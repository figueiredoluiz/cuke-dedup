//! Rule evaluation over the shared step-definition representation.

mod evidence;
pub(crate) mod fingerprints;
pub(crate) mod pair_records;
mod pairs;
pub(crate) mod parameter_types;
mod similarity;
mod string_metrics;
mod suppression;
mod usage;

pub use parameter_types::merge_parameter_types;
pub(crate) use suppression::UnmatchedSuppressionOutcome;

use crate::config::Config;
use crate::model::{AnalysisResult, FeatureStep, StepDefinition};
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::BTreeMap;

/// Default record and byte allowances for unused finding evidence.
pub(crate) const UNUSED_FINDING_LIMITS: (usize, usize) = (
    crate::resource_limits::MAX_UNUSED_FINDINGS,
    evidence::MAX_FINDING_EVIDENCE_BYTES,
);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CandidateSourceCensus {
    pub(crate) evaluated: usize,
    pub(crate) skipped: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnalysisCensus {
    pub(crate) incomplete: bool,
    pub(crate) truncated: bool,
    pub(crate) candidate_comparisons_evaluated: usize,
    pub(crate) skipped_candidate_comparisons: u64,
    pub(crate) truncated_structural_classes: usize,
    pub(crate) candidate_sources: BTreeMap<String, CandidateSourceCensus>,
}

impl AnalysisCensus {
    /// Accumulates the counts and completeness from independently evaluated scopes.
    pub(crate) fn merge(&mut self, other: Self) {
        self.incomplete |= other.incomplete;
        self.truncated |= other.truncated;
        self.candidate_comparisons_evaluated = self
            .candidate_comparisons_evaluated
            .saturating_add(other.candidate_comparisons_evaluated);
        self.skipped_candidate_comparisons = self
            .skipped_candidate_comparisons
            .saturating_add(other.skipped_candidate_comparisons);
        self.truncated_structural_classes = self
            .truncated_structural_classes
            .saturating_add(other.truncated_structural_classes);
        for (source, count) in other.candidate_sources {
            let total = self.candidate_sources.entry(source).or_default();
            total.evaluated = total.evaluated.saturating_add(count.evaluated);
            total.skipped = total.skipped.saturating_add(count.skipped);
        }
    }
}

/// Checks advisory suppressions once against the whole result.
pub(crate) fn unmatched_suppressions(
    config: &Config,
    definitions: &[StepDefinition],
) -> UnmatchedSuppressionOutcome {
    suppression::SuppressionIndex::new(config, definitions).unmatched()
}

#[derive(Debug)]
/// Analysis data plus diagnostics describing how complete the result is.
///
/// Callers that need to render partial results before failing should use
/// [`analyze_with_diagnostics`]. Callers that only accept complete analysis can use [`analyze`].
#[non_exhaustive]
pub struct AnalysisOutcome {
    /// Findings and analyzed inputs available before completeness handling.
    pub result: AnalysisResult,
    /// Diagnostics describing analysis that was bounded before it could finish.
    ///
    /// A non-empty list means findings are a subset of what a complete run would report, so the
    /// absence of a finding proves nothing. Findings that are present remain valid.
    pub incomplete: Vec<String>,
}

/// Evaluates every configured rule against extracted definitions and feature steps.
pub fn analyze(
    definitions: Vec<StepDefinition>,
    feature_steps: Vec<FeatureStep>,
    config: &Config,
) -> Result<AnalysisResult> {
    let outcome = analyze_with_diagnostics(definitions, feature_steps, config)?;
    if !outcome.incomplete.is_empty() {
        bail!(outcome.incomplete.join("; "));
    }
    Ok(outcome.result)
}

/// Runs analysis while preserving partial results when bounded work cannot complete.
///
/// A non-empty [`AnalysisOutcome::incomplete`] means findings are a subset of a complete run, so
/// the absence of a finding proves nothing. This form lets CLI and library consumers write
/// diagnostic reports and decide their own severity. Candidate-generation truncation and matcher
/// compilation limits are both surfaced through `incomplete`.
pub fn analyze_with_diagnostics(
    definitions: Vec<StepDefinition>,
    feature_steps: Vec<FeatureStep>,
    config: &Config,
) -> Result<AnalysisOutcome> {
    Ok(analyze_internal(
        definitions,
        feature_steps,
        config,
        false,
        None,
        None,
        Some(UNUSED_FINDING_LIMITS),
    )?
    .0)
}

/// Analyzes definitions with indirect usage merged from every selected Ruby source.
/// Missing metadata in the older entry points conservatively disables Ruby unused findings.
pub fn analyze_with_step_usage(
    definitions: Vec<StepDefinition>,
    feature_steps: Vec<FeatureStep>,
    config: &Config,
    usage: &crate::source_adapter::IndirectStepUsage,
) -> Result<AnalysisOutcome> {
    Ok(analyze_internal(
        definitions,
        feature_steps,
        config,
        false,
        Some(usage),
        None,
        Some(UNUSED_FINDING_LIMITS),
    )?
    .0)
}

/// CLI entry point: analysis with indirect usage that also returns the candidate census and the
/// config suppressions that select no definition. Missing unused limits disable unused findings.
pub(crate) fn analyze_for_cli(
    indirect_usage: &crate::source_adapter::IndirectStepUsage,
    definitions: Vec<StepDefinition>,
    feature_steps: Vec<FeatureStep>,
    config: &Config,
    pair_records: Option<&mut pair_records::PairRecords>,
    unused_limits: Option<(usize, usize)>,
) -> Result<(
    AnalysisOutcome,
    AnalysisCensus,
    suppression::UnmatchedSuppressionOutcome,
)> {
    analyze_internal(
        definitions,
        feature_steps,
        config,
        !config.mixed_analysis(),
        Some(indirect_usage),
        pair_records,
        unused_limits,
    )
}

/// Names two comparison domains in a mixed-domain refusal, in label order; two domains sharing a
/// label are named as such.
fn mixed_domains(left: &str, right: &str) -> String {
    match left.cmp(right) {
        std::cmp::Ordering::Equal => {
            format!("definitions from two comparison domains labelled `{left}`")
        }
        std::cmp::Ordering::Less => {
            format!("definitions from comparison domains `{left}` and `{right}`")
        }
        std::cmp::Ordering::Greater => {
            format!("definitions from comparison domains `{right}` and `{left}`")
        }
    }
}

/// Shared pipeline: pair rules, then feature usage and static overlap on the comparison budget the
/// pair stage left, indirect usage, and unused definitions; findings are sorted by primary path,
/// line, column and rule. Fails on invalid analysis limits or definitions from more than one
/// comparison domain. Unmatched suppressions are collected only when
/// `include_unmatched_suppressions` is set; `pair_records` receives one record per evaluated pair.
fn analyze_internal(
    definitions: Vec<StepDefinition>,
    feature_steps: Vec<FeatureStep>,
    config: &Config,
    include_unmatched_suppressions: bool,
    indirect_usage: Option<&crate::source_adapter::IndirectStepUsage>,
    pair_records: Option<&mut pair_records::PairRecords>,
    unused_limits: Option<(usize, usize)>,
) -> Result<(
    AnalysisOutcome,
    AnalysisCensus,
    suppression::UnmatchedSuppressionOutcome,
)> {
    config.validate_analysis_limits()?;
    let mut findings = Vec::new();
    if let Some(first) = definitions.first() {
        let domain = first.analysis_profile().domain;
        if let Some(other) = definitions
            .iter()
            .map(|d| d.analysis_profile().domain)
            .find(|other| *other != domain)
        {
            bail!(
                "{} require separate analysis runs with explicit definition and feature roots",
                mixed_domains(domain.label, other.label)
            );
        }
    }
    let suppressions = suppression::SuppressionIndex::new(config, &definitions);
    let pair_analysis = pairs::analyze_definition_pairs(
        &definitions,
        config,
        &suppressions,
        &mut findings,
        pair_records,
    );
    let overlap_budget = config
        .candidate_allowance()
        .saturating_sub(pair_analysis.census.candidate_comparisons_evaluated);
    let mut usage = usage::analyze_feature_usage(
        &definitions,
        &feature_steps,
        config,
        &suppressions,
        &mut findings,
        overlap_budget,
    );
    usage::apply_indirect_usage(&definitions, indirect_usage, config, &mut usage);
    let unused_incomplete = unused_limits.and_then(|limits| {
        usage::analyze_unused_with_limits(
            &definitions,
            &usage.used,
            config,
            &suppressions,
            &mut findings,
            usage.suppression_remaining,
            limits,
        )
    });
    let unused_truncated = unused_incomplete.is_some();
    usage.incomplete.extend(unused_incomplete);
    let unmatched_suppressions = if include_unmatched_suppressions {
        suppressions.unmatched()
    } else {
        suppression::UnmatchedSuppressionOutcome::default()
    };
    findings.sort_by(|left, right| {
        left.primary
            .path
            .cmp(&right.primary.path)
            .then(left.primary.line.cmp(&right.primary.line))
            .then(left.primary.column.cmp(&right.primary.column))
            .then(left.rule.cmp(&right.rule))
    });
    let mut census = pair_analysis.census;
    census.candidate_comparisons_evaluated = census
        .candidate_comparisons_evaluated
        .saturating_add(usage.overlap_census.evaluated);
    census.skipped_candidate_comparisons = census
        .skipped_candidate_comparisons
        .saturating_add(usage.overlap_census.skipped);
    census.truncated |= usage.overlap_census.skipped > 0;
    census.truncated |= usage.ambiguity_truncated || unused_truncated;
    census
        .candidate_sources
        .insert("matcherOverlap".to_owned(), usage.overlap_census);
    let mut incomplete = usage.incomplete;
    incomplete.extend(pair_analysis.incomplete);
    census.incomplete |= !incomplete.is_empty();
    Ok((
        AnalysisOutcome {
            result: AnalysisResult {
                definitions,
                feature_steps,
                findings,
            },
            incomplete,
        },
        census,
        unmatched_suppressions,
    ))
}

#[cfg(test)]
mod tests;
