//! Snapshots only the Git configuration needed for the private working-tree view.

use super::git_metadata::copy_bounded_git_metadata;
use super::git_process::{path_from_git_bytes, read_git_process};
use super::git_view::{checkout_metadata_git, git_path_setting, isolated_git};
use crate::contained_read::input as git_input;
use anyhow::{bail, Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

const GIT_FILE_SETTINGS: [&str; 2] = ["core.excludesfile", "core.attributesfile"];

/// Captures comparison settings and scoped file selections in one bounded Git query.
pub(super) fn worktree_settings(
    executable: &OsStr,
    repository: &Path,
    alias: Option<&Path>,
    scratch: &Path,
) -> Result<Vec<OsString>> {
    const INVALID: &str = "invalid Git worktree settings";
    let mut git = checkout_metadata_git(executable, repository, scratch);
    git.args(["config", "--null", "--show-scope", "--get-regexp", r"^(core\.(filemode|symlinks|ignorecase|precomposeunicode|autocrlf|eol|safecrlf|checkstat|trustctime|sparsecheckout|sparsecheckoutcone|longpaths|excludesfile|attributesfile)|index\.sparse)$"]);
    let Some(bytes) =
        read_worktree_configuration(&mut git, "failed to read Git worktree settings")?
    else {
        return Ok(Vec::new());
    };
    let fields: Vec<_> = bytes
        .strip_suffix(b"\0")
        .context(INVALID)?
        .split(|byte| *byte == 0)
        .collect();
    let (entries, incomplete) = fields.as_chunks::<2>();
    if !incomplete.is_empty() {
        bail!(INVALID);
    }

    let mut settings = scalar_worktree_settings(entries)?;
    snapshot_configured_git_inputs(
        executable,
        repository,
        alias,
        scratch,
        entries,
        &mut settings,
    )?;
    Ok(settings)
}

/// Keeps scalar values in Git's read order and leaves file settings for snapshotting.
fn scalar_worktree_settings(entries: &[[&[u8]; 2]]) -> Result<Vec<OsString>> {
    let mut settings = Vec::new();
    for &[_, record] in entries {
        let separator = record.iter().position(|byte| *byte == b'\n');
        let key = &record[..separator.unwrap_or(record.len())];
        if GIT_FILE_SETTINGS
            .iter()
            .any(|setting| key == setting.as_bytes())
        {
            continue;
        }
        let mut setting = record.to_vec();
        if let Some(separator) = separator {
            setting[separator] = b'=';
        }
        settings.push(path_from_git_bytes(&setting)?.into_os_string());
    }
    Ok(settings)
}

/// Collects bounded Git configuration output and distinguishes no value from a query failure.
pub(super) fn read_worktree_configuration(
    git: &mut Command,
    failure: &str,
) -> Result<Option<Vec<u8>>> {
    const LIMIT: u64 = 256 * 1024;
    let (stdout, status, stderr) = read_git_process(git, failure, |stdout| {
        let mut bytes = Vec::new();
        stdout.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            bail!("Git worktree settings exceed the 256 KiB limit");
        }
        Ok(bytes)
    })?;
    // Git returns 1 without output when no selected settings exist.
    if status.code() == Some(1) && stderr.is_empty() && stdout.is_empty() {
        return Ok(None);
    }
    if !status.success() {
        bail!("{failure}");
    }
    Ok(Some(stdout))
}

/// Snapshots selected Git files, confining local and worktree settings to the checkout.
fn snapshot_configured_git_inputs(
    executable: &OsStr,
    repository: &Path,
    alias: Option<&Path>,
    scratch: &Path,
    entries: &[[&[u8]; 2]],
    settings: &mut Vec<OsString>,
) -> Result<()> {
    for key in GIT_FILE_SETTINGS {
        // Git prints matching records in read order. The last value for each key wins.
        let Some((scope, value)) = entries.iter().rev().find_map(|&[scope, record]| {
            let mut record = record.splitn(2, |byte| *byte == b'\n');
            (record.next() == Some(key.as_bytes())).then(|| (scope, record.next()))
        }) else {
            continue;
        };
        if let Some(setting) =
            configured_git_override(executable, repository, alias, scratch, key, scope, value)?
        {
            settings.push(setting);
        }
    }
    Ok(())
}

/// Applies disabled and optional path semantics before snapshotting the selected input.
fn configured_git_override(
    executable: &OsStr,
    repository: &Path,
    alias: Option<&Path>,
    scratch: &Path,
    key: &str,
    scope: &[u8],
    value: Option<&[u8]>,
) -> Result<Option<OsString>> {
    let repository_owned = repository_owns_setting(scope, key)?;
    let value = value.with_context(|| format!("Git setting {key} needs a path"))?;
    let (path, optional) = value
        .strip_prefix(b":(optional)")
        .map_or((value, false), |path| (path, true));
    let path = expand_captured_git_path(executable, scratch, key, path)?;
    let destination = scratch.join(key);
    if git_input_is_disabled(&path) {
        return Ok((!optional || !path.as_os_str().is_empty())
            .then(|| git_path_setting(key, &destination)));
    }
    if !snapshot_git_setting(
        repository,
        alias,
        &path,
        &destination,
        key,
        repository_owned,
        optional,
    )? {
        return Ok(None);
    }
    Ok(Some(git_path_setting(key, &destination)))
}

/// Distinguishes contained repository settings from operator-selected paths.
fn repository_owns_setting(scope: &[u8], key: &str) -> Result<bool> {
    match scope {
        b"local" | b"worktree" => Ok(true),
        b"global" | b"system" => Ok(false),
        _ => bail!("cannot verify the Git configuration scope for {key}"),
    }
}

/// Copies the selected Git input and reports whether Git needs an explicit override.
fn snapshot_git_setting(
    repository: &Path,
    alias: Option<&Path>,
    path: &Path,
    destination: &Path,
    key: &str,
    repository_owned: bool,
    optional: bool,
) -> Result<bool> {
    let source = configured_git_input_source(repository, path)?;
    let kind = format!("Git setting {key}");
    let opened = if repository_owned {
        git_input::open_repository_input(repository, alias, &source)
    } else {
        open_operator_git_input(&source)
    }
    .with_context(|| format!("failed to open {kind}"))?;
    if let Some(opened) = opened {
        let unanchored = (!repository_owned).then_some(source.as_path());
        copy_bounded_git_metadata(unanchored, destination, opened, &kind)?;
    } else if optional {
        return Ok(false); // An absent optional value leaves Git's implicit default active.
    }
    Ok(true)
}

/// Expands one captured raw value using Git's path interpolation without rereading configuration.
fn expand_captured_git_path(
    executable: &OsStr,
    scratch: &Path,
    key: &str,
    raw: &[u8],
) -> Result<PathBuf> {
    let mut default = OsString::from("--default=");
    // The caller removed the optional marker so Git cannot inspect the target during expansion.
    if raw.starts_with(b":(optional)") {
        default.push("./");
    }
    default.push(path_from_git_bytes(raw)?.as_os_str());
    let mut git = isolated_git(executable, scratch, scratch);
    git.args(["config", "--file"])
        .arg(scratch.join("git/config"))
        .args(["--null", "--path"])
        .arg(default)
        .args(["--get", key]);
    let failure = format!("failed to resolve Git setting {key}");
    let bytes = read_worktree_configuration(&mut git, &failure)?.context(failure.clone())?;
    let path = bytes
        .strip_suffix(b"\0")
        .filter(|bytes| !bytes.contains(&0))
        .context(failure)?;
    path_from_git_bytes(path)
}

/// Opens a regular file selected by Git's system or operator configuration.
pub(super) fn open_operator_git_input(source: &Path) -> Result<Option<File>> {
    match source.metadata() {
        Ok(metadata) if metadata.is_file() => {
            Ok(Some(crate::contained_read::open_nonblocking(source)?))
        }
        Ok(_) => bail!("must select a regular file of at most 1 MiB"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Recognizes explicit disabled Git file inputs without consulting a device.
fn git_input_is_disabled(path: &Path) -> bool {
    path.as_os_str().is_empty()
        || path == Path::new("/dev/null")
        || (cfg!(windows) && path.as_os_str().eq_ignore_ascii_case("NUL"))
}

/// Resolves a configured Git input relative to the worktree root before opening it.
#[cfg(not(windows))]
fn configured_git_input_source(repository: &Path, path: &Path) -> Result<PathBuf> {
    Ok(repository.join(path))
}

/// Admits Windows disk and file-share paths before any filesystem operation.
#[cfg(windows)]
pub(super) fn configured_git_input_source(repository: &Path, path: &Path) -> Result<PathBuf> {
    use std::path::Component;

    if !path.has_root() && matches!(path.components().next(), Some(Component::Prefix(_))) {
        bail!("configured Git input must use a Windows filesystem path with a stable base");
    }
    let source = std::path::absolute(repository.join(path))?;
    if !supported_windows_prefix(&source) || source.file_name().is_some_and(windows_git_device_name)
    {
        bail!("configured Git input must use a Windows filesystem path");
    }
    Ok(source)
}

/// Accepts Windows disk and ordinary share prefixes.
#[cfg(windows)]
fn supported_windows_prefix(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
            Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => {
                !share.eq_ignore_ascii_case("pipe") && !share.eq_ignore_ascii_case("mailslot")
            }
            _ => false, // fail-closed: other namespaces do not identify ordinary filesystem paths
        },
        _ => false, // fail-closed: a Windows absolute source needs a disk or share prefix
    }
}

/// Identifies reserved DOS device basenames, including extension and stream spellings.
#[cfg(windows)]
fn windows_git_device_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let basename = name
        .split(['.', ':'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        basename.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].into_iter().any(|prefix| {
        basename.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(suffix.as_bytes(), [b'1'..=b'9']) || matches!(suffix, "¹" | "²" | "³")
        })
    })
}
