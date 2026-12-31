//! Runs bounded Git readers and drains diagnostics independently.

use anyhow::{bail, Context, Result};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Runs a Git query with a caller-supplied bounded stdout reader and capped diagnostic retention.
/// Stops and reaps the process if stdout cannot be read completely.
pub(super) fn read_git_process<T>(
    git: &mut Command,
    failure: &str,
    read_stdout: impl FnOnce(ChildStdout) -> Result<T>,
) -> Result<(T, ExitStatus, Vec<u8>)> {
    let (data, status, stderr) = read_git_with_diagnostics(git, failure, read_stdout)?;
    Ok((data, status, stderr.prefix))
}

/// The raw prefix stays unmodified for callers that parse Git's diagnostics.
#[derive(Default)]
pub(super) struct GitDiagnostics {
    pub(super) prefix: Vec<u8>,
    pub(super) truncated: bool,
}

/// Keeps a writer so a rejected stdout result can wake the reader even if a helper inherited stderr.
pub(super) fn read_git_with_diagnostics<T>(
    git: &mut Command,
    failure: &str,
    read_stdout: impl FnOnce(ChildStdout) -> Result<T>,
) -> Result<(T, ExitStatus, GitDiagnostics)> {
    let (reader, mut wake) = io::pipe()?;
    let process = git
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(wake.try_clone()?)
        .spawn();
    // Command retains an explicit pipe across spawns. Release it before waiting for EOF.
    git.stderr(Stdio::null());
    let mut child = process.with_context(|| failure.to_owned())?;
    let cancelled = AtomicBool::new(false);
    let result = std::thread::scope(|scope| -> Result<_> {
        let stdout = child.stdout.take().context("missing Git stdout")?;
        let diagnostics = std::thread::Builder::new()
            .spawn_scoped(scope, || read_git_diagnostics(reader, &cancelled))?;
        let result = read_and_wait(&mut child, failure, || read_stdout(stdout));
        if !matches!(result, Ok((Ok(_), _))) {
            cancelled.store(true, Ordering::Release);
            // The reader may already have stopped. The byte is never returned to a caller.
            let _ = wake.write_all(&[0]);
        }
        drop(wake);
        let stderr = join_diagnostics(diagnostics)?;
        let (data, status) = result?;
        Ok((data?, status, stderr?))
    });
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Propagates a worker panic before inspecting process or stream errors.
fn join_diagnostics<T>(reader: std::thread::ScopedJoinHandle<'_, T>) -> Result<T> {
    reader
        .join()
        .map_err(|_| anyhow::anyhow!("Git diagnostic reader failed"))
}

/// Stops a child whose stdout reader rejected the result and then reaps it.
fn read_and_wait<T>(
    child: &mut Child,
    failure: &str,
    read_stdout: impl FnOnce() -> Result<T>,
) -> Result<(Result<T>, ExitStatus)> {
    let data = read_stdout();
    if data.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().with_context(|| failure.to_owned())?;
    Ok((data, status))
}

/// Keeps only the first 8 KiB of Git diagnostics while draining the pipe.
fn read_git_diagnostics(
    mut reader: impl Read,
    cancelled: &AtomicBool,
) -> io::Result<GitDiagnostics> {
    const LIMIT: usize = 8 * 1024;
    let mut output = GitDiagnostics::default();
    let mut buffer = [0; LIMIT];
    while !cancelled.load(Ordering::Acquire) {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let kept = count.min(LIMIT - output.prefix.len());
        output.prefix.extend_from_slice(&buffer[..kept]);
        output.truncated |= count > kept;
    }
    Ok(output)
}

/// Converts a raw Git path to a `PathBuf` byte for byte; never fails on Unix.
#[cfg(unix)]
pub(super) fn path_from_git_bytes(bytes: &[u8]) -> Result<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    Ok(PathBuf::from(OsStr::from_bytes(bytes)))
}

/// Converts a Git path to a `PathBuf` on non-Unix targets; errors when the bytes are not UTF-8.
#[cfg(not(unix))]
pub(super) fn path_from_git_bytes(bytes: &[u8]) -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::str::from_utf8(bytes).context("git returned a non-UTF-8 file name")?,
    ))
}

/// Runs a Git command and reports failure before consuming its output.
pub(super) fn checked_git_output(command: &mut Command, failure: &str) -> Result<Vec<u8>> {
    let output = command.output().with_context(|| failure.to_owned())?;
    if !output.status.success() {
        bail!(
            "{failure}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests;
