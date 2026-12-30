//! Opens Unix checkout components relative to retained directory handles.

use super::{Access, Entry, LinkLimitExceeded, NotRegular};
use anyhow::Result;
use rustix::fs::{fstat, open, openat, readlinkat, statat, AtFlags, FileType, Mode, OFlags, Stat};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::ffi::OsStringExt;
#[cfg(any(not(target_os = "linux"), test))]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Requests a searchable directory handle without following a replacement link.
fn directory_flags() -> OFlags {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let access = OFlags::PATH;
    #[cfg(target_os = "macos")]
    let access = OFlags::from_bits_retain(libc::O_SEARCH as _);
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    let access = OFlags::RDONLY;
    access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// Verifies a native directory spelling using the handle reached without following links.
#[cfg(any(not(target_os = "linux"), test))]
pub(super) fn same_directory_without_links(root: &Path, spelling: &Path) -> io::Result<bool> {
    let Ok(relative) = spelling.strip_prefix("/") else {
        return Ok(false);
    };
    let mut dir = open_root(Path::new("/"), Access::Git)?;
    for part in relative.components() {
        dir = File::from(openat(
            &dir,
            part.as_os_str(),
            directory_flags(),
            Mode::empty(),
        )?);
    }
    crate::contained_read::same_file_as(&dir, root)
}

/// Counts the symlink hops the kernel spends resolving an operator-configured alias
/// spelling, returning `None` when they exceed the limit or cannot be established.
pub(super) fn alias_hops(path: &Path, limit: usize) -> Option<usize> {
    bounded_alias_hops(path, limit).ok()
}

/// Distinguishes a spent allowance from an alias that cannot be inspected.
pub(super) fn bounded_alias_hops(path: &Path, limit: usize) -> Result<usize> {
    Ok(probe_alias(path, limit, false)?.0)
}

/// Checks directory identity using the same bounded traversal that charges its links.
#[cfg(any(not(target_os = "linux"), test))]
pub(super) fn bounded_same_directory(
    root: &Path,
    spelling: &Path,
    limit: usize,
) -> Result<Option<usize>> {
    let (hops, reached) = probe_alias(spelling, limit, true)?;
    let canonical = std::fs::metadata(root)?;
    Ok(reached
        .filter(|found| {
            u128::from(canonical.dev()) == found.st_dev as u128
                && u128::from(canonical.ino()) == found.st_ino as u128
        })
        .map(|_| hops))
}

/// Traverses from a retained root handle; native identity mode requires a directory endpoint.
fn probe_alias(
    path: &Path,
    limit: usize,
    directory_identity: bool,
) -> Result<(usize, Option<Stat>)> {
    let mut allowance = limit;
    let mut dir = open_root(Path::new("/"), Access::Git)?;
    let mut remaining = VecDeque::new();
    super::prepend_components(path, &mut remaining)?;
    while let Some(name) = remaining.pop_front() {
        if let Some(reached) = walk_alias_component(
            &mut dir,
            &name,
            &mut remaining,
            &mut allowance,
            directory_identity,
        )? {
            return Ok((limit - allowance, Some(reached)));
        }
    }
    let reached = directory_identity.then(|| fstat(&dir)).transpose()?;
    Ok((limit - allowance, reached))
}

/// Advances through a directory or follows one link within the configured allowance.
fn walk_alias_component(
    dir: &mut File,
    name: &OsStr,
    remaining: &mut VecDeque<OsString>,
    allowance: &mut usize,
    directory_identity: bool,
) -> Result<Option<Stat>> {
    if count_only_parent(dir, name, directory_identity)? {
        return Ok(None);
    }
    let metadata = statat(&*dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    advance_alias_metadata(
        dir,
        name,
        remaining,
        allowance,
        directory_identity,
        metadata,
    )
}

/// Applies the observed type without re-resolving the name outside the retained parent.
fn advance_alias_metadata(
    dir: &mut File,
    name: &OsStr,
    remaining: &mut VecDeque<OsString>,
    allowance: &mut usize,
    directory_identity: bool,
    metadata: Stat,
) -> Result<Option<Stat>> {
    match FileType::from_raw_mode(metadata.st_mode) {
        FileType::Symlink => {
            let target = read_alias_target(dir, name, allowance)?;
            queue_alias_target(dir, &target, remaining)?;
        }
        FileType::Directory => {
            return advance_alias_directory(dir, name, remaining, directory_identity, metadata)
        }
        _ if directory_identity => return Err(io::Error::from(io::ErrorKind::NotADirectory).into()),
        _ => (), // A regular or special leaf has no directory or link to follow.
    }
    Ok(None)
}

/// Preserves the count-only probe's parent handling without an extra metadata query.
fn count_only_parent(dir: &mut File, name: &OsStr, directory_identity: bool) -> Result<bool> {
    if !directory_identity && name.as_encoded_bytes() == b".." {
        *dir = File::from(openat(&*dir, name, directory_flags(), Mode::empty())?);
        return Ok(true);
    }
    Ok(false)
}

/// Returns terminal identity without requesting search access on that final directory.
fn advance_alias_directory(
    dir: &mut File,
    name: &OsStr,
    remaining: &VecDeque<OsString>,
    directory_identity: bool,
    metadata: Stat,
) -> Result<Option<Stat>> {
    if directory_identity && remaining.is_empty() {
        return Ok(Some(metadata));
    }
    *dir = File::from(openat(&*dir, name, directory_flags(), Mode::empty())?);
    Ok(None)
}

/// Charges the hop before reading its target.
fn read_alias_target(dir: &File, name: &OsStr, allowance: &mut usize) -> Result<PathBuf> {
    *allowance = allowance.checked_sub(1).ok_or(LinkLimitExceeded)?;
    let target = readlinkat(dir, name, Vec::new())?;
    Ok(OsString::from_vec(target.into_bytes()).into())
}

/// Rebases an absolute alias target or queues a relative target at the current directory.
fn queue_alias_target(
    dir: &mut File,
    target: &Path,
    remaining: &mut VecDeque<OsString>,
) -> Result<()> {
    let target = if target.is_absolute() {
        *dir = open_root(Path::new("/"), Access::Git)?;
        target.strip_prefix("/")?
    } else {
        target
    };
    super::prepend_components(target, remaining)
}

/// Opens the canonical checkout directory selected by the operator.
pub(super) fn open_root(repository: &Path, _: Access) -> io::Result<File> {
    Ok(File::from(open(
        repository,
        directory_flags(),
        Mode::empty(),
    )?))
}

/// Reads only link data or opens a child of the current directory handle.
pub(super) fn open_component(
    parent: &File,
    name: &OsStr,
    leaf: bool,
    access: Access,
    _: bool,
    _: bool,
    behind_links: bool,
) -> io::Result<Entry> {
    open_component_using(
        parent,
        name,
        leaf,
        || {
            #[cfg(test)]
            if let Some(error) = super::tests::injected_leaf_open_error(name) {
                return Err(error);
            }
            open_leaf(parent, name, access, behind_links)
        },
        File::metadata,
    )
}

/// Resolves one entry and checks the leaf returned by the supplied native open operation.
pub(super) fn open_component_using(
    parent: &File,
    name: &OsStr,
    leaf: bool,
    open_leaf: impl FnOnce() -> io::Result<File>,
    inspect_leaf: impl FnOnce(&File) -> io::Result<Metadata>,
) -> io::Result<Entry> {
    let metadata = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let kind = FileType::from_raw_mode(metadata.st_mode);
    if kind == FileType::Symlink {
        let target = readlinkat(parent, name, Vec::new())?;
        return Ok(Entry::Link(OsString::from_vec(target.into_bytes()).into()));
    }
    if !leaf {
        // A search permission failure must not hide an already known type mismatch.
        if kind != FileType::Directory {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let directory = openat(parent, name, directory_flags(), Mode::empty())?;
        return Ok(Entry::Directory(File::from(directory)));
    }
    if kind != FileType::RegularFile {
        return Err(io::Error::new(io::ErrorKind::InvalidData, NotRegular));
    }
    open_checked_leaf(open_leaf, inspect_leaf)
}

/// Opens a verified leaf candidate and checks the type on the resulting handle.
fn open_checked_leaf(
    open_leaf: impl FnOnce() -> io::Result<File>,
    inspect_leaf: impl FnOnce(&File) -> io::Result<Metadata>,
) -> io::Result<Entry> {
    let file = open_leaf()?;
    // An inspection failure after a successful open cannot establish a missing entry.
    let metadata = inspect_leaf(&file).map_err(io::Error::other)?;
    if !metadata.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, NotRegular));
    }
    Ok(Entry::File(file))
}

/// A no-follow stat proved the leaf is regular, but no content handle was granted.
#[derive(Debug)]
pub(super) struct UnreadableFeature;

impl std::fmt::Display for UnreadableFeature {
    /// Describes the limited evidence returned by the terminal feature probe.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("regular feature file is not readable")
    }
}

impl std::error::Error for UnreadableFeature {}

/// Opens a regular leaf after checking its type relative to the retained directory.
fn open_leaf(parent: &File, name: &OsStr, access: Access, behind_links: bool) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match openat(parent, name, flags, Mode::empty()).map_err(io::Error::from) {
        Ok(file) => Ok(File::from(file)),
        // A directory or ancestor failure cannot enter this branch. The metadata alone
        // proves the type for discovery, but cannot grant a read or a native spelling.
        Err(error)
            if access == Access::Feature && error.kind() == io::ErrorKind::PermissionDenied =>
        {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                UnreadableFeature,
            ))
        }
        // A direct unreadable Ruby spelling stays an operational failure: admit it on a
        // read-free handle so extraction's own read names the file. The same unreadable file
        // reached behind a symlink leaves Ruby's outcome unknown, so the request refuses
        // instead; Git inputs always report the unreadable setting as an open failure.
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                && !behind_links
                && matches!(access, Access::Source(_)) =>
        {
            // O_PATH is Linux-only and O_EVTONLY is Apple-only; other unix targets have
            // neither, so they keep the plain open error for unreadable spellings.
            #[cfg(target_os = "linux")]
            let access = OFlags::PATH;
            #[cfg(target_vendor = "apple")]
            let access = OFlags::from_bits_retain(libc::O_EVTONLY as _);
            #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
            let access = OFlags::RDONLY;
            Ok(File::from(openat(
                parent,
                name,
                access | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?))
        }
        Err(error) => Err(error),
    }
}
