//! Gitignore-aware repository discovery.

use crate::config::Config;
use crate::gherkin::FeatureFormat;
use crate::resource_limits::{
    MAX_DISCOVERY_GLOB_EVALUATIONS, MAX_DISCOVERY_SELECTED_FILES, MAX_DISCOVERY_SOURCE_BYTES,
    MAX_DISCOVERY_WALK_ENTRIES, MAX_PROJECT_INPUT_BYTES,
};
use crate::source_adapter;
use crate::source_adapter::SourceAdapterRegistration;
pub use crate::source_adapter::{SourceFile, SourceLanguage};
use anyhow::{bail, Context, Result};
use globset::{Glob, GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

mod feature_links;
mod ignore_rules;
mod mixed;
mod scan;
pub(crate) use mixed::{FeatureOwner, MixedSuite};

#[derive(Debug, Clone, PartialEq, Eq)]
/// A discovered feature file together with its parser and matching config pattern.
#[non_exhaustive]
pub struct FeatureFile {
    /// Absolute feature-file path.
    pub path: PathBuf,
    /// Parser selected from the discovered filename.
    pub format: FeatureFormat,
    /// Effective glob pattern that selected this file.
    pub pattern: String,
    pub(crate) owner: FeatureOwner,
    pub(crate) symlink: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
/// Deterministically ordered files discovered for one analysis run.
#[non_exhaustive]
pub struct DiscoveredFiles {
    /// Resolved source-loading edges used by definition extraction.
    pub dependencies: Vec<source_adapter::SourceDependency>,
    /// Source-loading calls that dependency discovery refused to follow, with the reason.
    pub dependency_gaps: Vec<source_adapter::DependencyGap>,
    /// Gherkin feature files and their selected parser formats.
    pub features: Vec<FeatureFile>,
    /// Definition sources selected through their registered frontend.
    pub definitions: Vec<SourceFile>,
    /// Sources of opt-in languages that were not selected because automatic discovery or only
    /// suffix-agnostic definition patterns matched them, less those that dependency resolution
    /// then followed a load to and analyzed.
    pub skipped_definitions: Vec<SourceFile>,
    /// Non-fatal filesystem traversal errors collected during discovery.
    pub errors: Vec<String>,
    /// Configured feature patterns that matched no files.
    pub unmatched_feature_patterns: Vec<String>,
    /// Configured definition patterns that matched no files.
    pub unmatched_definition_patterns: Vec<String>,
    pub(crate) mixed_suite: Option<MixedSuite>,
    pub(crate) feature_links: feature_links::FeatureLinks,
}

/// Discovers configured feature and definition files while respecting ignore rules, within a
/// fresh run-wide discovery budget.
pub fn discover(config: &Config) -> Result<DiscoveredFiles> {
    discover_within(config, &DiscoveryBudget::default())
}

/// Run-wide discovery work: walk entries, selected files, selected source bytes and glob
/// evaluations. One budget spans every discovery of a run. Totals only grow; the first total past
/// its limit is recorded, and discovery stops at it.
#[derive(Debug)]
pub(crate) struct DiscoveryBudget(Arc<DiscoveryCounters>);

/// Shared by the walk's entry filter, which the walker requires to be `Send + Sync + 'static`.
#[derive(Debug)]
struct DiscoveryCounters {
    limits: [usize; 4],
    spent: [AtomicUsize; 4],
    /// One past the index of the first exhausted unit; 0 while none is.
    exhausted: AtomicUsize,
}

const ENTRIES: usize = 0;
const FILES: usize = 1;
const BYTES: usize = 2;
const GLOBS: usize = 3;
const UNITS: [&str; 4] = [
    "walk entries",
    "selected files",
    "selected source bytes",
    "glob evaluations",
];

impl Default for DiscoveryBudget {
    /// The run-wide discovery caps.
    fn default() -> Self {
        Self::with_limits([
            MAX_DISCOVERY_WALK_ENTRIES,
            MAX_DISCOVERY_SELECTED_FILES,
            MAX_DISCOVERY_SOURCE_BYTES,
            MAX_DISCOVERY_GLOB_EVALUATIONS,
        ])
    }
}

impl DiscoveryBudget {
    /// A budget with nothing spent, limits indexed as [`UNITS`].
    fn with_limits(limits: [usize; 4]) -> Self {
        Self(Arc::new(DiscoveryCounters {
            limits,
            spent: Default::default(),
            exhausted: AtomicUsize::new(0),
        }))
    }

    /// Charges `amount` to `unit` and reports whether every total is still within its limit.
    /// Discovery runs on one thread; atomics only satisfy the walker's filter bounds.
    fn charge(&self, unit: usize, amount: usize) -> bool {
        let counters = &self.0;
        let total = counters.spent[unit]
            .fetch_add(amount, Ordering::Relaxed)
            .saturating_add(amount);
        if total > counters.limits[unit] {
            counters.exhausted.store(unit + 1, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// The recorded exhaustion as the run's fatal error.
    fn check(&self) -> Result<()> {
        match self.0.exhausted.load(Ordering::Relaxed) {
            0 => Ok(()),
            unit => bail!(
                "discovery exceeds {} {}; exclude generated or vendored directories or narrow the \
                 feature and definition globs",
                self.0.limits[unit - 1],
                UNITS[unit - 1]
            ),
        }
    }

    /// Charges `amount` to `unit`, failing once any limit is exceeded.
    fn spend(&self, unit: usize, amount: usize) -> Result<()> {
        self.charge(unit, amount);
        self.check()
    }

    /// Evaluates one glob after charging it.
    fn matches(&self, matcher: &GlobMatcher, path: &Path) -> Result<bool> {
        self.spend(GLOBS, 1)?;
        Ok(matcher.is_match(path))
    }

    /// Totals charged so far, indexed as [`UNITS`].
    #[cfg(test)]
    pub(crate) fn spent(&self) -> [usize; 4] {
        std::array::from_fn(|unit| self.0.spent[unit].load(Ordering::Relaxed))
    }
}

/// [`discover`] charging `budget`. A run with a reference baseline discovers both trees within one
/// budget. Exceeding any limit is fatal: no partial file set is returned.
pub(crate) fn discover_within(
    config: &Config,
    budget: &DiscoveryBudget,
) -> Result<DiscoveredFiles> {
    discover_within_case_policy(
        config,
        budget,
        cfg!(any(windows, target_os = "macos")),
        true,
    )
}

/// Preserves regular-file discovery on both sides of a reference comparison.
pub(crate) fn discover_regular_files(
    config: &Config,
    budget: &DiscoveryBudget,
) -> Result<DiscoveredFiles> {
    discover_within_case_policy(
        config,
        budget,
        cfg!(any(windows, target_os = "macos")),
        false,
    )
}

/// Discovers sources with an optional Cucumber.js case-alias check during mixed selection.
fn discover_within_case_policy(
    config: &Config,
    budget: &DiscoveryBudget,
    check_case_aliases: bool,
    include_feature_links: bool,
) -> Result<DiscoveredFiles> {
    scan::discover_within_case_policy(config, budget, check_case_aliases, include_feature_links)
}

/// Resolves link admission and suite ownership after the discovery walk.
fn select_feature_suites(
    config: &Config,
    budget: &DiscoveryBudget,
    files: &mut DiscoveredFiles,
    conventional: Option<mixed::ConventionalCandidate>,
) -> Result<()> {
    let links_resolved = if let Some(candidate) = conventional {
        candidate.select(config, budget, files)?
    } else {
        false
    };
    if !links_resolved {
        #[cfg(target_os = "linux")]
        {
            // Only a rejected or absent mixed candidate reaches this single-suite path.
            files.feature_links.allow_comparison = true;
        }
        let mut omitted = Vec::new();
        files.resolve_feature_links(config, budget, |path| omitted.push(path))?;
        select_conventional_suite(config, budget, files, &omitted)?;
    }
    Ok(())
}

/// Finds the walked spelling of a conventional top-level directory without following links.
pub(crate) fn conventional_directory<'a>(
    root: &Path,
    name: &str,
    paths: impl Iterator<Item = &'a Path>,
) -> Option<PathBuf> {
    let literal = root.join(name);
    if !literal
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return None;
    }
    let name = std::ffi::OsStr::new(name);
    let mut seen = std::collections::BTreeSet::new();
    paths
        .filter_map(|path| path.strip_prefix(root).ok()?.iter().next())
        .filter(|spelling| spelling.eq_ignore_ascii_case(name) && seen.insert(*spelling))
        .map(|spelling| root.join(spelling))
        .find(|directory| {
            directory == &literal
                || crate::contained_read::same_directory(directory, &literal).unwrap_or(false)
        })
}

/// Selects a standalone conventional suite using admitted features or selected omissions.
fn select_conventional_suite(
    config: &Config,
    budget: &DiscoveryBudget,
    files: &mut DiscoveredFiles,
    omitted: &[PathBuf],
) -> Result<()> {
    if !config.definitions.is_empty()
        || !files.definitions.is_empty()
        || files.skipped_definitions.is_empty()
    {
        return Ok(());
    }
    let Some((language, root)) = conventional_scope(config, files, omitted) else {
        return Ok(());
    };
    promote_definitions(config, budget, files, language, &root)
}

/// Requires every registered conventional adapter to agree on one admitted suite.
fn conventional_scope(
    config: &Config,
    files: &DiscoveredFiles,
    omitted: &[PathBuf],
) -> Option<(SourceLanguage, PathBuf)> {
    // When a feature survives, only the admitted set can establish conventional ownership.
    let omitted_evidence = if files.features.is_empty() {
        omitted
    } else {
        &[]
    };
    let mut scopes = config
        .adapters()
        .registrations()
        .iter()
        .filter_map(|entry| scope_for_registration(entry, config, files, omitted_evidence));
    scopes
        .next()
        .filter(|scope| scopes.all(|other| &other == scope))
}

/// Binds one adapter to a walked conventional root and its admitted feature set.
fn scope_for_registration(
    entry: &SourceAdapterRegistration,
    config: &Config,
    files: &DiscoveredFiles,
    omitted_evidence: &[PathBuf],
) -> Option<(SourceLanguage, PathBuf)> {
    let root = conventional_directory(
        &config.root,
        entry.adapter.conventional_suite_root(&config.root)?,
        files
            .features
            .iter()
            .take(1)
            .map(|feature| feature.path.as_path())
            .chain(
                omitted_evidence
                    .iter()
                    .filter(|path| path.extension().is_some_and(|ext| ext == "feature"))
                    .map(PathBuf::as_path),
            ),
    )?;
    files
        .features
        .iter()
        .all(|feature| {
            feature.path.starts_with(&root)
                && feature.path.extension().is_some_and(|ext| ext == "feature")
        })
        .then_some((entry.adapter.language(), root))
}

/// Checks opt-in sources only once their conventional suite has been selected.
fn promote_definitions(
    config: &Config,
    budget: &DiscoveryBudget,
    files: &mut DiscoveredFiles,
    language: SourceLanguage,
    root: &Path,
) -> Result<()> {
    for file in std::mem::take(&mut files.skipped_definitions) {
        if file.language == language && file.path.starts_with(root) {
            if config.is_placeholder(&file.path)? {
                continue;
            }
            admit_source_bytes(budget, std::fs::symlink_metadata(&file.path).ok())?;
            files.definitions.push(file);
        } else {
            files.skipped_definitions.push(file);
        }
    }
    Ok(())
}

/// Charges one selected file and, when its source will be read, the bytes the bounded reader can
/// read from it. A metadata failure charges no bytes; the reader reports that file later.
fn admit_selected(budget: &DiscoveryBudget, entry: &ignore::DirEntry, read: bool) -> Result<()> {
    budget.spend(FILES, 1)?;
    if read {
        admit_source_bytes(budget, entry.metadata().ok())?;
    }
    Ok(())
}

/// Charges bytes for a discovered source that will be read, leaving read failures to extraction.
fn admit_source_bytes(budget: &DiscoveryBudget, metadata: Option<std::fs::Metadata>) -> Result<()> {
    let length = metadata.map_or(0, |entry| entry.len().min(MAX_PROJECT_INPUT_BYTES + 1));
    budget.spend(BYTES, usize::try_from(length).unwrap_or(usize::MAX))
}

/// Configured patterns, in order, that match none of `paths`; each evaluation is charged.
fn unmatched_patterns<'a>(
    budget: &DiscoveryBudget,
    globs: &[(GlobMatcher, String)],
    root: &Path,
    paths: impl Iterator<Item = &'a PathBuf> + Clone,
) -> Result<Vec<String>> {
    let mut unmatched = Vec::new();
    for (matcher, pattern) in globs {
        let mut matched = false;
        for path in paths.clone() {
            if budget.matches(matcher, path.strip_prefix(root).unwrap_or(path))? {
                matched = true;
                break;
            }
        }
        if !matched {
            unmatched.push(pattern.clone());
        }
    }
    Ok(unmatched)
}

/// Compiles patterns into matchers paired with their original text for diagnostics.
fn compile_pattern_matchers(
    patterns: &[String],
    kind: &str,
    case_aliases: bool,
) -> Result<Vec<(GlobMatcher, String)>> {
    patterns
        .iter()
        .map(|pattern| {
            let glob = GlobBuilder::new(pattern)
                .case_insensitive(case_aliases)
                .literal_separator(case_aliases)
                .build()
                .with_context(|| format!("invalid {kind} glob pattern `{pattern}`"))?;
            Ok((glob.compile_matcher(), pattern.clone()))
        })
        .collect()
}

/// The configuration's exclude globs, as a dependency-discovery hook reads them. The default
/// excludes nothing.
#[derive(Clone, Debug, Default)]
pub struct ExcludeSet(GlobSet);

impl ExcludeSet {
    /// Whether any exclude glob matches `path` itself, a path relative to the configuration root.
    pub fn is_match(&self, path: impl AsRef<Path>) -> bool {
        self.0.is_match(path)
    }

    /// Whether the configuration excludes `relative`, a path relative to its root: some glob
    /// matches the path or one of its ancestors, in its own or its trailing-`/` directory form, as
    /// discovery's walk prunes them.
    pub fn excludes(&self, relative: &Path) -> bool {
        relative
            .ancestors()
            .any(|part| self.0.is_match(part) || self.0.is_match(format!("{}/", part.display())))
    }
}

/// Builds one `GlobSet` from `patterns`; an empty list matches nothing. Errors name the first
/// invalid pattern and its `kind`.
fn compile_globs(patterns: &[String], kind: &str) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(
            Glob::new(pattern)
                .with_context(|| format!("invalid {kind} glob pattern `{pattern}`"))?,
        );
    }
    builder
        .build()
        .with_context(|| format!("failed to build {kind} glob set"))
}

/// Opt-in languages are selected only by a pattern that depends on their suffix, so a broad
/// pattern such as `features/**` keeps selecting the same files it did before the language existed.
fn names_suffix(matcher: &GlobMatcher, path: &Path) -> bool {
    !matcher.is_match(path.with_extension("cuke-dedup-suffix-probe"))
}

#[cfg(test)]
mod tests;
