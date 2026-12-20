//! Linux live comparisons of selected native feature-link chains.

use super::{FeatureLinks, LinkOmission};
use crate::config::Config;
use crate::contained_read::input::{InputRoots, OutsideRoots};
use crate::discovery::{admit_source_bytes, DiscoveryBudget, FeatureFile, ENTRIES};
use crate::modes::{ChangedGit, IndexLinks};
use crate::resource_limits::{
    read_file_utf8, MAX_CHANGED_PATH_BYTES, MAX_DISCOVERY_SOURCE_BYTES, MAX_PROJECT_INPUT_BYTES,
};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[cfg(test)]
mod tests;

/// One visited entry whose exact checkout spelling can change independently in Git.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ComparedInput {
    path: PathBuf,
    directory: bool,
}

/// The complete opened route and terminal identity used to read the selected feature.
#[derive(Debug, Clone)]
pub(super) struct FeatureTrace {
    inputs: Vec<ComparedInput>,
    identity: (u64, u64),
    _pin: Arc<File>,
    snapshot: Arc<OnceLock<String>>,
}

impl PartialEq for FeatureTrace {
    /// Compares the observed route and file identity; the pinned handle only preserves lifetime.
    fn eq(&self, other: &Self) -> bool {
        self.inputs == other.inputs && self.identity == other.identity
    }
}

impl Eq for FeatureTrace {}

/// A resolved trace and file size before the caller charges or retains it.
struct TracedTarget {
    trace: FeatureTrace,
    metadata: Metadata,
    path_bytes: usize,
}

impl FeatureLinks {
    /// Admits a native link only after a bounded, contained route reaches a regular file.
    pub(super) fn admit_comparison(
        &mut self,
        config: &Config,
        budget: &DiscoveryBudget,
        feature: &FeatureFile,
    ) -> Result<bool> {
        let index = config
            .index_links
            .as_ref()
            .context("live comparison requires Git link evidence")?;
        let target = trace_target(index, budget, &feature.path, MAX_CHANGED_PATH_BYTES)?;
        let trace = match target {
            Ok(trace) => trace,
            Err(reason) => {
                self.omit(reason, feature.path.strip_prefix(&config.root)?);
                self.affect(feature.owner);
                return Ok(false);
            }
        };
        let total = self.comparison_bytes.saturating_add(trace.path_bytes);
        ensure!(
            total <= MAX_CHANGED_PATH_BYTES,
            "selected feature symlink inputs exceed the changed-path byte limit"
        );
        admit_source_bytes(budget, Some(trace.metadata))?;
        self.comparison_bytes = total;
        self.repository
            .get_or_insert_with(|| index.repository().to_owned());
        self.comparisons.insert(feature.path.clone(), trace.trace);
        Ok(true)
    }

    /// Adds selected aliases only after every literal Git query succeeds.
    pub(crate) fn project_changed(
        &self,
        git: &ChangedGit,
        oid: &str,
        changed: &mut BTreeSet<PathBuf>,
    ) -> Result<()> {
        if self.comparisons.is_empty() {
            return Ok(());
        }
        let root = self
            .repository
            .as_deref()
            .context("feature comparison has no repository root")?;
        self.snapshot_sources(root, MAX_DISCOVERY_SOURCE_BYTES)?;
        let inputs = self
            .comparisons
            .values()
            .flat_map(|trace| {
                trace
                    .inputs
                    .iter()
                    .filter(|input| !input.directory)
                    .map(|input| input.path.clone())
            })
            .collect();
        let changed_inputs = git.changed_selected_at(oid, &inputs)?;
        let aliases = self
            .comparisons
            .iter()
            .filter(|(_, trace)| {
                trace
                    .inputs
                    .iter()
                    .any(|input| !input.directory && changed_inputs.contains(&input.path))
            })
            .map(|(alias, _)| alias.clone());
        changed.extend(aliases);
        Ok(())
    }

    /// Captures exact bytes before querying Git, under the existing aggregate source allowance.
    fn snapshot_sources(&self, root: &Path, limit: usize) -> Result<()> {
        let mut bytes = 0usize;
        for (path, trace) in &self.comparisons {
            let source = self.open_comparison_source(root, path, trace)?;
            bytes = bytes.saturating_add(source.len());
            ensure!(
                bytes <= limit,
                "selected feature source snapshots exceed the byte limit"
            );
            let snapshot = trace.snapshot.get_or_init(|| source.clone());
            ensure!(
                source == *snapshot,
                "feature symlink {} changed after projection",
                path.display()
            );
        }
        Ok(())
    }

    /// Reopens the same entry chain and terminal identity before reading feature bytes.
    pub(crate) fn read_comparison_source(
        &self,
        root: &Path,
        path: &Path,
    ) -> Result<Option<String>> {
        let Some(trace) = self.comparisons.get(path) else {
            return Ok(None);
        };
        let snapshot = trace
            .snapshot
            .get()
            .context("feature source was not captured before Git projection")?;
        let source = self.open_comparison_source(root, path, trace)?;
        ensure!(
            source == *snapshot,
            "feature symlink {} changed after projection",
            path.display()
        );
        Ok(Some(source))
    }

    /// Reads the current bytes through the original contained route and terminal identity.
    fn open_comparison_source(
        &self,
        root: &Path,
        path: &Path,
        trace: &FeatureTrace,
    ) -> Result<String> {
        let mut expected = trace.inputs.iter();
        let changed = || format!("feature symlink {} changed after discovery", path.display());
        let file = InputRoots::new(self.read_root(root), &[])
            .feature_input(path, |parent, name, directory| {
                ensure!(
                    expected.next().is_some_and(|input| {
                        input.path == parent.join(name) && input.directory == directory
                    }),
                    "{}",
                    changed()
                );
                Ok(())
            })
            .with_context(changed)?
            .with_context(changed)?;
        ensure!(expected.next().is_none(), "{}", changed());
        let metadata = file.metadata().with_context(changed)?;
        ensure!(
            (metadata.dev(), metadata.ino()) == trace.identity,
            "{}",
            changed()
        );
        read_file_utf8(file, path, "feature file", MAX_PROJECT_INPUT_BYTES)
    }
}

/// Resolves the complete native route while bounding retained Git names.
fn trace_target(
    index: &IndexLinks,
    budget: &DiscoveryBudget,
    path: &Path,
    byte_limit: usize,
) -> Result<Result<TracedTarget, LinkOmission>> {
    let mut inputs = Vec::new();
    let mut path_bytes = 0usize;
    let mut non_directories = 0usize;
    let opened =
        InputRoots::new(index.repository(), &[]).feature_input(path, |parent, name, directory| {
            budget.spend(ENTRIES, 1)?;
            non_directories += usize::from(!directory);
            path_bytes = path_bytes.saturating_add(entry_bytes(parent, name));
            ensure!(
                path_bytes <= byte_limit,
                "one feature symlink chain exceeds the changed-path byte limit"
            );
            inputs.push(ComparedInput {
                path: parent.join(name),
                directory,
            });
            Ok(())
        });
    let file = match classify_opened_feature(opened)? {
        Ok(file) => file,
        Err(reason) => return Ok(Err(reason)),
    };
    // fail-closed: a materialized index placeholder has no native redirect in its opened route.
    if non_directories < 2
        || inputs
            .iter()
            .any(|input| is_git_metadata(index.repository(), &input.path))
    {
        return Ok(Err(LinkOmission::Unresolved));
    }
    // open_checked_leaf already rejects non-regular files on the opened handle.
    let metadata = file
        .metadata()
        .context("failed to inspect selected feature")?;
    Ok(Ok(TracedTarget {
        trace: FeatureTrace {
            inputs,
            identity: (metadata.dev(), metadata.ino()),
            _pin: Arc::new(file),
            snapshot: Arc::new(OnceLock::new()),
        },
        metadata,
        path_bytes,
    }))
}

/// Keeps known missing or denied inputs separate from observer and budget failures.
fn classify_opened_feature(opened: Result<Option<File>>) -> Result<Result<File, LinkOmission>> {
    match opened {
        Ok(Some(file)) => Ok(Ok(file)),
        Ok(None) => Ok(Err(LinkOmission::Unresolved)),
        Err(error) if error.is::<OutsideRoots>() => Ok(Err(LinkOmission::External)),
        Err(error) if error.is::<io::Error>() => classify_open_io_error(error),
        Err(error) => Err(error),
    }
}

/// Keeps missing native entries incomplete while resource exhaustion aborts the report.
fn classify_open_io_error(error: anyhow::Error) -> Result<Result<File, LinkOmission>> {
    // fail-closed: retained handles can exhaust descriptor limits; never report a partial corpus.
    if descriptor_exhausted(&error) {
        Err(error)
    } else {
        Ok(Err(LinkOmission::Unresolved))
    }
}

/// Distinguishes process and system descriptor exhaustion from an absent feature path.
fn descriptor_exhausted(error: &anyhow::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|cause| {
        matches!(
            cause.raw_os_error(),
            Some(libc::EMFILE) | Some(libc::ENFILE)
        )
    })
}

/// Charges each retained spelling, including its container and entry kind.
fn entry_bytes(parent: &Path, name: &OsStr) -> usize {
    parent.as_os_str().len() + name.len() + std::mem::size_of::<ComparedInput>()
}

/// Git never reports changes to its private metadata as selected worktree paths.
fn is_git_metadata(repository: &Path, path: &Path) -> bool {
    path.strip_prefix(repository)
        .ok()
        .and_then(|relative| relative.components().next())
        .is_some_and(|first| first.as_os_str() == ".git")
}
