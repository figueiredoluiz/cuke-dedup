//! Resolves selected roots and links using a stack of verified directory handles.

use super::{platform, prepend_components, Access, Entry, InputRoots, OutsideRoots, NOT_REGULAR};
use anyhow::{bail, Result};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
#[cfg(windows)]
use std::path::Component;
use std::path::{Path, PathBuf};

impl InputRoots<'_> {
    /// Opens one selected input through directory handles and returns its resolved spelling.
    pub(super) fn walk(self, source: &Path, access: Access) -> Result<Option<(File, PathBuf)>> {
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

        Walk::new(self, source, access, verbatim)?.run()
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
    fn run(mut self) -> Result<Option<(File, PathBuf)>> {
        while let Some((name, entry)) = self.next_entry()? {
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

    /// Advances past directory markers, keeping an absent component distinct from an empty queue.
    fn next_entry(&mut self) -> Result<Option<(OsString, Option<Entry>)>> {
        while let Some(name) = self.remaining.pop_front() {
            if !self.advance_directory_marker(&name)? {
                let entry = self.open_component(&name)?;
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
        let (root, tail, hops) = self.roots.relative(&spelling, self.access)?;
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
        if matches!(self.access, Access::Source(_)) {
            #[cfg(target_os = "macos")]
            let target = native_handle_path(&file).map_err(|_| OutsideRoots)?;
            #[cfg(windows)]
            let target = crate::config::normalize_platform_path(
                winx::file::get_file_path(&file).map_err(|_| OutsideRoots)?,
            );
            self.roots.relative(&target, self.access)?;
            return Ok((file, target));
        }
        self.resolved.push(name);
        Ok((file, self.resolved))
    }

    /// Returns a directory handle and its checked spelling for directory callers.
    fn finish_directory(mut self) -> Result<Option<(File, PathBuf)>> {
        if matches!(self.access, Access::Directory { .. }) {
            #[cfg(target_os = "macos")]
            return self
                .parents
                .pop()
                .map(|directory| self.finish_native_directory(directory))
                .transpose();
            #[cfg(not(target_os = "macos"))]
            return Ok(self.parents.pop().map(|handle| (handle, self.resolved)));
        }
        if self.access == Access::Git {
            bail!(NOT_REGULAR);
        }
        Ok(None)
    }

    /// Checks that the reported native spelling still names the opened directory in scope.
    #[cfg(target_os = "macos")]
    fn finish_native_directory(&self, directory: File) -> Result<(File, PathBuf)> {
        let target = native_handle_path(&directory)?;
        self.roots.relative(&target, self.access)?;
        if !crate::contained_read::same_file_as(&directory, &target)? {
            return Err(OutsideRoots.into());
        }
        Ok((directory, target))
    }

    /// Expands a link while preserving the existing Git and native source hop-limit outcomes.
    fn follow_link(&mut self, target: &Path) -> Result<bool> {
        self.links += 1;
        if target.is_absolute() {
            self.rebase_absolute_link(target)?;
        } else {
            prepend_components(target, &mut self.remaining)?;
        }
        if self.links <= self.access.link_limit() {
            return Ok(true);
        }
        if self.access == Access::Git {
            bail!("too many links in the configured Git input path");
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
        let (root, relative, hops) = self.roots.relative(&spelling, self.access)?;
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
}

/// Reads the native path from an opened macOS handle without re-resolving the request.
#[cfg(target_os = "macos")]
fn native_handle_path(handle: &File) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let name = rustix::fs::getpath(handle)?;
    Ok(PathBuf::from(OsString::from_vec(name.into_bytes())))
}

/// Recognizes a final directory marker before path rebasing can erase it.
pub(super) fn directory_required(target: &Path) -> bool {
    let raw = target.as_os_str().as_encoded_bytes();
    raw.ends_with(b"/")
        || raw.ends_with(b"/.")
        || (cfg!(windows) && (raw.ends_with(b"\\") || raw.ends_with(b"\\.")))
}
