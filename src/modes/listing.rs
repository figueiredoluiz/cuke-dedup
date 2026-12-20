//! Lists bounded working-tree paths through Git's native comparison and ignore rules.

use super::git_process::{path_from_git_bytes, read_git_process};
use super::git_view::resolve_commit;
use super::ChangedGit;
use crate::resource_limits::{MAX_CHANGED_PATH_BYTES, MAX_CHANGED_PATH_RECORDS};
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[cfg(test)]
mod tests;

const LITERAL_PATHSPEC: &str = ":(literal)";
const ROOT_GIT_ENTRY: &str = ":(top,literal).git";
const LITERAL_COMMAND_BYTES: usize = 10 * 1024 - ROOT_GIT_ENTRY.len() - 1;

/// Returns tracked changes since `base` plus untracked files beneath `root`.
pub fn git_changed_files(root: &Path, base: &str) -> Result<BTreeSet<PathBuf>> {
    ChangedGit::new(root)?.changed_files(root, base)
}

impl ChangedGit {
    /// Compares paths using the same private index that discovery will inspect.
    pub(crate) fn changed_files(&self, root: &Path, base: &str) -> Result<BTreeSet<PathBuf>> {
        git_changed_files_with_limits(
            self,
            root,
            base,
            MAX_CHANGED_PATH_RECORDS,
            MAX_CHANGED_PATH_BYTES,
        )
    }

    /// Pins the comparison revision before discovery or additional literal queries.
    #[cfg(target_os = "linux")]
    pub(crate) fn comparison_base(&self, root: &Path, base: &str) -> Result<String> {
        self.ensure_trackable(root)?;
        resolve_commit(self.metadata_command(root), base)
    }

    /// Lists the initial scope against an already resolved revision.
    #[cfg(target_os = "linux")]
    pub(crate) fn changed_files_at(&self, root: &Path, oid: &str) -> Result<BTreeSet<PathBuf>> {
        self.ensure_trackable(root)?;
        list_changed_files_at(
            self,
            root,
            oid,
            oid,
            None,
            &mut ChangedPathBudget {
                records: MAX_CHANGED_PATH_RECORDS,
                bytes: MAX_CHANGED_PATH_BYTES,
            },
        )
    }

    /// Queries observed leaf entries under one result allowance and bounded command batches.
    #[cfg(target_os = "linux")]
    pub(crate) fn changed_selected_at(
        &self,
        oid: &str,
        inputs: &BTreeSet<PathBuf>,
    ) -> Result<BTreeSet<PathBuf>> {
        self.changed_selected_with_limits(oid, inputs, LITERAL_COMMAND_BYTES, 128)
    }

    /// Runs the same bounded query with explicit allowances for boundary regressions.
    #[cfg(target_os = "linux")]
    fn changed_selected_with_limits(
        &self,
        oid: &str,
        inputs: &BTreeSet<PathBuf>,
        command_bytes: usize,
        max_batches: usize,
    ) -> Result<BTreeSet<PathBuf>> {
        let mut budget = ChangedPathBudget {
            records: MAX_CHANGED_PATH_RECORDS,
            bytes: MAX_CHANGED_PATH_BYTES,
        };
        let mut batch = BTreeSet::new();
        let mut batch_bytes = 0usize;
        let mut batches = 0usize;
        let mut changed = BTreeSet::new();
        for input in inputs {
            let relative = input
                .strip_prefix(&self.repository)
                .context("feature link input is outside its Git checkout")?;
            let bytes = LITERAL_PATHSPEC.len() + relative.as_os_str().len() + 1;
            ensure!(
                bytes <= command_bytes,
                "literal Git path exceeds the command byte limit"
            );
            if batch_bytes + bytes > command_bytes {
                self.append_selected_batch(
                    oid,
                    &mut batch,
                    &mut batches,
                    &mut budget,
                    &mut changed,
                    max_batches,
                )?;
                batch_bytes = 0;
            }
            batch.insert(relative.to_owned());
            batch_bytes += bytes;
        }
        if !batch.is_empty() {
            self.append_selected_batch(
                oid,
                &mut batch,
                &mut batches,
                &mut budget,
                &mut changed,
                max_batches,
            )?;
        }
        Ok(changed)
    }

    /// Adds one complete literal batch without exposing a partial selection to callers.
    #[cfg(target_os = "linux")]
    fn append_selected_batch(
        &self,
        oid: &str,
        batch: &mut BTreeSet<PathBuf>,
        batches: &mut usize,
        budget: &mut ChangedPathBudget,
        changed: &mut BTreeSet<PathBuf>,
        max_batches: usize,
    ) -> Result<()> {
        *batches += 1;
        ensure!(
            *batches <= max_batches,
            "feature link Git queries exceed the command limit"
        );
        changed.extend(list_changed_files_at(
            self,
            &self.repository,
            oid,
            oid,
            Some(batch),
            budget,
        )?);
        batch.clear();
        Ok(())
    }
}

/// Runs both native listings under one allowance, returning a set only if both succeed.
pub(super) fn git_changed_files_with_limits(
    git: &ChangedGit,
    root: &Path,
    base: &str,
    records: usize,
    bytes: usize,
) -> Result<BTreeSet<PathBuf>> {
    list_changed_files(
        git,
        root,
        base,
        None,
        &mut ChangedPathBudget { records, bytes },
    )
}

/// Queries the entire scope or an explicit set of known relative leaf names.
fn list_changed_files(
    git: &ChangedGit,
    root: &Path,
    base: &str,
    selection: Option<&BTreeSet<PathBuf>>,
    budget: &mut ChangedPathBudget,
) -> Result<BTreeSet<PathBuf>> {
    if selection.is_some_and(BTreeSet::is_empty) {
        return Ok(BTreeSet::new());
    }
    git.ensure_trackable(root)?;
    let oid = resolve_commit(git.metadata_command(root), base)?;
    list_changed_files_at(git, root, &oid, base, selection, budget)
}

/// Uses the bounded Git listing with a revision fixed before discovery.
fn list_changed_files_at(
    git: &ChangedGit,
    root: &Path,
    oid: &str,
    base: &str,
    selection: Option<&BTreeSet<PathBuf>>,
    budget: &mut ChangedPathBudget,
) -> Result<BTreeSet<PathBuf>> {
    let arguments = selection
        .map(literal_arguments)
        .transpose()?
        .unwrap_or_default();
    collect_changed_paths(oid, base, |args, failure| {
        list_selected_paths(git, root, selection, &arguments, budget, args, failure)
    })
}

/// Runs both Git listings under the same budget.
fn collect_changed_paths(
    oid: &str,
    base: &str,
    mut query: impl FnMut(&[&str], &str) -> Result<Vec<PathBuf>>,
) -> Result<BTreeSet<PathBuf>> {
    let tracked = query(
        &[
            "diff",
            "--relative",
            "--name-only",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            // Select rename destinations without loading historical blobs for similarity scoring.
            "--no-renames",
            "--ignore-submodules=dirty",
            "--diff-filter=ACMRT",
            oid,
            "--",
        ],
        &format!("git diff against `{base}` failed"),
    )?;
    let untracked = query(
        &["ls-files", "--others", "--exclude-standard", "-z", "--"],
        "git untracked-file discovery failed",
    )?;
    Ok(tracked.into_iter().chain(untracked).collect())
}

/// Runs one literal-aware listing and checks the selected result scope.
fn list_selected_paths(
    git: &ChangedGit,
    root: &Path,
    selection: Option<&BTreeSet<PathBuf>>,
    arguments: &[OsString],
    budget: &mut ChangedPathBudget,
    args: &[&str],
    failure: &str,
) -> Result<Vec<PathBuf>> {
    let mut command = git.worktree_command(root);
    command.args(args).args(arguments);
    if selection.is_some() && args.first() == Some(&"ls-files") {
        // Keep the root as the common pathspec prefix so Git retains indexed
        // ancestor ignore files. Git never emits its .git metadata entry.
        command.arg(ROOT_GIT_ENTRY);
    }
    collect_git_paths(&mut command, failure, root, budget, selection)
}

/// Preserves native name bytes and leaves headroom for Windows argument quoting.
fn literal_arguments(selection: &BTreeSet<PathBuf>) -> Result<Vec<OsString>> {
    let mut remaining = LITERAL_COMMAND_BYTES;
    let mut arguments = Vec::new();
    for path in selection {
        remaining = remaining
            .checked_sub(LITERAL_PATHSPEC.len() + path.as_os_str().len() + 1)
            .context("literal Git paths exceed the command byte limit")?;
        ensure!(
            is_literal_leaf(path),
            "invalid relative path for a literal Git query"
        );
        let mut literal = OsString::from(LITERAL_PATHSPEC);
        for part in path {
            if literal.len() > LITERAL_PATHSPEC.len() {
                literal.push("/");
            }
            literal.push(part);
        }
        arguments.push(literal);
    }
    Ok(arguments)
}

/// Rejects changed-file mode when the analyzed root itself is excluded by Git.
pub fn ensure_changed_root_is_trackable(root: &Path) -> Result<()> {
    ChangedGit::new(root)?.ensure_trackable(root)
}

/// Counts every Git record and byte of its absolute path before collection.
pub(super) struct ChangedPathBudget {
    pub(super) records: usize,
    pub(super) bytes: usize,
}

/// Reads one listing, draining bounded diagnostics independently and reaping a stopped child.
#[cfg(test)]
pub(super) fn git_paths(
    mut git: Command,
    arguments: &[&str],
    failure: &str,
    root: &Path,
    budget: &mut ChangedPathBudget,
) -> Result<Vec<PathBuf>> {
    collect_git_paths(git.args(arguments), failure, root, budget, None)
}

/// Collects one native Git listing or rejects the entire command result.
fn collect_git_paths(
    command: &mut Command,
    failure: &str,
    root: &Path,
    budget: &mut ChangedPathBudget,
    selection: Option<&BTreeSet<PathBuf>>,
) -> Result<Vec<PathBuf>> {
    let (paths, status, stderr) = read_git_process(command, failure, |stdout| {
        read_git_path_records(BufReader::new(stdout), root, budget, selection)
    })?;
    if !status.success() {
        bail!("{failure}: {}", String::from_utf8_lossy(&stderr).trim());
    }
    Ok(paths)
}

/// Reads the unrestricted Git path listing used by the test oracle.
#[cfg(test)]
pub(super) fn read_git_paths(
    reader: impl BufRead,
    root: &Path,
    budget: &mut ChangedPathBudget,
) -> Result<Vec<PathBuf>> {
    read_git_path_records(reader, root, budget, None)
}

/// Charges each NUL-terminated record before validating or retaining its path.
fn read_git_path_records(
    mut reader: impl BufRead,
    root: &Path,
    budget: &mut ChangedPathBudget,
    selection: Option<&BTreeSet<PathBuf>>,
) -> Result<Vec<PathBuf>> {
    let root_prefix = root.join("x").as_os_str().len() - 1;
    let mut paths = Vec::new();
    let mut record = Vec::new();
    loop {
        record.clear();
        let max_record = if budget.records == 0 {
            1
        } else {
            budget.bytes.saturating_sub(root_prefix).saturating_add(1)
        };
        let read = reader
            .by_ref()
            .take(max_record as u64)
            .read_until(0, &mut record)?;
        if read == 0 {
            return Ok(paths);
        }
        let cost = root_prefix.saturating_add(read);
        if budget.records == 0 || cost > budget.bytes {
            bail!("Git changed-path listing exceeds the record or byte limit");
        }
        budget.records -= 1;
        budget.bytes -= cost;
        let bytes = record
            .strip_suffix(b"\0")
            .context("invalid Git path listing")?;
        paths.push(root.join(git_record_path(bytes, selection)?));
    }
}

/// Validates the raw framing and confines a literal query to exact leaf records.
fn git_record_path(bytes: &[u8], selection: Option<&BTreeSet<PathBuf>>) -> Result<PathBuf> {
    if selection.is_some() {
        ensure!(
            !bytes.ends_with(b"/"),
            "literal Git query returned a directory record"
        );
    }
    let path = path_from_git_bytes(bytes)?;
    ensure!(
        is_relative_path(&path),
        "invalid relative path in Git listing"
    );
    if let Some(selection) = selection {
        ensure!(
            selection.contains(&path),
            "Git listed a path outside the literal selection"
        );
    }
    Ok(path)
}

/// Rejects spellings that path iteration would silently normalize before encoding.
fn is_literal_leaf(path: &Path) -> bool {
    is_relative_path(path)
        && path
            .as_os_str()
            .as_encoded_bytes()
            .split(|&byte| std::path::is_separator(char::from(byte)))
            .all(|name| !matches!(name, b"" | b"." | b"..") && !name.contains(&0))
}

/// Rejects empty, absolute and parent-relative names before joining them to the checkout.
fn is_relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}
