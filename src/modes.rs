//! Changed-files and existing-findings baseline modes for incremental CI adoption.

use crate::model::{stable_fingerprint_parts, Finding, Rule, StepDefinition, Suppression};
use crate::resource_limits::{LimitedWriter, MAX_BASELINE_INPUT_BYTES};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
mod comparison_snapshot;
mod git_config;
mod git_metadata;
mod git_process;
mod git_view;
mod index_links;
mod listing;
mod native_changes;
mod reference;

#[cfg(target_os = "linux")]
pub(crate) use comparison_snapshot::SnapshotKind;
use git_config::read_worktree_configuration;
use git_process::{path_from_git_bytes, read_git_process};
pub(crate) use git_view::feature_repository_root;
pub(crate) use index_links::IndexLinks;
pub use listing::{ensure_changed_root_is_trackable, git_changed_files};
pub(crate) use native_changes::project_native_changes;
pub(crate) use reference::baseline_snapshot;

#[cfg(test)]
use crate::{config::canonical_platform_path, contained_read::input as git_input};
#[cfg(all(test, windows))]
use git_config::configured_git_input_source;
#[cfg(test)]
use git_config::{open_operator_git_input, worktree_settings};
#[cfg(test)]
use git_metadata::{
    copy_bounded_git_metadata, copy_git_bytes, copy_git_index, copy_git_info, shared_index_hint,
    snapshot_shared_index,
};
#[cfg(test)]
use git_process::checked_git_output;
#[cfg(test)]
use git_view::{
    clear_git_environment, git_executable, git_output_path, git_path_setting, resolve_commit,
};
#[cfg(test)]
use listing::{git_changed_files_with_limits, git_paths, read_git_paths, ChangedPathBudget};
#[cfg(test)]
use std::io::Read;
#[cfg(test)]
use std::{fs::File, process::Command};

/// Uses an index snapshot and the checkout's objects with an independent worktree config.
pub(crate) struct ChangedGit {
    scratch: tempfile::TempDir,
    executable: PathBuf,
    git_directory: PathBuf,
    repository: PathBuf,
    objects: PathBuf,
    settings: Vec<OsString>,
}

/// Retains findings whose primary or related location belongs to `changed`.
pub fn retain_changed_findings(findings: &mut Vec<Finding>, changed: &BTreeSet<PathBuf>) {
    findings.retain(|finding| {
        changed.contains(&finding.primary.path)
            || finding
                .related
                .iter()
                .any(|location| changed.contains(&location.path))
    });
}

/// Schema version of the compact, reviewable baseline format.
pub const BASELINE_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Accepted semantic finding fingerprints and their multiplicities.
#[non_exhaustive]
pub struct BaselineFile {
    /// Baseline format version.
    pub schema_version: u32,
    /// Stable fingerprint counts, sorted for deterministic pull-request diffs.
    pub fingerprints: BTreeMap<String, usize>,
}

impl BaselineFile {
    /// Creates a baseline using the current schema version.
    pub fn new(fingerprints: BTreeMap<String, usize>) -> Self {
        Self {
            schema_version: BASELINE_SCHEMA_VERSION,
            fingerprints,
        }
    }

    /// Returns a baseline with no fingerprints at the current schema version.
    fn empty() -> Self {
        Self::new(BTreeMap::new())
    }
}

impl Default for BaselineFile {
    /// Returns a baseline with no fingerprints at the current schema version.
    fn default() -> Self {
        Self::new(BTreeMap::new())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
/// Effect of applying or rewriting a baseline.
#[non_exhaustive]
pub struct BaselineOutcome {
    /// Findings matched and suppressed by the baseline.
    pub suppressed: usize,
    /// Active findings beyond the baseline's recorded multiplicities.
    pub new_findings: usize,
    /// Fingerprint instances added while updating.
    pub added: usize,
    /// Fingerprint instances removed while updating.
    pub removed: usize,
}

/// Resolves baseline identity from a finding's definition file when comparison spans suites.
pub(crate) struct BaselineDomains<'a>(BTreeMap<&'a Path, &'static str>);

impl<'a> BaselineDomains<'a> {
    /// Indexes extracted definition files by their analysis domain.
    pub(crate) fn new(definitions: &'a [StepDefinition]) -> Self {
        Self(
            definitions
                .iter()
                .map(|definition| {
                    (
                        definition.location.path.as_path(),
                        definition.analysis_profile().domain.label,
                    )
                })
                .collect(),
        )
    }
}

/// Wraps the ordinary fingerprint in a domain key when suite isolation is required.
fn baseline_key(finding: &Finding, domains: Option<&BaselineDomains<'_>>) -> Result<String> {
    let fingerprint = finding_fingerprint(finding);
    let Some(domains) = domains else {
        return Ok(fingerprint);
    };
    // An ambiguous feature step is anchored to its first matched definition.
    let source = if finding.rule == Rule::AmbiguousStep {
        finding
            .related
            .first()
            .context("ambiguous finding has no matched definition")?
    } else {
        &finding.primary
    };
    let domain = domains
        .0
        .get(source.path.as_path())
        .context("finding has no baseline comparison domain")?;
    Ok(stable_fingerprint_parts([
        "finding-domain",
        domain,
        &fingerprint,
    ]))
}

/// Suppresses findings found in a schema-compatible semantic baseline.
///
/// Multiplicity is consumed in finding order, so adding another instance of accepted
/// duplication remains visible even when its content fingerprint is already present.
pub fn apply_baseline(findings: &mut [Finding], baseline_path: &Path) -> Result<BaselineOutcome> {
    apply_baseline_with_domains(findings, baseline_path, None)
}

/// Applies a saved file using either domain-specific keys or the ordinary public keys.
pub(crate) fn apply_baseline_with_domains(
    findings: &mut [Finding],
    baseline_path: &Path,
    domains: Option<&BaselineDomains<'_>>,
) -> Result<BaselineOutcome> {
    let baseline = load_baseline(baseline_path)?;
    apply_loaded_baseline(findings, baseline_path, &baseline, domains)
}

/// Suppresses `findings` against a baseline built from the active findings in `accepted`.
///
/// `revision` stands in for the baseline path, so suppression reasons read
/// `present in baseline <revision>`.
pub(crate) fn apply_reference_baseline(
    findings: &mut [Finding],
    accepted: &[Finding],
    revision: &str,
    domains: Option<(&BaselineDomains<'_>, &BaselineDomains<'_>)>,
) -> Result<BaselineOutcome> {
    let (live, reference) = domains.unzip();
    let baseline = build_baseline(accepted, reference)?;
    apply_loaded_baseline(findings, Path::new(revision), &baseline, live)
}

/// Rewrites a baseline from the current active findings and suppresses those findings.
pub fn update_baseline(findings: &mut [Finding], baseline_path: &Path) -> Result<BaselineOutcome> {
    update_baseline_with_domains(findings, baseline_path, None)
}

/// Rewrites the saved baseline with the identity used by this run.
pub(crate) fn update_baseline_with_domains(
    findings: &mut [Finding],
    baseline_path: &Path,
    domains: Option<&BaselineDomains<'_>>,
) -> Result<BaselineOutcome> {
    update_baseline_with_limit(
        findings,
        baseline_path,
        MAX_BASELINE_INPUT_BYTES as usize,
        domains,
    )
}

/// Stages a baseline within the read ceiling before replacing it or suppressing any findings.
fn update_baseline_with_limit(
    findings: &mut [Finding],
    baseline_path: &Path,
    max_bytes: usize,
    domains: Option<&BaselineDomains<'_>>,
) -> Result<BaselineOutcome> {
    let destination = crate::output_file::OutputFile::open(baseline_path, true)?;
    let previous = if let Some(file) = destination.previous() {
        load_baseline_for_update(baseline_path, file)?
    } else {
        BaselineFile::empty()
    };
    let current = build_baseline(findings, domains)?;
    let added = count_added(&previous.fingerprints, &current.fingerprints);
    let removed = count_added(&current.fingerprints, &previous.fingerprints);
    write_baseline(destination, baseline_path, &current, max_bytes)?;
    let mut outcome = apply_loaded_baseline(findings, baseline_path, &current, domains)?;
    outcome.added = added;
    outcome.removed = removed;
    Ok(outcome)
}

/// Writes a staged baseline within its input ceiling before committing it.
fn write_baseline(
    destination: crate::output_file::OutputFile,
    baseline_path: &Path,
    current: &BaselineFile,
    max_bytes: usize,
) -> Result<()> {
    let stage = destination.stage(|out| {
        let mut writer = LimitedWriter {
            inner: out,
            remaining: max_bytes,
        };
        serde_json::to_writer_pretty(&mut writer, current)?;
        std::io::Write::write_all(&mut writer, b"\n")?;
        Ok(())
    });
    stage
        .and_then(crate::output_file::Staged::commit)
        .with_context(|| format!("failed to write baseline {}", baseline_path.display()))
}

/// Parses a baseline to apply; errors unless its schema version equals `BASELINE_SCHEMA_VERSION`.
fn load_baseline(baseline_path: &Path) -> Result<BaselineFile> {
    let baseline = parse_baseline(baseline_path)?;
    if baseline.schema_version != BASELINE_SCHEMA_VERSION {
        bail!(
            "unsupported baseline schema version `{}` (expected `{}`); regenerate it with --update-baseline",
            baseline.schema_version,
            BASELINE_SCHEMA_VERSION
        );
    }
    Ok(baseline)
}

/// Parses a baseline that is about to be replaced; accepts older schema versions and errors on a
/// newer one.
fn load_baseline_for_update(baseline_path: &Path, file: &std::fs::File) -> Result<BaselineFile> {
    let text = crate::resource_limits::read_file_utf8(
        file.try_clone()?,
        baseline_path,
        "baseline",
        MAX_BASELINE_INPUT_BYTES,
    )?;
    let baseline = decode_baseline(&text, baseline_path)?;
    if baseline.schema_version > BASELINE_SCHEMA_VERSION {
        bail!(
            "baseline schema version `{}` is newer than supported version `{}` and cannot be replaced safely",
            baseline.schema_version,
            BASELINE_SCHEMA_VERSION
        );
    }
    Ok(baseline)
}

/// Reads and deserializes a baseline without checking its schema version.
///
/// Errors on I/O failure, input over `MAX_BASELINE_INPUT_BYTES`, invalid UTF-8, or invalid JSON.
fn parse_baseline(baseline_path: &Path) -> Result<BaselineFile> {
    let file = crate::contained_read::open_nonblocking(baseline_path)
        .with_context(|| format!("failed to read baseline {}", baseline_path.display()))?;
    let inspect_context = format!("failed to inspect baseline {}", baseline_path.display());
    if !file.metadata().context(inspect_context)?.is_file() {
        bail!("baseline {} is not a regular file", baseline_path.display());
    }
    let text = crate::resource_limits::read_file_utf8(
        file,
        baseline_path,
        "baseline",
        MAX_BASELINE_INPUT_BYTES,
    )?;
    decode_baseline(&text, baseline_path)
}

/// Decodes one bounded semantic baseline with path context on malformed input.
fn decode_baseline(text: &str, baseline_path: &Path) -> Result<BaselineFile> {
    // serde_json's default recursion limit remains enabled for untrusted baseline input.
    serde_json::from_str(text)
        .with_context(|| format!("failed to parse baseline {}", baseline_path.display()))
}

/// Counts active findings per baseline key; suppressed and `Off` findings are left out.
fn build_baseline(
    findings: &[Finding],
    domains: Option<&BaselineDomains<'_>>,
) -> Result<BaselineFile> {
    let mut baseline = BaselineFile::empty();
    for finding in findings.iter().filter(|finding| finding.is_active()) {
        *baseline
            .fingerprints
            .entry(baseline_key(finding, domains)?)
            .or_default() += 1;
    }
    Ok(baseline)
}

/// Suppresses each active finding whose fingerprint has multiplicity left in `baseline`,
/// consuming one per match in finding order; unmatched active findings count as new.
///
/// Skips inactive findings and rejects missing domain evidence when isolation is required.
fn apply_loaded_baseline(
    findings: &mut [Finding],
    baseline_path: &Path,
    baseline: &BaselineFile,
    domains: Option<&BaselineDomains<'_>>,
) -> Result<BaselineOutcome> {
    let mut allowance = baseline.fingerprints.clone();
    let mut outcome = BaselineOutcome::default();
    for finding in findings {
        if !finding.is_active() {
            continue;
        }
        let fingerprint = baseline_key(finding, domains)?;
        match allowance.get_mut(&fingerprint) {
            Some(remaining) if *remaining > 0 => {
                *remaining -= 1;
                finding.suppression = Some(Suppression {
                    reason: format!("present in baseline {}", baseline_path.display()),
                });
                outcome.suppressed += 1;
            }
            _ => outcome.new_findings += 1,
        }
    }
    Ok(outcome)
}

/// Returns a location-independent fingerprint for baseline comparison.
pub fn finding_fingerprint(finding: &Finding) -> String {
    let rule = finding.rule.to_string();
    if let Some(cluster) = &finding.evidence.cluster {
        let mut fingerprints = cluster
            .definition_fingerprints
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        fingerprints.sort_unstable();
        return stable_fingerprint_parts(
            ["finding-cluster", rule.as_str()]
                .into_iter()
                .chain(fingerprints),
        );
    }
    if let Some(comparison) = &finding.evidence.comparison {
        let mut sides = [
            comparison.left_fingerprint.as_str(),
            comparison.right_fingerprint.as_str(),
        ];
        sides.sort_unstable();
        return stable_fingerprint_parts(
            ["finding-comparison", rule.as_str()]
                .into_iter()
                .chain(sides),
        );
    }
    if let Some(original) = &finding.original_fingerprint {
        return crate::model::fingerprint_hex(original);
    }
    stable_fingerprint_parts([
        "finding-fallback",
        rule.as_str(),
        &finding.message,
        &finding.evidence.matcher_difference,
        &finding.evidence.handler_evidence,
    ])
}

/// Sums, per fingerprint, the instances `current` has beyond `previous`; fingerprints present
/// only in `previous` contribute nothing.
fn count_added(previous: &BTreeMap<String, usize>, current: &BTreeMap<String, usize>) -> usize {
    current
        .iter()
        .map(|(fingerprint, count)| {
            count.saturating_sub(previous.get(fingerprint).copied().unwrap_or_default())
        })
        .sum()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::indexed_link;
