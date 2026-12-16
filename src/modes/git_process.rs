//! Runs bounded Git readers and drains diagnostics independently.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};

/// Runs a Git query with a caller-supplied bounded stdout reader and capped diagnostic retention.
/// Stops and reaps the process if stdout cannot be read completely.
pub(super) fn read_git_process<T>(
    git: &mut Command,
    failure: &str,
    read_stdout: impl FnOnce(ChildStdout) -> Result<T>,
) -> Result<(T, ExitStatus, Vec<u8>)> {
    let mut child = git
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| failure.to_owned())?;
    let result = read_git_pipes(&mut child, failure, read_stdout);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Reads stdout and joins the diagnostic reader before returning the process result.
fn read_git_pipes<T>(
    child: &mut Child,
    failure: &str,
    read_stdout: impl FnOnce(ChildStdout) -> Result<T>,
) -> Result<(T, ExitStatus, Vec<u8>)> {
    let stdout = child.stdout.take().context("missing Git stdout")?;
    let stderr = child.stderr.take().context("missing Git stderr")?;
    let diagnostics = std::thread::Builder::new().spawn(move || read_git_diagnostics(stderr))?;
    let (data, status) = read_and_wait(child, failure, || read_stdout(stdout))?;
    let stderr = diagnostics
        .join()
        .map_err(|_| anyhow::anyhow!("Git diagnostic reader failed"))??;
    Ok((data?, status, stderr))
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
fn read_git_diagnostics(mut reader: impl Read) -> std::io::Result<Vec<u8>> {
    let mut prefix = Vec::new();
    reader.by_ref().take(8 * 1024).read_to_end(&mut prefix)?;
    std::io::copy(&mut reader, &mut std::io::sink())?;
    Ok(prefix)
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
