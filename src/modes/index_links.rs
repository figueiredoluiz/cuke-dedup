//! Git's stage-zero links can appear as ordinary files with core.symlinks=false.
use super::{path_from_git_bytes, read_git_process, read_worktree_configuration, ChangedGit};
use crate::contained_read::{Contained, LINK_REMEDY};
use crate::resource_limits::{WorkBudget, MAX_CHANGED_PATH_BYTES, MAX_DISCOVERY_WALK_ENTRIES};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::fs::Metadata;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Mutex;

#[cfg(test)]
mod listing_tests;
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
        remaining: usize,
        blob_bytes: usize,
    ) -> Result<Self> {
        // The index covers the checkout, including explicitly authorized sibling Ruby roots.
        let root = &git.repository;
        let command = || git.worktree_command(root);
        let symlinks = read_worktree_configuration(
            command().args(["config", "--type=bool", "--get", "core.symlinks"]),
            "failed to read Git symlink settings",
        )?;
        let LinkNames { paths, folded } = if symlinks.as_deref() == Some(b"false\n") {
            collect_link_names(command, remaining)?
        } else {
            LinkNames::default()
        };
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
            Some(oid) => oid.as_deref(),
            None => self.alternate_oid(relative, path, &mut query.probes)?,
        };
        let Some(oid) = oid else {
            return Ok(false); // fail-closed: no stage-zero link for this directory entry.
        };
        query
            .matches(&self.root, path, oid)
            .with_context(|| format!("cannot verify Git index link {}", path.display()))
    }

    /// Resolves an alternate spelling only if exactly one indexed link matches the entry.
    fn alternate_oid(
        &self,
        relative: &Path,
        selected: &Path,
        probes: &mut WorkBudget,
    ) -> Result<Option<&str>> {
        let Some(candidates) = self.folded.get(&fold(relative)) else {
            return Ok(None);
        };
        let mut matched = None;
        for candidate in candidates {
            if same_entry(&self.root, candidate, selected, probes)? {
                ensure!(
                    matched.is_none(),
                    "ambiguous Git index link {}",
                    selected.display()
                );
                matched = self.paths.get(candidate).and_then(Option::as_deref);
            }
        }
        Ok(matched)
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

/// Holds indexed links and exact records that exclude alternate matches.
#[derive(Default)]
struct LinkNames {
    paths: BTreeMap<PathBuf, Option<String>>,
    folded: BTreeMap<PathBuf, Vec<PathBuf>>,
}

impl LinkNames {
    /// Records a validated stage-zero link under the retained metadata allowance.
    fn insert_link(&mut self, header: &[u8], raw: &[u8], remaining: &mut usize) -> Result<()> {
        if let Some(oid) = stage_zero_link_id(header)? {
            *remaining = remaining
                .checked_sub(header.len() + raw.len() + 2)
                .context("Git index links exceed their byte limit")?;
            let path = index_link_path(raw)?;
            self.folded
                .entry(fold(&path))
                .or_default()
                .push(path.clone());
            self.paths.insert(path, Some(oid.to_owned()));
        }
        Ok(())
    }

    /// Records an exact index spelling that takes precedence over an alternate link.
    fn insert_blocker(&mut self, raw: &[u8], remaining: &mut usize) -> Result<()> {
        let path = path_from_git_bytes(raw)?;
        if !self.paths.contains_key(&path) && self.folded.contains_key(&fold(&path)) {
            *remaining = remaining
                .checked_sub(raw.len() + 1)
                .context("Git index aliases exceed their byte limit")?;
            self.paths.insert(path, None);
        }
        Ok(())
    }
}

/// Collects stage-zero links first, then verifies their exact blockers.
fn collect_link_names(command: impl Fn() -> Command, mut remaining: usize) -> Result<LinkNames> {
    let mut names = LinkNames::default();
    visit_index(&command, |header, raw| {
        names.insert_link(header, raw, &mut remaining)
    })?;
    if !names.folded.is_empty() {
        visit_index(command, |_, raw| names.insert_blocker(raw, &mut remaining))?;
    }
    Ok(names)
}

/// Accepts only valid object IDs from stage-zero link records.
fn stage_zero_link_id(header: &[u8]) -> Result<Option<&str>> {
    let Some(oid) = header
        .strip_prefix(b"120000 ")
        .and_then(|h| h.strip_suffix(b" 0"))
    else {
        return Ok(None); // fail-closed: other records do not authorize a placeholder.
    };
    ensure!(
        matches!(oid.len(), 40 | 64) && oid.iter().all(u8::is_ascii_hexdigit),
        "invalid Git index link ID"
    );
    Ok(Some(std::str::from_utf8(oid)?))
}

/// Checks that a stage-zero link name is a nonempty checkout-relative path.
fn index_link_path(raw: &[u8]) -> Result<PathBuf> {
    let path = path_from_git_bytes(raw)?;
    ensure!(
        !path.as_os_str().is_empty()
            && path.components().all(|c| matches!(c, Component::Normal(_))),
        "invalid relative Git index link"
    );
    Ok(path)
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
        let (empty, status, stderr) =
            read_git_process(git.args(["--stage", "-z"]), failure, |stdout| {
                visit_index_records(
                    BufReader::new(stdout),
                    IndexListingLimits {
                        records: MAX_DISCOVERY_WALK_ENTRIES,
                        // Two 64 MiB snapshot inputs can contribute to a split index.
                        listing_bytes: 128 * 1024 * 1024,
                        record_bytes: MAX_CHANGED_PATH_BYTES as u64 + 1,
                    },
                    &mut visit,
                )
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

struct IndexListingLimits {
    records: usize,
    listing_bytes: u64,
    record_bytes: u64,
}

/// Streams bounded records and reports whether Git emitted an empty listing.
fn visit_index_records(
    reader: impl BufRead,
    limits: IndexListingLimits,
    visit: &mut impl FnMut(&[u8], &[u8]) -> Result<()>,
) -> Result<bool> {
    let mut reader = reader.take(limits.listing_bytes + 1);
    let mut record = Vec::new();
    let mut remaining = limits.records;
    loop {
        record.clear();
        // At the count limit, one byte distinguishes an overflow from EOF.
        let read_limit = if remaining == 0 {
            1
        } else {
            limits.record_bytes
        };
        if reader
            .by_ref()
            .take(read_limit)
            .read_until(0, &mut record)?
            == 0
        {
            return Ok(remaining == limits.records);
        }
        ensure!(
            remaining > 0 && reader.limit() > 0 && record.pop() == Some(0),
            "Git index listing exceeds its record or byte limit"
        );
        remaining -= 1;
        let tab = record
            .iter()
            .position(|b| *b == b'\t')
            .context("invalid Git index record")?;
        visit(&record[..tab], &record[tab + 1..])?;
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
    let mut path = root.to_owned();
    for part in relative {
        charge_alias_probe(probes)?;
        #[cfg(windows)]
        ensure!(
            crate::config::plain_name(part) && crate::config::plain_chars(part),
            "cannot verify Git index alias for {}",
            selected.display()
        );
        path.push(part);
        let Some(metadata) = candidate_metadata(&path)? else {
            return Ok(false);
        };
        if !is_plain_entry(&metadata) {
            return Ok(false);
        }
    }
    same_native_entry(&path, selected, probes)
}

/// Charges each directory lookup before accessing the filesystem.
fn charge_alias_probe(probes: &mut WorkBudget) -> Result<()> {
    ensure!(
        probes.admit(1),
        "Git index alias lookup exceeds its work limit"
    );
    Ok(())
}

/// Treats unavailable alternate spellings as misses and propagates operational failures.
fn candidate_metadata(path: &Path) -> io::Result<Option<Metadata>> {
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
fn same_native_entry(path: &Path, selected: &Path, _: &mut WorkBudget) -> Result<bool> {
    Ok(path.canonicalize()? == selected.canonicalize()?)
}

/// Confirms matching device and inode before checking the directory entry of multi-link files.
#[cfg(target_os = "linux")]
fn same_native_entry(path: &Path, selected: &Path, probes: &mut WorkBudget) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let original = path.symlink_metadata()?;
    let current = selected.symlink_metadata()?;
    if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
        return Ok(false);
    }
    if current.nlink() == 1 {
        return Ok(true);
    }
    same_hard_link_entry(path, selected, probes)
}

/// Distinguishes the selected entry from another hard link to the same inode.
#[cfg(target_os = "linux")]
fn same_hard_link_entry(path: &Path, selected: &Path, probes: &mut WorkBudget) -> Result<bool> {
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
    Ok(!contains_indexed_entry(parent, path, probes)?)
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
        Ok(live == self.read_blob(oid, size, length)?)
    }

    /// Reads the exact staged bytes and validates the batch response framing.
    fn read_blob(&mut self, oid: &str, size: u64, length: usize) -> Result<Vec<u8>> {
        let (actual, mut stdout) = self.blobs.request(oid)?;
        ensure!(actual == size, "Git index blob changed");
        let mut blob = vec![0; length + 1];
        stdout.read_exact(&mut blob)?;
        ensure!(
            blob.pop() == Some(b'\n') && stdout.buffer().is_empty(),
            "invalid Git blob framing"
        );
        Ok(blob)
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
    fn request(&mut self, oid: &str) -> Result<(u64, BufReader<&mut ChildStdout>)> {
        let child = match &mut self.child {
            Some(child) => child,
            slot @ None => slot.insert(self.command.spawn()?),
        };
        writeln!(
            child.stdin.as_mut().context("missing Git blob input")?,
            "{oid}"
        )?;
        let mut stdout = BufReader::new(child.stdout.as_mut().context("missing Git blob output")?);
        let size = read_blob_size(&mut stdout, oid)?;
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

/// Parses the bounded object header for the requested blob.
fn read_blob_size(reader: impl BufRead, oid: &str) -> Result<u64> {
    let mut header = String::new();
    reader.take(96).read_line(&mut header)?;
    Ok(header
        .strip_suffix('\n')
        .and_then(|h| h.strip_prefix(oid))
        .and_then(|h| h.strip_prefix(" blob "))
        .context("missing or invalid Git index blob")?
        .parse()?)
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
