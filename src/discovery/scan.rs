//! Entry selection and accounting for the no-follow discovery walk.

use super::ignore_rules::IgnoreRules;
use super::mixed::{ConventionalCandidate, FeatureOwner};
use super::{
    admit_selected, compile_globs, compile_pattern_matchers, names_suffix, select_feature_suites,
    unmatched_patterns, DiscoveredFiles, DiscoveryBudget, ExcludeSet, FeatureFile, FeatureFormat,
    SourceFile, ENTRIES, GLOBS,
};
use crate::config::{Config, MixedFeatureSelection};
use crate::display_text::DiagnosticDetails;
use anyhow::Result;
use globset::GlobMatcher;
use ignore::{DirEntry, Walk, WalkBuilder};
use std::path::Path;
use std::sync::Arc;

/// Discovers sources under the caller's platform case and feature-link policy.
pub(super) fn discover_within_case_policy(
    config: &Config,
    budget: &DiscoveryBudget,
    check_case_aliases: bool,
    include_feature_links: bool,
) -> Result<DiscoveredFiles> {
    let mut scan = Scan::new(config, budget, check_case_aliases, include_feature_links)?;
    scan.walk()?;
    scan.finish()
}

/// Owns the pending selection state so each walk entry follows one decision order.
struct Scan<'a> {
    config: &'a Config,
    budget: &'a DiscoveryBudget,
    feature_globs: Vec<(GlobMatcher, String)>,
    definition_globs: Option<Vec<(GlobMatcher, String)>>,
    excludes: ExcludeSet,
    files: DiscoveredFiles,
    conventional: Option<ConventionalCandidate>,
    case_alias_globs: Vec<(GlobMatcher, String)>,
    errors: DiagnosticDetails,
    include_feature_links: bool,
}

impl<'a> Scan<'a> {
    /// Compiles selection patterns once and enables only the configured case policy.
    fn new(
        config: &'a Config,
        budget: &'a DiscoveryBudget,
        check_case_aliases: bool,
        include_feature_links: bool,
    ) -> Result<Self> {
        let feature_globs = compile_pattern_matchers(&config.features, "feature", false)?;
        let definition_globs = Self::definition_globs(config)?;
        let excludes = ExcludeSet(compile_globs(&config.exclude, "exclude")?);
        let mut files = DiscoveredFiles::default();
        files.feature_links.changed_since =
            config.index_links.is_some() && config.reference_source_root().is_none();
        let conventional = ConventionalCandidate::new(config);
        let case_alias_globs = Self::case_alias_globs(config, check_case_aliases, &conventional)?;
        Ok(Self {
            config,
            budget,
            feature_globs,
            definition_globs,
            excludes,
            files,
            conventional,
            case_alias_globs,
            errors: DiagnosticDetails::default(),
            include_feature_links,
        })
    }

    /// Leaves default definition discovery implicit when no patterns were supplied.
    fn definition_globs(config: &Config) -> Result<Option<Vec<(GlobMatcher, String)>>> {
        if config.definitions.is_empty() {
            return Ok(None);
        }
        Ok(Some(compile_pattern_matchers(
            &config.definitions,
            "definition",
            false,
        )?))
    }

    /// Compiles case-insensitive feature aliases only for framework-owned conventional candidates.
    fn case_alias_globs(
        config: &Config,
        check_case_aliases: bool,
        conventional: &Option<ConventionalCandidate>,
    ) -> Result<Vec<(GlobMatcher, String)>> {
        if check_case_aliases
            && conventional.is_some()
            && config.mixed_feature_selection == MixedFeatureSelection::Framework
        {
            compile_pattern_matchers(&config.features, "feature", true)
        } else {
            Ok(Vec::new())
        }
    }

    /// Checks run-wide limits and ignore errors before examining each delivered entry.
    fn walk(&mut self) -> Result<()> {
        let (rules, ancestor_error) =
            IgnoreRules::new(&self.config.root, !self.config.include_hidden)?;
        let rules = Arc::new(rules);
        self.record_ancestor_error(ancestor_error)?;
        for entry in self.walker(Arc::clone(&rules)) {
            self.budget.check()?;
            rules.check()?;
            self.walk_entry(entry)?;
        }
        self.budget.check()?;
        // A refusal recorded at an entry the excludes then dropped surfaces here.
        rules.check()
    }

    /// Charges the same entry budget for an invalid ancestor ignore file.
    fn record_ancestor_error(&mut self, ancestor_error: bool) -> Result<()> {
        if ancestor_error {
            self.walk_error("an ignore file above it has invalid entries")?;
        }
        Ok(())
    }

    /// Preserves walker error accounting while visiting successful entries.
    fn walk_entry(&mut self, entry: Result<DirEntry, ignore::Error>) -> Result<()> {
        match entry {
            Ok(entry) => self.visit(entry),
            Err(error) => self.walk_error(error),
        }
    }

    /// Records a charged traversal diagnostic without discarding other entries.
    fn walk_error(&mut self, error: impl std::fmt::Display) -> Result<()> {
        self.budget.spend(ENTRIES, 1)?;
        self.errors.push(format!(
            "failed while walking target directory {}: {error}",
            self.config.root.display()
        ));
        Ok(())
    }

    /// Builds the no-follow walk with the existing filter and charge order.
    fn walker(&self, rules: Arc<IgnoreRules>) -> Walk {
        let root = self.config.root.clone();
        let walk_excludes = self.excludes.clone();
        let walk_budget = DiscoveryBudget(Arc::clone(&self.budget.0));
        let mut builder = WalkBuilder::new(&self.config.root);
        // Ignore files and the hidden filter are applied by IgnoreRules; the walker only traverses.
        builder
            .standard_filters(false)
            .follow_links(false)
            .filter_entry(move |entry| {
                // The root is always admitted; ignored and hidden descendants are not charged.
                if entry.depth() == 0 || !rules.admits(entry) {
                    return entry.depth() == 0;
                }
                // Past a limit, admit the entry unexamined so the loop stops at it.
                if !walk_budget.charge(ENTRIES, 1) || !walk_budget.charge(GLOBS, 2) {
                    return true;
                }
                let relative = entry.path().strip_prefix(&root).unwrap_or(entry.path());
                let directory_form = format!("{}/", relative.to_string_lossy().replace('\\', "/"));
                !walk_excludes.is_match(relative) && !walk_excludes.is_match(directory_form)
            });
        builder.build()
    }

    /// Routes one admitted walk entry through feature, conventional and definition selection.
    fn visit(&mut self, entry: DirEntry) -> Result<()> {
        let relative = entry
            .path()
            .strip_prefix(&self.config.root)
            .unwrap_or(entry.path());
        if self.selectable_entry(&entry) && self.eligible_path(relative)? {
            return self.route_selected(entry);
        }
        Ok(())
    }

    /// Gives a feature match precedence over conventional and definition selection.
    fn route_selected(&mut self, entry: DirEntry) -> Result<()> {
        let relative = entry
            .path()
            .strip_prefix(&self.config.root)
            .unwrap_or(entry.path());
        let feature_pattern = self.feature_pattern(relative)?;
        let symlink = entry.path_is_symlink();
        if let Some(pattern) = feature_pattern {
            let format = FeatureFormat::from_path(relative);
            return self.admit_feature(entry, format, pattern, symlink);
        }
        self.route_non_feature(entry, symlink)
    }

    /// Checks conventional ownership before considering a regular definition source.
    fn route_non_feature(&mut self, entry: DirEntry, symlink: bool) -> Result<()> {
        let relative = entry
            .path()
            .strip_prefix(&self.config.root)
            .unwrap_or(entry.path());
        if self.observe_conventional(&entry, relative, symlink)? || symlink {
            return Ok(());
        }
        self.admit_definition(entry)
    }

    /// Charges the entry's selection check before applying its final exclude guard.
    fn eligible_path(&self, relative: &Path) -> Result<bool> {
        self.budget.spend(GLOBS, 1)?;
        Ok(!self.excludes.is_match(relative))
    }

    /// Observes top-level directories and admits only regular files or enabled links.
    fn selectable_entry(&mut self, entry: &DirEntry) -> bool {
        let file_type = entry.file_type();
        if file_type
            .as_ref()
            .is_some_and(|kind| kind.is_file() || (self.include_feature_links && kind.is_symlink()))
        {
            return true;
        }
        if file_type.as_ref().is_some_and(|kind| kind.is_dir()) && entry.depth() == 1 {
            if let Some(candidate) = &mut self.conventional {
                candidate.observe_directory(entry.path());
            }
        }
        false
    }

    /// Returns the first configured feature match, charging each attempted glob.
    fn feature_pattern(&self, relative: &Path) -> Result<Option<String>> {
        for (matcher, pattern) in &self.feature_globs {
            if self.budget.matches(matcher, relative)? {
                return Ok(Some(pattern.clone()));
            }
        }
        Ok(None)
    }

    /// Publishes a selected feature only after placeholder and budget checks.
    fn admit_feature(
        &mut self,
        entry: DirEntry,
        format: FeatureFormat,
        pattern: String,
        symlink: bool,
    ) -> Result<()> {
        let symlink = symlink || self.config.is_placeholder(entry.path())?;
        admit_selected(self.budget, &entry, !symlink)?;
        self.files.features.push(FeatureFile {
            format,
            path: entry.into_path(),
            pattern,
            owner: FeatureOwner::Framework,
            symlink,
        });
        Ok(())
    }

    /// Buffers only conventional candidates that did not match a feature pattern.
    fn observe_conventional(
        &mut self,
        entry: &DirEntry,
        relative: &Path,
        symlink: bool,
    ) -> Result<bool> {
        let case_alias = self.case_alias(relative)?;
        let symlink = symlink
            || (self.config.reference_source_root().is_some()
                && (case_alias
                    || self
                        .conventional
                        .as_ref()
                        .is_some_and(|candidate| candidate.can_observe(entry.path())))
                && self.config.is_placeholder(entry.path())?);
        if self.indexed_regular_alias(entry, case_alias, symlink) {
            return Ok(true);
        }
        self.record_conventional(entry, case_alias, symlink)
    }

    /// Applies case withholding and buffers a conventional feature or link.
    fn record_conventional(
        &mut self,
        entry: &DirEntry,
        case_alias: bool,
        symlink: bool,
    ) -> Result<bool> {
        // Omitted historical aliases may have exercised either runner's feature corpus.
        let withhold = case_alias
            && (!symlink
                || self.config.reference_source_root().is_some()
                || self
                    .files
                    .feature_links
                    .usable_case_alias(self.config, entry.path()));
        let Some(candidate) = &mut self.conventional else {
            return Ok(false);
        };
        if withhold {
            candidate.withhold_framework_ownership();
            self.case_alias_globs.clear();
        }
        if symlink {
            candidate.observe_link(self.config, entry.path(), &mut self.files.feature_links)?;
            return Ok(true);
        }
        Ok(candidate.observe_feature(entry.path(), false))
    }

    /// Checks the optional case-alias globs until the first match.
    fn case_alias(&self, relative: &Path) -> Result<bool> {
        for (matcher, _) in &self.case_alias_globs {
            if self.budget.matches(matcher, relative)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Defers ownership of an indexed regular replacement to Git comparison.
    fn indexed_regular_alias(&mut self, entry: &DirEntry, case_alias: bool, symlink: bool) -> bool {
        if !self.files.feature_links.changed_since || !case_alias || symlink {
            return false;
        }
        if !self
            .config
            .index_links
            .as_ref()
            .is_some_and(|links| links.contains(entry.path()))
        {
            return false;
        }
        self.conventional
            .as_mut()
            .is_some_and(|candidate| candidate.observe_feature(entry.path(), true))
    }

    /// Selects a definition source without letting an opt-in language use broad globs.
    fn admit_definition(&mut self, entry: DirEntry) -> Result<()> {
        let relative = entry
            .path()
            .strip_prefix(&self.config.root)
            .unwrap_or(entry.path());
        let Some(adapter) = self.config.adapters().adapter_for_path(relative) else {
            return Ok(());
        };
        let language = adapter.language();
        let opt_in = !adapter.discover_by_default();
        let Some(selected) = self.definition_selection(relative, opt_in)? else {
            return Ok(());
        };
        if selected && self.config.is_placeholder(entry.path())? {
            return Ok(());
        }
        admit_selected(self.budget, &entry, selected)?;
        self.record_definition(
            SourceFile {
                path: entry.into_path(),
                language,
            },
            selected,
        );
        Ok(())
    }

    /// Separates selected definitions from sources excluded by a configured glob.
    fn record_definition(&mut self, file: SourceFile, selected: bool) {
        if selected {
            self.files.definitions.push(file);
        } else {
            self.files.skipped_definitions.push(file);
        }
    }

    /// Stops once a default language matches or an opt-in suffix is named.
    fn definition_selection(&self, relative: &Path, opt_in: bool) -> Result<Option<bool>> {
        let Some(globs) = &self.definition_globs else {
            return Ok(Some(!opt_in));
        };
        let mut selection = None;
        for (matcher, _) in globs {
            if !self.budget.matches(matcher, relative)? {
                continue;
            }
            if !opt_in {
                return Ok(Some(true));
            }
            self.budget.spend(GLOBS, 1)?;
            if names_suffix(matcher, relative) {
                return Ok(Some(true));
            }
            selection = Some(false);
        }
        Ok(selection)
    }

    /// Applies unmatched diagnostics, suite routing, sorting and dependency discovery in order.
    fn finish(mut self) -> Result<DiscoveredFiles> {
        self.files.unmatched_feature_patterns = unmatched_patterns(
            self.budget,
            &self.feature_globs,
            &self.config.root,
            self.files.features.iter().map(|file| &file.path),
        )?;
        select_feature_suites(
            self.config,
            self.budget,
            &mut self.files,
            self.conventional.take(),
        )?;
        self.files
            .features
            .sort_by(|left, right| left.path.cmp(&right.path));
        self.files
            .definitions
            .sort_by(|left, right| left.path.cmp(&right.path));
        self.files.unmatched_definition_patterns = match &self.definition_globs {
            None => Vec::new(),
            Some(globs) => unmatched_patterns(
                self.budget,
                globs,
                &self.config.root,
                self.files
                    .definitions
                    .iter()
                    .chain(&self.files.skipped_definitions)
                    .map(|file| &file.path),
            )?,
        };
        self.files.errors = self.errors.into_lines();
        self.config
            .adapters()
            .discover_dependencies(self.config, &self.excludes, &mut self.files);
        Ok(self.files)
    }
}
