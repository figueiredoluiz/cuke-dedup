//! Materializes the bounded historical checkout used by reference comparisons.

use super::git_process::{path_from_git_bytes, read_git_with_diagnostics};
use super::git_view::{checkout_metadata_git, git_executable, isolated_git};
use super::ChangedGit;
use crate::resource_limits::{MAX_CHANGED_PATH_BYTES, MAX_WORKSPACE_SCAN_ENTRIES};
use anyhow::{bail, ensure, Context, Result};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

// Snapshotting is additional disk work, separate from the analyzer's per-source read limits.
const MAX_BASELINE_CHECKOUT_BYTES: u64 = 512 * 1024 * 1024;

/// Materializes a fetched commit without running checkout hooks or configured filters.
/// An independent local clone avoids registering worktrees or modifying the caller's index.
pub(crate) fn baseline_snapshot(root: &Path, revision: &str) -> Result<(ChangedGit, PathBuf)> {
    validate_baseline_revision(revision)?;
    let executable = git_executable(root)?;
    let temporary = tempfile::tempdir().context("cannot create temporary baseline checkout")?;
    let source_git = |directory: &Path| {
        checkout_metadata_git(executable.as_os_str(), directory, temporary.path())
    };
    let oid = baseline_revision(source_git(root), revision)?;
    inspect_baseline_tree(source_git(root), oid.trim())?;
    let repository = baseline_repository(source_git(root))?;
    let (repository, scope) = materialize_baseline(
        root,
        &repository,
        oid.trim(),
        executable.as_os_str(),
        temporary.path(),
    )?;
    let git_directory = repository.join(".git");
    let git = ChangedGit {
        objects: git_directory.join("objects"),
        git_directory,
        repository,
        executable,
        scratch: temporary,
        settings: Vec::new(),
    };
    Ok((git, scope))
}

/// Refuses revision spellings that are empty or can be mistaken for a Git option.
fn validate_baseline_revision(revision: &str) -> Result<()> {
    if revision.trim().is_empty() || revision.starts_with('-') {
        bail!("invalid baseline revision `{revision}`");
    }
    Ok(())
}

/// Clones, checks out and verifies the requested analysis scope inside the historical checkout.
fn materialize_baseline(
    root: &Path,
    repository: &Path,
    oid: &str,
    executable: &OsStr,
    temporary: &Path,
) -> Result<(PathBuf, PathBuf)> {
    let relative = root
        .strip_prefix(repository)
        .context("baseline root is outside repository")?;
    let checkout = temporary.join("checkout");
    clone_baseline(
        checkout_metadata_git(executable, repository, temporary),
        repository,
        &checkout,
    )?;
    let mut git = isolated_git(executable, &checkout, temporary);
    baseline_git(
        &mut git,
        &["checkout".as_ref(), "--detach".as_ref(), oid.as_ref()],
    )?;
    baseline_scope(&checkout, relative)
}

/// Requires the historical analysis directory to stay inside the private checkout.
fn baseline_scope(checkout: &Path, relative: &Path) -> Result<(PathBuf, PathBuf)> {
    let scoped = checkout.join(relative);
    if !scoped.is_dir() {
        bail!("baseline revision does not contain the analysis directory");
    }
    let scoped = crate::config::canonical_platform_path(&scoped)?;
    let checkout = crate::config::canonical_platform_path(checkout)?;
    if !scoped.starts_with(&checkout) {
        bail!("baseline analysis directory escapes its checkout");
    }
    Ok((checkout, scoped))
}

/// Resolves a baseline revision to a commit without checking out a path from that revision.
fn baseline_revision(mut command: Command, revision: &str) -> Result<String> {
    let oid = baseline_git(
        &mut command,
        &[
            "rev-parse".as_ref(),
            "--verify".as_ref(),
            "--end-of-options".as_ref(),
            format!("{revision}^{{commit}}").as_ref(),
        ],
    )?;
    String::from_utf8(oid).context("invalid baseline commit id")
}

/// Runs a Git operation without asking the checkout's filesystem monitor.
fn baseline_git(command: &mut Command, args: &[&OsStr]) -> Result<Vec<u8>> {
    command.args(["-c", "core.fsmonitor=false"]).args(args);
    // The largest reply we need is the repository root, including native paths encoded as UTF-8.
    baseline_output(
        command,
        128 * 1024,
        "baseline Git output exceeds the reply limit",
        "baseline Git operation failed",
    )
}

/// Rejects oversized replies before interpreting them and retains only the Git reader's diagnostic prefix.
fn baseline_output(
    command: &mut Command,
    limit: usize,
    overflow: &str,
    failure: &str,
) -> Result<Vec<u8>> {
    let (bytes, status, stderr) =
        read_git_with_diagnostics(command, "failed to run Git for baseline", |stdout| {
            let mut bytes = Vec::new();
            stdout.take(limit as u64 + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= limit, "{overflow}");
            Ok(bytes)
        })?;
    if !status.success() {
        let notice = if stderr.truncated {
            " (Git diagnostic truncated)"
        } else {
            ""
        };
        bail!(
            "{failure}{notice}: {}",
            String::from_utf8_lossy(&stderr.prefix).trim()
        );
    }
    Ok(bytes)
}

/// Validates the historical tree against the snapshot limits before materialization.
fn inspect_baseline_tree(mut command: Command, oid: &str) -> Result<()> {
    command.args([
        "-c",
        "core.fsmonitor=false",
        "ls-tree",
        "--full-tree",
        "-r",
        "-z",
        "--format=%(objectmode) %(objectsize)%x09%(path)",
        oid,
    ]);
    // Each raw path has up to 6 mode digits, one space, 20 size digits, a tab and a NUL.
    let bytes = baseline_output(
        &mut command,
        MAX_CHANGED_PATH_BYTES + 29 * MAX_WORKSPACE_SCAN_ENTRIES,
        "baseline tree listing exceeds the bounded snapshot metadata limit",
        "baseline Git tree enumeration failed",
    )?;
    let mut total_bytes = 0_u64;
    let mut path_bytes = 0;
    for (index, record) in bytes.split_inclusive(|byte| *byte == 0).enumerate() {
        let entry = record
            .strip_suffix(&[0])
            .context("invalid baseline tree entry")?;
        let tab = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .context("invalid baseline tree entry")?;
        let (header, path) = entry.split_at(tab);
        ensure!(path.len() > 1, "invalid baseline tree entry");
        path_bytes += path.len() - 1;
        ensure!(
            path_bytes <= MAX_CHANGED_PATH_BYTES,
            "baseline checkout exceeds the path byte limit"
        );
        total_bytes =
            total_bytes.saturating_add(baseline_entry_size(std::str::from_utf8(header)?)?);
        if total_bytes > MAX_BASELINE_CHECKOUT_BYTES || index >= MAX_WORKSPACE_SCAN_ENTRIES {
            bail!("baseline checkout exceeds the 512 MiB / 100000-file snapshot limit");
        }
    }
    Ok(())
}

/// Reads the advertised blob size and refuses a submodule entry.
fn baseline_entry_size(entry: &str) -> Result<u64> {
    if entry.starts_with("160000 ") {
        bail!("baseline checkout contains unsupported submodules");
    }
    let (_, size) = entry
        .split_once(' ')
        .context("invalid baseline tree entry")?;
    Ok(size.parse()?)
}

/// Reads the repository root without removing whitespace that belongs to the path.
fn baseline_repository(mut command: Command) -> Result<PathBuf> {
    let bytes = baseline_git(
        &mut command,
        &["rev-parse".as_ref(), "--show-toplevel".as_ref()],
    )?;
    Ok(crate::config::normalize_platform_path(path_from_git_bytes(
        bytes.strip_suffix(b"\n").unwrap_or(&bytes),
    )?))
}

/// Creates the independent local clone without materializing a checkout yet.
fn clone_baseline(mut source: Command, repository: &Path, checkout: &Path) -> Result<()> {
    // The source uses the operator's trust settings. Only a local transport is needed.
    source.env("GIT_ALLOW_PROTOCOL", "file");
    baseline_git(
        &mut source,
        &[
            "clone".as_ref(),
            "--shared".as_ref(),
            "--no-checkout".as_ref(),
            "--template=".as_ref(),
            #[cfg(windows)]
            "--config".as_ref(),
            #[cfg(windows)]
            "core.symlinks=false".as_ref(),
            "--".as_ref(),
            repository.as_os_str(),
            checkout.as_os_str(),
        ],
    )?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests;
