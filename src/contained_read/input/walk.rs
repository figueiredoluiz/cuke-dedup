//! Resolves selected roots and links using a stack of verified directory handles.

#[cfg(target_os = "linux")]
use super::available;
use super::{
    platform, prepend_components, Access, Entry, InputRoots, LinkLimitExceeded, OutsideRoots,
    RootMatch, NOT_REGULAR,
};
use anyhow::{bail, Result};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
#[cfg(windows)]
use std::path::Component;
use std::path::{Path, PathBuf};

impl InputRoots<'_> {
    /// Opens a Linux feature through the checkout and observes entries opened by that walk.
    #[cfg(target_os = "linux")]
    pub(crate) fn feature_input(
        self,
        path: &Path,
        observe: impl FnMut(&Path, &OsStr, bool) -> Result<()>,
    ) -> Result<Option<File>> {
        let entry = available(self.walk_observing(path, Access::Git, observe))?;
        Ok(entry.map(|(file, _)| file))
    }

    /// Opens one selected input through directory handles and returns its resolved spelling.
    pub(super) fn walk(self, source: &Path, access: Access) -> Result<Option<(File, PathBuf)>> {
        self.walk_observing(source, access, |_, _, _| Ok(()))
    }

    /// Reports each opened entry to a caller that needs the actual link chain.
    pub(super) fn walk_observing(
        self,
        source: &Path,
        access: Access,
        mut observe: impl FnMut(&Path, &OsStr, bool) -> Result<()>,
    ) -> Result<Option<(File, PathBuf)>> {
        if !supported_request(source, access) {
            return Ok(None);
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

        classify_rebase_budget(
            Walk::new(self, source, access, verbatim)?.run(&mut observe),
            access,
        )
    }
}

/// Keeps callback failures distinct from link allowances spent by the walker.
#[derive(Debug)]
struct ObserverFailure(anyhow::Error);

impl std::fmt::Display for ObserverFailure {
    /// Retains the callback's diagnostic until its original error is returned.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::error::Error for ObserverFailure {}

/// A marked callback failure keeps its diagnostic if it is formatted before classification.
#[cfg(test)]
#[test]
fn observer_failure_display_preserves_context() {
    let error = anyhow::anyhow!("inner failure").context("observer stopped");
    assert_eq!(ObserverFailure(error).to_string(), "observer stopped");
}

/// A spent Unix rebase allowance has Ruby's known unavailable-candidate outcome.
fn classify_rebase_budget(
    result: Result<Option<(File, PathBuf)>>,
    access: Access,
) -> Result<Option<(File, PathBuf)>> {
    match result {
        Err(error) => match error.downcast::<ObserverFailure>() {
            Ok(ObserverFailure(error)) => Err(error),
            Err(error) if access != Access::Git && error.is::<LinkLimitExceeded>() => Ok(None),
            Err(error) => Err(error),
        },
        result => result,
    }
}

/// Keeps source-specific native address limits before the first component is inspected.
fn supported_request(source: &Path, access: Access) -> bool {
    if access == Access::Git {
        return true;
    }
    let bytes = source.as_os_str().as_encoded_bytes();
    #[cfg(unix)]
    if bytes.len() >= libc::PATH_MAX as usize {
        return false;
    }
    !bytes.contains(&0)
}

struct Walk<'a> {
    roots: InputRoots<'a>,
    access: Access,
    verbatim: bool,
    root: &'a Path,
    links: usize,
    remaining: VecDeque<OsString>,
    parents: Vec<File>,
    resolved: PathBuf,
}

impl<'a> Walk<'a> {
    /// Opens the selected root and initializes the queue relative to that handle.
    fn new(roots: InputRoots<'a>, source: &Path, access: Access, verbatim: bool) -> Result<Self> {
        let (root, relative, links) = roots.relative(source, access)?;
        let mut remaining = VecDeque::new();
        prepend_components(&relative, &mut remaining)?;
        Ok(Self {
            roots,
            access,
            verbatim,
            root,
            links,
            remaining,
            parents: vec![platform::open_root(root, access)?],
            resolved: root.to_owned(),
        })
    }

    /// Advances until a verified terminal handle, a refusal or a known miss.
    fn run(
        mut self,
        observe: &mut impl FnMut(&Path, &OsStr, bool) -> Result<()>,
    ) -> Result<Option<(File, PathBuf)>> {
        while let Some((name, entry)) = self.next_entry(observe)? {
            match entry {
                Some(Entry::Directory(directory)) => {
                    self.parents.push(directory);
                    self.resolved.push(name);
                }
                Some(Entry::File(file)) => return self.finish_file(file, name).map(Some),
                Some(Entry::Link(target)) if self.follow_link(&target)? => (),
                Some(Entry::Link(_)) | None => return Ok(None),
            }
        }
        self.finish_directory()
    }

    /// Invokes the observer only for entries the platform opener actually inspected.
    fn observe_entry(
        &self,
        name: &OsStr,
        entry: Option<&Entry>,
        observe: &mut impl FnMut(&Path, &OsStr, bool) -> Result<()>,
    ) -> Result<()> {
        if let Some(entry) = entry {
            observe(&self.resolved, name, matches!(entry, Entry::Directory(_)))
                .map_err(ObserverFailure)?;
        }
        Ok(())
    }

    /// Advances past directory markers, keeping an absent component distinct from an empty queue.
    fn next_entry(
        &mut self,
        observe: &mut impl FnMut(&Path, &OsStr, bool) -> Result<()>,
    ) -> Result<Option<(OsString, Option<Entry>)>> {
        while let Some(name) = self.remaining.pop_front() {
            if !self.advance_directory_marker(&name)? {
                let entry = self.open_component(&name)?;
                self.observe_entry(&name, entry.as_ref(), observe)?;
                return Ok(Some((name, entry)));
            }
        }
        Ok(None)
    }

    /// Handles dot markers and parent movement without opening an unverified parent.
    fn advance_directory_marker(&mut self, name: &OsStr) -> Result<bool> {
        if name == "." {
            return Ok(true);
        }
        if name != ".." {
            return Ok(false);
        }
        if self.parents.len() == 1 {
            self.rebase_parent()?;
        } else {
            self.parents.pop();
            self.resolved.pop();
        }
        Ok(true)
    }

    /// Switches directly to another authorized root when a source target crosses between roots.
    fn rebase_parent(&mut self) -> Result<()> {
        if self.access == Access::Git {
            return Err(OutsideRoots.into());
        }
        let mut ancestor = self.root.parent().unwrap_or(self.root);
        // Only parent components climb here. A final directory marker follows any surviving dots.
        while self
            .remaining
            .front()
            .is_some_and(|part| part.as_encoded_bytes() == b"..")
        {
            self.remaining.pop_front();
            ancestor = ancestor.parent().unwrap_or(ancestor);
        }
        let mut spelling = ancestor.to_owned();
        for part in self.remaining.drain(..) {
            spelling.push(part);
        }
        let (root, tail, hops) = self.rebase_root(&spelling)?;
        self.links += hops;
        self.parents = vec![platform::open_root(root, self.access)?];
        self.root = root;
        self.resolved = root.to_owned();
        prepend_components(&tail, &mut self.remaining)
    }

    /// Observes the next native entry relative to the retained parent.
    fn open_component(&self, name: &OsStr) -> Result<Option<Entry>> {
        let parent = self.parents.last().expect("the selected root stays open");
        let final_component = self.remaining.is_empty();
        let leaf = final_component && !matches!(self.access, Access::Directory { .. });
        match platform::open_component(
            parent,
            name,
            leaf,
            self.access,
            self.verbatim && self.access != Access::Git,
            final_component,
            self.links > 0,
        ) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            result => Ok(Some(result?)),
        }
    }

    /// Preserves native source names on platforms where spelling can differ from the request.
    fn finish_file(mut self, file: File, name: OsString) -> Result<(File, PathBuf)> {
        #[cfg(any(windows, target_os = "macos"))]
        if matches!(self.access, Access::Source(_) | Access::Feature) {
            let target = native_handle_path(&file).map_err(|_| OutsideRoots)?;
            self.roots.relative(&target, self.access)?;
            return Ok((file, target));
        }
        self.resolved.push(name);
        Ok((file, self.resolved))
    }

    /// Returns a directory handle only for callers that asked for a directory.
    fn finish_directory(mut self) -> Result<Option<(File, PathBuf)>> {
        if matches!(self.access, Access::Directory { .. }) {
            return Ok(self.parents.pop().map(|handle| (handle, self.resolved)));
        }
        if self.access == Access::Git {
            bail!(NOT_REGULAR);
        }
        Ok(None)
    }

    /// Rejects a redirect beyond the hop limit before interpreting its target.
    fn follow_link(&mut self, target: &Path) -> Result<bool> {
        self.links += 1;
        if !self.link_within_limit()? {
            return Ok(false);
        }
        if target.is_absolute() {
            self.rebase_absolute_link(target)?;
            // An absolute target can add hops while selecting a root alias.
            return self.link_within_limit();
        }
        prepend_components(target, &mut self.remaining)?;
        Ok(true)
    }

    /// Classifies exhausted walks according to the requesting reader.
    fn link_within_limit(&self) -> Result<bool> {
        if self.links <= self.access.link_limit() {
            return Ok(true);
        }
        if self.access == Access::Git {
            return Err(LinkLimitExceeded.into());
        }
        // Ruby's own source probe fails with ELOOP, so later candidates stay eligible.
        Ok(false)
    }

    /// Rebases an absolute link and keeps any directory requirement before surviving components.
    fn rebase_absolute_link(&mut self, target: &Path) -> Result<()> {
        let rest: Vec<_> = self.remaining.drain(..).collect();
        let mut spelling = target.to_owned();
        for part in &rest {
            spelling.push(part);
        }
        let (root, relative, hops) = self.rebase_root(&spelling)?;
        self.links += hops;
        if root == self.root {
            self.parents.truncate(1);
        } else {
            self.parents = vec![platform::open_root(root, self.access)?];
            self.root = root;
        }
        self.resolved = root.to_owned();
        prepend_components(&relative, &mut self.remaining)?;
        if directory_required(target) {
            let boundary = self.remaining.len().saturating_sub(rest.len());
            self.remaining.insert(boundary, OsString::from("."));
        }
        Ok(())
    }

    /// Carries the remaining Unix hop allowance into either root rebase.
    fn rebase_root(&self, spelling: &Path) -> Result<RootMatch<'a>> {
        #[cfg(unix)]
        let allowance = Some(self.access.link_limit() - self.links);
        #[cfg(windows)]
        let allowance = None;
        self.roots
            .relative_with_alias_budget(spelling, self.access, allowance)
    }
}

/// Reads the native path from an opened macOS handle without re-resolving the request.
#[cfg(target_os = "macos")]
pub(super) fn native_handle_path(handle: &File) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let name = rustix::fs::getpath(handle)?;
    Ok(PathBuf::from(OsString::from_vec(name.into_bytes())))
}

/// Reads the normalized Windows path from an opened handle.
#[cfg(windows)]
pub(super) fn native_handle_path(handle: &File) -> io::Result<PathBuf> {
    winx::file::get_file_path(handle).map(crate::config::normalize_platform_path)
}

/// Recognizes a final directory marker before path rebasing can erase it.
pub(super) fn directory_required(target: &Path) -> bool {
    let raw = target.as_os_str().as_encoded_bytes();
    raw.ends_with(b"/")
        || raw.ends_with(b"/.")
        || (cfg!(windows) && (raw.ends_with(b"\\") || raw.ends_with(b"\\.")))
}
