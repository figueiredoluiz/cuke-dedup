//! Opens Windows checkout components relative to retained directory handles.

use super::{
    walk, Access, Entry, InputRoots, NotRegular, OutsideRoots, ParentUnavailable,
    UnsupportedComponent, UnsupportedLink,
};
use anyhow::Result;
use cap_primitives::fs as handle;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const REPARSE_POINT: u32 = 0x400;

/// Counts the hops chargeable to an operator-configured alias spelling. The retained Windows
/// aliases are spelling variants of the canonical root rather than reparse chains, so the
/// verifiable charge is the single hop the alias substitution itself represents.
pub(super) fn alias_hops(_: &Path, _: usize) -> Option<usize> {
    Some(1)
}

/// A metadata lookup can succeed even when the directory denies listing or explicit traversal.
/// Source reads retain their existing traversal and attribute requirements.
fn directory_access(access: Access) -> u32 {
    const FILE_TRAVERSE: u32 = 0x0020;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    if matches!(access, Access::Feature | Access::Directory { list: false }) {
        0
    } else {
        FILE_TRAVERSE | FILE_READ_ATTRIBUTES
    }
}

/// Opens the canonical checkout directory selected by the operator.
pub(super) fn open_root(repository: &Path, access: Access) -> io::Result<File> {
    if matches!(access, Access::Git | Access::Directory { list: true }) {
        return handle::open_ambient_dir(repository, cap_primitives::ambient_authority());
    }
    let opened = open_directory_handle(repository, directory_access(access));
    checked_directory(share_blocking(opened, access))
}

/// Opens the directory handle before the caller classifies native open errors.
fn open_directory_handle(path: &Path, desired_access: u32) -> io::Result<File> {
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .access_mode(desired_access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Requires a directory handle and preserves the caller's chosen open-error classification.
pub(super) fn checked_directory(opened: io::Result<File>) -> io::Result<File> {
    let file = opened?;
    if !file.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the configured source root is not a directory",
        ));
    }
    Ok(file)
}

/// Reports a blocked parent-handle open as unknown instead of a sharing miss; the candidate
/// itself may still be readable the way Ruby reads it.
fn share_blocking(result: io::Result<File>, access: Access) -> io::Result<File> {
    result.map_err(|error| {
        // ERROR_ACCESS_DENIED joins the sharing violations: a bypass-traverse caller can
        // still open the named child even when the parent handle is refused.
        if access != Access::Git && matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
            // Keep the kind outside the miss classes so the payload reaches the request
            // boundary and leaves the request unresolved instead of falling through.
            io::Error::other(ParentUnavailable)
        } else {
            error
        }
    })
}

impl InputRoots<'_> {
    /// Verifies both spellings if the runner must reuse the walked path for descendant lookups.
    pub(super) fn windows_directory_target(
        self,
        (directory, walked): (File, PathBuf),
    ) -> Result<PathBuf> {
        let native = directory_spelling(walk::native_handle_path(&directory), &walked)?;
        let output = self.windows_directory_output(&native, &walked)?;
        if !same_opened_directory(&directory, &native)?
            || (output != native && !same_opened_directory(&directory, output)?)
        {
            return Err(OutsideRoots.into());
        }
        Ok(output.to_owned())
    }

    /// Retains the walked spelling when a native path cannot be reused by the current walker.
    pub(super) fn windows_directory_output<'path>(
        self,
        native: &'path Path,
        walked: &'path Path,
    ) -> Result<&'path Path> {
        let access = Access::Directory { list: false };
        match self.relative(native, access) {
            Ok((_, tail, _)) => {
                if reusable_directory_suffix(&tail) {
                    return Ok(native);
                }
                self.relative(walked, access)?;
            }
            Err(error) if error.is::<OutsideRoots>() => {
                self.verify_windows_directory_root(native, walked, access)?;
            }
            Err(error) => return Err(error),
        }
        Ok(walked)
    }

    /// Confirms the walked root in the native namespace without normalizing its descendant names.
    fn verify_windows_directory_root(
        self,
        native: &Path,
        walked: &Path,
        access: Access,
    ) -> Result<()> {
        let (root, _, _) = self.relative(walked, access)?;
        let prefix: PathBuf = native
            .components()
            .take(root.components().count())
            .collect();
        let (selected, tail, _) = self.relative(&prefix, access)?;
        if selected == root && tail.as_os_str().is_empty() {
            return Ok(());
        }
        Err(OutsideRoots.into())
    }
}

/// Keeps the walked spelling if Windows denies a normalized lookup, as it can on SMB.
pub(super) fn directory_spelling(
    native: io::Result<PathBuf>,
    walked: &Path,
) -> io::Result<PathBuf> {
    match native {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(walked.to_owned()),
        result => result,
    }
}

/// Checks descendant names that the runner may feed back into an ordinary Windows lookup.
fn reusable_directory_suffix(suffix: &Path) -> bool {
    suffix.components().all(|component| {
        matches!(component, Component::Normal(name)
            if crate::config::plain_name(name) && crate::config::plain_chars(name))
    })
}

/// Opens a spelling for an identity proof, preserving the native error if it cannot be read.
fn open_identity_directory(path: &Path) -> io::Result<File> {
    checked_directory(open_directory_handle(path, 0))
}

/// Compares the opened directory with the reported spelling without requesting listing access.
fn same_opened_directory(directory: &File, target: &Path) -> io::Result<bool> {
    let named = open_identity_directory(target)?;
    same_directory_ids(directory_identity(directory)?, directory_identity(&named)?)
}

/// Reads the volume and full file ID without reopening the directory or requesting access.
fn directory_identity(directory: &File) -> io::Result<(u64, u128)> {
    let id = fs_id::FileID::new(directory)?;
    Ok((id.storage_id(), id.internal_file_id()))
}

/// Refuses identities that the filesystem marks as unavailable.
pub(super) fn same_directory_ids(left: (u64, u128), right: (u64, u128)) -> io::Result<bool> {
    if [left.1, right.1]
        .into_iter()
        .any(|id| matches!(id, 0 | u128::MAX))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a full directory file ID is unavailable",
        ));
    }
    Ok(left == right)
}

/// Verifies two spellings of a directory root using metadata-only opens.
pub(super) fn same_directory_without_listing(root: &Path, alternate: &Path) -> io::Result<bool> {
    let directory = open_identity_directory(root)?;
    same_opened_directory(&directory, alternate)
}

/// Compares spellings with non-Unicode UTF-16 units before handle identity verification.
pub(super) fn same_non_unicode_spelling(left: &OsStr, right: &OsStr) -> bool {
    (left.to_str().is_none() || right.to_str().is_none())
        && uppercase_wide(left) == uppercase_wide(right)
}

/// Uppercases Unicode scalars while preserving each unpaired surrogate exactly.
fn uppercase_wide(name: &OsStr) -> Vec<u32> {
    let mut spelling = Vec::new();
    for unit in char::decode_utf16(name.encode_wide()) {
        match unit {
            Ok(scalar) => spelling.extend(scalar.to_uppercase().map(u32::from)),
            Err(surrogate) => spelling.push(u32::from(surrogate.unpaired_surrogate())),
        }
    }
    spelling
}

/// Inspects one Windows child using handle-relative opens and reads any link by handle.
pub(super) fn open_component(
    parent: &File,
    name: &OsStr,
    leaf: bool,
    access: Access,
    verbatim: bool,
    final_component: bool,
    _: bool,
) -> io::Result<Entry> {
    if !crate::config::file_component_name(name, verbatim) || !crate::config::plain_chars(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            UnsupportedComponent,
        ));
    }
    let name = Path::new(name);
    let entry = handle::stat(parent, name, handle::FollowSymlinks::No)?;
    if handle::MetadataExt::file_attributes(&entry) & REPARSE_POINT != 0 {
        return read_link(parent, name, access);
    }
    open_regular_component(parent, name, leaf, access, final_component, &entry)
}

/// Applies the requested type and access policy to an ordinary Windows component.
pub(super) fn open_regular_component(
    parent: &File,
    name: &Path,
    leaf: bool,
    access: Access,
    final_component: bool,
    entry: &handle::Metadata,
) -> io::Result<Entry> {
    if leaf && !entry.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, NotRegular));
    }
    if !leaf && !entry.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    let file = if leaf {
        open_leaf(parent, name, access)?
    } else {
        open_directory(parent, name, access, final_component)?
    };
    checked_entry(file, leaf)
}

/// Reads a reparse point with the existing difference between Git and source diagnostics.
fn read_link(parent: &File, name: &Path, access: Access) -> io::Result<Entry> {
    match handle::read_link_contents(parent, name) {
        Ok(target) => Ok(Entry::Link(target)),
        Err(error) if access == Access::Git => Err(error),
        // Ruby cannot load an unfollowable reparse point either.
        Err(_) => Err(io::Error::new(io::ErrorKind::InvalidData, UnsupportedLink)),
    }
}

/// Opens one terminal file without following links and with the selected source sharing policy.
fn open_leaf(parent: &File, name: &Path, access: Access) -> io::Result<File> {
    let mut opts = handle::OpenOptions::new();
    opts.read(true)
        ._cap_fs_ext_follow(handle::FollowSymlinks::No);
    if access == Access::Feature {
        use cap_primitives::fs::OpenOptionsExt;
        opts.access_mode(0);
    }
    if let Access::Source(Some(mode)) = access {
        use cap_primitives::fs::OpenOptionsExt;
        opts.share_mode(mode);
    }
    handle::open(parent, name, &opts)
}

/// Keeps the directory open mode tied to the requesting operation and component position.
fn open_directory(
    parent: &File,
    name: &Path,
    access: Access,
    final_component: bool,
) -> io::Result<File> {
    use cap_primitives::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    // Git reads and the final stored-name query parent need listing access.
    let listing = matches!(access, Access::Git)
        || (matches!(access, Access::Directory { list: true }) && final_component);
    let opened = if listing {
        handle::open_dir_nofollow(parent, name)
    } else {
        let mut opts = handle::OpenOptions::new();
        opts.access_mode(directory_access(access))
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            ._cap_fs_ext_follow(handle::FollowSymlinks::No);
        handle::open(parent, name, &opts)
    };
    share_blocking(opened, access)
}

/// Confirms the expected kind on the opened handle and rejects reparse points.
fn checked_entry(file: File, leaf: bool) -> io::Result<Entry> {
    let meta = file.metadata()?;
    let expected_type = if leaf { meta.is_file() } else { meta.is_dir() };
    if meta.file_attributes() & REPARSE_POINT != 0 || !expected_type {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Git input path changed during lookup",
        ));
    }
    Ok(if leaf {
        Entry::File(file)
    } else {
        Entry::Directory(file)
    })
}
