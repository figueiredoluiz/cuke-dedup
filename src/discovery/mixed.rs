//! Evidence for conventional and configured feature ownership in automatic CLI runs.

use super::feature_links::{FeatureLinks, FeatureTarget};
use super::{
    admit_source_bytes, DiscoveredFiles, DiscoveryBudget, FeatureFile, FeatureFormat,
    SourceLanguage, FILES, MAX_DISCOVERY_SELECTED_FILES,
};
use crate::config::{Config, MixedFeatureSelection};
use anyhow::{bail, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum FeatureOwner {
    #[default]
    Framework,
    Conventional,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MixedSuite {
    pub(crate) conventional_language: SourceLanguage,
}

/// A conventional path awaiting suite selection and, for indexed links, live verification.
#[derive(Default)]
struct PendingFeature {
    path: PathBuf,
    symlink: bool,
    case_alias: bool,
}

/// An observed conventional root and feature files the framework matcher did not select.
pub(super) struct ConventionalCandidate {
    expected_root: PathBuf,
    walked_root: Option<PathBuf>,
    language: SourceLanguage,
    additional_features: Vec<PendingFeature>,
    provisional_omissions: FeatureLinks,
    omitted_features: bool,
    proven_framework_paths: bool,
    retain_omitted_reference: bool,
}

impl ConventionalCandidate {
    /// Enables mixed selection only for automatic feature and definition discovery.
    pub(super) fn new(config: &Config) -> Option<Self> {
        if config.mixed_feature_selection == MixedFeatureSelection::Disabled
            || !config.definitions.is_empty()
        {
            return None;
        }
        let mut defaults = config
            .adapters()
            .registrations()
            .iter()
            .filter_map(|entry| {
                let adapter = entry.adapter;
                let directory = adapter.conventional_suite_root(&config.root)?;
                Some((config.root.join(directory), adapter.language()))
            });
        let (expected_root, language) = defaults.next()?;
        if defaults.any(|entry| entry != (expected_root.clone(), language))
            || !expected_root
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_dir())
        {
            return None;
        }
        Some(Self {
            expected_root,
            walked_root: None,
            language,
            additional_features: Vec::new(),
            provisional_omissions: FeatureLinks::default(),
            omitted_features: false,
            proven_framework_paths: config.mixed_feature_selection
                == MixedFeatureSelection::Framework,
            retain_omitted_reference: config.retains_reference_suite(),
        })
    }

    /// Retains the identity of a top-level directory delivered by the filtered no-follow walk.
    pub(super) fn observe_directory(&mut self, path: &Path) {
        let (Some(spelling), Some(expected)) = (path.file_name(), self.expected_root.file_name())
        else {
            return;
        };
        if spelling.eq_ignore_ascii_case(expected)
            && (path == self.expected_root
                || crate::contained_read::same_directory(path, &self.expected_root)
                    .unwrap_or(false))
        {
            self.walked_root = Some(path.to_path_buf());
        }
    }

    /// Buffers only conventional features missing from the configured selection.
    pub(super) fn observe_feature(&mut self, path: &Path, case_alias: bool) -> bool {
        if !self.can_observe(path) {
            return false;
        }
        self.retain(path, false, case_alias);
        true
    }

    /// Collects potential feature links separately from the selected-file accounting.
    pub(super) fn observe_link(
        &mut self,
        config: &Config,
        path: &Path,
        links: &mut FeatureLinks,
    ) -> Result<()> {
        if self.can_observe(path) {
            if links.changed_since {
                // A selected alias establishes suite ownership even when Git omits its steps.
                self.retain(path, true, false);
                return Ok(());
            }
            match links.target(config, path) {
                FeatureTarget::Regular(_) => self.retain(path, true, false),
                FeatureTarget::Omitted(reason) => {
                    self.provisional_omissions
                        .omit(reason, path.strip_prefix(&config.root)?);
                }
            }
        }
        Ok(())
    }

    /// A provisional feature must be inside the observed conventional root.
    pub(super) fn can_observe(&self, path: &Path) -> bool {
        self.walked_root
            .as_ref()
            .is_some_and(|root| conventional_feature(path, root))
    }

    /// Keeps usable conventional features within the existing retained-path cap.
    fn retain(&mut self, path: &Path, symlink: bool, case_alias: bool) {
        if self.additional_features.len() == MAX_DISCOVERY_SELECTED_FILES {
            self.omitted_features = true;
        } else {
            self.additional_features.push(PendingFeature {
                path: path.to_path_buf(),
                symlink,
                case_alias,
            });
        }
    }

    /// Withdraws exclusive ownership when a runner glob can match a case alias.
    pub(super) fn withhold_framework_ownership(&mut self) {
        self.proven_framework_paths = false;
    }

    /// Activates two-domain routing when both source selections and a conventional feature exist.
    /// Returns whether configured links were resolved, even if provisional routing was rejected.
    pub(super) fn select(
        mut self,
        config: &Config,
        budget: &DiscoveryBudget,
        files: &mut DiscoveredFiles,
    ) -> Result<bool> {
        let Some(root) = self.walked_root.clone() else {
            return Ok(false);
        };
        if !self.has_mixed_sources(config, files, &root) {
            return Ok(false);
        }
        self.ensure_selected_limit()?;
        let configured_conventional = files
            .features
            .iter()
            .any(|feature| conventional_feature(&feature.path, &root));
        if !self.prepare_selected_mode(config, budget, files, &root)? {
            return Ok(false);
        }
        let (owner, selected_omissions) =
            self.resolve_configured_links(config, budget, files, &root)?;
        self.admit_pending_features(config, budget, files, owner)?;
        self.finish_suite(
            config,
            budget,
            files,
            &root,
            configured_conventional,
            selected_omissions,
        )
    }

    /// Refuses a partial conventional candidate before routing either suite.
    fn ensure_selected_limit(&self) -> Result<()> {
        if self.omitted_features {
            bail!("discovery exceeds {MAX_DISCOVERY_SELECTED_FILES} selected files in the conventional feature tree");
        }
        Ok(())
    }

    /// Prepares the live comparison only when a Git change filter is active.
    fn prepare_selected_mode(
        &mut self,
        config: &Config,
        budget: &DiscoveryBudget,
        files: &mut DiscoveredFiles,
        root: &Path,
    ) -> Result<bool> {
        if files.feature_links.changed_since {
            self.prepare_live_comparison(config, budget, files, root)
        } else {
            Ok(true)
        }
    }

    /// Publishes mixed ownership or restores the configured-only fallback.
    fn finish_suite(
        &self,
        config: &Config,
        budget: &DiscoveryBudget,
        files: &mut DiscoveredFiles,
        root: &Path,
        configured_conventional: bool,
        selected_omissions: FeatureLinks,
    ) -> Result<bool> {
        if self.falls_back_to_framework(files, root, configured_conventional) {
            files.feature_links = selected_omissions;
            for feature in &mut files.features {
                feature.owner = FeatureOwner::Framework;
            }
            return Ok(true);
        }
        files
            .feature_links
            .include_omissions(&self.provisional_omissions, self.owner());
        if !files.feature_links.changed_since {
            super::promote_definitions(config, budget, files, self.language, root)?;
        }
        files.mixed_suite = Some(MixedSuite {
            conventional_language: self.language,
        });
        Ok(true)
    }

    /// Assigns configured ownership before resolving its selected native links.
    fn resolve_configured_links(
        &self,
        config: &Config,
        budget: &DiscoveryBudget,
        files: &mut DiscoveredFiles,
        root: &Path,
    ) -> Result<(FeatureOwner, FeatureLinks)> {
        let framework_paths = self.proven_framework_paths;
        for feature in &mut files.features {
            if !framework_paths || conventional_feature(&feature.path, root) {
                feature.owner = FeatureOwner::Unresolved;
            }
        }
        files.resolve_feature_links(config, budget, drop)?;
        let selected_omissions = files.feature_links.clone();
        Ok((self.owner(), selected_omissions))
    }

    /// Keeps provisional ownership consistent across configured and conventional paths.
    fn owner(&self) -> FeatureOwner {
        if self.proven_framework_paths {
            FeatureOwner::Conventional
        } else {
            FeatureOwner::Unresolved
        }
    }

    /// Requires compatible configured sources and a possible conventional feature.
    fn has_mixed_sources(&self, config: &Config, files: &DiscoveredFiles, root: &Path) -> bool {
        let Some(first) = files.definitions.first() else {
            return false;
        };
        let adapters = config.adapters();
        let domain = adapters.comparison_domain(first.language);
        if adapters.comparison_domain(self.language) == domain {
            return false;
        }
        if files
            .definitions
            .iter()
            .any(|file| adapters.comparison_domain(file.language) != domain)
        {
            return false;
        }
        if !files
            .skipped_definitions
            .iter()
            .any(|file| file.language == self.language && file.path.starts_with(root))
        {
            return false;
        }
        !self.additional_features.is_empty()
            || self.preserves_omitted_suite()
            || files
                .features
                .iter()
                .any(|feature| conventional_feature(&feature.path, root))
    }

    /// An omission can retain an existing scope, but cannot establish a new live scope.
    fn preserves_omitted_suite(&self) -> bool {
        self.retain_omitted_reference && self.provisional_omissions.incomplete()
    }

    /// Promotes the live Ruby definitions before admitting linked features for comparison.
    fn prepare_live_comparison(
        &mut self,
        config: &Config,
        budget: &DiscoveryBudget,
        files: &mut DiscoveredFiles,
        root: &Path,
    ) -> Result<bool> {
        let count = files.definitions.len();
        super::promote_definitions(config, budget, files, self.language, root)?;
        if files.definitions.len() == count {
            return Ok(false);
        }
        #[cfg(target_os = "linux")]
        {
            // Both configured and conventional aliases use the same pinned live comparison.
            files.feature_links.allow_comparison = true;
        }
        for feature in &mut self.additional_features {
            feature.symlink = feature.symlink || config.is_placeholder(&feature.path)?;
            if feature.case_alias && !feature.symlink {
                self.proven_framework_paths = false;
            }
        }
        Ok(true)
    }

    /// Admits buffered conventional paths only after both domains can be selected.
    fn admit_pending_features(
        &mut self,
        config: &Config,
        budget: &DiscoveryBudget,
        files: &mut DiscoveredFiles,
        owner: FeatureOwner,
    ) -> Result<()> {
        for PendingFeature { path, symlink, .. } in std::mem::take(&mut self.additional_features) {
            let feature = FeatureFile {
                path,
                format: FeatureFormat::Gherkin,
                pattern: format!(
                    "{}/**/*.feature",
                    self.expected_root
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                ),
                owner,
                symlink,
            };
            if feature.symlink {
                if !files.feature_links.admit(config, budget, &feature)? {
                    continue;
                }
                budget.spend(FILES, 1)?;
            } else {
                budget.spend(FILES, 1)?;
                admit_source_bytes(budget, feature.path.symlink_metadata().ok())?;
            }
            files.features.push(feature);
        }
        Ok(())
    }

    /// Restores a configured-only suite when no conventional feature survived admission.
    fn falls_back_to_framework(
        &self,
        files: &DiscoveredFiles,
        root: &Path,
        configured_conventional: bool,
    ) -> bool {
        !files.feature_links.changed_since
            && !configured_conventional
            && !self.preserves_omitted_suite()
            && !files
                .features
                .iter()
                .any(|feature| conventional_feature(&feature.path, root))
    }
}

/// The conventional Ruby runner reads plain Gherkin under its observed suite root.
fn conventional_feature(path: &Path, root: &Path) -> bool {
    path.starts_with(root) && path.extension() == Some(OsStr::new("feature"))
}
