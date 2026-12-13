//! Git's stage-zero links can appear as ordinary files with core.symlinks=false.
use super::{path_from_git_bytes, read_git_process, read_worktree_configuration, ChangedGit};
use crate::contained_read::{Contained, LINK_REMEDY};
use crate::resource_limits::{WorkBudget, MAX_CHANGED_PATH_BYTES, MAX_DISCOVERY_WALK_ENTRIES};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

#[cfg(all(test, unix))]
mod tests;

/// Index metadata is shared by the walk, conventional selection and dependency discovery.
#[derive(Debug)]
pub(crate) struct IndexLinks {
    root: PathBuf,
    paths: BTreeMap<PathBuf, Option<String>>,
    folded: BTreeMap<PathBuf, Vec<PathBuf>>,
    query: Mutex<BlobQuery>,
}

impl IndexLinks {
    /// Uses only the checked, private snapshot, including its bounded shared index.
    pub(crate) fn new(git: &ChangedGit) -> Result<Self> {
        Self::with_limits(git, MAX_CHANGED_PATH_BYTES, MAX_CHANGED_PATH_BYTES)
    }

    /// Separates the metadata budget from the shared allowance for matching content.
    pub(super) fn with_limits(
        git: &ChangedGit,
        mut remaining: usize,
        blob_bytes: usize,
    ) -> Result<Self> {
        // The index covers the checkout, including explicitly authorized sibling Ruby roots.
        let root = &git.repository;
        let command = || git.worktree_command(root);
        let symlinks = read_worktree_configuration(
            command().args(["config", "--type=bool", "--get", "core.symlinks"]),
            "failed to read Git symlink settings",
        )?;
        let mut paths = BTreeMap::new();
        let mut folded = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
        if symlinks.as_deref() == Some(b"false\n") {
            visit_index(command, |header, raw| {
                if let Some(oid) = header
                    .strip_prefix(b"120000 ")
                    .and_then(|h| h.strip_suffix(b" 0"))
                {
                    ensure!(
                        matches!(oid.len(), 40 | 64) && oid.iter().all(u8::is_ascii_hexdigit),
                        "invalid Git index link ID"
                    );
                    remaining = remaining
                        .checked_sub(header.len() + raw.len() + 2)
                        .context("Git index links exceed their byte limit")?;
                    let path = path_from_git_bytes(raw)?;
                    ensure!(
                        !path.as_os_str().is_empty()
                            && path.components().all(|c| matches!(c, Component::Normal(_))),
                        "invalid relative Git index link"
                    );
                    let oid = std::str::from_utf8(oid)?.to_owned();
                    folded.entry(fold(&path)).or_default().push(path.clone());
                    paths.insert(path, Some(oid));
                }
                Ok(())
            })?;
            if !folded.is_empty() {
                // An exact record for a regular file or conflict takes precedence over an alias.
                visit_index(command, |_, raw| {
                    let path = path_from_git_bytes(raw)?;
                    if !paths.contains_key(&path) && folded.contains_key(&fold(&path)) {
                        remaining = remaining
                            .checked_sub(raw.len() + 1)
                            .context("Git index aliases exceed their byte limit")?;
                        paths.insert(path, None);
                    }
                    Ok(())
                })?;
            }
        }
        Ok(Self {
            root: root.clone(),
            paths,
            folded,
            query: Mutex::new(BlobQuery {
                sizes: Batch::new(command(), "--batch-check"),
                blobs: Batch::new(command(), "--batch"),
                remaining: blob_bytes,
                probes: WorkBudget::new(MAX_DISCOVERY_WALK_ENTRIES),
            }),
        })
    }

    /// Compare only the checkout prefix. A verbatim-only suffix must survive unchanged.
    pub(super) fn relative<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        if let Ok(relative) = path.strip_prefix(&self.root) {
            return Some(relative);
        }
        #[cfg(windows)]
        {
            let mut parts = path.components();
            let prefix = parts
                .by_ref()
                .take(self.root.components().count())
                .collect();
            if crate::config::normalize_platform_path(prefix) == self.root {
                return Some(parts.as_path());
            }
        }
        None
    }

    /// Checks provisional ownership without requesting a blob or reading live bytes.
    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.relative(path).is_some_and(|relative| {
            self.paths.get(relative).map_or_else(
                || !self.folded.is_empty() && self.folded.contains_key(&fold(relative)),
                Option::is_some,
            )
        })
    }

    /// Checks the directory entry only for a selected path with possible alternate spellings.
    pub(crate) fn matches(&self, path: &Path) -> Result<bool> {
        if self.folded.is_empty() {
            return Ok(false);
        }
        let Some(relative) = self.relative(path) else {
            return Ok(false);
        };
        let mut query = self.lock()?;
        let oid = match self.paths.get(relative) {
            Some(oid) => oid.as_ref(),
            None => {
                let mut matched = None;
                if let Some(candidates) = self.folded.get(&fold(relative)) {
                    for candidate in candidates {
                        if same_entry(&self.root, candidate, path, &mut query.probes)? {
                            ensure!(
                                matched.is_none(),
                                "ambiguous Git index link {}",
                                path.display()
                            );
                            matched = self.paths.get(candidate).and_then(Option::as_ref);
                        }
                    }
                }
                matched
            }
        };
        let Some(oid) = oid else {
            return Ok(false); // fail-closed: no stage-zero link for this directory entry.
        };
        query
            .matches(&self.root, path, oid)
            .with_context(|| format!("cannot verify Git index link {}", path.display()))
    }

    /// Serializes both batch streams and their shared allowances across source readers.
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, BlobQuery>> {
        self.query
            .lock()
            .map_err(|_| anyhow::anyhow!("Git blob query interrupted"))
    }

    /// Checks both processes after the last registration import.
    pub(crate) fn finish(&self) -> Result<()> {
        let mut query = self.lock()?;
        query.sizes.finish()?;
        query.blobs.finish()
    }
}

/// Bounds even compressed-index expansion and keeps sparse directories collapsed.
fn visit_index(
    command: impl Fn() -> Command,
    mut visit: impl FnMut(&[u8], &[u8]) -> Result<()>,
) -> Result<()> {
    let failure = "failed to list Git index links";
    let mut sparse = true;
    loop {
        let mut git = command();
        git.arg("ls-files");
        if sparse {
            git.arg("--sparse");
        }
        let mut empty = true;
        let ((), status, stderr) =
            read_git_process(git.args(["--stage", "-z"]), failure, |stdout| {
                // Two 64 MiB snapshot inputs can contribute to a split index.
                let mut reader = BufReader::new(stdout).take(128 * 1024 * 1024 + 1);
                let mut record = Vec::new();
                let mut remaining = MAX_DISCOVERY_WALK_ENTRIES;
                loop {
                    record.clear();
                    if reader
                        .by_ref()
                        .take(MAX_CHANGED_PATH_BYTES as u64 + 1)
                        .read_until(0, &mut record)?
                        == 0
                    {
                        return Ok(());
                    }
                    ensure!(
                        remaining > 0 && reader.limit() > 0 && record.pop() == Some(0),
                        "Git index listing exceeds its record or byte limit"
                    );
                    empty = false;
                    remaining -= 1;
                    let tab = record
                        .iter()
                        .position(|b| *b == b'\t')
                        .context("invalid Git index record")?;
                    visit(&record[..tab], &record[tab + 1..])?;
                }
            })?;
        // Older Git rejects --sparse with a usage error before listing any entries.
        if sparse && empty && status.code() == Some(129) {
            sparse = false;
            continue;
        }
        ensure!(
            status.success(),
            "{failure}: {}",
            String::from_utf8_lossy(&stderr).trim()
        );
        return Ok(());
    }
}

/// Narrows candidates only. Native file identity must still prove an alternate spelling.
fn fold(path: &Path) -> PathBuf {
    use unicode_normalization::UnicodeNormalization;
    path.iter()
        .map(|part| match part.to_str() {
            Some(name) => std::ffi::OsString::from(
                name.nfd().flat_map(char::to_uppercase).collect::<String>(),
            ),
            None => part.to_ascii_uppercase(),
        })
        .collect()
}

/// Rejects redirections and distinct case-sensitive siblings before comparing bytes.
pub(super) fn same_entry(
    root: &Path,
    relative: &Path,
    selected: &Path,
    probes: &mut WorkBudget,
) -> Result<bool> {
    let mut charge = || -> Result<()> {
        ensure!(
            probes.admit(1),
            "Git index alias lookup exceeds its work limit"
        );
        Ok(())
    };
    let mut path = root.to_owned();
    for part in relative {
        charge()?;
        #[cfg(windows)]
        ensure!(
            crate::config::plain_name(part) && crate::config::plain_chars(part),
            "cannot verify Git index alias for {}",
            selected.display()
        );
        path.push(part);
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::NotADirectory
                        | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                return Ok(false)
            }
            Err(error) => return Err(error.into()),
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Ok(false);
            }
        }
        if metadata.is_symlink() || !(metadata.is_dir() || metadata.is_file()) {
            return Ok(false);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(path.canonicalize()? == selected.canonicalize()?)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let original = path.symlink_metadata()?;
        let current = selected.symlink_metadata()?;
        if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
            return Ok(false);
        }
        if current.nlink() == 1 {
            return Ok(true);
        }
        // Two hard links can share an inode and differ only by case. Check actual entries.
        let parent = selected.parent().context("missing Git link parent")?;
        if !crate::contained_read::same_directory(
            parent,
            path.parent().context("missing index parent")?,
        )? {
            return Ok(false);
        }
        if path.file_name() != selected.file_name() {
            for entry in std::fs::read_dir(parent)? {
                charge()?;
                if Some(entry?.file_name().as_os_str()) == path.file_name() {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// Git's portable batch interfaces allow a size check before requesting content.
#[derive(Debug)]
struct BlobQuery {
    sizes: Batch,
    blobs: Batch,
    remaining: usize,
    probes: WorkBudget,
}

impl BlobQuery {
    /// Charges only comparisons whose live and staged lengths agree.
    fn matches(&mut self, root: &Path, path: &Path, oid: &str) -> Result<bool> {
        let metadata = path.symlink_metadata()?;
        ensure!(
            metadata.is_file(),
            "Git index candidate changed during discovery"
        );
        let (size, _) = self.sizes.request(oid)?;
        if metadata.len() != size {
            return Ok(false);
        }
        let length = usize::try_from(size)?;
        self.remaining = self
            .remaining
            .checked_sub(length)
            .context("Git link blobs exceed their byte limit")?;
        let live = Contained::new(root, LINK_REMEDY).read_bytes(path, "Git index link", size)?;
        let (actual, mut stdout) = self.blobs.request(oid)?;
        ensure!(actual == size, "Git index blob changed");
        let mut blob = vec![0; length + 1];
        stdout.read_exact(&mut blob)?;
        ensure!(
            blob.pop() == Some(b'\n') && stdout.buffer().is_empty(),
            "invalid Git blob framing"
        );
        Ok(live == blob)
    }
}

/// One lazy, ordered Git batch stream.
#[derive(Debug)]
struct Batch {
    command: Command,
    child: Option<Child>,
}

impl Batch {
    /// Configures the private Git view without starting an unused query.
    fn new(mut command: Command, mode: &str) -> Self {
        command
            .args(["cat-file", mode])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Self {
            command,
            child: None,
        }
    }

    /// Validates the requested object and leaves its optional contents for the caller.
    fn request(&mut self, oid: &str) -> Result<(u64, BufReader<&mut std::process::ChildStdout>)> {
        let child = match &mut self.child {
            Some(child) => child,
            slot @ None => slot.insert(self.command.spawn()?),
        };
        writeln!(
            child.stdin.as_mut().context("missing Git blob input")?,
            "{oid}"
        )?;
        let mut stdout = BufReader::new(child.stdout.as_mut().context("missing Git blob output")?);
        let mut header = String::new();
        stdout.by_ref().take(96).read_line(&mut header)?;
        let size = header
            .strip_suffix('\n')
            .and_then(|h| h.strip_prefix(oid))
            .and_then(|h| h.strip_prefix(" blob "))
            .context("missing or invalid Git index blob")?
            .parse()?;
        Ok((size, stdout))
    }

    /// Verifies successful process completion and exact output framing.
    fn finish(&mut self) -> Result<()> {
        if let Some(child) = &mut self.child {
            child.stdin.take();
            let mut stdout = child.stdout.take().context("missing Git blob stream")?;
            ensure!(stdout.read(&mut [0])? == 0, "unexpected Git blob data");
            ensure!(child.wait()?.success(), "Git blob query failed");
            self.child = None;
        }
        Ok(())
    }
}

impl Drop for Batch {
    /// Reaps the batch process on a rejected discovery or an interrupted query.
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
