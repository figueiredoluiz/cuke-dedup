//! Checks candidate spellings against the working tree's native directory entries.

use crate::resource_limits::WorkBudget;
#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{ensure, Result};
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// Narrows candidates only. Native file identity must still prove an alternate spelling.
pub(in crate::modes) fn fold(path: &Path) -> PathBuf {
    use caseless::Caseless;
    path.iter()
        .map(|part| match part.to_str() {
            Some(name) if name.is_ascii() => part.to_ascii_lowercase(),
            // Fold the prior uppercase key to preserve existing candidate groups.
            Some(name) => std::ffi::OsString::from(
                uppercase_spelling(name)
                    .default_case_fold()
                    .nfd()
                    .collect::<String>(),
            ),
            None => part.to_ascii_uppercase(),
        })
        .collect()
}

/// Produces the original uppercase spelling used to group index candidates.
fn uppercase_spelling(name: &str) -> impl Iterator<Item = char> + '_ {
    name.nfd().flat_map(char::to_uppercase)
}

/// Retains the previous key for checks that require the original candidate group.
fn uppercase_component(part: &std::ffi::OsStr) -> std::ffi::OsString {
    match part.to_str() {
        Some(name) => uppercase_spelling(name).collect::<String>().into(),
        None => part.to_ascii_uppercase(),
    }
}

/// Matches only the checkout prefix and preserves verbatim path spellings below it.
pub(super) fn relative_to<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(relative);
    }
    #[cfg(windows)]
    {
        let mut parts = path.components();
        let prefix = parts.by_ref().take(root.components().count()).collect();
        if crate::config::normalize_platform_path(prefix).as_path() == root {
            return Some(parts.as_path());
        }
    }
    None
}

/// Rejects redirections and distinct case-sensitive siblings before comparing bytes.
pub(in crate::modes) fn same_entry(
    root: &Path,
    relative: &Path,
    selected: &Path,
    probes: &mut WorkBudget,
) -> Result<bool> {
    let legacy_group = || {
        relative_to(root, selected).is_some_and(|selected_relative| {
            relative
                .iter()
                .map(uppercase_component)
                .eq(selected_relative.iter().map(uppercase_component))
        })
    };
    let mut path = root.to_owned();
    for part in relative {
        charge_alias_probe(probes)?;
        #[cfg(windows)]
        if !crate::config::plain_name(part) || !crate::config::plain_chars(part) {
            ensure!(
                !legacy_group(),
                "cannot verify Git index alias for {}",
                selected.display()
            );
            return Ok(false);
        }
        path.push(part);
        let Some(metadata) = candidate_metadata(&path, || !legacy_group())? else {
            return Ok(false);
        };
        if !is_plain_entry(&metadata) {
            return Ok(false);
        }
    }
    same_native_entry(&path, selected, probes, legacy_group)
}

/// Charges each directory lookup before accessing the filesystem.
fn charge_alias_probe(probes: &mut WorkBudget) -> Result<()> {
    ensure!(
        probes.admit(1),
        "Git index alias lookup exceeds its work limit"
    );
    Ok(())
}

/// Treats unavailable spellings as misses and preserves operational errors outside the wider group.
fn candidate_metadata(
    path: &Path,
    wider_group: impl FnOnce() -> bool,
) -> io::Result<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::PermissionDenied
            ) =>
        {
            Ok(None)
        }
        Err(error) if error.kind() == io::ErrorKind::InvalidFilename && wider_group() => Ok(None),
        Err(error) => Err(error),
    }
}

/// Rejects link and special-file redirections in the indexed spelling.
fn is_plain_entry(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !metadata.is_symlink() && (metadata.is_dir() || metadata.is_file())
}

/// Checks both verified spellings with the host's native path resolution.
#[cfg(not(target_os = "linux"))]
fn same_native_entry(
    path: &Path,
    selected: &Path,
    _: &mut WorkBudget,
    _legacy_group: impl FnOnce() -> bool,
) -> Result<bool> {
    Ok(path.canonicalize()? == selected.canonicalize()?)
}

/// Confirms matching device and inode before checking the directory entry of multi-link files.
#[cfg(target_os = "linux")]
fn same_native_entry(
    path: &Path,
    selected: &Path,
    probes: &mut WorkBudget,
    legacy_group: impl FnOnce() -> bool,
) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let original = path.symlink_metadata()?;
    let current = selected.symlink_metadata()?;
    if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
        return Ok(false);
    }
    if current.nlink() == 1 {
        return Ok(true);
    }
    // The existing scan of recorded names applies only to the original candidate groups.
    if !legacy_group() {
        return Ok(false);
    }
    same_hard_link_entry(path, selected, &current, probes)
}

/// Distinguishes the selected entry from another hard link to the same inode.
#[cfg(target_os = "linux")]
pub(super) fn same_hard_link_entry(
    path: &Path,
    selected: &Path,
    expected: &Metadata,
    probes: &mut WorkBudget,
) -> Result<bool> {
    let parent = selected.parent().context("missing Git link parent")?;
    if !crate::contained_read::same_directory(
        parent,
        path.parent().context("missing index parent")?,
    )? {
        return Ok(false);
    }
    if path.file_name() == selected.file_name() {
        return Ok(true);
    }
    same_alternate_entry(parent, path, selected, expected, probes)
}

/// Rechecks the names after the directory scan gives a provisional alternate match.
#[cfg(target_os = "linux")]
fn same_alternate_entry(
    parent: &Path,
    indexed: &Path,
    selected: &Path,
    expected: &Metadata,
    probes: &mut WorkBudget,
) -> Result<bool> {
    if contains_indexed_entry(parent, indexed, probes)? {
        return Ok(false);
    }
    names_still_match(indexed, selected, expected, probes)
}

/// Checks both names against the initial observation before accepting the alternate lookup.
#[cfg(target_os = "linux")]
pub(super) fn names_still_match(
    indexed: &Path,
    selected: &Path,
    expected: &Metadata,
    probes: &mut WorkBudget,
) -> Result<bool> {
    Ok(names_expected_inode(indexed, expected, probes)?
        && names_expected_inode(selected, expected, probes)?)
}

/// Verifies that a queried name still reaches the initially observed native inode.
#[cfg(target_os = "linux")]
fn names_expected_inode(path: &Path, expected: &Metadata, probes: &mut WorkBudget) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    charge_alias_probe(probes)?;
    Ok(candidate_metadata(path, || false)?.is_some_and(|actual| {
        is_plain_entry(&actual) && (actual.dev(), actual.ino()) == (expected.dev(), expected.ino())
    }))
}

/// Determines whether the index spelling names a separate entry in the selected parent.
#[cfg(target_os = "linux")]
fn contains_indexed_entry(parent: &Path, path: &Path, probes: &mut WorkBudget) -> Result<bool> {
    for entry in std::fs::read_dir(parent)? {
        charge_alias_probe(probes)?;
        if Some(entry?.file_name().as_os_str()) == path.file_name() {
            return Ok(true);
        }
    }
    Ok(false)
}
