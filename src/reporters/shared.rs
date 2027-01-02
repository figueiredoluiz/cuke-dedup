use super::{CliReportMetadata, CorpusCensus, ReportContext, Summary, JSON_SCHEMA_VERSION};
use crate::analysis::AnalysisCensus;
use crate::display_text::is_invisible_format;
use crate::model::{
    AnalysisResult, DefinitionCluster, DefinitionComparison, Finding, FindingEvidence, MatcherDiff,
    Rule, Severity, SourceLocation, Suppression,
};
use crate::resource_limits::{LimitedWriter, MAX_BUFFERED_REPORT_BYTES, MAX_REPORT_FIELD_BYTES};
use anyhow::Result;
use serde::Serialize;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::Path;

#[cfg(not(test))]
pub(super) const MAX_BUFFERED_REPORT_FINDINGS: usize = 10_000;
#[cfg(test)]
pub(super) const MAX_BUFFERED_REPORT_FINDINGS: usize = 100;
#[cfg(not(test))]
pub(super) const MAX_REPORTED_CLUSTER_MEMBERS: usize = 256;
#[cfg(test)]
pub(super) const MAX_REPORTED_CLUSTER_MEMBERS: usize = 16;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JsonReport<'a> {
    schema_version: &'static str,
    summary: Summary,
    #[serde(skip_serializing_if = "Option::is_none")]
    metrics: Option<&'a super::ExecutionMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    corpus: Option<CorpusCensus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis: Option<AnalysisCensus>,
    findings: Vec<ReportFinding>,
    findings_truncated: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReportFinding {
    rule: Rule,
    severity: Severity,
    message: String,
    primary: ReportLocation,
    related: Vec<ReportLocation>,
    related_locations_truncated: bool,
    evidence: FindingEvidence,
    suggested_action: String,
    suppression: Option<Suppression>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReportLocation {
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) column: usize,
    pub(super) end_line: usize,
    pub(super) end_column: usize,
}

pub(super) struct BoundedFindings<'a> {
    pub(super) findings: Vec<&'a Finding>,
    pub(super) truncated: usize,
}

/// Selects up to `MAX_BUFFERED_REPORT_FINDINGS` findings by `finding_priority`, keeping input
/// order within each priority and skipping findings that do not fit the format byte budget.
///
/// `active_only` excludes inactive findings first; `truncated` counts the eligible findings left
/// out.
pub(super) fn bounded_findings<'a>(
    result: &'a AnalysisResult,
    active_only: bool,
    mut finding_cost: impl FnMut(&Finding) -> Option<usize>,
) -> BoundedFindings<'a> {
    let eligible = |finding: &&Finding| !active_only || finding.is_active();
    let total = result.findings.iter().filter(eligible).count();
    let mut findings = Vec::with_capacity(total.min(MAX_BUFFERED_REPORT_FINDINGS));
    // Reserve space for the template, summaries, rule descriptors, and CLI metadata.
    let mut remaining = MAX_BUFFERED_REPORT_BYTES - 64 * 1024;
    for priority in 0..4 {
        for finding in result.findings.iter().filter(eligible) {
            if finding_priority(finding) == priority {
                if findings.len() == MAX_BUFFERED_REPORT_FINDINGS {
                    return BoundedFindings {
                        truncated: total - findings.len(),
                        findings,
                    };
                }
                let Some(cost) = finding_cost(finding).filter(|cost| *cost <= remaining) else {
                    continue;
                };
                remaining -= cost;
                findings.push(finding);
            }
        }
    }
    BoundedFindings {
        truncated: total - findings.len(),
        findings,
    }
}

/// Counts a JSON finding at its actual depth inside the report's findings array.
pub(super) fn json_finding_cost(finding: &Finding, root: &Path) -> Option<usize> {
    pretty_json_cost(&convert_finding(finding, root), 2)
}

/// Retains the conservative HTML charge for visible cards, escaped embedded data and markup.
pub(super) fn html_finding_cost(finding: &Finding, root: &Path) -> Option<usize> {
    let mut counter = LimitedWriter {
        inner: io::sink(),
        remaining: MAX_BUFFERED_REPORT_BYTES,
    };
    serde_json::to_writer(&mut counter, &convert_finding(finding, root)).ok()?;
    Some(
        (MAX_BUFFERED_REPORT_BYTES - counter.remaining)
            .saturating_mul(18)
            .saturating_add(4096),
    )
}

/// Counts actual pretty JSON bytes plus enclosing indentation and the array separator.
pub(super) fn pretty_json_cost(value: &impl Serialize, depth: usize) -> Option<usize> {
    let mut counter = JsonCostCounter {
        bytes: depth * 2 + 2,
        extra_indent: depth * 2,
    };
    serde_json::to_writer_pretty(&mut counter, value).ok()?;
    Some(counter.bytes)
}

/// Accounts for the indentation added when a pretty JSON value is nested in its report.
struct JsonCostCounter {
    bytes: usize,
    extra_indent: usize,
}

impl Write for JsonCostCounter {
    /// Rejects oversized values while counting every newline's enclosing indentation.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let indent = bytes.iter().filter(|byte| **byte == b'\n').count() * self.extra_indent;
        let next = self
            .bytes
            .saturating_add(bytes.len())
            .saturating_add(indent);
        if next > MAX_BUFFERED_REPORT_BYTES {
            return Err(io::Error::other("report finding exceeds byte budget"));
        }
        self.bytes = next;
        Ok(bytes.len())
    }

    /// The counter has no buffered output to flush.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Ranks a finding for report order: 0 active error, 1 other active, 2 inactive error, 3 other.
fn finding_priority(finding: &Finding) -> u8 {
    match (finding.is_active(), finding.severity) {
        (true, Severity::Error) => 0,
        (true, _) => 1,
        (false, Severity::Error) => 2,
        (false, _) => 3,
    }
}

/// Builds the JSON report value without corpus or analysis censuses.
pub(super) fn report_value<'a>(context: &ReportContext<'a>) -> JsonReport<'a> {
    report_value_with_metadata(context, None, json_finding_cost)
}

/// Builds the JSON report value from up to `MAX_BUFFERED_REPORT_FINDINGS` findings, active before
/// inactive, adding corpus and analysis censuses when `metadata` is given.
pub(super) fn report_value_with_metadata<'a>(
    context: &ReportContext<'a>,
    metadata: Option<&CliReportMetadata<'_>>,
    finding_cost: fn(&Finding, &Path) -> Option<usize>,
) -> JsonReport<'a> {
    let selected = bounded_findings(context.result, false, |finding| {
        finding_cost(finding, context.root)
    });
    JsonReport {
        schema_version: JSON_SCHEMA_VERSION,
        summary: context.summary.clone(),
        metrics: context.metrics,
        corpus: metadata.map(|metadata| metadata.corpus.clone()),
        analysis: metadata.map(|metadata| metadata.analysis.clone()),
        findings: selected
            .findings
            .into_iter()
            .map(|finding| convert_finding(finding, context.root))
            .collect(),
        findings_truncated: selected.truncated,
    }
}

/// Converts a finding for structured reports, sanitizing text with `report_safe`.
///
/// Keeps up to `MAX_REPORTED_CLUSTER_MEMBERS` cluster fingerprints and one fewer related
/// locations, flagging either cut. Every string is sampled before copying and sanitizing.
fn convert_finding(finding: &Finding, root: &Path) -> ReportFinding {
    let retained_related = MAX_REPORTED_CLUSTER_MEMBERS.saturating_sub(1);
    ReportFinding {
        rule: finding.rule,
        severity: finding.severity,
        message: report_safe(&finding.message),
        primary: convert_location(&finding.primary, root),
        related: finding
            .related
            .iter()
            .take(retained_related)
            .map(|location| convert_location(location, root))
            .collect(),
        related_locations_truncated: finding.related.len() > retained_related,
        evidence: convert_evidence(&finding.evidence),
        suggested_action: report_safe(&finding.suggested_action),
        suppression: finding.suppression.as_ref().map(|suppression| Suppression {
            reason: report_safe(&suppression.reason),
        }),
    }
}

/// Sanitizes comparison and cluster evidence while retaining scores, counts and omission flags.
fn convert_evidence(evidence: &FindingEvidence) -> FindingEvidence {
    let comparison = evidence
        .comparison
        .as_ref()
        .map(|comparison| DefinitionComparison {
            left_fingerprint: report_safe(&comparison.left_fingerprint),
            right_fingerprint: report_safe(&comparison.right_fingerprint),
            left_matcher: report_safe(&comparison.left_matcher),
            right_matcher: report_safe(&comparison.right_matcher),
            left_handler: report_safe(&comparison.left_handler),
            right_handler: report_safe(&comparison.right_handler),
            matcher_diff: MatcherDiff {
                prefix: report_safe(&comparison.matcher_diff.prefix),
                left_change: report_safe(&comparison.matcher_diff.left_change),
                right_change: report_safe(&comparison.matcher_diff.right_change),
                suffix: report_safe(&comparison.matcher_diff.suffix),
            },
        });
    let cluster = evidence.cluster.as_ref().map(|cluster| {
        let definition_fingerprints = cluster
            .definition_fingerprints
            .iter()
            .take(MAX_REPORTED_CLUSTER_MEMBERS)
            .map(|fingerprint| report_safe(fingerprint))
            .collect::<Vec<_>>();
        DefinitionCluster {
            member_count: cluster.member_count,
            members_truncated: cluster.members_truncated
                || definition_fingerprints.len() < cluster.member_count,
            definition_fingerprints,
            pair_findings_collapsed: cluster.pair_findings_collapsed,
        }
    });
    FindingEvidence {
        matcher_similarity: evidence.matcher_similarity,
        handler_similarity: evidence.handler_similarity,
        matcher_difference: report_safe(&evidence.matcher_difference),
        handler_evidence: report_safe(&evidence.handler_evidence),
        comparison,
        cluster,
    }
}

/// Converts a location with its path made relative to `root` when under it, `/`-separated, and
/// sanitized with `report_safe`.
pub(super) fn convert_location(location: &SourceLocation, root: &Path) -> ReportLocation {
    ReportLocation {
        path: display_path(location, root, true),
        line: location.line,
        column: location.column,
        end_line: location.end_line,
        end_column: location.end_column,
    }
}

/// Projects the root-relative path once, before adding the display location suffix.
fn display_path(location: &SourceLocation, root: &Path, keep_whitespace: bool) -> String {
    let relative_path = location
        .path
        .strip_prefix(root)
        .unwrap_or(&location.path)
        .as_os_str();
    if let Some(text) = relative_path.to_str() {
        return sanitize(text, keep_whitespace, true);
    }

    #[cfg(unix)]
    let characters = relative_path
        .as_encoded_bytes()
        .utf8_chunks()
        .flat_map(|chunk| {
            chunk
                .valid()
                .chars()
                .chain((!chunk.invalid().is_empty()).then_some(char::REPLACEMENT_CHARACTER))
        });
    #[cfg(windows)]
    let characters = {
        use std::os::windows::ffi::OsStrExt;
        char::decode_utf16(relative_path.encode_wide())
            .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
    };
    #[cfg(any(unix, windows))]
    {
        sanitize_characters(characters, None, keep_whitespace, true)
    }
    #[cfg(not(any(unix, windows)))]
    {
        sanitize(&relative_path.to_string_lossy(), keep_whitespace, true)
    }
}

/// Formats a sampled root-relative path and its source position without copying the full path.
pub(super) fn display_location(
    location: &SourceLocation,
    root: &Path,
    keep_whitespace: bool,
) -> String {
    let path = display_path(location, root, keep_whitespace);
    format!("{path}:{}:{}", location.line, location.column)
}

/// Formats `count` and `singular`, appending `s` unless `count` is 1.
pub(super) fn count_label(count: usize, singular: &str) -> String {
    let suffix = if count == 1 { "" } else { "s" };
    format!("{count} {singular}{suffix}")
}

/// Escapes invisible formatting, drops unwanted controls, and bounds source and rendered bytes.
fn sanitize(value: &str, keep_whitespace: bool, normalize_separators: bool) -> String {
    sanitize_characters(
        value.chars(),
        Some(value.len()),
        keep_whitespace,
        normalize_separators,
    )
}

/// Stores only the rendered prefix. When a lossy path's length is unknown, counts its trailing
/// decoded bytes after truncation without collecting the whole path.
fn sanitize_characters(
    mut characters: impl Iterator<Item = char>,
    source_len: Option<usize>,
    keep_whitespace: bool,
    normalize_separators: bool,
) -> String {
    let limit = MAX_REPORT_FIELD_BYTES;
    let marker_boundary = limit - 64;
    let mut rendered = String::with_capacity(source_len.unwrap_or(limit).min(limit));
    let mut consumed = 0;
    let mut retained = (0, 0);
    for character in characters.by_ref() {
        consumed += character.len_utf8();
        if consumed > limit {
            break;
        }
        if is_invisible_format(character) {
            let _ = write!(rendered, "{}", character.escape_unicode());
        } else if !character.is_control()
            || (keep_whitespace && matches!(character, '\n' | '\r' | '\t'))
        {
            rendered.push(match character {
                '\\' if normalize_separators => '/',
                other => other,
            });
        }
        if rendered.len() > limit {
            break;
        }
        if consumed <= marker_boundary && rendered.len() <= marker_boundary {
            retained = (consumed, rendered.len());
        }
    }
    if consumed > limit || rendered.len() > limit {
        let source_len =
            source_len.unwrap_or_else(|| consumed + characters.map(char::len_utf8).sum::<usize>());
        rendered.truncate(retained.1);
        let _ = write!(rendered, "… [{} bytes omitted]", source_len - retained.0);
    }
    rendered
}

/// Sanitizes text for a terminal, where even newlines and tabs would break line-oriented output.
pub(super) fn terminal_safe(value: &str) -> String {
    sanitize(value, false, false)
}

/// Sanitizes text for structured reports, which preserve intentional line breaks and tabs.
pub(super) fn report_safe(value: &str) -> String {
    sanitize(value, true, false)
}

/// Serializes through a capped writer so escape expansion cannot allocate an oversized output.
pub(super) fn bounded_json(value: &impl Serialize, pretty: bool) -> Result<String> {
    let mut writer = LimitedWriter {
        inner: Vec::new(),
        remaining: MAX_BUFFERED_REPORT_BYTES,
    };
    if pretty {
        serde_json::to_writer_pretty(&mut writer, value)?;
    } else {
        serde_json::to_writer(&mut writer, value)?;
    }
    Ok(String::from_utf8(writer.inner)?)
}

#[cfg(test)]
mod tests;
