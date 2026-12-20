//! Checks captured Linux feature-link inputs against a pinned Git tree.

use super::git_process::read_git_process;
use super::ChangedGit;
use anyhow::{bail, ensure, Context, Result};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

#[cfg(test)]
mod tests;

/// Native kind and executable state captured with one opened feature input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotKind {
    Link,
    File { executable: bool },
}

impl ChangedGit {
    /// Detects a captured leaf that Git called unchanged despite different base content or mode.
    pub(crate) fn snapshot_differs_from_base(
        &self,
        oid: &str,
        path: &Path,
        bytes: &[u8],
        kind: SnapshotKind,
    ) -> Result<bool> {
        let relative = path
            .strip_prefix(&self.repository)
            .context("feature link input is outside its Git checkout")?;
        let Some((mode, base_oid)) = self.base_leaf(oid, relative)? else {
            return Ok(!self.ignored_without_base(relative)?);
        };
        if self.snapshot_mode_differs(&mode, kind)? {
            return Ok(true);
        }
        Ok(self.hash_snapshot(relative, bytes, kind == SnapshotKind::Link, oid.len())? != base_oid)
    }

    /// Applies Git's executable-bit policy to the captured regular-file mode.
    fn snapshot_mode_differs(&self, base_mode: &str, kind: SnapshotKind) -> Result<bool> {
        match (base_mode, kind) {
            ("120000", SnapshotKind::Link) => Ok(false),
            ("100644", SnapshotKind::File { executable: false })
            | ("100755", SnapshotKind::File { executable: true }) => Ok(false),
            ("100644" | "100755", SnapshotKind::File { .. }) => self.tracks_filemode(),
            _ => Ok(true),
        }
    }

    /// Reads the private Git view's boolean file-mode setting only when modes disagree.
    fn tracks_filemode(&self) -> Result<bool> {
        let mut command = self.worktree_command(&self.repository);
        command.args(["config", "--bool", "--get", "core.filemode"]);
        let (output, status, stderr) = read_git_process(
            &mut command,
            "cannot inspect Git file-mode policy",
            |stdout| {
                let mut bytes = Vec::new();
                stdout.take(7).read_to_end(&mut bytes)?;
                Ok(bytes)
            },
        )?;
        ensure!(stderr.is_empty(), "invalid Git file-mode response");
        match (status.code(), output.as_slice()) {
            (Some(0), b"true\n") | (Some(1), b"") => Ok(true),
            (Some(0), b"false\n") => Ok(false),
            _ => bail!("invalid Git file-mode response"),
        }
    }

    /// Reads at most one exact path from the immutable comparison tree.
    fn base_leaf(&self, oid: &str, relative: &Path) -> Result<Option<(String, String)>> {
        let mut command = self.worktree_command(&self.repository);
        command.args(["ls-tree", "-z", "--full-tree", oid, "--"]);
        command.arg(literal_pathspec(relative));
        let limit = relative.as_os_str().len().saturating_add(256);
        let output = small_git_output(&mut command, limit, "cannot inspect comparison base path")?;
        parse_base_entry(&output, relative, oid.len())
    }

    /// Checks the pinned index before an absent base path can use the ignore exemption.
    fn index_has_leaf(&self, relative: &Path) -> Result<bool> {
        let mut command = self.worktree_command(&self.repository);
        command.args(["ls-files", "--cached", "-z", "--full-name", "--"]);
        command.arg(literal_pathspec(relative));
        let limit = relative.as_os_str().len().saturating_add(2);
        let output = small_git_output(&mut command, limit, "cannot inspect comparison index path")?;
        if output.is_empty() {
            return Ok(false);
        }
        ensure!(
            output.strip_suffix(&[0]) == Some(relative.as_os_str().as_encoded_bytes()),
            "comparison index returned another path"
        );
        Ok(true)
    }

    /// Uses Git's own path filters for regular bytes; native link text is an unfiltered blob.
    fn hash_snapshot(
        &self,
        relative: &Path,
        bytes: &[u8],
        link: bool,
        oid_len: usize,
    ) -> Result<String> {
        let mut input = tempfile::NamedTempFile::new_in(self.scratch.path())?;
        input.write_all(bytes)?;
        input.flush()?;
        let mut command = self.worktree_command(&self.repository);
        command.arg("hash-object");
        if link {
            command.arg("--no-filters");
        } else {
            let mut path = OsString::from("--path=");
            path.push(relative.as_os_str());
            command.arg(path);
        }
        command.arg("--").arg(input.path());
        let output = small_git_output(
            &mut command,
            oid_len + 2,
            "cannot hash captured feature input",
        )?;
        parse_hash(&output, oid_len)
    }

    /// Distinguishes an intentionally ignored untracked target from a missed live query.
    fn ignored_without_base(&self, relative: &Path) -> Result<bool> {
        let mut command = self.worktree_command(&self.repository);
        command.args(["check-ignore", "--quiet", "--no-index", "--"]);
        command.arg(Path::new(".").join(relative));
        let (output, status, stderr) = read_git_process(
            &mut command,
            "cannot check ignored feature input",
            |stdout| {
                let mut bytes = Vec::new();
                stdout.take(1).read_to_end(&mut bytes)?;
                Ok(bytes)
            },
        )?;
        ensure!(
            output.is_empty() && stderr.is_empty(),
            "invalid Git ignore response"
        );
        match status.code() {
            Some(0) => Ok(!self.index_has_leaf(relative)?),
            Some(1) => Ok(false),
            _ => bail!("Git ignore check failed"),
        }
    }
}

/// Uses one literal repository-relative path in both pinned tree and index queries.
fn literal_pathspec(relative: &Path) -> OsString {
    let mut pathspec = OsString::from(":(top,literal)");
    pathspec.push(relative.as_os_str());
    pathspec
}

/// Requires one exact NUL-framed tree record for the requested native path.
fn parse_base_entry(
    output: &[u8],
    relative: &Path,
    oid_len: usize,
) -> Result<Option<(String, String)>> {
    if output.is_empty() {
        return Ok(None);
    }
    let record = output
        .strip_suffix(&[0])
        .context("invalid comparison tree entry")?;
    ensure!(!record.contains(&0), "ambiguous comparison tree entry");
    let tab = record
        .iter()
        .position(|byte| *byte == b'\t')
        .context("invalid comparison tree entry")?;
    ensure!(
        record[tab + 1..] == *relative.as_os_str().as_encoded_bytes(),
        "comparison tree returned another path"
    );
    Ok(Some(parse_base_header(&record[..tab], oid_len)?))
}

/// Validates Git's fixed mode, kind and object-name fields.
fn parse_base_header(header: &[u8], oid_len: usize) -> Result<(String, String)> {
    let header = std::str::from_utf8(header)?;
    let mut fields = header.split(' ');
    let mode = fields.next().context("missing comparison mode")?;
    let kind = fields.next().context("missing comparison kind")?;
    let hash = fields.next().context("missing comparison object")?;
    ensure!(
        fields.next().is_none() && matches!(kind, "blob" | "tree" | "commit"),
        "invalid comparison tree entry"
    );
    ensure!(
        hash.len() == oid_len && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid comparison object id"
    );
    Ok((mode.to_owned(), hash.to_owned()))
}

/// Checks the short object name produced by Git without trimming path bytes.
fn parse_hash(output: &[u8], oid_len: usize) -> Result<String> {
    let hash = output
        .strip_suffix(b"\n")
        .context("invalid captured input hash")?;
    ensure!(
        hash.len() == oid_len && hash.iter().all(u8::is_ascii_hexdigit),
        "invalid captured input hash"
    );
    Ok(std::str::from_utf8(hash)?.to_owned())
}

/// Reads a Git reply without allowing an unbounded child output or diagnostic.
fn small_git_output(command: &mut Command, limit: usize, failure: &str) -> Result<Vec<u8>> {
    let (output, status, _) = read_git_process(command, failure, |stdout| {
        let mut bytes = Vec::new();
        stdout.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= limit,
            "Git comparison reply exceeds its byte limit"
        );
        Ok(bytes)
    })?;
    ensure!(status.success(), "{failure}");
    Ok(output)
}
