//! Opens project and library inputs through selected directory handles.

use anyhow::Result;
use std::collections::VecDeque;
#[cfg(any(not(target_os = "linux"), test))]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
#[path = "input/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "input/windows.rs"]
mod platform;

mod alias;
mod walk;
use alias::{relative_to_root, LinkLimitExceeded};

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

/// A denied probe cannot prove that a module or feature path is missing.
fn checked_candidate<T>(result: Result<Option<T>>) -> Result<Option<T>> {
    if let Some(error) = result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<io::Error>())
    {
        if error.kind() == io::ErrorKind::PermissionDenied {
            return result;
        }
        #[cfg(windows)]
        if matches!(error.raw_os_error(), Some(32 | 33)) {
            return result;
        }
    }
    available(result)
}

/// Native spelling is optional once the walker has verified a regular feature file.
fn feature_spelling(_file: &File, _walked: PathBuf) -> io::Result<PathBuf> {
    #[cfg(all(test, unix))]
    if let Some(kind) = tests::FEATURE_NAME_FAILURE.take() {
        return Err(kind.into());
    }
    #[cfg(any(windows, target_os = "macos"))]
    let name = walk::native_handle_path(_file);
    #[cfg(not(any(windows, target_os = "macos")))]
    let name = Ok(_walked);
    name
}

enum Entry {
    Directory(File),
    File(File),
    Link(PathBuf),
}

/// Opens a fixed relative file by handle, declining any link in the component chain.
pub(crate) fn open_unlinked_file(dir: &Path, relative: &Path) -> io::Result<Option<File>> {
    // Windows may allow a named child without allowing directory enumeration.
    let directory = Access::Directory { list: false };
    let mut parent = platform::open_root(dir, directory)?;
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            // fail-closed: only direct child names can be opened against the retained handle.
            return Ok(None);
        };
        let leaf = components.peek().is_none();
        let access = if leaf { Access::Git } else { directory };
        match platform::open_component(&parent, name, leaf, access, false, leaf, false)? {
            Entry::Directory(next) => parent = next,
            Entry::File(file) => return Ok(Some(file)),
            Entry::Link(_) => return Ok(None),
        }
    }
    Ok(None)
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
    Feature,
    Directory { list: bool },
}

impl Access {
    /// Keeps alternate root spelling admission consistent for Ruby directory and source lookups.
    #[cfg(windows)]
    fn uses_metadata_root_proof(self) -> bool {
        matches!(
            self,
            Self::Source(_) | Self::Feature | Self::Directory { list: false }
        )
    }

    /// Keeps Git's hop allowance separate from the native Ruby lookup limit.
    fn link_limit(self) -> usize {
        if self == Self::Git {
            MAX_LINKS
        } else {
            SOURCE_LINKS
        }
    }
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
    fn relative(self, path: &Path, access: Access) -> Result<RootMatch<'a>> {
        self.relative_with_alias_budget(path, access, None)
    }

    /// Reuses the root order while limiting Unix alias proof to the remaining walk allowance.
    fn relative_with_alias_budget(
        self,
        path: &Path,
        access: Access,
        rebase_budget: Option<usize>,
    ) -> Result<RootMatch<'a>> {
        // One platform normalization serves every root check and the native spelling fallback.
        let normalized = crate::config::normalize_platform_path(path.to_owned());
        if let Some(found) = self.library_relative(&normalized, access, rebase_budget)? {
            return Ok(found);
        }
        if let Some(found) =
            relative_to_root(self.project, self.alias, &normalized, access, rebase_budget)?
        {
            return Ok(found);
        }
        #[cfg(not(target_os = "linux"))]
        if access != Access::Git {
            return self.native_spelling_relative(&normalized, access, rebase_budget);
        }
        Err(OutsideRoots.into())
    }

    /// Looks for a spelling variant only among the already authorized roots.
    #[cfg(not(target_os = "linux"))]
    fn native_spelling_relative(
        self,
        normalized: &Path,
        access: Access,
        rebase_budget: Option<usize>,
    ) -> Result<RootMatch<'a>> {
        let roots =
            std::iter::once(self.project).chain(self.libraries.iter().map(PathBuf::as_path));
        select_spelling_root(roots, cfg!(target_os = "macos"), |root, normalize| {
            verified_case_suffix(root, normalized, normalize, access, rebase_budget)
        })?
        .ok_or_else(|| OutsideRoots.into())
    }

    /// Prefers a configured load root and its verified alias before the project prefix.
    fn library_relative(
        self,
        normalized: &Path,
        access: Access,
        rebase_budget: Option<usize>,
    ) -> Result<Option<RootMatch<'a>>> {
        for (index, root) in self.libraries.iter().enumerate() {
            let alias = self.library_aliases.get(index).and_then(Option::as_deref);
            if let Some(found) = relative_to_root(root, alias, normalized, access, rebase_budget)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// Resolves a regular source file, preserving refusal separately from an unreadable candidate.
    pub(crate) fn readable_file(self, path: &Path) -> Result<Option<PathBuf>> {
        let entry = available(self.walk(path, Access::Source(self.share_mode)))?;
        Ok(entry.map(|(_, resolved)| resolved))
    }

    /// Return the opened file and its verified suffix, preserving alternate native root spellings.
    pub(crate) fn module_file(self, path: &Path) -> Result<Option<(File, PathBuf)>> {
        let access = Access::Source(self.share_mode);
        let entry = checked_candidate(self.walk(path, access))?;
        entry
            .map(|(file, resolved)| {
                self.relative(&resolved, access)
                    .map(|(_, suffix, _)| (file, suffix))
            })
            .transpose()
    }

    /// Feature selection needs a verified file type even when content reads are denied.
    pub(crate) fn feature_file(
        self,
        path: &Path,
        warn: impl FnOnce(io::Error),
    ) -> Result<Option<PathBuf>> {
        let result = self.walk(path, Access::Feature);
        #[cfg(unix)]
        if result
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<io::Error>())
            .and_then(io::Error::get_ref)
            .is_some_and(|cause| cause.is::<platform::UnreadableFeature>())
        {
            return Ok(Some(path.to_owned()));
        }
        let Some((file, walked)) = checked_candidate(result)? else {
            return Ok(None); // fail-closed: no regular file was established.
        };
        match feature_spelling(&file, walked) {
            Ok(native) => {
                self.relative(&native, Access::Feature)?;
                Ok(Some(native))
            }
            Err(error) => {
                warn(error);
                Ok(Some(path.to_owned()))
            }
        }
    }

    /// Verifies a directory without treating an access failure as a missing candidate.
    pub(crate) fn checked_directory(self, path: &Path) -> Result<Option<PathBuf>> {
        let entry = checked_candidate(self.walk(path, Access::Directory { list: false }))?;
        entry
            .map(|entry| self.directory_spelling(entry))
            .transpose()
    }

    /// Keeps the resolver's original root prefix when a directory has another native spelling.
    pub(crate) fn module_directory_suffix(self, path: &Path) -> Result<Option<PathBuf>> {
        self.checked_directory(path)?
            .map(|directory| {
                self.relative(&directory, Access::Directory { list: false })
                    .map(|(_, suffix, _)| suffix)
            })
            .transpose()
    }

    /// Resolves a directory alias under the same root and hop limits as a source lookup.
    pub(crate) fn directory_target(self, path: &Path) -> Result<Option<PathBuf>> {
        self.directory_target_using(path, |entry| self.directory_spelling(entry))
    }

    /// Verifies the opened directory using the platform's native name when available.
    fn directory_spelling(self, entry: (File, PathBuf)) -> Result<PathBuf> {
        #[cfg(target_os = "macos")]
        let target = self.native_directory_target(&entry.0);
        #[cfg(windows)]
        let target = self.windows_directory_target(entry);
        #[cfg(not(any(windows, target_os = "macos")))]
        let target = Ok(entry.1);
        target
    }

    /// Classifies misses while opening the directory and propagates any later verification failure.
    fn directory_target_using(
        self,
        path: &Path,
        verify: impl FnOnce((File, PathBuf)) -> Result<PathBuf>,
    ) -> Result<Option<PathBuf>> {
        let entry = available(self.walk(path, Access::Directory { list: false }))?;
        entry.map(verify).transpose()
    }

    /// Checks that the reported native spelling still names the opened directory in scope.
    #[cfg(target_os = "macos")]
    fn native_directory_target(self, directory: &File) -> Result<PathBuf> {
        let target = walk::native_handle_path(directory)?;
        self.relative(&target, Access::Directory { list: false })?;
        if !crate::contained_read::same_file_as(directory, &target)? {
            return Err(OutsideRoots.into());
        }
        Ok(target)
    }

    /// Opens the parent for a Windows filename query without following an unapproved link.
    #[cfg(windows)]
    pub(crate) fn source_directory(self, path: &Path) -> Result<Option<File>> {
        let entry = available(self.walk(path, Access::Directory { list: true }))?;
        Ok(entry.map(|(handle, _)| handle))
    }
}

type RootMatch<'a> = (&'a Path, PathBuf, usize);

/// Exhausts the existing root order before considering any new spelling.
#[cfg(any(not(target_os = "linux"), test))]
fn select_spelling_root<'a>(
    roots: impl IntoIterator<Item = &'a Path> + Clone,
    allow_normalization: bool,
    mut verify: impl FnMut(&'a Path, bool) -> Result<Option<(PathBuf, usize)>>,
) -> Result<Option<RootMatch<'a>>> {
    for normalize in [false, true] {
        if normalize && !allow_normalization {
            break;
        }
        for root in roots.clone() {
            if let Some((relative, hops)) = verify(root, normalize)? {
                return Ok(Some((root, relative, hops)));
            }
        }
    }
    Ok(None)
}

/// Accepts a native spelling variant of the selected directory.
#[cfg(any(not(target_os = "linux"), all(test, unix)))]
fn verified_case_suffix(
    root: &Path,
    spelling: &Path,
    normalize: bool,
    access: Access,
    rebase_budget: Option<usize>,
) -> Result<Option<(PathBuf, usize)>> {
    let Some((prefix, tail, normalized)) = spelling_candidate(root, spelling, normalize, access)
    else {
        return Ok(None);
    };
    if normalized != normalize {
        return Ok(None);
    }
    Ok(
        verified_spelling_hops(root, &prefix, normalized, access, rebase_budget)?
            .map(|hops| (tail, hops)),
    )
}

/// Keeps the initial spelling policy and bounds the native Unix proof during rebases.
#[cfg(any(not(target_os = "linux"), all(test, unix)))]
fn verified_spelling_hops(
    root: &Path,
    prefix: &Path,
    normalized: bool,
    access: Access,
    rebase_budget: Option<usize>,
) -> Result<Option<usize>> {
    #[cfg(unix)]
    if !normalized {
        if let Some(allowance) = rebase_budget {
            return bounded_case_hops(root, prefix, allowance);
        }
    }
    let _ = rebase_budget;
    Ok(verified_root_spelling(root, prefix, normalized, access)?.then_some(0))
}

/// Makes a distinct case spelling prove the endpoint reached within the remaining budget.
#[cfg(all(unix, any(not(target_os = "linux"), test)))]
fn bounded_case_hops(root: &Path, prefix: &Path, allowance: usize) -> Result<Option<usize>> {
    if prefix == root {
        return Ok(None);
    }
    match platform::bounded_same_directory(root, prefix, allowance) {
        Err(error) if error.is::<LinkLimitExceeded>() => Err(error),
        Ok(found) => Ok(found),
        Err(_) => Ok(None), // An inaccessible candidate cannot establish this native spelling.
    }
}

/// Splits a spelling candidate without dropping the original request used for final markers.
#[cfg(any(not(target_os = "linux"), all(test, unix)))]
fn spelling_candidate(
    root: &Path,
    spelling: &Path,
    allow_normalization: bool,
    access: Access,
) -> Option<(PathBuf, PathBuf, bool)> {
    let mut components = spelling.components();
    let mut prefix = PathBuf::new();
    let mut normalized = false;
    for original in root.components() {
        let right = components.next()?.as_os_str();
        normalized |=
            spelling_needs_normalization(original.as_os_str(), right, allow_normalization, access)?;
        prefix.push(right);
    }
    let mut tail = components.as_path().to_owned();
    if normalized && walk::directory_required(spelling) {
        tail.push(".");
    }
    Some((prefix, tail, normalized))
}

/// Confirms a distinct spelling against the selected native directory.
#[cfg(any(not(target_os = "linux"), all(test, unix)))]
fn verified_root_spelling(
    root: &Path,
    prefix: &Path,
    normalized: bool,
    _access: Access,
) -> Result<bool> {
    if prefix == root {
        return Ok(false);
    }
    if !normalized {
        #[cfg(windows)]
        if _access.uses_metadata_root_proof() {
            // A failed root proof leaves the candidate unknown even if the root itself is absent.
            return platform::same_directory_without_listing(root, prefix)
                .map_err(|error| io::Error::other(error).into());
        }
        return Ok(crate::contained_read::same_directory(root, prefix).unwrap_or(false));
    }
    #[cfg(unix)]
    {
        normalized_prefix_available(platform::same_directory_without_links(root, prefix))
    }
    #[cfg(not(unix))]
    {
        Ok(false)
    }
}

/// Rejects a symlink candidate and retains the source reader's other I/O distinctions.
#[cfg(all(unix, any(not(target_os = "linux"), test)))]
fn normalized_prefix_available(result: io::Result<bool>) -> Result<bool> {
    match result {
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => Ok(false),
        result => Ok(available(result.map(Some).map_err(Into::into))?.unwrap_or(false)),
    }
}

/// Classifies a spelling match or rejects the component when neither comparison matches.
#[cfg(any(not(target_os = "linux"), all(test, unix)))]
fn spelling_needs_normalization(
    left: &OsStr,
    right: &OsStr,
    allow: bool,
    _access: Access,
) -> Option<bool> {
    if same_component_spelling(left, right, false) {
        return Some(false);
    }
    #[cfg(windows)]
    if _access.uses_metadata_root_proof() && platform::same_non_unicode_spelling(left, right) {
        return Some(false);
    }
    (allow && same_component_spelling(left, right, true)).then_some(true)
}

/// Compares candidate spellings before the caller verifies native directory identity.
#[cfg(any(not(target_os = "linux"), test))]
fn same_component_spelling(left: &OsStr, right: &OsStr, normalize: bool) -> bool {
    use unicode_normalization::UnicodeNormalization;

    left == right
        || left
            .as_encoded_bytes()
            .eq_ignore_ascii_case(right.as_encoded_bytes())
        || left
            .to_str()
            .zip(right.to_str())
            .is_some_and(|(left, right)| {
                if normalize {
                    left.nfd()
                        .flat_map(char::to_uppercase)
                        .nfd()
                        .eq(right.nfd().flat_map(char::to_uppercase).nfd())
                } else {
                    left.chars()
                        .flat_map(char::to_uppercase)
                        .eq(right.chars().flat_map(char::to_uppercase))
                }
            })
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

#[cfg(test)]
mod tests;
