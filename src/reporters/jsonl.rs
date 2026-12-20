use super::shared::{convert_location, report_safe, ReportLocation, MAX_REPORTED_CLUSTER_MEMBERS};
use super::{
    CliReportMetadata, CorpusCensus, ExecutionMetrics, ReportContext, Summary, JSONL_SCHEMA_VERSION,
};
use crate::analysis::AnalysisCensus;
use crate::model::{Finding, MatcherDiff, Rule, Severity};
use crate::resource_limits::{LimitedWriter, MAX_BUFFERED_REPORT_BYTES};
use anyhow::{Context, Result};
use serde::Serialize;
use std::io::{BufWriter, Write};

pub(super) const JSONL_TEXT_LIMIT_CHARS: usize = 2_000;
const MAX_JSONL_FINDINGS: usize = 10_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonlFinding {
    schema_version: &'static str,
    #[serde(rename = "type")]
    record_type: &'static str,
    tool_version: &'static str,
    fingerprint: String,
    active: bool,
    contributes_to_threshold: bool,
    rule: Rule,
    severity: Severity,
    message: String,
    primary: ReportLocation,
    related: Vec<ReportLocation>,
    related_locations_truncated: bool,
    evidence: JsonlEvidence,
    suggested_action: String,
    suppression: Option<JsonlSuppression>,
    truncated_fields: Vec<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonlEvidence {
    matcher_similarity: Option<f64>,
    handler_similarity: Option<f64>,
    matcher_difference: String,
    handler_evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison: Option<JsonlComparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cluster: Option<JsonlCluster>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonlCluster {
    member_count: usize,
    definition_fingerprints: Vec<String>,
    pair_findings_collapsed: usize,
    members_truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonlComparison {
    left_fingerprint: String,
    right_fingerprint: String,
    left_matcher: String,
    right_matcher: String,
    left_handler: String,
    right_handler: String,
    matcher_diff: JsonlMatcherDiff,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonlMatcherDiff {
    prefix: String,
    left_change: String,
    right_change: String,
    suffix: String,
}

#[derive(Serialize)]
struct JsonlSuppression {
    reason: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonlSummary<'a> {
    schema_version: &'static str,
    #[serde(rename = "type")]
    record_type: &'static str,
    tool_version: &'static str,
    summary: &'a Summary,
    #[serde(skip_serializing_if = "Option::is_none")]
    metrics: Option<&'a ExecutionMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    corpus: Option<CorpusCensus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis: Option<AnalysisCensus>,
    record_count: usize,
    findings_truncated: usize,
    truncated: bool,
}

/// Renders at most 10,000 finding records and a final summary within 16 MiB, including newlines.
/// Long free-text evidence is capped and named in each finding's `truncatedFields`; the summary counts omitted findings while preserving full-analysis totals.
pub fn render_jsonl(context: &ReportContext<'_>) -> Result<String> {
    let mut output = Vec::new();
    write_jsonl_context(context, None, &mut output)?;
    Ok(String::from_utf8(output)?)
}

/// Streams bounded finding records in input order and a complete summary, optionally with CLI censuses.
pub(super) fn write_jsonl_context(
    context: &ReportContext<'_>,
    metadata: Option<&CliReportMetadata<'_>>,
    writer: &mut dyn Write,
) -> Result<()> {
    write_jsonl_with_limits(
        context,
        metadata,
        writer,
        MAX_JSONL_FINDINGS,
        MAX_BUFFERED_REPORT_BYTES,
    )
}

/// Reserves the largest possible summary first, skips non-fitting records, and enforces both ceilings.
pub(super) fn write_jsonl_with_limits(
    context: &ReportContext<'_>,
    metadata: Option<&CliReportMetadata<'_>>,
    writer: &mut dyn Write,
    max_findings: usize,
    max_bytes: usize,
) -> Result<()> {
    let total = context.result.findings.len();
    let mut summary = JsonlSummary {
        schema_version: JSONL_SCHEMA_VERSION,
        record_type: "summary",
        tool_version: context.tool_version,
        summary: &context.summary,
        metrics: context.metrics,
        corpus: metadata.map(|metadata| metadata.corpus.clone()),
        analysis: metadata.map(|metadata| metadata.analysis.clone()),
        record_count: total + 1,
        findings_truncated: total,
        truncated: false,
    };
    // Counts can only lose digits, and `false` is longer than `true`.
    let reserved = jsonl_record(&summary, max_bytes)
        .context("JSONL summary exceeds the report byte limit")?
        .len();
    let mut writer = LimitedWriter {
        inner: BufWriter::new(writer),
        remaining: max_bytes,
    };
    let emitted = write_jsonl_findings(context, &mut writer, max_findings, reserved)?;
    summary.record_count = emitted + 1;
    summary.findings_truncated = total - emitted;
    summary.truncated = emitted < total;
    writer.write_all(
        &jsonl_record(&summary, reserved).context("failed to serialize JSONL summary")?,
    )?;
    writer.flush()?;
    Ok(())
}

/// Writes only complete finding records that fit after reserving the summary.
fn write_jsonl_findings(
    context: &ReportContext<'_>,
    writer: &mut LimitedWriter<impl Write>,
    max_findings: usize,
    reserved: usize,
) -> Result<usize> {
    let mut emitted = 0;
    for finding in &context.result.findings {
        if emitted == max_findings {
            break;
        }
        let Some(bytes) = fitting_jsonl_record(
            &jsonl_finding(finding, context),
            writer.remaining - reserved,
        )
        .context("failed to serialize JSONL finding")?
        else {
            continue;
        };
        writer.write_all(&bytes)?;
        emitted += 1;
    }
    Ok(emitted)
}

/// Omits only capacity failures from the owned record buffer, preserving serialization errors.
pub(super) fn fitting_jsonl_record(
    record: &impl Serialize,
    budget: usize,
) -> serde_json::Result<Option<Vec<u8>>> {
    match jsonl_record(record, budget) {
        Ok(bytes) => Ok(Some(bytes)),
        // The owned Vec writer can fail only when the record exceeds its remaining budget.
        Err(error) if error.is_io() => Ok(None),
        Err(error) => Err(error),
    }
}

/// Serializes a complete newline-terminated record within its byte budget.
fn jsonl_record(record: &impl Serialize, budget: usize) -> serde_json::Result<Vec<u8>> {
    let mut output = LimitedWriter {
        inner: Vec::new(),
        remaining: budget,
    };
    serde_json::to_writer(&mut output, record)?;
    output.write_all(b"\n").map_err(serde_json::Error::io)?;
    Ok(output.inner)
}

/// Converts a finding to a JSONL record with free text capped by `bounded_jsonl_text`.
///
/// Keeps up to `MAX_REPORTED_CLUSTER_MEMBERS` cluster fingerprints and one fewer related
/// locations, flagging either cut; fingerprint strings are also bounded and sanitized.
fn jsonl_finding(finding: &Finding, context: &ReportContext<'_>) -> JsonlFinding {
    let mut truncated_fields = Vec::new();
    let message = bounded_jsonl_text(&finding.message, "message", &mut truncated_fields);
    let evidence = jsonl_evidence(finding, &mut truncated_fields);
    let retained_related = MAX_REPORTED_CLUSTER_MEMBERS.saturating_sub(1);
    let suggested_action = bounded_jsonl_text(
        &finding.suggested_action,
        "suggestedAction",
        &mut truncated_fields,
    );
    let suppression = finding
        .suppression
        .as_ref()
        .map(|suppression| JsonlSuppression {
            reason: bounded_jsonl_text(
                &suppression.reason,
                "suppression.reason",
                &mut truncated_fields,
            ),
        });
    JsonlFinding {
        schema_version: JSONL_SCHEMA_VERSION,
        record_type: "finding",
        tool_version: context.tool_version,
        fingerprint: crate::modes::finding_fingerprint(finding),
        active: finding.is_active(),
        contributes_to_threshold: finding.is_active()
            && finding.severity == Severity::Error
            && finding.rule.contributes_to_duplication_threshold(),
        rule: finding.rule,
        severity: finding.severity,
        message,
        primary: convert_location(&finding.primary, context.root),
        related: finding
            .related
            .iter()
            .take(retained_related)
            .map(|location| convert_location(location, context.root))
            .collect(),
        related_locations_truncated: finding.related.len() > retained_related,
        evidence,
        suggested_action,
        suppression,
        truncated_fields,
    }
}

/// Builds evidence in the stable truncation-field order used by JSONL records.
fn jsonl_evidence(finding: &Finding, truncated_fields: &mut Vec<&'static str>) -> JsonlEvidence {
    let matcher_difference = bounded_jsonl_text(
        &finding.evidence.matcher_difference,
        "evidence.matcherDifference",
        truncated_fields,
    );
    let handler_evidence = bounded_jsonl_text(
        &finding.evidence.handler_evidence,
        "evidence.handlerEvidence",
        truncated_fields,
    );
    JsonlEvidence {
        matcher_similarity: finding.evidence.matcher_similarity,
        handler_similarity: finding.evidence.handler_similarity,
        matcher_difference,
        handler_evidence,
        comparison: jsonl_comparison(finding, truncated_fields),
        cluster: jsonl_cluster(finding),
    }
}

/// Converts optional pair evidence without changing its field order or text bounds.
fn jsonl_comparison(
    finding: &Finding,
    truncated_fields: &mut Vec<&'static str>,
) -> Option<JsonlComparison> {
    finding
        .evidence
        .comparison
        .as_ref()
        .map(|comparison| JsonlComparison {
            left_fingerprint: report_safe(&comparison.left_fingerprint),
            right_fingerprint: report_safe(&comparison.right_fingerprint),
            left_matcher: bounded_jsonl_text(
                &comparison.left_matcher,
                "evidence.comparison.leftMatcher",
                truncated_fields,
            ),
            right_matcher: bounded_jsonl_text(
                &comparison.right_matcher,
                "evidence.comparison.rightMatcher",
                truncated_fields,
            ),
            left_handler: bounded_jsonl_text(
                &comparison.left_handler,
                "evidence.comparison.leftHandler",
                truncated_fields,
            ),
            right_handler: bounded_jsonl_text(
                &comparison.right_handler,
                "evidence.comparison.rightHandler",
                truncated_fields,
            ),
            matcher_diff: jsonl_matcher_diff(&comparison.matcher_diff, truncated_fields),
        })
}

/// Caps each matcher-diff segment in its serialized field order.
fn jsonl_matcher_diff(
    diff: &MatcherDiff,
    truncated_fields: &mut Vec<&'static str>,
) -> JsonlMatcherDiff {
    JsonlMatcherDiff {
        prefix: bounded_jsonl_text(
            &diff.prefix,
            "evidence.comparison.matcherDiff.prefix",
            truncated_fields,
        ),
        left_change: bounded_jsonl_text(
            &diff.left_change,
            "evidence.comparison.matcherDiff.leftChange",
            truncated_fields,
        ),
        right_change: bounded_jsonl_text(
            &diff.right_change,
            "evidence.comparison.matcherDiff.rightChange",
            truncated_fields,
        ),
        suffix: bounded_jsonl_text(
            &diff.suffix,
            "evidence.comparison.matcherDiff.suffix",
            truncated_fields,
        ),
    }
}

/// Keeps the bounded cluster fingerprint list and its truncation signal together.
fn jsonl_cluster(finding: &Finding) -> Option<JsonlCluster> {
    finding
        .evidence
        .cluster
        .as_ref()
        .map(|cluster| JsonlCluster {
            member_count: cluster.member_count,
            definition_fingerprints: cluster
                .definition_fingerprints
                .iter()
                .take(MAX_REPORTED_CLUSTER_MEMBERS)
                .map(|fingerprint| report_safe(fingerprint))
                .collect(),
            pair_findings_collapsed: cluster.pair_findings_collapsed,
            members_truncated: cluster.members_truncated
                || cluster.definition_fingerprints.len() > MAX_REPORTED_CLUSTER_MEMBERS,
        })
}

/// Sanitizes `value` with `report_safe` and caps it at `JSONL_TEXT_LIMIT_CHARS` characters; a cut
/// value ends with `…` and adds `field` to `truncated_fields`.
fn bounded_jsonl_text(
    value: &str,
    field: &'static str,
    truncated_fields: &mut Vec<&'static str>,
) -> String {
    let sampled = value.len() > crate::resource_limits::MAX_REPORT_FIELD_BYTES;
    let value = report_safe(value);
    if sampled {
        truncated_fields.push(field);
    }
    if value.chars().count() <= JSONL_TEXT_LIMIT_CHARS {
        return value;
    }
    if !sampled {
        truncated_fields.push(field);
    }
    value
        .chars()
        .take(JSONL_TEXT_LIMIT_CHARS.saturating_sub(1))
        .chain(std::iter::once('\u{2026}'))
        .collect()
}
