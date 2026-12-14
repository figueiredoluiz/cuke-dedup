//! Bounded source-only resolution. No Ruby, gem metadata or installation hooks are executed.

use super::{descendants, literal_string, syntax_error, text};
use crate::config::{canonical_platform_path, normalize_platform_path, Config};
use crate::contained_read::input::{
    trusted_checkout_alias, InputRoots, OutsideRoots, ParentUnavailable, UnsupportedLink,
};
use crate::discovery::DiscoveredFiles;
use crate::discovery::ExcludeSet;
use crate::resource_limits::{
    charge_dependency_probe, known_input_limit_exceeded, read_utf8, WorkBudget,
    MAX_DEPENDENCY_CANDIDATE_PROBES, MAX_PROJECT_INPUT_BYTES, MAX_PROJECT_METADATA_BYTES,
    MAX_REGISTRATION_MODULES, MAX_REGISTRATION_MODULE_BYTES,
};
use crate::source_adapter::columns::ColumnIndex;
use crate::source_adapter::{
    DependencyGap, LoadRequestEvidence, SourceDependency, SourceFile, SourceLoadRequest,
};
use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tree_sitter::Node;

/// Resolves the Ruby source graph from the selected files into discovery's edges and gaps.
pub(crate) fn resolve(config: &Config, excludes: &ExcludeSet, files: &mut DiscoveredFiles) {
    if !files
        .definitions
        .iter()
        .any(|file| file.language == super::RUBY)
    {
        return;
    }
    let budget = (MAX_REGISTRATION_MODULES, MAX_REGISTRATION_MODULE_BYTES);
    if let Err(error) = resolve_graph(
        config,
        excludes,
        files,
        budget,
        MAX_DEPENDENCY_CANDIDATE_PROBES,
        MAX_PROJECT_METADATA_BYTES,
    ) {
        files.errors.push(format!(
            "Ruby dependency discovery is incomplete: {error:#}"
        ));
    }
    files.definitions.sort_by(|a, b| a.path.cmp(&b.path));
}

/// Dependency-only modules admitted so far and their bytes, plus the sticky refusal reason.
struct Expansion {
    modules: WorkBudget,
    bytes: WorkBudget,
    refused: Option<String>,
}

impl Expansion {
    /// An expansion with nothing admitted against `(modules, bytes)`.
    fn new((max_modules, max_bytes): (usize, usize)) -> Self {
        Self {
            modules: WorkBudget::new(max_modules),
            bytes: WorkBudget::new(max_bytes),
            refused: None,
        }
    }

    /// Charges a new dependency-only target. Selected entry points are never charged. Once a limit
    /// refuses a target every later new target is refused with the same reason, so a smaller file
    /// cannot slip in after the graph was cut.
    fn admit(&mut self, target: &Path) -> Option<String> {
        if self.refused.is_none() {
            // A target whose metadata vanishes after `is_file` is charged no bytes here; reading it
            // fails next and extraction reports the file, so no false byte limit is blamed.
            let size = std::fs::metadata(target)
                .map_or(0, |meta| usize::try_from(meta.len()).unwrap_or(usize::MAX));
            // `admit` does not latch, so `refused` is the latch; it also carries this adapter's
            // reason. A target refused for bytes leaves its module charged, but nothing is
            // charged after a refusal.
            if !self.modules.admit(1) {
                self.refused = Some(format!(
                    "the source graph exceeds the {}-file limit",
                    grouped(self.modules.limit())
                ));
            } else if !self.bytes.admit(size) {
                self.refused = Some(format!(
                    "the source graph exceeds the {} limit",
                    byte_limit(self.bytes.limit())
                ));
            }
        }
        self.refused.clone()
    }
}

/// `1024` as `1,024`, matching how the limits are documented.
pub(super) fn grouped(value: usize) -> String {
    let digits = value.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// A byte limit in whole MiB when it is one (`64 MiB`), otherwise in bytes (`15-byte`).
pub(super) fn byte_limit(bytes: usize) -> String {
    const MIB: usize = 1 << 20;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", grouped(bytes / MIB))
    } else {
        format!("{}-byte", grouped(bytes))
    }
}

/// Resolves project-local load paths against the historical copy during comparison.
fn resolve_load_path(config: &Config, path: &Path) -> anyhow::Result<PathBuf> {
    // On Windows, a root without a volume inherits the original project's volume. A volume
    // without a root is drive-relative, so neither form is classified by is_absolute().
    let rooted = matches!(
        path.components().next(),
        Some(Component::Prefix(_) | Component::RootDir)
    );
    let original = config.reference_source_root();
    let spelling = original
        .filter(|_| rooted)
        .unwrap_or(&config.root)
        .join(path);
    let canonical = canonical_platform_path(&spelling)?;
    let Some((original, canonical_suffix)) = original
        .filter(|_| !canonical.starts_with(&config.root))
        .and_then(|root| {
            canonical
                .strip_prefix(root)
                .ok()
                .map(|suffix| (root, suffix))
        })
    else {
        return Ok(canonical);
    };
    let historical = if rooted {
        let path = normalize_platform_path(std::path::absolute(spelling)?);
        let relative = project_relative_spelling(&path, original).unwrap_or(canonical_suffix);
        canonical_platform_path(&config.root.join(relative))?
    } else {
        canonical
    };
    // An absolute alias stored in the reference can still name its original project directory.
    let source_relative = historical
        .strip_prefix(original)
        .ok()
        .filter(|_| !historical.starts_with(&config.root));
    let historical = match source_relative {
        Some(relative) => canonical_platform_path(&config.root.join(relative))?,
        None => historical,
    };
    validate_reference_load_path(&config.root, historical)
}

/// Accepts a resolved load directory only if it remains inside the reference checkout.
fn validate_reference_load_path(root: &Path, historical: PathBuf) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        historical.starts_with(root),
        "historical Ruby load path resolves outside the reference root"
    );
    Ok(historical)
}

/// Checks that a relative spelling does not leave the project before re-entering it.
fn stays_in_reference_root(suffix: &Path) -> bool {
    suffix
        .components()
        .try_fold(0_usize, |depth, component| match component {
            Component::ParentDir => depth.checked_sub(1),
            _ => Some(depth + usize::from(matches!(component, Component::Normal(_)))),
        })
        .is_some()
}

/// Keeps the symlink-bearing suffix after the first matching root whose suffix stays inside it.
fn project_relative_spelling<'a>(path: &'a Path, original: &Path) -> Option<&'a Path> {
    let direct = path.strip_prefix(original).ok();
    if direct.is_some_and(stays_in_reference_root) {
        return direct;
    }
    // Aliases and paths that re-enter the project may spell the root differently.
    let ancestors: Vec<_> = path.ancestors().collect();
    ancestors.into_iter().rev().find_map(|ancestor| {
        let relative = path.strip_prefix(ancestor).ok()?;
        (stays_in_reference_root(relative)
            && canonical_platform_path(ancestor).is_ok_and(|directory| directory == original))
        .then_some(relative)
    })
}

/// Resolves each configured load directory to its canonical form with the verified configured
/// spelling that names it, so explicit loads and provider aliases written through that spelling
/// resolve without admitting aliases supplied only by source requests.
fn load_root_pairs(config: &Config) -> anyhow::Result<Vec<(PathBuf, Option<PathBuf>)>> {
    let configured = super::config::load_paths(config);
    let mut pairs = Vec::with_capacity(configured.len());
    for spelling in &configured {
        let canonical = resolve_load_path(config, spelling)?;
        let alias = trusted_checkout_alias(
            &normalize_platform_path(
                std::path::absolute(config.root.join(spelling)).map_err(anyhow::Error::new)?,
            ),
            &canonical,
            &canonical,
        );
        pairs.push((canonical, alias));
    }
    Ok(pairs)
}

/// Resolves the configured load directories with discovery's authorization rules, so sessions
/// admit the same additional input directories as the dependency walk.
pub(super) fn authorized_load_roots(config: &Config) -> Vec<(PathBuf, Option<PathBuf>)> {
    let root = config.root.clone();
    // fail-closed: a session that cannot resolve load roots keeps only the configured names.
    let Ok(pairs) = load_root_pairs(config) else {
        return Vec::new();
    };
    let authorized =
        config.has_explicit_config_file() || pairs.iter().all(|(path, _)| path.starts_with(&root));
    if authorized && pairs.iter().all(|(path, _)| path.is_dir()) {
        pairs
    } else {
        Vec::new()
    }
}

/// Walks the Ruby source graph from the selected files, recording each followed top-level load
/// as an edge and each load refused by the expansion `budget` as a gap.
fn resolve_graph(
    config: &Config,
    excludes: &ExcludeSet,
    files: &mut DiscoveredFiles,
    budget: (usize, usize),
    candidate_limit: usize,
    request_limit: usize,
) -> anyhow::Result<()> {
    let root = config.root.clone();
    let mut load_paths = Vec::new();
    let mut load_aliases = Vec::new();
    for (canonical, alias) in load_root_pairs(config)? {
        load_paths.push(canonical);
        load_aliases.push(alias);
    }
    anyhow::ensure!(
        config.has_explicit_config_file() || load_paths.iter().all(|path| path.starts_with(&root)),
        "external Ruby load paths require an explicitly selected configuration file (--config)"
    );
    anyhow::ensure!(
        load_paths.iter().all(|p| p.is_dir()),
        "rubyLoadPaths must contain source directories"
    );
    let project_base = std::slice::from_ref(&root);
    // The operator may select the project through a directory symlink; explicit loads spelled
    // through that same alias must keep resolving without admitting arbitrary request prefixes.
    let alias = config
        .requested_root()
        .and_then(|requested| trusted_checkout_alias(requested, &root, &root));
    let roots = source_roots(&root, alias.as_deref(), &load_paths, &load_aliases);
    let mut queue: VecDeque<_> = files
        .definitions
        .iter()
        .filter(|f| f.language == super::RUBY)
        .cloned()
        .collect();
    // An entry point that cannot be canonicalized loses only its own edges; extraction reports it.
    let mut entry_points: BTreeSet<_> = queue
        .iter()
        .filter_map(|f| canonical_platform_path(&f.path).ok())
        .collect();
    let mut known = entry_points.clone();
    let runner = std::cell::OnceCell::new();
    // Skipped Ruby files by canonical path. A load this graph admits analyzes the file, so it is no
    // longer skipped; targets are canonical, discovered paths derive from the normalized root.
    let mut skipped: std::collections::BTreeMap<_, _> = files
        .skipped_definitions
        .iter()
        .filter(|file| file.language == super::RUBY)
        .filter_map(|file| Some((canonical_platform_path(&file.path).ok()?, file.path.clone())))
        .collect();
    let mut promoted = BTreeSet::new();
    let mut expansion = Expansion::new(budget);
    let mut probes = WorkBudget::new(candidate_limit);
    let mut requests = WorkBudget::new(request_limit);
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_ruby::LANGUAGE.into())?;
    'walk: while let Some(file) = queue.pop_front() {
        // Extraction reports an unreadable source itself; only this file's loads stay unresolved.
        let Ok(source) = read_utf8(
            &file.path,
            "Ruby dependency source",
            MAX_PROJECT_INPUT_BYTES,
        ) else {
            continue;
        };
        super::source_capture::record(&source);
        let source = super::prepare_nuls(&source).into_owned();
        let columns = ColumnIndex::new(&source);
        let tree = parser
            .parse(&source, None)
            .ok_or_else(|| anyhow::anyhow!("Ruby parser produced no dependency tree"))?;
        let program = tree.root_node();
        if syntax_error(program, &source).is_some() {
            continue;
        }
        // Top-level statements come in source order, so the first loads are admitted and a gap
        // lands on the load that crossed the limit.
        let mut cursor = program.walk();
        let statements: Vec<_> = program.named_children(&mut cursor).collect();
        let caller = std::cell::OnceCell::new();
        for node in statements {
            let Some((method, request)) = static_load_request(node, &source) else {
                continue;
            };
            if method == "require" && request.starts_with('~') {
                continue; // fail-closed: ordinary require expands the runtime user's home.
            }
            let resolved = if method == "require_relative" {
                // fail-closed: Ruby anchors the request to the actual caller's path.
                caller
                    .get_or_init(|| canonical_platform_path(&file.path).ok())
                    .as_deref()
                    .map_or(Ok(None), |source| {
                        relative_load_path(roots, source, &request, &mut probes)?.map_or(
                            Ok(None),
                            |candidate| {
                                let suffix =
                                    feature_suffix(candidate.as_os_str().as_encoded_bytes());
                                find_request_target(
                                    roots,
                                    suffix,
                                    std::iter::once(Some(candidate)),
                                    true,
                                    &mut probes,
                                )
                            },
                        )
                    })
            } else {
                let bases = if explicit_load_path(&request) {
                    project_base
                } else {
                    &load_paths
                };
                request_target(roots, bases, &request, &mut probes)
            };
            let target = match within_roots(resolved) {
                Ok(Some(target)) => target,
                Ok(None) => continue,
                Err(error) => {
                    files.dependency_gaps.push(DependencyGap::new(
                        columns.location(&file, node, &source),
                        error.to_string(),
                    ));
                    break 'walk;
                }
            };
            if !target.starts_with(&root) && !load_paths.iter().any(|path| target.starts_with(path))
            {
                continue;
            }
            if target
                .strip_prefix(&root)
                .is_ok_and(|relative| excludes.excludes(relative))
            {
                continue;
            }
            if !known.contains(&target) {
                if config.is_placeholder(&target)? {
                    files.dependency_gaps.push(DependencyGap::new(
                        columns.location(&file, node, &source),
                        "Git link placeholder cannot supply a Ruby dependency".to_owned(),
                    ));
                    continue;
                }
                if let Some(reason) = known_input_limit_exceeded(
                    &target,
                    "Ruby dependency source",
                    MAX_PROJECT_INPUT_BYTES,
                ) {
                    files.dependency_gaps.push(DependencyGap::new(
                        columns.location(&file, node, &source),
                        reason,
                    ));
                    continue;
                }
                if let Some(reason) = expansion.admit(&target) {
                    files.dependency_gaps.push(DependencyGap::new(
                        columns.location(&file, node, &source),
                        reason,
                    ));
                    continue;
                }
                // A narrow glob cannot establish that this source loads only through its caller.
                // Check once per new target. A partial runner scan cannot prove load order.
                let independent = runner.get_or_init(|| {
                    runner_entries(
                        &root,
                        alias.as_deref(),
                        crate::resource_limits::MAX_WORKSPACE_SCAN_ENTRIES,
                    )
                });
                if !independent
                    .as_ref()
                    .is_ok_and(|files| file_identity(&target).is_ok_and(|id| !files.contains(&id)))
                {
                    entry_points.insert(target.clone());
                }
                known.insert(target.clone());
                if let Some(discovered) = skipped.remove(&target) {
                    promoted.insert(discovered);
                }
                let source_file = SourceFile {
                    path: target.clone(),
                    language: super::RUBY,
                };
                files.definitions.push(source_file.clone());
                queue.push_back(source_file);
            }
            let dependency_only = !entry_points.contains(&target);
            let mut edge = SourceDependency::new(columns.location(&file, node, &source), target)
                .with_dependency_only_target(dependency_only);
            // Only path-bound requests can prove a mixin load. Ruby can skip a bare feature
            // based on process state, even when discovery finds exactly one matching source.
            if !request.starts_with('~')
                && (method == "require_relative" || Path::new(&request).is_absolute())
            {
                let retained_bytes =
                    2 * size_of::<usize>() + size_of::<SourceLoadRequest>() + request.capacity();
                edge.request = if requests.admit(retained_bytes) {
                    LoadRequestEvidence::Recorded(Arc::new(SourceLoadRequest {
                        method,
                        path: request,
                    }))
                } else {
                    LoadRequestEvidence::BudgetExceeded
                };
            }
            files.dependencies.push(edge);
        }
    }
    // One pass after the walk: removing each promoted file as it is admitted would rescan the
    // unbounded skipped list once per admitted file.
    files
        .skipped_definitions
        .retain(|file| !promoted.contains(&file.path));
    Ok(())
}

/// Compares actual files so hard links and alternate directory spellings share an identity.
#[cfg(unix)]
fn file_identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let info = path.metadata()?;
    Ok((info.dev(), info.ino()))
}

/// Obtains the volume serial and file index without opening the source for reading.
#[cfg(windows)]
fn file_identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().access_mode(0).open(path)?;
    let info = winx::winapi_util::file::information(&file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

/// Cucumber-Ruby expands features and vendor/{gems,plugins}/*/cucumber before the recursive glob.
/// Check independently loaded files without selecting them for analysis or executing their code.
fn runner_entries(
    root: &Path,
    project_alias: Option<&Path>,
    limit: usize,
) -> anyhow::Result<BTreeSet<(u64, u64)>> {
    // Default entry points are project-relative. Do not search configured load paths per entry.
    let roots = source_roots(root, project_alias, &[], &[]);
    let mut entries = BTreeSet::new();
    let mut work = WorkBudget::new(limit);
    collect_runner_sources(&root.join("features"), roots, &mut entries, &mut work)?;
    for vendor in ["vendor/gems", "vendor/plugins"] {
        let Some(directory) = roots.directory_target(&root.join(vendor))? else {
            continue;
        };
        for package in std::fs::read_dir(directory)? {
            anyhow::ensure!(work.admit(1), "Ruby runner entry limit exceeded");
            let package = package?;
            let name = package.file_name();
            let name = name.as_encoded_bytes();
            if name.starts_with(b".") {
                continue;
            }
            // The first glob matches any entry named cucumber. Cucumber then normalizes
            // backslashes before checking its type and expanding the second glob.
            if name.iter().any(|byte| b"*?[{\\".contains(byte)) {
                if let Some(dir) = roots.directory_target(&package.path())? {
                    anyhow::ensure!(
                        !crate::contained_read::candidate_exists(&dir.join("cucumber")),
                        "ambiguous Ruby runner glob"
                    );
                }
                continue;
            }
            collect_runner_sources(
                &package.path().join("cucumber"),
                roots,
                &mut entries,
                &mut work,
            )?;
        }
    }
    Ok(entries)
}

/// The recursive glob skips dot names and linked subdirectories. A file link's visible suffix
/// controls loading, even when the target has a different extension.
fn collect_runner_sources(
    directory: &Path,
    roots: InputRoots<'_>,
    entries: &mut BTreeSet<(u64, u64)>,
    work: &mut WorkBudget,
) -> anyhow::Result<()> {
    let Some(directory) = roots.directory_target(directory)? else {
        return Ok(());
    };
    let mut stack = vec![std::fs::read_dir(directory)?];
    while let Some(current) = stack.last_mut() {
        let Some(entry) = current.next() else {
            stack.pop();
            continue;
        };
        anyhow::ensure!(work.admit(1), "Ruby runner entry limit exceeded");
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            // Bound open directory handles as well as total work.
            anyhow::ensure!(stack.len() < 64, "Ruby runner directory depth exceeded");
            stack.push(std::fs::read_dir(entry.path())?);
        } else if entry.path().extension().is_some_and(|ext| ext == "rb") {
            if kind.is_file() {
                entries.insert(file_identity(&entry.path())?);
            } else if kind.is_symlink() {
                if let Some(target) = roots.readable_file(&entry.path())? {
                    entries.insert(file_identity(&target)?);
                }
            }
        }
    }
    Ok(())
}

/// Uses the admitted load directories with the sharing flags of the native Ruby loader.
pub(super) fn source_roots<'a>(
    project: &'a Path,
    alias: Option<&'a Path>,
    libraries: &'a [PathBuf],
    library_aliases: &'a [Option<PathBuf>],
) -> InputRoots<'a> {
    let roots = InputRoots::new(project, libraries);
    #[cfg(windows)]
    let roots = {
        use winsafe::co::FILE_SHARE;
        roots.with_read_sharing((FILE_SHARE::READ | FILE_SHARE::WRITE).raw())
    };
    let roots = roots.with_library_aliases(library_aliases);
    let roots = if let Some(alias) = alias {
        roots.with_project_alias(alias)
    } else {
        roots
    };
    roots
}

/// Selects the literal loading request understood by Ruby dependency discovery.
pub(super) fn static_load_request(node: Node<'_>, source: &str) -> Option<(&'static str, String)> {
    if node.kind() != "call" || node.child_by_field_name("receiver").is_some() {
        return None;
    }
    let method = match text(node.child_by_field_name("method")?, source) {
        "require" => "require",
        "require_relative" => "require_relative",
        _ => return None, // fail-closed: discovery does not follow other loaders.
    };
    let args = node
        .child_by_field_name("arguments")
        .filter(|args| args.named_child_count() == 1)?;
    let argument = args.named_child(0).filter(|arg| arg.kind() == "string")?;
    if descendants(argument)
        .iter()
        .any(|node| node.kind() == "interpolation")
    {
        return None;
    }
    let path = literal_string(text(argument, source))?;
    (!path.contains('\0')).then_some((method, path))
}

/// Suffixes Ruby treats as native libraries: `.so`, `.o` and `.dll` map to the platform's library
/// suffix, and `.bundle` is that suffix on macOS.
const NATIVE_SUFFIXES: [&str; 4] = ["so", "o", "dll", "bundle"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeatureSuffix {
    Ruby,
    Native,
    Other,
}

/// Classifies the suffix Ruby reads from the effective feature spelling.
fn feature_suffix(spelling: &[u8]) -> FeatureSuffix {
    let extension = spelling
        .iter()
        .rposition(|&byte| byte == b'.')
        .and_then(|dot| spelling.get(dot + 1..));
    if extension == Some(b"rb".as_slice()) {
        FeatureSuffix::Ruby
    } else if NATIVE_SUFFIXES
        .iter()
        .any(|suffix| extension == Some(suffix.as_bytes()))
    {
        FeatureSuffix::Native
    } else {
        FeatureSuffix::Other
    }
}

/// Selects a source from the given bases after the caller determines the request is locally anchored. Ruby
/// loads a `.rb` request as written and every other request with
/// `.rb` appended, dotted names included (`checkout.v2` loads `checkout.v2.rb`, `trailing.`
/// loads `trailing..rb` on Unix); the extension test is case-sensitive. A native-suffix request falls back
/// to `<request>.rb` only when no base holds a native library for it.
pub(super) fn request_target(
    roots: InputRoots<'_>,
    bases: &[PathBuf],
    request: &str,
    probes: &mut WorkBudget,
) -> anyhow::Result<Option<PathBuf>> {
    let explicit = explicit_load_path(request);
    let candidates = bases.iter().map(|base| join_load_path(base, request));
    find_request_target(
        roots,
        feature_suffix(request.as_bytes()),
        candidates,
        explicit,
        probes,
    )
}

/// Resolves the filesystem alias of a configured provider without applying Ruby's lexical expansion.
pub(super) fn configured_provider_path(
    base: &Path,
    request: &str,
    probes: &mut WorkBudget,
    libraries: &[PathBuf],
    library_aliases: &[Option<PathBuf>],
    project_alias: Option<&Path>,
) -> anyhow::Result<Option<PathBuf>> {
    within_roots(configured_provider_in_root(
        base,
        request,
        probes,
        libraries,
        library_aliases,
        project_alias,
    ))
}

/// A refused source stops this request, while work-budget errors reach discovery's diagnostics.
fn within_roots(result: anyhow::Result<Option<PathBuf>>) -> anyhow::Result<Option<PathBuf>> {
    match result {
        Err(error) if refused_lookup(&error) => Ok(None),
        other => other,
    }
}

/// A lookup the walker cannot admit or attempt leaves only this request unresolved: descriptor
/// exhaustion keeps Ruby's possible selection unknown, and an uninspectable Windows reparse point
/// may still be the file Ruby opens. Work-budget errors still reach discovery's diagnostics.
fn refused_lookup(error: &anyhow::Error) -> bool {
    if error.is::<OutsideRoots>() {
        return true;
    }
    error.downcast_ref::<io::Error>().is_some_and(|cause| {
        cause
            .get_ref()
            .is_some_and(|cause| cause.is::<UnsupportedLink>() || cause.is::<ParentUnavailable>())
            || descriptor_exhaustion(cause)
    })
}

/// Whether the failure means the process cannot open another file right now.
#[cfg(unix)]
fn descriptor_exhaustion(cause: &io::Error) -> bool {
    matches!(cause.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
}

/// Whether the failure means the process cannot open another handle right now.
#[cfg(windows)]
fn descriptor_exhaustion(cause: &io::Error) -> bool {
    matches!(cause.raw_os_error(), Some(4)) // ERROR_TOO_MANY_OPEN_FILES
}

/// Resolves the configured alias inside its project and authorized load directories.
fn configured_provider_in_root(
    base: &Path,
    request: &str,
    probes: &mut WorkBudget,
    libraries: &[PathBuf],
    library_aliases: &[Option<PathBuf>],
    project_alias: Option<&Path>,
) -> anyhow::Result<Option<PathBuf>> {
    let roots = source_roots(base, project_alias, libraries, library_aliases);
    let path = base.join(request);
    #[cfg(windows)]
    let path = if path.is_absolute() {
        path
    } else if let Some(anchored) = join_load_path(base, request) {
        anchored
    } else {
        return Ok(None); // fail-closed: the relative volume has no known working directory.
    };
    let suffix = feature_suffix(request.as_bytes());
    if suffix == FeatureSuffix::Native {
        for candidate in native_candidates(&path) {
            charge_dependency_probe(probes)?;
            if roots.readable_file(&candidate)?.is_some() {
                return Ok(None);
            }
        }
    }
    let source = if suffix == FeatureSuffix::Ruby {
        path
    } else {
        append_ruby_suffix(&path)
    };
    charge_dependency_probe(probes)?;
    roots.readable_file(&source)
}

/// Ruby expands absolute paths and explicit dot-relative paths before appending a suffix.
fn explicit_load_path(request: &str) -> bool {
    Path::new(request).is_absolute()
        || request
            .strip_prefix("..")
            .or_else(|| request.strip_prefix('.'))
            .is_some_and(|rest| rest.starts_with(std::path::is_separator))
}

/// Rechecks the target of an eager Ruby load from the prepared caller.
pub(super) fn current_load_target(
    roots: &InputRoots<'_>,
    request: &SourceLoadRequest,
    target: &Path,
    source: &Path,
    probes: &mut WorkBudget,
) -> anyhow::Result<bool> {
    if !request.path.is_ascii() {
        return Ok(false); // fail-closed: the decoded path can depend on Ruby's source encoding.
    }
    let relative = request.method == "require_relative";
    let candidate = if relative {
        relative_load_path(*roots, source, &request.path, probes)?
    } else {
        source
            .parent()
            .and_then(|base| join_load_path(base, &request.path))
    };
    // fail-closed: an unsupported caller-relative path cannot identify the loaded file.
    let Some(candidate) = candidate else {
        return Ok(false);
    };
    let suffix = if relative {
        feature_suffix(candidate.as_os_str().as_encoded_bytes())
    } else {
        feature_suffix(request.path.as_bytes())
    };
    if suffix == FeatureSuffix::Native {
        // fail-closed: Ruby can reuse a loaded native feature before looking for a Ruby fallback.
        return Ok(false);
    }
    // The recheck resolves exactly like the recording pass: derive explicitness from the
    // request spelling so the Ruby suffix appends the same way the edge resolved.
    let explicit = explicit_load_path(&request.path);
    let resolved = find_request_target(
        *roots,
        suffix,
        std::iter::once(Some(candidate)),
        explicit,
        probes,
    )?;
    Ok(resolved.as_deref() == Some(target))
}

/// Joins a feature to a load directory without importing another drive's working directory.
#[cfg(windows)]
fn join_load_path(base: &Path, request: &str) -> Option<PathBuf> {
    use std::path::Prefix;
    let path = Path::new(request);
    if path.components().any(|part| match part {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(_) => false,
            Prefix::UNC(server, share) => {
                !crate::config::plain_name(server)
                    || !crate::config::plain_chars(server)
                    || !crate::config::plain_chars(share)
            }
            _ => true, // fail-closed: a literal cannot introduce a device or extended namespace.
        },
        Component::Normal(name) => !crate::config::plain_chars(name),
        _ => false, // pattern-ok: Ruby accepts root and dot components.
    }) {
        return None;
    }
    let mut spelling = path;
    if let Some(Component::Prefix(prefix)) =
        path.components().next().filter(|_| !path.is_absolute())
    {
        let Some(Component::Prefix(caller)) = base.components().next() else {
            return None; // fail-closed: the caller has no known drive.
        };
        if !matches!((prefix.kind(), caller.kind()), (Prefix::Disk(a), Prefix::Disk(b)) if a.eq_ignore_ascii_case(&b))
        {
            return None; // fail-closed: another drive's working directory is process state.
        }
        spelling = Path::new(&request[2..]);
        if matches!(spelling.components().next(), Some(Component::Prefix(_))) {
            return None; // fail-closed: a second volume cannot replace the caller.
        }
    }
    if !verbatim_load_root(base) || spelling.is_absolute() {
        return Some(base.join(spelling));
    }
    // PathBuf::push normalizes verbatim paths immediately. A bare require appends its suffix first.
    let mut joined = if spelling.has_root() {
        base.components().next()?.as_os_str().to_owned()
    } else {
        let mut parent = base.as_os_str().to_owned();
        if !parent.as_encoded_bytes().ends_with(b"\\") {
            parent.push(r"\");
        }
        parent
    };
    joined.push(spelling.to_str()?.replace('/', r"\"));
    Some(joined.into())
}

/// Recognizes the canonical extended namespaces retained by Windows project discovery.
#[cfg(windows)]
fn verbatim_load_root(path: &Path) -> bool {
    use std::path::Prefix;
    matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _)))
}

/// Unix load paths use the ordinary filesystem join.
#[cfg(not(windows))]
fn join_load_path(base: &Path, request: &str) -> Option<PathBuf> {
    Some(base.join(request))
}

/// Expands the relative literal using the path of Ruby's actual caller.
#[cfg(not(windows))]
fn relative_load_path(
    _: InputRoots<'_>,
    source: &Path,
    request: &str,
    _: &mut WorkBudget,
) -> anyhow::Result<Option<PathBuf>> {
    Ok(lexical_load_path(&source.with_file_name(request)))
}

/// Expands against the caller on its own drive and restores a short final component as CRuby does.
#[cfg(windows)]
fn relative_load_path(
    roots: InputRoots<'_>,
    source: &Path,
    request: &str,
    probes: &mut WorkBudget,
) -> anyhow::Result<Option<PathBuf>> {
    let expanded = source
        .parent()
        .and_then(|base| join_load_path(base, request))
        .and_then(|path| lexical_load_path(&path));
    let Some(expanded) = expanded else {
        return Ok(None); // fail-closed: the load has no known absolute spelling.
    };
    let Some(name) = expanded.file_name() else {
        return Ok(Some(expanded));
    };
    use std::os::windows::ffi::OsStrExt;
    if verbatim_load_root(&expanded)
        || name.encode_wide().count() > 12
        || name
            .to_str()
            .and_then(|value| value.rsplit_once('.'))
            .is_some_and(|(_, extension)| extension.encode_utf16().count() > 3)
    {
        return Ok(Some(expanded));
    }
    charge_dependency_probe(probes)?;
    let Some(parent) = expanded.parent() else {
        return Ok(None);
    };
    let Some(directory) = roots.source_directory(parent)? else {
        return Ok(Some(expanded));
    };
    Ok(windows_stored_filename(expanded, &directory))
}

/// Restores the stored name of one directory entry. CRuby keeps the spelling when the query misses or fails.
#[cfg(windows)]
fn windows_stored_filename(path: PathBuf, parent: &std::fs::File) -> Option<PathBuf> {
    // fail-closed: Ruby's Windows string conversion cannot prove an ill-formed UTF-16 path.
    let parent_path = normalize_platform_path(winx::file::get_file_path(parent).ok()?);
    let query = parent_path.join(path.file_name()?);
    let query = query.to_str()?;
    let mut entry = winsafe::WIN32_FIND_DATA::default();
    if !matches!(
        winsafe::HFINDFILE::FindFirstFile(query, &mut entry),
        Ok((_guard, true))
    ) {
        return Some(path);
    }
    let name = entry.cFileName();
    let name = std::ffi::OsStr::new(&name);
    // A stored name that Win32 would reinterpret cannot identify the final source.
    (crate::config::plain_chars(name) && crate::config::plain_name(name))
        .then(|| path.with_file_name(name))
}

/// Expands dot components without following symlinks, as Ruby does before explicit lookup.
#[cfg(not(windows))]
fn lexical_load_path(path: &Path) -> Option<PathBuf> {
    let mut names = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                names.pop();
            }
            Component::Normal(name) => names.push(name),
            // pattern-ok: callers join requests onto an absolute base, so dots never reach this arm.
            _ => {}
        }
    }
    let mut expanded = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
    expanded.extend(names);
    Some(expanded)
}

/// Uses the Win32 full-path expansion that Ruby uses, then removes a trailing slash and dot.
#[cfg(windows)]
fn lexical_load_path(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Prefix;

    if !path.is_absolute()
        || path.components().any(|part| match part {
            Component::Prefix(prefix) => !matches!(
                prefix.kind(),
                Prefix::Disk(_)
                    | Prefix::UNC(_, _)
                    | Prefix::VerbatimDisk(_)
                    | Prefix::VerbatimUNC(_, _)
            ),
            Component::Normal(name) => !crate::config::plain_chars(name),
            _ => false, // pattern-ok: Windows handles root and dot components.
        })
    {
        return None;
    }
    let expanded = if verbatim_load_root(path) {
        // CRuby calls GetFullPathNameW even when the caller has an extended prefix.
        winx::file::get_full_path(path).ok()?
    } else {
        std::path::absolute(path).ok()?
    };
    if expanded.file_name().is_none()
        || !matches!(
            expanded.as_os_str().as_encoded_bytes().last(),
            Some(b'/' | b'\\' | b'.')
        )
    {
        return Some(expanded);
    }
    let mut wide: Vec<_> = expanded.as_os_str().encode_wide().collect();
    if wide
        .last()
        .is_some_and(|&last| last == u16::from(b'/') || last == u16::from(b'\\'))
    {
        wide.pop();
    }
    if wide.last() == Some(&u16::from(b'.')) {
        wide.pop();
    }
    Some(std::ffi::OsString::from_wide(&wide).into())
}

/// Enumerates the platform library spellings that can shadow a Ruby source fallback.
fn native_candidates(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    NATIVE_SUFFIXES.into_iter().map(|suffix| {
        if path.extension().is_some() {
            path.with_extension(suffix)
        } else {
            path.with_file_name(format!(".{suffix}"))
        }
    })
}

/// Checks Ruby source candidates for each base, honoring native-extension ambiguity.
fn find_request_target(
    roots: InputRoots<'_>,
    suffix: FeatureSuffix,
    paths: impl Iterator<Item = Option<PathBuf>> + Clone,
    explicit: bool,
    probes: &mut WorkBudget,
) -> anyhow::Result<Option<PathBuf>> {
    // fail-closed: Ruby searches every base for a native library before any `.rb` fallback, and
    // which suffix it accepts depends on the platform, so any native candidate leaves the load
    // unresolved rather than guessing.
    if suffix == FeatureSuffix::Native {
        for path in paths.clone() {
            let Some(path) = path else {
                charge_dependency_probe(probes)?;
                return Ok(None); // fail-closed: this base may select an unknown drive-relative file.
            };
            for candidate in native_candidates(&path) {
                if direct_load_file(roots, &candidate, explicit, probes)?.is_some() {
                    return Ok(None);
                }
            }
        }
    }
    let explicit_ruby_suffix = suffix == FeatureSuffix::Ruby;
    for path in paths {
        let Some(path) = path else {
            charge_dependency_probe(probes)?;
            return Ok(None); // fail-closed: this base may select an unknown drive-relative file.
        };
        if let Some(path) = ruby_file(roots, &path, explicit_ruby_suffix, explicit, probes)? {
            // Ruby's own load probe opens the candidate: an unreadable hit in a searched base is
            // skipped in favor of a later readable base. A direct explicit spelling stays an
            // operational failure instead, so its edge survives to extraction's read.
            if explicit || std::fs::File::open(&path).is_ok() {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

/// Probes a direct filename as Ruby does and returns the spelling Ruby subsequently opens.
fn direct_load_file(
    roots: InputRoots<'_>,
    path: &Path,
    explicit: bool,
    probes: &mut WorkBudget,
) -> anyhow::Result<Option<(PathBuf, PathBuf)>> {
    charge_dependency_probe(probes)?;
    let expanded = lexical_load_path(path).unwrap_or_default();
    let probe = if explicit { path } else { &expanded };
    #[cfg(windows)]
    let probe = if verbatim_load_root(probe) {
        &expanded
    } else {
        probe
    };
    Ok(roots
        .readable_file(probe)?
        .map(|resolved| (expanded, resolved)))
}

/// Appends the source suffix without replacing any dotted part of the original filename.
fn append_ruby_suffix(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".rb");
    PathBuf::from(name)
}

/// Resolves a direct Ruby source or checks the suffixed candidate in the order Ruby expands it.
fn ruby_file(
    roots: InputRoots<'_>,
    path: &Path,
    ruby_suffix: bool,
    explicit: bool,
    probes: &mut WorkBudget,
) -> anyhow::Result<Option<PathBuf>> {
    let candidate = if ruby_suffix {
        let Some((expanded, resolved)) = direct_load_file(roots, path, explicit, probes)? else {
            return Ok(None);
        };
        if !explicit || path.as_os_str() == expanded.as_os_str() {
            return Ok(Some(resolved));
        }
        charge_dependency_probe(probes)?;
        Some(expanded)
    } else {
        charge_dependency_probe(probes)?;
        if explicit {
            lexical_load_path(path).map(|expanded| append_ruby_suffix(&expanded))
        } else {
            lexical_load_path(&append_ruby_suffix(path))
        }
    };
    roots.readable_file(candidate.as_deref().unwrap_or(Path::new("")))
}

#[cfg(test)]
mod tests;
