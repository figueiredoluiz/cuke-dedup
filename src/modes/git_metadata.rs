//! Copies bounded Git metadata into a private working-tree view.

use super::git_process::{path_from_git_bytes, read_git_process};
use super::git_view::isolated_git;
use anyhow::{bail, Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

/// Checks the private index and copies its one shared counterpart if requested by Git.
pub(super) fn snapshot_shared_index(
    executable: &OsStr,
    original_index: &Path,
    directory: &Path,
    objects: &Path,
    oid_len: usize,
) -> Result<()> {
    let mut probe = isolated_git(executable, directory, directory);
    probe
        .env("GIT_DIR", ".")
        .env("GIT_OBJECT_DIRECTORY", objects)
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.splitIndex=keep",
            "rev-parse",
            "--shared-index-path",
        ]);
    let (status, stderr) = inspect_private_index(&mut probe)?;
    if status.success() {
        return Ok(());
    }
    // Git 2.31 and 2.54 first read the referenced shared index, even for this path query.
    // Probe only in scratch, and use the diagnostic as a filename hint for a bounded copy.
    let name = (status.code() == Some(128))
        .then(|| shared_index_hint(&stderr, directory, oid_len))
        .flatten()
        .with_context(|| {
            format!(
                "failed to inspect the private Git index: {}",
                String::from_utf8_lossy(&stderr).trim()
            )
        })?;
    copy_git_index(&original_index.with_file_name(&name), &directory.join(name))
        .context("failed to snapshot the Git shared index")?;
    let (status, stderr) = inspect_private_index(&mut probe)?;
    if !status.success() {
        bail!(
            "failed to inspect the private Git shared index: {}",
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    Ok(())
}

/// Runs a private index probe and retains its bounded diagnostic.
fn inspect_private_index(
    probe: &mut std::process::Command,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    let (_, status, stderr) = read_git_process(
        probe,
        "failed to inspect the private Git index",
        |mut stdout| Ok(std::io::copy(&mut stdout, &mut std::io::sink())?),
    )?;
    Ok((status, stderr))
}

/// Extracts a single shared-index filename from Git's missing-file diagnostic in scratch.
pub(super) fn shared_index_hint(
    stderr: &[u8],
    directory: &Path,
    oid_len: usize,
) -> Option<OsString> {
    let mut names = stderr
        .split(|byte| *byte == b'\n')
        .filter_map(|line| index_hint_name(line, directory, oid_len));
    let name = names.next()?;
    names.next().is_none().then_some(name)
}

/// Validates one diagnostic filename as a shared index in the private directory.
fn index_hint_name(line: &[u8], directory: &Path, oid_len: usize) -> Option<OsString> {
    const MARKER: &[u8] = b": index file open failed:";
    let line = line.strip_prefix(b"fatal: ")?;
    let end = line
        .windows(MARKER.len())
        .rposition(|part| part == MARKER)?;
    let path = crate::config::normalize_platform_path(path_from_git_bytes(&line[..end]).ok()?);
    let name = path.file_name()?;
    valid_index_hint(name, &path, directory, oid_len).then(|| name.to_owned())
}

/// Requires an exact scratch-directory name with the expected object ID width.
fn valid_index_hint(name: &OsStr, path: &Path, directory: &Path, oid_len: usize) -> bool {
    let Some(digest) = name
        .to_str()
        .and_then(|name| name.strip_prefix("sharedindex."))
    else {
        return false; // fail-closed: other names are not Git shared indexes.
    };
    directory.join(path) == directory.join(name)
        && digest.len() == oid_len
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Copies a regular Git index of at most 64 MiB and preserves its modification time for stat comparisons.
pub(super) fn copy_git_index(source: &Path, destination: &Path) -> std::io::Result<()> {
    const LIMIT: u64 = 64 * 1024 * 1024;
    const LIMIT_ERROR: &str = "Git index exceeds the 64 MiB comparison limit";
    let (input, metadata) = open_git_index(source, LIMIT, LIMIT_ERROR)?;
    let parent = destination
        .parent()
        .ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    copy_git_bytes(input, &mut output, LIMIT, LIMIT_ERROR)?;
    output
        .as_file()
        .set_times(fs::FileTimes::new().set_modified(metadata.modified()?))?;
    output
        .persist(destination)
        .map(|_| ())
        .map_err(|error| error.error)
}

/// Opens the index and checks its file type and advertised size before copying.
fn open_git_index(
    source: &Path,
    limit: u64,
    refusal: &str,
) -> std::io::Result<(File, fs::Metadata)> {
    let input = crate::contained_read::open_nonblocking(source)?;
    let metadata = input.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Git index is not a regular file",
        ));
    }
    if metadata.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            refusal.to_owned(),
        ));
    }
    Ok((input, metadata))
}

/// Copies a bounded Git metadata file into the private comparison directory.
pub(super) fn copy_git_info(source: &Path, destination: &Path) -> Result<()> {
    const KIND: &str = "Git comparison metadata";
    let metadata = match source.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let input = metadata
        .is_file()
        .then(|| crate::contained_read::open_nonblocking(source))
        .transpose()?;
    match input {
        Some(input) if source.symlink_metadata()?.is_file() => {
            copy_bounded_git_metadata(Some(source), destination, input, KIND)
        }
        _ => bail!("{KIND} must be a regular file of at most 1 MiB"),
    }
}

/// Copies a verified regular Git metadata handle with a byte limit independent of its size hint.
pub(super) fn copy_bounded_git_metadata(
    unanchored: Option<&Path>,
    destination: &Path,
    input: File,
    kind: &str,
) -> Result<()> {
    const LIMIT: u64 = 1024 * 1024;
    let refusal = format!("{kind} must be a regular file of at most 1 MiB");
    verify_git_metadata(unanchored, &input, LIMIT, &refusal)?;
    let mut bytes = Vec::new();
    copy_git_bytes(input, &mut bytes, LIMIT, &refusal)?;
    let directory = destination
        .parent()
        .context("missing Git metadata directory")?;
    fs::create_dir_all(directory)?;
    fs::write(destination, bytes)?;
    Ok(())
}

/// Checks that the open metadata is bounded and still names the selected file.
fn verify_git_metadata(
    unanchored: Option<&Path>,
    input: &File,
    limit: u64,
    refusal: &str,
) -> Result<()> {
    let opened = input.metadata()?;
    if !opened.is_file() || opened.len() > limit {
        bail!("{refusal}");
    }
    if let Some(source) = unanchored {
        if !crate::contained_read::same_file_as(input, source)? {
            bail!("{refusal}");
        }
    }
    Ok(())
}

/// Copies at most the Git input limit and checks that the input ended without writing excess bytes.
pub(super) fn copy_git_bytes(
    mut input: impl Read,
    mut output: impl Write,
    limit: u64,
    refusal: &str,
) -> std::io::Result<()> {
    std::io::copy(&mut input.by_ref().take(limit), &mut output)?;
    if std::io::copy(&mut input.take(1), &mut std::io::sink())? != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            refusal.to_owned(),
        ));
    }
    Ok(())
}
