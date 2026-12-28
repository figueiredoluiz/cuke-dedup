//! Selection and bounded diagnostics for feature-file symlinks.
use super::{admit_source_bytes, DiscoveredFiles, DiscoveryBudget, FeatureFile, FeatureOwner};
use crate::config::{canonical_platform_path, Config};
use crate::contained_read::{Contained, ContainmentRefused, Reason, LINK_REMEDY};
use anyhow::Result;
#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
mod comparison;
#[cfg(test)]
mod tests;

/// Skipped selected feature links, counted by reason with one example in path order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FeatureLinks {
    pub(super) changed_since: bool,
    #[cfg(target_os = "linux")]
    pub(super) allow_comparison: bool,
    repository: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    comparisons: BTreeMap<PathBuf, comparison::FeatureTrace>,
    #[cfg(target_os = "linux")]
    comparison_bytes: usize,
    omitted_conventional: bool,
    omitted_framework: bool,
    external: Option<(usize, PathBuf)>,
    unresolved: Option<(usize, PathBuf)>,
}

impl FeatureLinks {
    /// Count and first relative path of links that resolve outside the checkout.
    pub(crate) fn external(&self) -> Option<(usize, &Path)> {
        self.external
            .as_ref()
            .map(|(count, path)| (*count, path.as_path()))
    }

    /// Count and first relative path of broken, cyclic or non-regular links.
    pub(crate) fn unresolved(&self) -> Option<(usize, &Path)> {
        self.unresolved
            .as_ref()
            .map(|(count, path)| (*count, path.as_path()))
    }

    /// Whether selected links were omitted from the feature corpus.
    pub(crate) fn incomplete(&self) -> bool {
        self.external.is_some() || self.unresolved.is_some()
    }

    /// Scopes omissions to one mixed corpus while retaining pinned comparison traces.
    pub(crate) fn scoped(&self, owner: FeatureOwner) -> Self {
        let affected = match owner {
            FeatureOwner::Conventional => self.omitted_conventional,
            FeatureOwner::Framework => self.omitted_framework,
            FeatureOwner::Unresolved => self.incomplete(),
        };
        let mut scoped = self.clone();
        if !affected {
            scoped.external = None;
            scoped.unresolved = None;
            scoped.omitted_conventional = false;
            scoped.omitted_framework = false;
        }
        scoped
    }

    /// Containment boundary for reads of the discovered corpus.
    pub(crate) fn read_root<'a>(&'a self, root: &'a Path) -> &'a Path {
        self.repository.as_deref().unwrap_or(root)
    }
}

/// Adds one omitted link, keeping bounded and deterministic evidence.
fn record(summary: &mut Option<(usize, PathBuf)>, count: usize, relative: &Path) {
    if let Some((total, first)) = summary {
        *total += count;
        if relative < first.as_path() {
            *first = relative.to_owned();
        }
    } else {
        *summary = Some((count, relative.to_owned()));
    }
}

impl DiscoveredFiles {
    /// Resolves selected links and passes omitted logical paths to the caller for suite selection.
    pub(super) fn resolve_feature_links(
        &mut self,
        config: &Config,
        budget: &DiscoveryBudget,
        mut on_omission: impl FnMut(PathBuf),
    ) -> Result<()> {
        if !self.features.iter().any(|file| file.symlink) {
            return Ok(());
        }
        for feature in std::mem::take(&mut self.features) {
            if !feature.symlink || self.feature_links.admit(config, budget, &feature)? {
                self.features.push(feature);
            } else {
                on_omission(feature.path);
            }
        }
        Ok(())
    }
}

impl FeatureLinks {
    /// Checks optional ownership evidence without reading feature content or recording omissions.
    pub(super) fn usable_case_alias(&mut self, config: &Config, path: &Path) -> bool {
        matches!(self.target(config, path), FeatureTarget::Regular(_))
    }

    /// Admits a regular target within the checkout, charging its size under the walked alias.
    pub(super) fn admit(
        &mut self,
        config: &Config,
        budget: &DiscoveryBudget,
        feature: &FeatureFile,
    ) -> Result<bool> {
        #[cfg(target_os = "linux")]
        if self.changed_since && self.allow_comparison {
            return self.admit_comparison(config, budget, feature);
        }
        match self.target(config, &feature.path) {
            FeatureTarget::Regular(metadata) => {
                admit_source_bytes(budget, Some(metadata))?;
                Ok(true)
            }
            FeatureTarget::Omitted(reason) => {
                self.omit(reason, feature.path.strip_prefix(&config.root)?);
                self.affect(feature.owner);
                Ok(false)
            }
        }
    }

    /// Retains a bounded sample of omitted links without assigning provisional ownership.
    pub(super) fn omit(&mut self, reason: LinkOmission, relative: &Path) {
        match reason {
            LinkOmission::External => record(&mut self.external, 1, relative),
            LinkOmission::Unresolved => record(&mut self.unresolved, 1, relative),
        }
    }

    /// Adds provisional omissions only after their conventional suite is selected.
    pub(super) fn include_omissions(&mut self, provisional: &Self, owner: FeatureOwner) {
        if provisional.incomplete() {
            for (summary, other) in [
                (&mut self.external, &provisional.external),
                (&mut self.unresolved, &provisional.unresolved),
            ] {
                if let Some((count, first)) = other {
                    record(summary, *count, first);
                }
            }
            self.affect(owner);
        }
    }

    /// Marks which corpus can make claims about an omitted feature.
    fn affect(&mut self, owner: FeatureOwner) {
        self.omitted_conventional |= owner != FeatureOwner::Framework;
        self.omitted_framework |= owner != FeatureOwner::Conventional;
    }
}

/// Reason a selected alias supplies no feature steps.
pub(super) enum LinkOmission {
    External,
    Unresolved,
}

/// Readable, contained target evidence or a recorded omission.
pub(super) enum FeatureTarget {
    Omitted(LinkOmission),
    Regular(Metadata),
}

impl FeatureLinks {
    /// Verifies the target and opens it without transferring feature content.
    pub(super) fn target(&mut self, config: &Config, path: &Path) -> FeatureTarget {
        if self.changed_since || config.reference_source_root().is_some() {
            return FeatureTarget::Omitted(LinkOmission::Unresolved);
        }
        let Ok(target) = canonical_platform_path(path) else {
            return FeatureTarget::Omitted(LinkOmission::Unresolved);
        };
        if !target.starts_with(&config.root)
            && !target.starts_with(
                self.repository
                    .get_or_insert_with(|| crate::modes::feature_repository_root(&config.root)),
            )
        {
            return FeatureTarget::Omitted(LinkOmission::External);
        }
        let metadata = Contained::new(self.read_root(&config.root), LINK_REMEDY)
            .open(path, "feature file")
            .and_then(|file| file.metadata().map_err(Into::into));
        classify_target_metadata(metadata)
    }
}

/// Classifies a verified handle's metadata or an error from opening or inspecting the handle.
fn classify_target_metadata(result: Result<Metadata>) -> FeatureTarget {
    match result {
        Ok(metadata) => FeatureTarget::Regular(metadata),
        Err(error)
            if error
                .downcast_ref::<ContainmentRefused>()
                .is_some_and(|refusal| refusal.reason == Reason::Outside) =>
        {
            FeatureTarget::Omitted(LinkOmission::External)
        }
        Err(_) => FeatureTarget::Omitted(LinkOmission::Unresolved),
    }
}
