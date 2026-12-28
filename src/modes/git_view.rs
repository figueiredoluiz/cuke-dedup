//! Builds the private Git working-tree view for path comparisons.

use super::git_config::worktree_settings;
use super::git_metadata::{copy_git_index, copy_git_info, snapshot_shared_index};
use super::git_process::{checked_git_output, path_from_git_bytes};
use super::ChangedGit;
use crate::config::canonical_platform_path;
#[cfg(windows)]
use crate::contained_read::input as git_input;
use anyhow::{bail, Context, Result};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Removes caller Git settings, including the repository environment exported to hooks.
pub(super) fn clear_git_environment(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        // Windows preserves spelling but treats environment names case-insensitively.
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
}

/// Builds an isolated Git command with an explicit checkout and no process-wide Git config.
pub(super) fn isolated_git(executable: &OsStr, root: &Path, scratch: &Path) -> Command {
    let mut command = Command::new(executable);
    clear_git_environment(&mut command);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", scratch.join("no-config"))
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", scratch.join("no-grafts"))
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(root)
        .arg("-c")
        .arg(git_path_setting(
            "core.hooksPath",
            &scratch.join("no-hooks"),
        ));
    command
}

/// Reads checkout metadata with Git's protected configuration and with filesystem monitors disabled.
pub(super) fn checkout_metadata_git(executable: &OsStr, root: &Path, scratch: &Path) -> Command {
    let mut command = isolated_git(executable, root, scratch);
    command
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["-c", "core.fsmonitor="]);
    command
}

/// Formats a Git path setting without changing the bytes of the path.
pub(super) fn git_path_setting(key: &str, value: &Path) -> OsString {
    let mut setting = OsString::from(key);
    setting.push("=");
    setting.push(value.as_os_str());
    setting
}

/// Resolves Git through absolute PATH entries outside the analyzed checkout.
pub(super) fn git_executable(root: &Path) -> Result<PathBuf> {
    let root = canonical_platform_path(root)?;
    let checkout = root.ancestors().find(|path| path.join(".git").exists());
    let path = std::env::var_os("PATH").context("Git requires PATH")?;
    std::env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .filter(|directory| checkout.is_none_or(|root| !directory.starts_with(root)))
        .find_map(|directory| {
            let resolved_directory = canonical_platform_path(&directory).ok()?;
            if checkout.is_some_and(|root| resolved_directory.starts_with(root)) {
                return None;
            }
            let candidate = directory.join(if cfg!(windows) { "git.exe" } else { "git" });
            let target = canonical_platform_path(&candidate).ok()?;
            // Command dispatchers may use the invoked name to select Git.
            (checkout.is_none_or(|root| !target.starts_with(root))
                && git_file_is_executable(&target))
            .then_some(candidate)
        })
        .context("could not locate Git in PATH")
}

/// Resolves a verified enclosing checkout, falling back to the analysis root.
pub(crate) fn feature_repository_root(root: &Path) -> PathBuf {
    let verified = || -> Result<PathBuf> {
        let marker = root
            .ancestors()
            .find(|dir| crate::contained_read::candidate_exists(&dir.join(".git")))
            .context("no enclosing checkout")?;
        if marker == root {
            return Ok(root.to_owned());
        }
        let executable = git_executable(root)?;
        let scratch = tempfile::tempdir()?;
        let bytes = checked_git_output(
            checkout_metadata_git(executable.as_os_str(), root, scratch.path())
                .args(["rev-parse", "--show-toplevel"]),
            "cannot determine feature repository root",
        )?;
        let worktree = canonical_platform_path(&git_output_path(&bytes)?)?;
        anyhow::ensure!(
            worktree == marker,
            "Git worktree does not match enclosing checkout"
        );
        Ok(worktree)
    };
    // fail-closed: only a verified enclosing checkout can admit sibling targets.
    verified().unwrap_or_else(|_| root.to_owned())
}

/// Checks that a Git executable candidate is a regular executable file on Unix.
#[cfg(unix)]
fn git_file_is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

/// Checks that a Git executable candidate is a regular file on Windows.
#[cfg(not(unix))]
fn git_file_is_executable(path: &Path) -> bool {
    path.is_file()
}

impl ChangedGit {
    /// Prepares a Git view with only the checkout settings needed to compare worktree paths.
    pub(crate) fn new(requested_root: &Path) -> Result<Self> {
        let root = &canonical_platform_path(requested_root)?;
        let scratch = tempfile::tempdir().context("cannot prepare changed-file comparison")?;
        let executable = git_executable(root)?;
        let (repository, objects) =
            snapshot_checkout(root, executable.as_os_str(), scratch.path())?;
        #[cfg(windows)]
        let alias = git_input::trusted_checkout_alias(requested_root, root, &repository);
        #[cfg(not(windows))]
        let alias: Option<PathBuf> = None;
        let settings = worktree_settings(
            executable.as_os_str(),
            &repository,
            alias.as_deref(),
            scratch.path(),
        )?;
        Ok(Self {
            git_directory: scratch.path().join("git"),
            scratch,
            executable,
            repository,
            objects,
            settings,
        })
    }

    /// Runs metadata queries where the operator's revision names are defined.
    pub(super) fn metadata_command(&self, root: &Path) -> Command {
        checkout_metadata_git(self.executable.as_os_str(), root, self.scratch.path())
    }

    /// Reads the worktree with the private config and index and the checkout's objects.
    pub(super) fn worktree_command(&self, root: &Path) -> Command {
        let scratch = self.scratch.path();
        let mut command = isolated_git(self.executable.as_os_str(), root, scratch);
        command
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_DIR", &self.git_directory)
            .env("GIT_WORK_TREE", &self.repository)
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .args(["-c", "core.bare=false"]);
        for setting in &self.settings {
            command.arg("-c").arg(setting);
        }
        command
    }

    /// Requires the requested scope to be in the worktree and addressable by Git.
    pub(super) fn ensure_trackable(&self, root: &Path) -> Result<()> {
        let root = canonical_platform_path(root)?;
        let relative = root
            .strip_prefix(&self.repository)
            .context("analysis directory is outside the Git repository")?;
        if relative.as_os_str().is_empty() {
            return Ok(());
        }
        // Capture stderr: inherited, Git's text would reach the terminal unescaped.
        let output = self
            .worktree_command(&self.repository)
            .args(["check-ignore", "--quiet", "--"])
            // Prevent a leading colon in the pathname from introducing Git pathspec magic.
            .arg(Path::new(".").join(relative))
            .output()
            .context("failed to check whether the changed-files target is ignored")?;
        match output.status.code() {
            Some(0) => bail!(
                "changed-files target {} is ignored by Git and cannot be analyzed incrementally",
                root.display()
            ),
            Some(1) => Ok(()),
            _ => bail!(
                "git check-ignore failed for target {}: {}",
                root.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }
}

/// Captures Git's private index and bounded comparison metadata.
fn snapshot_checkout(
    root: &Path,
    executable: &OsStr,
    scratch: &Path,
) -> Result<(PathBuf, PathBuf)> {
    let metadata = || checkout_metadata_git(executable, root, scratch);
    let query =
        |arguments: &[&str], failure: &str| checked_git_output(metadata().args(arguments), failure);
    let repository = comparison_repository(&query)?;
    let path = |name: &str| comparison_metadata_path(root, &query, name);
    let index = path("index")?;
    let objects = path("objects")?;
    let oid_len = comparison_oid_len(&query)?;
    let git_directory = init_comparison_git(executable, scratch, oid_len)?;
    snapshot_comparison_files(path, &index, &git_directory)?;
    snapshot_shared_index(executable, &index, &git_directory, &objects, oid_len)?;
    Ok((repository, objects))
}

/// Resolves the checkout root reported by Git using the caller's requested directory.
fn comparison_repository(query: &impl Fn(&[&str], &str) -> Result<Vec<u8>>) -> Result<PathBuf> {
    let path = query(
        &["rev-parse", "--show-toplevel"],
        "changed-files mode requires a Git repository",
    )?;
    Ok(canonical_platform_path(&git_output_path(&path)?)?)
}

/// Anchors a relative metadata location to the directory passed to Git.
fn comparison_metadata_path(
    root: &Path,
    query: &impl Fn(&[&str], &str) -> Result<Vec<u8>>,
    name: &str,
) -> Result<PathBuf> {
    let path = query(
        &["rev-parse", "--git-path", name],
        "failed to locate changed-file comparison metadata",
    )?;
    Ok(root.join(git_output_path(&path)?))
}

/// Identifies the repository's object format without writing an object.
fn comparison_oid_len(query: &impl Fn(&[&str], &str) -> Result<Vec<u8>>) -> Result<usize> {
    // Command::output closes stdin. Hashing the empty blob does not store it.
    let hash = query(
        &["hash-object", "--stdin"],
        "failed to identify Git object format",
    )?;
    let oid = hash
        .strip_suffix(b"\n")
        .filter(|oid| oid.iter().all(u8::is_ascii_hexdigit))
        .context("unsupported Git object format for changed-file comparison")?;
    Ok(oid.len())
}

/// Initializes an independent bare Git directory with the checkout's object format.
fn init_comparison_git(executable: &OsStr, scratch: &Path, oid_len: usize) -> Result<PathBuf> {
    let mut init = isolated_git(executable, scratch, scratch);
    init.args(["init", "--quiet", "--bare", "--template="]);
    match oid_len {
        40 => {}
        64 => {
            init.arg("--object-format=sha256");
        }
        _ => bail!("unsupported Git object format for changed-file comparison"),
    }
    let directory = scratch.join("git");
    checked_git_output(
        init.arg(&directory),
        "failed to prepare changed-file comparison",
    )?;
    Ok(directory)
}

/// Copies only the index and metadata used by the independent working-tree view.
fn snapshot_comparison_files(
    path: impl Fn(&str) -> Result<PathBuf>,
    index: &Path,
    git_directory: &Path,
) -> Result<()> {
    // Git may refresh stat entries during diff. Let it do that in the private index.
    match copy_git_index(index, &git_directory.join("index")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("failed to snapshot the Git index"),
    }
    for name in ["info/exclude", "info/attributes", "info/sparse-checkout"] {
        copy_git_info(&path(name)?, &git_directory.join(name))?;
    }
    Ok(())
}

/// Decodes Git's single path output, preserving whitespace that belongs to the name.
pub(super) fn git_output_path(bytes: &[u8]) -> Result<PathBuf> {
    path_from_git_bytes(bytes.strip_suffix(b"\n").context("missing path from Git")?)
}

/// Peels `base` to a commit and returns its object id.
///
/// Rejects a blank or `-`-prefixed `base` before running Git; errors when `rev-parse` fails or
/// prints anything other than a hex object id.
pub(super) fn resolve_commit(mut git: Command, base: &str) -> Result<String> {
    if base.trim().is_empty() || base.starts_with('-') {
        bail!("invalid --changed-since revision `{base}`");
    }
    let revision = format!("{base}^{{commit}}");
    let output = git
        .args(["rev-parse", "--verify", "--end-of-options"])
        .arg(&revision)
        .output()
        .with_context(|| "failed to resolve the --changed-since revision")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        bail!("could not resolve --changed-since revision `{base}`: {stderr}");
    }
    let oid = String::from_utf8(output.stdout)
        .context("git returned a non-UTF-8 commit object id")?
        .trim()
        .to_owned();
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("git returned an invalid commit object id for `{base}`");
    }
    Ok(oid)
}
