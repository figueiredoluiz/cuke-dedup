//! Opens Unix checkout components relative to retained directory handles.

use super::{Access, Entry, NotRegular};
use anyhow::Result;
use rustix::fs::{open, openat, readlinkat, statat, AtFlags, FileType, Mode, OFlags};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::ffi::OsStringExt;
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
    let mut allowance = limit;
    let mut dir = open_root(Path::new("/"), Access::Git).ok()?;
    let mut remaining = VecDeque::new();
    super::prepend_components(path, &mut remaining).ok()?;
    while let Some(name) = remaining.pop_front() {
        walk_alias_component(&mut dir, &name, &mut remaining, &mut allowance)?;
    }
    Some(limit - allowance)
}

/// Advances through a directory or follows one link within the configured allowance.
fn walk_alias_component(
    dir: &mut File,
    name: &OsStr,
    remaining: &mut VecDeque<OsString>,
    allowance: &mut usize,
) -> Option<()> {
    match alias_component_kind(dir, name).ok()? {
        FileType::Symlink => {
            let target = read_alias_target(dir, name, allowance)?;
            queue_alias_target(dir, &target, remaining).ok()?;
        }
        FileType::Directory => {
            *dir = File::from(openat(&*dir, name, directory_flags(), Mode::empty()).ok()?);
        }
        _ => (), // A regular or special leaf has no directory or link to follow.
    }
    Some(())
}

/// Treats a parent marker as a directory step without following any candidate symlink.
fn alias_component_kind(dir: &File, name: &OsStr) -> io::Result<FileType> {
    if name.as_encoded_bytes() == b".." {
        return Ok(FileType::Directory);
    }
    let metadata = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(FileType::from_raw_mode(metadata.st_mode))
}

/// Charges the hop before reading its target.
fn read_alias_target(dir: &File, name: &OsStr, allowance: &mut usize) -> Option<PathBuf> {
    *allowance = allowance.checked_sub(1)?;
    let target = readlinkat(dir, name, Vec::new()).ok()?;
    Some(OsString::from_vec(target.into_bytes()).into())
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

/// Opens a leaf without following it and preserves Ruby's direct unreadable-file fallback.
fn open_leaf(parent: &File, name: &OsStr, access: Access, behind_links: bool) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match openat(parent, name, flags, Mode::empty()).map_err(io::Error::from) {
        Ok(file) => Ok(File::from(file)),
        // A direct unreadable Ruby spelling stays an operational failure: admit it on a
        // read-free handle so extraction's own read names the file. The same unreadable file
        // reached behind a symlink leaves Ruby's outcome unknown, so the request refuses
        // instead; Git inputs always report the unreadable setting as an open failure.
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                && !behind_links
                && !matches!(access, Access::Git) =>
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
