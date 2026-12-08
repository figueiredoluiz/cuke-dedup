//! Opens project and library inputs through selected directory handles.

use anyhow::{bail, Result};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

const OUTSIDE: &str = "selects a path outside the checkout";
const NOT_REGULAR: &str = "must select a regular file of at most 1 MiB";
const MAX_LINKS: usize = 40;

/// The kernel's symlink hop limit for source lookups, matching Ruby's own ELOOP point.
#[cfg(target_os = "macos")]
const SOURCE_LINKS: usize = 32;
#[cfg(not(target_os = "macos"))]
const SOURCE_LINKS: usize = MAX_LINKS;

#[derive(Debug)]
struct NotRegular;

impl std::fmt::Display for NotRegular {
    /// Keeps the established regular-file diagnostic for callers.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(NOT_REGULAR)
    }
}

impl std::error::Error for NotRegular {}

/// A component this reader refuses to open, such as a Windows device or stream name.
#[derive(Debug)]
struct UnsupportedComponent;

impl std::fmt::Display for UnsupportedComponent {
    /// Keeps the established unsupported-component diagnostic for callers.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("unsupported Windows path component")
    }
}

impl std::error::Error for UnsupportedComponent {}

/// A reparse point this reader cannot follow, such as a cloud-storage placeholder.
#[derive(Debug)]
pub(crate) struct UnsupportedLink;

/// A parent handle the walker cannot open, such as a directory held with exclusive delete
/// access. The candidate itself stays unknown instead of reading as absent.
#[derive(Debug)]
pub(crate) struct ParentUnavailable;

impl std::fmt::Display for ParentUnavailable {
    /// Keeps the established blocked-parent diagnostic for callers.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a parent directory could not be opened for this lookup")
    }
}

impl std::error::Error for ParentUnavailable {}

impl std::fmt::Display for UnsupportedLink {
    /// Keeps the established reparse-point diagnostic for callers.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("unsupported reparse point")
    }
}

impl std::error::Error for UnsupportedLink {}

/// Skips a known unavailable candidate, propagating unexpected lookup failures to the caller.
fn available<T>(result: Result<Option<T>>) -> Result<Option<T>> {
    let unavailable = result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<io::Error>())
        .is_some_and(|cause| {
            #[cfg(windows)]
            if matches!(cause.raw_os_error(), Some(32 | 33)) {
                return true; // Windows sharing and lock violations make the candidate unreadable.
            }
            #[cfg(windows)]
            if matches!(cause.raw_os_error(), Some(123 | 206)) {
                return true; // Ruby's own probe fails on a name Windows cannot address.
            }
            #[cfg(unix)]
            if cause.raw_os_error() == Some(libc::ENAMETOOLONG) {
                return true; // Ruby's own probe fails on names this filesystem cannot store.
            }
            matches!(
                cause.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::IsADirectory
            ) || cause
                .get_ref()
                .is_some_and(|cause| cause.is::<NotRegular>() || cause.is::<UnsupportedComponent>())
        });
    if unavailable {
        Ok(None)
    } else {
        result
    }
}

enum Entry {
    Directory(File),
    File(File),
    Link(PathBuf),
}

/// Opens an existing Git input by walking verified parent handles under the checkout.
pub(crate) fn open_repository_input(
    repository: &Path,
    alias: Option<&Path>,
    source: &Path,
) -> Result<Option<File>> {
    let roots = InputRoots {
        project: repository,
        alias,
        libraries: &[],
        library_aliases: &[],
        share_mode: None,
    };
    Ok(roots.walk(source, Access::Git)?.map(|(file, _)| file))
}

/// A spelling that cannot be resolved within the selected roots.
#[derive(Debug)]
pub(crate) struct OutsideRoots;

impl std::fmt::Display for OutsideRoots {
    /// Preserves the existing Git diagnostic when the checkout refuses a spelling.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(OUTSIDE)
    }
}

impl std::error::Error for OutsideRoots {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Git,
    Source(Option<u32>),
    #[cfg(windows)]
    Directory,
}

/// Canonical project and load-path directories authorized by the caller.
#[derive(Clone, Copy)]
pub(crate) struct InputRoots<'a> {
    project: &'a Path,
    alias: Option<&'a Path>,
    libraries: &'a [PathBuf],
    library_aliases: &'a [Option<PathBuf>],
    share_mode: Option<u32>,
}

impl<'a> InputRoots<'a> {
    /// Uses the validated project and previously adopted load directories.
    pub(crate) fn new(project: &'a Path, libraries: &'a [PathBuf]) -> Self {
        Self {
            project,
            alias: None,
            libraries,
            library_aliases: &[],
            share_mode: None,
        }
    }

    /// Selects native sharing flags for file opens on Windows.
    #[cfg(windows)]
    pub(crate) fn with_read_sharing(mut self, mode: u32) -> Self {
        self.share_mode = Some(mode);
        self
    }

    /// Admits a verified alternate spelling of the project root selected by the operator.
    pub(crate) fn with_project_alias(mut self, alias: &'a Path) -> Self {
        self.alias = Some(alias);
        self
    }

    /// Admits each load root's verified configured spelling alongside its canonical form.
    pub(crate) fn with_library_aliases(mut self, aliases: &'a [Option<PathBuf>]) -> Self {
        self.library_aliases = aliases;
        self
    }

    /// Selects a root without opening the candidate or resolving an unknown prefix, and reports
    /// the symlink hops the kernel spends on a verified alias prefix so the lookup limit sees them.
    fn relative(self, path: &Path, access: Access) -> Result<(&'a Path, PathBuf, usize)> {
        // One platform normalization serves every root check and the case-variant fallback.
        let normalized = crate::config::normalize_platform_path(path.to_owned());
        let limit = if access == Access::Git {
            MAX_LINKS
        } else {
            SOURCE_LINKS
        };
        // macOS resolves /tmp, /var and /etc through system aliases on every spelling, so a
        // matching prefix always spends that link whether it names the project or a library.
        #[cfg(target_os = "macos")]
        let system_alias = access != Access::Git
            && [b"/tmp/", b"/var/", b"/etc/"].iter().any(|prefix| {
                normalized
                    .as_os_str()
                    .as_encoded_bytes()
                    .starts_with(*prefix)
            });
        #[cfg(not(target_os = "macos"))]
        let system_alias = false;
        // A configured load root's verified alias binds deeper than the project prefix, so a
        // request spelled through an intermediate symlink still lands in the authorized root.
        for (index, root) in self.libraries.iter().enumerate() {
            // A canonical match only pays the platform system alias; the alias spelling also
            // charges its own hops.
            if let Some(relative) = normalized_checkout_prefixes(root, None, &normalized) {
                return Ok((root, relative, usize::from(system_alias)));
            }
            if let Some(Some(alias)) = self.library_aliases.get(index) {
                if let Some(relative) = normalized_checkout_prefixes(root, Some(alias), &normalized)
                {
                    let hops = platform::alias_hops(alias, limit)
                        .ok_or(OutsideRoots)?
                        .max(usize::from(system_alias));
                    return Ok((root, relative, hops));
                }
            }
        }
        // A canonical project prefix costs no hops; only a verified alias spelling does.
        if let Some(relative) = normalized_checkout_prefixes(self.project, None, &normalized) {
            return Ok((self.project, relative, usize::from(system_alias)));
        }
        if let Some(alias) = self.alias {
            if let Some(relative) =
                normalized_checkout_prefixes(self.project, Some(alias), &normalized)
            {
                let hops = platform::alias_hops(alias, limit)
                    .ok_or(OutsideRoots)?
                    .max(usize::from(system_alias));
                return Ok((self.project, relative, hops));
            }
        }
        if access != Access::Git {
            // A case-variant spelling only names the selected directory where the filesystem
            // resolves it; on case-sensitive systems the verified suffix can never match.
            #[cfg(not(target_os = "linux"))]
            for root in
                std::iter::once(self.project).chain(self.libraries.iter().map(PathBuf::as_path))
            {
                if let Some(relative) = verified_case_suffix(root, &normalized) {
                    return Ok((root, relative, 0));
                }
            }
        }
        Err(OutsideRoots.into())
    }

    /// Resolves a regular source file, preserving refusal separately from an unreadable candidate.
    pub(crate) fn readable_file(self, path: &Path) -> Result<Option<PathBuf>> {
        let entry = available(self.walk(path, Access::Source(self.share_mode)))?;
        Ok(entry.map(|(_, resolved)| resolved))
    }

    /// Opens the parent for a Windows filename query without following an unapproved link.
    #[cfg(windows)]
    pub(crate) fn source_directory(self, path: &Path) -> Result<Option<File>> {
        let entry = available(self.walk(path, Access::Directory))?;
        Ok(entry.map(|(handle, _)| handle))
    }

    /// Walks each component relative to its verified parent, including absolute links to another admitted root.
    fn walk(self, source: &Path, access: Access) -> Result<Option<(File, PathBuf)>> {
        if access != Access::Git && source.as_os_str().as_encoded_bytes().contains(&0) {
            // A request carrying an interior NUL byte cannot name a loadable source on either
            // platform: Ruby raises on it and `std::path::absolute` would refuse it outright.
            return Ok(None);
        }
        #[cfg(unix)]
        if access != Access::Git {
            // Ruby's own open of the raw spelling fails on a path the kernel cannot address.
            if source.as_os_str().as_encoded_bytes().len() >= libc::PATH_MAX as usize {
                return Ok(None);
            }
        }
        #[cfg(windows)]
        let verbatim = matches!(source.components().next(), Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim());
        #[cfg(windows)]
        let normalized;
        #[cfg(windows)]
        let source = if access != Access::Git && source.is_absolute() && !verbatim {
            normalized = std::path::absolute(source)?;
            &normalized
        } else {
            source
        };
        #[cfg(not(windows))]
        let verbatim = false;
        let (mut root, relative, hops) = self.relative(source, access)?;
        let mut links = hops;
        let mut remaining = VecDeque::new();
        prepend_components(&relative, &mut remaining)?;
        let mut parents = vec![platform::open_root(root, access)?];
        let mut resolved = root.to_owned();
        while let Some(name) = remaining.pop_front() {
            if name == "." {
                continue;
            }
            if name == ".." {
                if parents.len() == 1 {
                    if access == Access::Git {
                        return Err(OutsideRoots.into());
                    }
                    // Switch directly to another selected root. No parent handle is opened.
                    let mut ancestor = root.parent().unwrap_or(root);
                    // Only parent components climb here: dot components are normalized out of
                    // spellings and the directory marker is queued after any surviving dots.
                    while remaining
                        .front()
                        .is_some_and(|part| part.as_encoded_bytes() == b"..")
                    {
                        remaining.pop_front();
                        ancestor = ancestor.parent().unwrap_or(ancestor);
                    }
                    let mut spelling = ancestor.to_owned();
                    for part in remaining.drain(..) {
                        spelling.push(part);
                    }
                    let (next, tail, hops) = self.relative(&spelling, access)?;
                    links += hops;
                    parents = vec![platform::open_root(next, access)?];
                    root = next;
                    resolved = next.to_owned();
                    prepend_components(&tail, &mut remaining)?;
                    continue;
                }
                parents.pop();
                resolved.pop();
                continue;
            }
            let parent = parents.last().expect("the selected root stays open");
            let leaf = remaining.is_empty();
            #[cfg(windows)]
            let leaf = leaf && access != Access::Directory;
            let entry = match platform::open_component(
                parent,
                &name,
                leaf,
                access,
                verbatim && access != Access::Git,
                remaining.is_empty(),
                links > 0,
            ) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                result => result?,
            };
            match entry {
                Entry::Directory(directory) => {
                    parents.push(directory);
                    resolved.push(name);
                }
                Entry::File(file) => {
                    #[cfg(any(windows, target_os = "macos"))]
                    if matches!(access, Access::Source(_)) {
                        #[cfg(target_os = "macos")]
                        let target = {
                            use std::os::unix::ffi::OsStringExt;
                            let name = rustix::fs::getpath(&file).map_err(|_| OutsideRoots)?;
                            PathBuf::from(OsString::from_vec(name.into_bytes()))
                        };
                        #[cfg(windows)]
                        let target = crate::config::normalize_platform_path(
                            winx::file::get_file_path(&file).map_err(|_| OutsideRoots)?,
                        );
                        self.relative(&target, access)?;
                        return Ok(Some((file, target)));
                    }
                    resolved.push(name);
                    return Ok(Some((file, resolved)));
                }
                Entry::Link(target) => {
                    links += 1;
                    // A trailing separator requires the target's last component to be a
                    // directory, but rebasing an absolute target drops that requirement.
                    let raw = target.as_os_str().as_encoded_bytes();
                    #[cfg(unix)]
                    let directory_required = raw.ends_with(b"/") || raw.ends_with(b"/.");
                    #[cfg(windows)]
                    let directory_required = raw.ends_with(b"/")
                        || raw.ends_with(b"/.")
                        || raw.ends_with(b"\\")
                        || raw.ends_with(b"\\.");
                    if target.is_absolute() {
                        // Rebase the target together with the remaining request components so an
                        // authorized alias whose canonical root lies deeper still matches.
                        let rest: Vec<_> = remaining.drain(..).collect();
                        let mut spelling = target.clone();
                        for part in &rest {
                            spelling.push(part);
                        }
                        let (next, relative, hops) = self.relative(&spelling, access)?;
                        links += hops;
                        if next == root {
                            parents.truncate(1);
                        } else {
                            parents = vec![platform::open_root(next, access)?];
                            root = next;
                        }
                        resolved = root.to_owned();
                        prepend_components(&relative, &mut remaining)?;
                        // The target's final component must be a directory; queue the marker
                        // before the surviving request components. A rebase may consume part of
                        // the request into the root prefix, so the boundary saturates.
                        if directory_required {
                            let boundary = remaining.len().saturating_sub(rest.len());
                            remaining.insert(boundary, OsString::from("."));
                        }
                    } else {
                        // The relative target keeps its own trailing-separator requirement.
                        prepend_components(&target, &mut remaining)?;
                    }
                    let limit = if access == Access::Git {
                        MAX_LINKS
                    } else {
                        SOURCE_LINKS
                    };
                    if links > limit {
                        if access == Access::Git {
                            bail!("too many links in the configured Git input path");
                        }
                        // Every followed hop was admitted, so this contained chain cannot name a
                        // readable source. Ruby's own probe fails with ELOOP and later candidates
                        // stay eligible; a refused target still resolves above.
                        return Ok(None);
                    }
                }
            }
        }
        #[cfg(windows)]
        if access == Access::Directory {
            return Ok(parents.pop().map(|handle| (handle, resolved)));
        }
        if access == Access::Git {
            bail!(NOT_REGULAR);
        }
        Ok(None)
    }
}

/// Accepts a case variant only when it names the selected directory on this filesystem.
#[cfg(not(target_os = "linux"))]
fn verified_case_suffix(root: &Path, spelling: &Path) -> Option<PathBuf> {
    let mut components = spelling.components();
    let mut prefix = PathBuf::new();
    for original in root.components() {
        let part = components.next()?;
        let left = original.as_os_str();
        let right = part.as_os_str();
        if left != right
            && !left
                .as_encoded_bytes()
                .eq_ignore_ascii_case(right.as_encoded_bytes())
            && !left
                .to_str()?
                .chars()
                .flat_map(char::to_uppercase)
                .eq(right.to_str()?.chars().flat_map(char::to_uppercase))
        {
            return None;
        }
        prefix.push(right);
    }
    (prefix != root && crate::contained_read::same_directory(root, &prefix).ok()?)
        .then_some(components.as_path().to_owned())
}

/// Admits an absolute configured path without resolving an external prefix on disk.
#[cfg(windows)]
pub(crate) fn checkout_relative(
    repository: &Path,
    alias: Option<&Path>,
    source: &Path,
) -> Result<PathBuf> {
    let normalized = crate::config::normalize_platform_path(source.to_path_buf());
    normalized_checkout_prefixes(repository, alias, &normalized).ok_or(OutsideRoots.into())
}

/// Strips one already normalized prefix, so repeated root checks avoid re-normalizing the request.
fn normalized_checkout_prefixes(
    repository: &Path,
    alias: Option<&Path>,
    normalized: &Path,
) -> Option<PathBuf> {
    if let Some(relative) = std::iter::once(repository)
        .chain(alias)
        .find_map(|prefix| normalized.strip_prefix(prefix).ok())
    {
        return Some(relative.to_path_buf());
    }
    // These system aliases are also recognized by the POSIX output path reader.
    #[cfg(target_os = "macos")]
    for (alias, physical) in [
        ("/var", "/private/var"),
        ("/tmp", "/private/tmp"),
        ("/etc", "/private/etc"),
    ] {
        if let Ok(rest) = normalized.strip_prefix(alias) {
            let expanded = Path::new(physical).join(rest);
            if let Ok(relative) = expanded.strip_prefix(repository) {
                return Some(relative.to_path_buf());
            }
        }
    }
    None
}

/// Verifies an alternate checkout spelling derived solely from the operator's analysis path.
pub(crate) fn trusted_checkout_alias(
    requested_root: &Path,
    canonical_root: &Path,
    repository: &Path,
) -> Option<PathBuf> {
    let depth = canonical_root
        .strip_prefix(repository)
        .ok()?
        .components()
        .count();
    let requested = std::path::absolute(requested_root).ok()?;
    let alias =
        crate::config::normalize_platform_path(requested.ancestors().nth(depth)?.to_path_buf());
    (alias != repository
        && crate::config::canonical_platform_path(&alias)
            .is_ok_and(|resolved| resolved == repository))
    .then_some(alias)
}

/// Queues relative names and preserves an explicit final directory requirement.
fn prepend_components(path: &Path, remaining: &mut VecDeque<OsString>) -> Result<()> {
    #[cfg(windows)]
    if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
        return Err(OutsideRoots.into());
    }
    if path.file_name().is_some_and(|name| {
        !path
            .as_os_str()
            .as_encoded_bytes()
            .ends_with(name.as_encoded_bytes())
    }) {
        remaining.push_front(OsString::from("."));
    }
    for component in path.components().rev() {
        match component {
            Component::Normal(name) => remaining.push_front(name.to_owned()),
            Component::ParentDir => remaining.push_front(OsString::from("..")),
            _ => (), // The caller supplied a checkout-relative path or a relative link target.
        }
    }
    Ok(())
}

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::fs::{open, openat, readlinkat, statat, AtFlags, FileType, Mode, OFlags};
    use std::os::unix::ffi::OsStringExt;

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

    /// Counts the symlink hops the kernel spends resolving an operator-configured alias
    /// spelling, returning `None` when they exceed the limit or cannot be established.
    pub(super) fn alias_hops(path: &Path, limit: usize) -> Option<usize> {
        use std::os::unix::ffi::OsStringExt;
        let mut hops = 0usize;
        let mut dir = File::from(open(Path::new("/"), directory_flags(), Mode::empty()).ok()?);
        let mut remaining = VecDeque::new();
        super::prepend_components(path, &mut remaining).ok()?;
        while let Some(name) = remaining.pop_front() {
            // prepend_components skips dot components, so only a parent directory is special.
            if name.as_encoded_bytes() == b".." {
                dir = File::from(openat(&dir, "..", directory_flags(), Mode::empty()).ok()?);
                continue;
            }
            let metadata = statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
            if FileType::from_raw_mode(metadata.st_mode) == FileType::Symlink {
                hops += 1;
                if hops > limit {
                    return None;
                }
                let target = readlinkat(&dir, &name, Vec::new()).ok()?;
                let target = PathBuf::from(OsString::from_vec(target.into()));
                if target.is_absolute() {
                    dir = File::from(open(Path::new("/"), directory_flags(), Mode::empty()).ok()?);
                    let relative = target.strip_prefix("/").ok()?;
                    super::prepend_components(relative, &mut remaining).ok()?;
                } else {
                    super::prepend_components(&target, &mut remaining).ok()?;
                }
            } else if FileType::from_raw_mode(metadata.st_mode).is_dir() {
                dir = File::from(openat(&dir, &name, directory_flags(), Mode::empty()).ok()?);
            }
        }
        Some(hops)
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
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = match openat(parent, name, flags, Mode::empty()).map_err(io::Error::from) {
            Ok(file) => File::from(file),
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
                File::from(
                    openat(
                        parent,
                        name,
                        access | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(io::Error::from)?,
                )
            }
            Err(error) => return Err(error),
        };
        // The stat above pinned the leaf's type without following links, so the admitted
        // read-free handle names the same regular file the open refused.
        Ok(Entry::File(file))
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use cap_primitives::fs as handle;
    use std::os::windows::fs::MetadataExt;

    const REPARSE_POINT: u32 = 0x400;

    /// Counts the hops chargeable to an operator-configured alias spelling. The retained Windows
    /// aliases are spelling variants of the canonical root rather than reparse chains, so the
    /// verifiable charge is the single hop the alias substitution itself represents.
    pub(super) fn alias_hops(_: &Path, _: usize) -> Option<usize> {
        Some(1)
    }

    /// Opens the canonical checkout directory selected by the operator.
    pub(super) fn open_root(repository: &Path, access: Access) -> io::Result<File> {
        if !matches!(access, Access::Source(_)) {
            return handle::open_ambient_dir(repository, cap_primitives::ambient_authority());
        }
        // Ruby can traverse a root and read named entries without directory listing access.
        const FILE_TRAVERSE: u32 = 0x0020;
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        use std::os::windows::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(repository);
        let file = share_blocking(file, access)?;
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
        if !crate::config::file_component_name(name, verbatim) || !crate::config::plain_chars(name)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                UnsupportedComponent,
            ));
        }
        let name = Path::new(name);
        let entry = handle::stat(parent, name, handle::FollowSymlinks::No)?;
        if handle::MetadataExt::file_attributes(&entry) & REPARSE_POINT != 0 {
            return match handle::read_link_contents(parent, name) {
                Ok(target) => Ok(Entry::Link(target)),
                Err(error) if access == Access::Git => Err(error),
                // Ruby cannot load an unfollowable reparse point either, so this request misses
                // without ending discovery of the remaining candidates.
                Err(_) => Err(io::Error::new(io::ErrorKind::InvalidData, UnsupportedLink)),
            };
        }
        if leaf && !entry.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, NotRegular));
        }
        let file = if leaf {
            let mut opts = handle::OpenOptions::new();
            opts.read(true)
                ._cap_fs_ext_follow(handle::FollowSymlinks::No);
            if let Access::Source(Some(mode)) = access {
                use cap_primitives::fs::OpenOptionsExt;
                opts.share_mode(mode);
            }
            handle::open(parent, name, &opts)?
        } else if matches!(access, Access::Directory) && !final_component {
            // Ruby can traverse a directory it cannot list, so source parents need no listing
            // access and a denial must not read as a missing candidate.
            use cap_primitives::fs::OpenOptionsExt;
            const FILE_TRAVERSE: u32 = 0x0020;
            const FILE_READ_ATTRIBUTES: u32 = 0x0080;
            const FILE_SHARE_READ: u32 = 0x1;
            const FILE_SHARE_WRITE: u32 = 0x2;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            let mut opts = handle::OpenOptions::new();
            opts.access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                ._cap_fs_ext_follow(handle::FollowSymlinks::No);
            share_blocking(handle::open(parent, name, &opts), access)?
        } else {
            // Git reads and the final stored-name query parent need listing access; every other
            // intermediate parent only needs traversal.
            use cap_primitives::fs::OpenOptionsExt;
            const FILE_TRAVERSE: u32 = 0x0020;
            const FILE_READ_ATTRIBUTES: u32 = 0x0080;
            const FILE_SHARE_READ: u32 = 0x1;
            const FILE_SHARE_WRITE: u32 = 0x2;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            let listing = matches!(access, Access::Git)
                || (matches!(access, Access::Directory) && final_component);
            let opened = if listing {
                handle::open_dir_nofollow(parent, name)
            } else {
                let mut opts = handle::OpenOptions::new();
                opts.access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                    ._cap_fs_ext_follow(handle::FollowSymlinks::No);
                handle::open(parent, name, &opts)
            };
            share_blocking(opened, access)?
        };
        let meta = file.metadata()?;
        if meta.file_attributes() & REPARSE_POINT != 0 || (leaf && !meta.is_file()) {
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
}

#[cfg(test)]
mod tests;
