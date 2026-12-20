use super::shared::{
    bounded_findings, count_label, display_location, terminal_safe, BoundedFindings,
    MAX_REPORTED_CLUSTER_MEMBERS,
};
use super::{ReportContext, Summary};
use crate::model::{Finding, Rule};
use anyhow::Result;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

/// Writes a plain-text terminal report to `writer`.
pub fn write_terminal(context: &ReportContext<'_>, writer: &mut dyn Write) -> Result<()> {
    write_terminal_with_color(context, writer, false)
}

/// Writes up to `MAX_BUFFERED_REPORT_FINDINGS` active findings grouped by rule, then the summary
/// and, when metrics are present, the detection time; `color` enables ANSI escapes.
pub(super) fn write_terminal_with_color(
    context: &ReportContext<'_>,
    writer: &mut dyn Write,
    color: bool,
) -> Result<()> {
    let mut limited = crate::resource_limits::LimitedWriter {
        inner: writer,
        remaining: crate::resource_limits::MAX_BUFFERED_REPORT_BYTES,
    };
    let writer = &mut limited;
    writeln!(writer, "CukeDedup v{}", context.tool_version)?;
    writeln!(writer)?;
    let findings_truncated = write_grouped_findings(context, writer, color)?;
    write_terminal_footer(context, writer, color, findings_truncated)
}

/// Selects active findings once, then writes them in rule and input order.
fn write_grouped_findings(
    context: &ReportContext<'_>,
    writer: &mut dyn Write,
    color: bool,
) -> Result<usize> {
    let mut wrote_rule = false;
    let mut findings_by_rule: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let selected = selected_terminal_findings(context, color);
    let findings_truncated = selected.truncated;
    for finding in selected.findings {
        findings_by_rule
            .entry(finding.rule)
            .or_default()
            .push(finding);
    }
    for (rule, findings) in findings_by_rule {
        if wrote_rule {
            writeln!(writer)?;
        }
        write_rule_group(rule, findings, context.root, writer, color)?;
        wrote_rule = true;
    }
    Ok(findings_truncated)
}

/// Charges each selected finding for its actual terminal bytes.
fn selected_terminal_findings<'a>(context: &ReportContext<'a>, color: bool) -> BoundedFindings<'a> {
    bounded_findings(context.result, true, |finding| {
        let mut counter = crate::resource_limits::LimitedWriter {
            inner: std::io::sink(),
            remaining: crate::resource_limits::MAX_BUFFERED_REPORT_BYTES,
        };
        write_finding(finding, context.root, &mut counter, color).ok()?;
        Some(crate::resource_limits::MAX_BUFFERED_REPORT_BYTES - counter.remaining + 1)
    })
}

/// Writes one rule heading and its retained findings in input order.
fn write_rule_group(
    rule: Rule,
    findings: Vec<&Finding>,
    root: &Path,
    writer: &mut dyn Write,
    color: bool,
) -> Result<()> {
    writeln!(writer, "{}", colorize(rule.to_string(), "1;36", color))?;
    writeln!(writer)?;
    for (index, finding) in findings.into_iter().enumerate() {
        if index > 0 {
            writeln!(writer)?;
        }
        write_finding(finding, root, writer, color)?;
    }
    Ok(())
}

/// Writes the complete-analysis totals after the bounded finding groups.
fn write_terminal_footer(
    context: &ReportContext<'_>,
    writer: &mut dyn Write,
    color: bool,
    findings_truncated: usize,
) -> Result<()> {
    write_terminal_analysis_summary(context, writer, findings_truncated)?;
    write_terminal_completion(context, writer, color)
}

/// Writes totals and omission details without replacing the analysis result.
fn write_terminal_analysis_summary(
    context: &ReportContext<'_>,
    writer: &mut dyn Write,
    findings_truncated: usize,
) -> Result<()> {
    let summary = &context.summary;
    if summary.findings > 0 {
        writeln!(writer)?;
    }
    if findings_truncated > 0 {
        writeln!(
            writer,
            "Showing the highest-severity findings; {} additional active findings omitted",
            findings_truncated
        )?;
    }
    writeln!(
        writer,
        "Analyzed {} and {}: {}, {}, {} suppressed",
        count_label(summary.definitions_analyzed, "definition"),
        count_label(summary.feature_steps_analyzed, "feature step"),
        count_label(summary.errors, "error"),
        count_label(summary.warnings, "warning"),
        summary.suppressed
    )?;
    write_duplication_summary(summary, writer)
}

/// Writes duplication totals and the contributing rule list when present.
fn write_duplication_summary(summary: &Summary, writer: &mut dyn Write) -> Result<()> {
    writeln!(
        writer,
        "Duplication: {} of {} definitions ({:.2}%), threshold {:.2}% — {}",
        summary.duplication.duplicated_definitions,
        summary.duplication.total_definitions,
        summary.duplication.percentage,
        summary.duplication.threshold,
        if summary.duplication.passed {
            "PASS"
        } else {
            "FAIL"
        }
    )?;
    if !summary.duplication.rules.is_empty() {
        writeln!(
            writer,
            "Contributing rules: {}",
            summary
                .duplication
                .rules
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )?;
    }
    Ok(())
}

/// Writes the final finding count and optional detection time.
fn write_terminal_completion(
    context: &ReportContext<'_>,
    writer: &mut dyn Write,
    color: bool,
) -> Result<()> {
    let summary = &context.summary;
    writeln!(writer)?;
    writeln!(
        writer,
        "{}",
        colorize(
            format!("Found {}.", count_label(summary.findings, "finding")),
            "90",
            color
        )
    )?;
    if let Some(metrics) = context.metrics {
        writeln!(
            writer,
            "{}",
            colorize(
                format!(
                    "Detection time: {:.1} ms",
                    metrics.discovery_ms + metrics.parsing_ms + metrics.analysis_ms
                ),
                "90",
                color
            )
        )?;
    }
    Ok(())
}

/// Writes one bounded finding identically during byte accounting and final rendering.
fn write_finding(
    finding: &Finding,
    root: &Path,
    writer: &mut dyn Write,
    color: bool,
) -> Result<()> {
    // The active-finding selection excludes Off.
    let severity_color = if finding.severity == crate::model::Severity::Error {
        "31"
    } else {
        "33"
    };
    let severity = colorize(format!("[{}]", finding.severity), severity_color, color);
    writeln!(writer, "  {severity} {}", terminal_safe(&finding.message))?;
    writeln!(
        writer,
        "    --> {}",
        colorize(display_location(&finding.primary, root, false), "94", color)
    )?;
    write_related_locations(finding, root, writer, color)?;
    write_finding_evidence(finding, writer)?;
    writeln!(
        writer,
        "    action: {}",
        terminal_safe(&finding.suggested_action)
    )?;
    Ok(())
}

/// Writes retained related locations and the omitted-location count.
fn write_related_locations(
    finding: &Finding,
    root: &Path,
    writer: &mut dyn Write,
    color: bool,
) -> Result<()> {
    let retained_related = MAX_REPORTED_CLUSTER_MEMBERS.saturating_sub(1);
    for related in finding.related.iter().take(retained_related) {
        writeln!(
            writer,
            "    related: {}",
            colorize(display_location(related, root, false), "94", color)
        )?;
    }
    if finding.related.len() > retained_related {
        writeln!(
            writer,
            "    related: ... {} more locations omitted",
            finding.related.len() - retained_related
        )?;
    }
    Ok(())
}

/// Writes only the evidence fields that carry report text.
fn write_finding_evidence(finding: &Finding, writer: &mut dyn Write) -> Result<()> {
    if !finding.evidence.matcher_difference.is_empty() {
        writeln!(
            writer,
            "    evidence: {}",
            terminal_safe(&finding.evidence.matcher_difference)
        )?;
    }
    if !finding.evidence.handler_evidence.is_empty() {
        writeln!(
            writer,
            "    handler: {}",
            terminal_safe(&finding.evidence.handler_evidence)
        )?;
    }
    Ok(())
}

/// Wraps `text` in the ANSI SGR `code` and a reset when `enabled`; otherwise returns it unchanged.
fn colorize(text: String, code: &str, enabled: bool) -> String {
    if enabled {
        format!("\u{1b}[{code}m{text}\u{1b}[0m")
    } else {
        text
    }
}
