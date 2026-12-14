use super::*;

/// Resolves the given selected files under `root` against an injected `(modules, bytes)` budget.
fn resolve_with(root: &Path, selected: &[&str], budget: (usize, usize)) -> DiscoveredFiles {
    resolve_with_probes(root, selected, budget, MAX_DEPENDENCY_CANDIDATE_PROBES)
}

/// Resolves selected files with an independent allowance for candidate probes.
fn resolve_with_probes(
    root: &Path,
    selected: &[&str],
    budget: (usize, usize),
    candidate_limit: usize,
) -> DiscoveredFiles {
    let config = Config::load(root, Default::default()).unwrap();
    let mut files = DiscoveredFiles {
        definitions: selected
            .iter()
            .map(|name| SourceFile {
                path: root.join(name),
                language: crate::ruby::RUBY,
            })
            .collect(),
        ..DiscoveredFiles::default()
    };
    resolve_graph(
        &config,
        &ExcludeSet::default(),
        &mut files,
        budget,
        candidate_limit,
        MAX_PROJECT_METADATA_BYTES,
    )
    .unwrap();
    files
}

/// Lines of the loads that resolved to an edge, and of the loads refused with each reason.
fn outcome(files: &DiscoveredFiles) -> (Vec<usize>, Vec<(usize, String)>) {
    let edges = files
        .dependencies
        .iter()
        .map(|edge| edge.location.line)
        .collect();
    let gaps = files
        .dependency_gaps
        .iter()
        .map(|gap| (gap.location.line, gap.reason.clone()))
        .collect();
    (edges, gaps)
}

/// The order proof shares a visit limit across roots and never returns partial evidence.
#[test]
fn runner_entry_limit_spans_all_default_roots() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    for name in ["features/helper.rb", "vendor/plugins/x/cucumber/helper.rb"] {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    // One feature file, one plugin package and its helper.
    for limit in 0..3 {
        assert!(runner_entries(&root, None, limit).is_err());
    }
    assert_eq!(runner_entries(&root, None, 3).unwrap().len(), 2);
}

/// Only loadable sources contribute identities, even when other entries look like Ruby paths.
#[cfg(unix)]
#[test]
fn runner_entries_skip_non_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let features = root.join("features");
    std::fs::create_dir(&features).unwrap();
    let helper = features.join("helper.rb");
    std::fs::write(&helper, "").unwrap();
    std::os::unix::fs::symlink("missing.rb", features.join("dangling.rb")).unwrap();
    assert!(std::process::Command::new("mkfifo")
        .arg(features.join("pipe.rb"))
        .status()
        .unwrap()
        .success());
    std::fs::create_dir_all(root.join("vendor/gems")).unwrap();
    std::fs::write(root.join("vendor/gems/acme[dev]"), "").unwrap();

    assert_eq!(
        runner_entries(&root, None, 4).unwrap(),
        BTreeSet::from([file_identity(&helper).unwrap()])
    );
}

/// A named child lookup does not need permission to enumerate the package.
#[cfg(windows)]
#[test]
fn runner_entries_probe_unlistable_package_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let package = root.join("vendor/gems/acme[dev]");
    std::fs::create_dir_all(&package).unwrap();
    let acl = |args: [&str; 2]| {
        assert!(std::process::Command::new("icacls.exe")
            .arg(&package)
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    let child = package.join("cucumber");
    for present in [false, true] {
        if present {
            std::fs::write(&child, "").unwrap();
        }
        // Deny listing, traversal or both on the package alone. Named access depends on the host.
        for deny in ["*S-1-1-0:(RD)", "*S-1-1-0:(X)", "*S-1-1-0:(RD,X)"] {
            acl(["/deny", deny]);
            let named = child.symlink_metadata();
            let result = runner_entries(&root, None, 1);
            acl(["/remove:d", "*S-1-1-0"]);
            if named.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                assert!(!present);
                assert!(result.unwrap().is_empty());
            } else {
                assert!(result.is_err(), "{deny}, present={present}");
            }
        }
    }
}

/// Exhaustion can only withdraw inherited evidence, never drop the dependency itself.
#[test]
fn runner_directory_depth_withholds_caller_inheritance() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    std::fs::write(root.join("entry.rb"), "require_relative 'helper'").unwrap();
    std::fs::write(root.join("helper.rb"), "module Helper; end").unwrap();
    std::fs::create_dir_all(root.join("features").join("a/".repeat(64))).unwrap();
    let files = resolve_with(&root, &["entry.rb"], (1, usize::MAX));
    assert_eq!(files.definitions.len(), 2);
    assert!(!files.dependencies[0].dependency_only);
}

/// Accepts the reference and its descendants and refuses siblings and ancestors by path component.
#[test]
fn historical_load_path_stays_inside_the_reference_checkout() {
    let directory = tempfile::tempdir().unwrap();
    let parent = canonical_platform_path(directory.path()).unwrap();
    let root = parent.join("reference");
    for (path, accepted) in [
        (root.clone(), true),
        (root.join("lib"), true),
        (parent.join("reference-other"), false),
        (parent.clone(), false),
    ] {
        std::fs::create_dir_all(&path).unwrap();
        let path = canonical_platform_path(&path).unwrap();
        let outcome = validate_reference_load_path(&root, path.clone());
        if accepted {
            assert_eq!(outcome.unwrap(), path);
        } else {
            assert_eq!(
                outcome.unwrap_err().to_string(),
                "historical Ruby load path resolves outside the reference root"
            );
        }
    }
}

/// A load past the byte or module budget is refused, and every later new load is refused too.
#[test]
fn expansion_budget_refuses_past_its_limits_and_stays_exhausted() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::write(root.join("a.rb"), "A = 1 # ten\n").unwrap();
    std::fs::write(root.join("b.rb"), "B = 1 # ten\n").unwrap();
    std::fs::write(root.join("c.rb"), "C\n").unwrap();
    std::fs::write(
        root.join("entry.rb"),
        "require_relative 'a'\nrequire_relative 'b'\nrequire_relative 'c'\nrequire_relative 'a'\n",
    )
    .unwrap();
    let bytes = "the source graph exceeds the 15-byte limit".to_owned();
    // `b` would take the graph past 15 bytes. The refusal is sticky: the 2-byte `c` that
    // would still fit is refused too, while the second load of the admitted `a` keeps its edge.
    let files = resolve_with(&root, &["entry.rb"], (8, 15));
    assert_eq!(
        outcome(&files),
        (vec![1, 4], vec![(2, bytes.clone()), (3, bytes)])
    );
    assert_eq!(files.definitions.len(), 2);
    assert!(files.errors.is_empty());

    let modules = "the source graph exceeds the 1-file limit".to_owned();
    let files = resolve_with(&root, &["entry.rb"], (1, usize::MAX));
    assert_eq!(
        outcome(&files),
        (vec![1, 4], vec![(2, modules.clone()), (3, modules)])
    );
}

/// Selected files are not charged; only dependency-only expansion spends the budget.
#[test]
fn selected_entry_points_never_charge_the_expansion_budget() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::write(
        root.join("first.rb"),
        "require_relative 'second'\nrequire_relative 'helper'\n",
    )
    .unwrap();
    std::fs::write(root.join("second.rb"), "SECOND = 1\n").unwrap();
    std::fs::write(root.join("helper.rb"), "HELPER = 1\n").unwrap();
    // Discriminating shape: two selected files and a one-module budget. The load between
    // selected files is not expansion, and the dependency-only `helper` fits only because the
    // two entry points are not charged; charging them would refuse it.
    let files = resolve_with(&root, &["first.rb", "second.rb"], (1, usize::MAX));
    assert_eq!(outcome(&files), (vec![1, 2], vec![]));
    let only = |edge: &SourceDependency| edge.dependency_only;
    assert_eq!(
        files.dependencies.iter().map(only).collect::<Vec<_>>(),
        [false, true]
    );
    // Opposite answer: an empty budget refuses the helper but still resolves the selected load.
    let files = resolve_with(&root, &["first.rb", "second.rb"], (0, 0));
    assert_eq!(
        outcome(&files),
        (
            vec![1],
            vec![(2, "the source graph exceeds the 0-file limit".to_owned())]
        )
    );
}

/// Requests resolve like Ruby: `.rb` as written, every other name with `.rb` appended, and a
/// native-suffix name only when no native library shadows it.
#[test]
fn requests_resolve_to_the_file_ruby_loads() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    for name in [
        "checkout.v2.rb",
        "config.local.rb",
        "trailing..rb",
        "trailing.rb",
        "helper.rb",
        "plain.rb",
        "free.so.rb",
        "free.o.rb",
        "free.dll.rb",
        "free.bundle.rb",
        "upper.rb",
        "shadow_so.so.rb",
        "shadow_o.o.rb",
        "shadow_dll.dll.rb",
        "shadow_bundle.bundle.rb",
        ".rb",
        ".rb.rb",
        ".so.rb",
        ".o.rb",
    ] {
        std::fs::write(root.join(name), "VALUE = 1\n").unwrap();
    }
    // An extensionless file is not a Ruby source; Ruby needs `bare.rb`. Each `shadow_*` load
    // has a native candidate under a different suffix, so every suffix is both a request and a
    // candidate in some row.
    for name in [
        "bare",
        "shadow_so.bundle",
        "shadow_o.so",
        "shadow_dll.o",
        "shadow_bundle.dll",
        ".so",
    ] {
        std::fs::write(root.join(name), "not a library\n").unwrap();
    }
    let requests = [
        "checkout.v2",
        "config.local",
        "trailing.",
        "helper.rb",
        "plain",
        "free.so",
        "free.o",
        "free.dll",
        "free.bundle",
        ".rb",
        "upper.RB",
        "bare",
        "shadow_so.so",
        "shadow_o.o",
        "shadow_dll.dll",
        "shadow_bundle.bundle",
        ".so",
        ".o",
    ];
    let entry: Vec<_> = requests
        .iter()
        .map(|request| format!("require_relative '{request}'"))
        .collect();
    std::fs::write(root.join("entry.rb"), entry.join("\n")).unwrap();
    let files = resolve_with(&root, &["entry.rb"], (32, usize::MAX));
    let folds_case = cfg!(windows) && root.join("upper.RB").is_file();
    let expected_lines = if folds_case { 11 } else { 10 };
    assert_eq!(
        outcome(&files),
        ((1..=expected_lines).collect::<Vec<_>>(), vec![])
    );
    let targets: Vec<_> = files
        .dependencies
        .iter()
        .map(|edge| {
            edge.target
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let mut expected = vec![
        "checkout.v2.rb",
        "config.local.rb",
        if cfg!(windows) {
            "trailing.rb"
        } else {
            "trailing..rb"
        },
        "helper.rb",
        "plain.rb",
        "free.so.rb",
        "free.o.rb",
        "free.dll.rb",
        "free.bundle.rb",
        ".rb",
    ];
    if folds_case {
        expected.push("upper.rb");
    }
    assert_eq!(targets, expected);
}

/// Explicit requests expand their paths before Ruby appends the selected suffix.
#[test]
fn explicit_requests_expand_before_suffix_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    std::fs::create_dir(root.join("helpers.rb")).unwrap();
    for path in [
        "helpers.rb/.rb",
        "helpers.rb.rb",
        "helper.rb",
        "trailing.rb",
        "trailing..rb",
    ] {
        std::fs::write(root.join(path), "").unwrap();
    }
    for (request, expected) in [
        ("./helpers.rb/", "helpers.rb.rb"),
        ("./missing/../helper", "helper.rb"),
        ("helpers.rb/", "helpers.rb/.rb"),
        (
            "./trailing.",
            if cfg!(windows) {
                "trailing.rb"
            } else {
                "trailing..rb"
            },
        ),
        ("trailing.", "trailing..rb"),
    ] {
        let target = request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            request,
            &mut WorkBudget::new(10),
        )
        .unwrap();
        assert_eq!(target, Some(root.join(expected)), "{request}");
    }
}

/// Direct requests check the original spelling, while suffix and load-path searches expand first.
#[test]
fn require_probes_the_path_selected_by_ruby() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    for file in ["helper.rb", "native.so", "native.so.rb"] {
        std::fs::write(root.join(file), "").unwrap();
    }
    std::fs::create_dir(root.join("present")).unwrap();
    let raw_native_exists = root.join("missing/../native.so").is_file();
    for (request, expected) in [
        ("./present/../helper.rb", Some("helper.rb")),
        (
            "./missing/../helper.rb",
            cfg!(windows).then_some("helper.rb"),
        ),
        ("./missing/../helper", Some("helper.rb")),
        ("missing/../helper.rb", Some("helper.rb")),
        ("missing/../helper", Some("helper.rb")),
        (
            "./missing/../native.so",
            (!raw_native_exists).then_some("native.so.rb"),
        ),
        ("missing/../native.so", None),
    ] {
        let target = request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            request,
            &mut WorkBudget::new(12),
        )
        .unwrap();
        assert_eq!(target, expected.map(|file| root.join(file)), "{request}");
    }
    std::fs::write(
        root.join("entry.rb"),
        "require_relative 'missing/../helper.rb'",
    )
    .unwrap();
    let files = resolve_with(&root, &["entry.rb"], (4, 1024));
    assert_eq!(outcome(&files), (vec![1], Vec::new()));
    assert_eq!(files.dependencies[0].target, root.join("helper.rb"));
}

/// A successful original probe selects Ruby’s lexically expanded file across a symlink and parent.
#[cfg(unix)]
#[test]
fn explicit_source_probe_returns_the_expanded_target() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    std::fs::create_dir_all(root.join("other/child")).unwrap();
    std::os::unix::fs::symlink(root.join("other/child"), root.join("link")).unwrap();
    let request = "./link/../helper.rb";
    let resolve = || {
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            request,
            &mut WorkBudget::new(8),
        )
        .unwrap()
    };
    std::fs::write(root.join("helper.rb"), "").unwrap();
    assert_eq!(resolve(), None);
    std::fs::write(root.join("other/helper.rb"), "").unwrap();
    assert_eq!(resolve(), Some(root.join("helper.rb")));
    use std::os::unix::fs::PermissionsExt;
    let original = root.join("other/helper.rb");
    std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A privileged test process can still open mode-zero files, just as Ruby can.
    if std::fs::File::open(&original).is_err() {
        assert_eq!(resolve(), None);
        let bases = [root.join("other"), root.clone()];
        assert_eq!(
            request_target(
                source_roots(&root, None, &[], &[]),
                &bases,
                "helper",
                &mut WorkBudget::new(8)
            )
            .unwrap(),
            Some(root.join("helper.rb"))
        );
    }
    std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::remove_file(root.join("helper.rb")).unwrap();
    assert_eq!(resolve(), None);
}

/// A relative load expands dot components against the caller's actual directory.
#[cfg(unix)]
#[test]
fn relative_loads_follow_the_actual_caller() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    for name in ["app", "links"] {
        std::fs::create_dir(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("helper.rb"), "").unwrap();
    }
    let caller = root.join("app/entry.rb");
    std::fs::write(&caller, "require_relative 'missing/../helper'").unwrap();
    std::os::unix::fs::symlink(&caller, root.join("links/entry.rb")).unwrap();
    let files = resolve_with(&root, &["links/entry.rb"], (4, 1024));
    assert_eq!(outcome(&files), (vec![1], Vec::new()));
    assert_eq!(files.dependencies[0].target, root.join("app/helper.rb"));
}

/// A native library in any searched base shadows a `.rb` fallback in a later one, as Ruby
/// searches every load path for a native library first.
#[test]
fn a_native_candidate_in_any_base_shadows_the_ruby_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let (first, second) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::write(second.join("x.so.rb"), "X = 1\n").unwrap();
    let bases = [first.clone(), second.clone()];
    let mut probes = WorkBudget::new(MAX_DEPENDENCY_CANDIDATE_PROBES);
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            &bases,
            "x.so",
            &mut probes
        )
        .unwrap(),
        Some(second.join("x.so.rb"))
    );
    std::fs::write(first.join("x.bundle"), "not a library\n").unwrap();
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            &bases,
            "x.so",
            &mut probes
        )
        .unwrap(),
        None
    );
    // A non-native request ignores native files entirely.
    std::fs::write(second.join("y.v2.rb"), "Y = 1\n").unwrap();
    std::fs::write(first.join("y.bundle"), "not a library\n").unwrap();
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            &bases,
            "y.v2",
            &mut probes
        )
        .unwrap(),
        Some(second.join("y.v2.rb"))
    );
}

/// A skipped Ruby file leaves the skipped list exactly when the graph admits a load of it:
/// directly, through `rubyLoadPaths`, or transitively. A load refused by the budget, nested
/// inside a method, or absent leaves the file skipped.
#[test]
fn admitted_loads_remove_files_from_the_skipped_list() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["lib"]}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("entry.rb"),
        "require_relative 'a'\nrequire 'k'\ndef m\n  require_relative 'd'\nend\n",
    )
    .unwrap();
    std::fs::write(
        root.join("a.rb"),
        "require_relative 'c'\nrequire_relative 'g'\n",
    )
    .unwrap();
    for name in ["c.rb", "g.rb", "d.rb", "h.rb", "lib/k.rb"] {
        std::fs::write(root.join(name), "VALUE = 1\n").unwrap();
    }
    let config = Config::load(&root, Default::default()).unwrap();
    let ruby = |name: &str| SourceFile {
        path: root.join(name),
        language: crate::ruby::RUBY,
    };
    let mut files = DiscoveredFiles {
        definitions: vec![ruby("entry.rb")],
        skipped_definitions: ["a.rb", "c.rb", "g.rb", "d.rb", "h.rb", "lib/k.rb"]
            .map(ruby)
            .to_vec(),
        ..DiscoveredFiles::default()
    };
    // Three dependency-only files fit: `a`, `k` (through the load path) and `c` (loaded by
    // `a`); `g` is the fourth and is refused.
    resolve_graph(
        &config,
        &ExcludeSet::default(),
        &mut files,
        (3, usize::MAX),
        MAX_DEPENDENCY_CANDIDATE_PROBES,
        MAX_PROJECT_METADATA_BYTES,
    )
    .unwrap();
    let skipped: Vec<_> = files
        .skipped_definitions
        .iter()
        .map(|file| {
            file.path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(skipped, ["g.rb", "d.rb", "h.rb"]);
    assert_eq!(files.dependency_gaps.len(), 1);
    assert_eq!(files.definitions.len(), 4);
}

/// An unreadable selected file skips only its own loads; the graph keeps resolving.
#[cfg(unix)]
#[test]
fn an_unreadable_selected_file_loses_only_its_own_loads() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::write(root.join("helper.rb"), "HELPER = 1\n").unwrap();
    std::fs::write(root.join("locked.rb"), "require_relative 'helper'\n").unwrap();
    std::fs::write(root.join("open.rb"), "\nrequire_relative 'helper'\n").unwrap();
    std::fs::set_permissions(
        root.join("locked.rb"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    // Root ignores file modes, so `locked.rb` stays readable and its line-1 load resolves too.
    let readable = std::fs::read(root.join("locked.rb")).is_ok();
    let expected_edges: Vec<usize> = [1, 2]
        .into_iter()
        .filter(|line| readable || *line == 2)
        .collect();
    let files = resolve_with(&root, &["locked.rb", "open.rb"], (8, usize::MAX));
    std::fs::set_permissions(
        root.join("locked.rb"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    // Discovery records no error; `open.rb` still resolves its load on line 2.
    assert!(files.errors.is_empty(), "{:?}", files.errors);
    assert_eq!(outcome(&files), (expected_edges, vec![]));
}

/// Limit numbers read like the documented table.
#[test]
fn limits_are_worded_like_the_documentation() {
    assert_eq!(grouped(0), "0");
    assert_eq!(grouped(999), "999");
    assert_eq!(grouped(1_024), "1,024");
    assert_eq!(grouped(1_234_567), "1,234,567");
    assert_eq!(byte_limit(64 << 20), "64 MiB");
    assert_eq!(byte_limit(15), "15-byte");
    assert_eq!(byte_limit((1 << 20) + 1), "1,048,577-byte");
}

/// Misses in an earlier Ruby source consume the same probe allowance as later sources.
#[test]
fn source_enumeration_ruby_counts_missing_candidates_across_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::write(
        root.join("first.rb"),
        "require_relative 'present'\nrequire_relative 'missing'\n",
    )
    .unwrap();
    std::fs::write(root.join("second.rb"), "require_relative 'later'\n").unwrap();
    for file in ["present.rb", "later.rb"] {
        std::fs::write(root.join(file), "# local dependency\n").unwrap();
    }
    let per_request = if cfg!(windows) { 2 } else { 1 };
    for (limit, complete) in [(3 * per_request, true), (2 * per_request, false)] {
        let files = resolve_with_probes(&root, &["first.rb", "second.rb"], (4, 1024), limit);
        let targets: Vec<_> = files
            .dependencies
            .iter()
            .map(|edge| edge.target.clone())
            .collect();
        if complete {
            assert_eq!(targets, [root.join("present.rb"), root.join("later.rb")]);
            assert!(files.dependency_gaps.is_empty());
        } else {
            assert_eq!(targets, [root.join("present.rb")]);
            let gap = files.dependency_gaps.first().unwrap();
            assert_eq!(files.dependency_gaps.len(), 1);
            assert_eq!(gap.location.path, root.join("second.rb"));
            assert_eq!(
                gap.reason,
                format!("dependency resolution exceeds the {limit}-candidate probe limit")
            );
        }
    }
}

/// Native-suffix probing consumes allowance before the Ruby source fallback is tried.
#[test]
fn source_enumeration_ruby_native_probe_precedes_source_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let fallback = root.join("example.so.rb");
    std::fs::write(&fallback, "# source fallback\n").unwrap();
    for (limit, expected) in [
        (5, Ok(Some(fallback.clone()))),
        (
            4,
            Err("dependency resolution exceeds the 4-candidate probe limit"),
        ),
    ] {
        let mut probes = WorkBudget::new(limit);
        let actual = request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "example.so",
            &mut probes,
        );
        assert_eq!(
            actual.map_err(|error| error.to_string()),
            expected.map_err(str::to_owned)
        );
    }
}

/// Exhausting the alias probe allowance refuses the configured assertion providers as a whole.
#[test]
fn source_enumeration_ruby_bounds_configured_assertion_aliases() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let provider = root.join("provider.rb");
    std::fs::write(&provider, "# configured provider\n").unwrap();
    let names = ["provider".to_owned(), "missing".to_owned()];
    use crate::ruby::{RubySession, RUBY, RUBY_ADAPTER};
    use crate::source_adapter::{
        SourceAdapter, SourceExtractionSession, UncertaintyCause, UncertaintyScope,
    };

    let available = ["provider", "missing", provider.to_str().unwrap()];
    for (probe_limit, aliases, expected_message) in [
        (2, available.as_slice(), None),
        (1, &[][..], Some("Ruby assertion-provider provenance is incomplete: dependency resolution exceeds the 1-candidate probe limit")),
    ] {
        let mut session = SourceExtractionSession::default();
        let state = session.state::<RubySession>().unwrap();
        *state = RubySession::with_assertion_probe_limit(
        Some(&root),
        &names,
        probe_limit,
        &[],
        &[],
        None,
    );
        assert_eq!(state.assertion_modules, aliases);
        let finalized = RUBY_ADAPTER.finalize_session(&mut session).unwrap();
        if let Some(message) = expected_message {
            let [notice] = finalized.uncertainties.as_slice() else {
                panic!("expected one assertion-provider notice, got {:?}", finalized.uncertainties);
            };
            assert_eq!(notice.scope, UncertaintyScope::Registry(RUBY));
            assert_eq!(notice.cause, UncertaintyCause::Source);
            assert_eq!(notice.message, message);
        } else {
            assert!(finalized.uncertainties.is_empty());
        }
    }
}

/// Optional request evidence is bounded and shares its text with the extraction session.
#[test]
fn mixin_request_metadata_keeps_edges_at_the_byte_limit() {
    use crate::ruby::RUBY_ADAPTER;
    use crate::source_adapter::{SourceAdapter, SourceExtractionSession};

    let dir = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(dir.path()).unwrap();
    let entry = SourceFile {
        path: root.join("entry.rb"),
        language: crate::ruby::RUBY,
    };
    std::fs::write(
        &entry.path,
        "require_relative 'first'\nrequire_relative 'later'\nclass Receiver; include Helper; end\nGiven('same') { first() }; Then('same') { second() }",
    )
    .unwrap();
    std::fs::write(root.join("first.rb"), "module Helper; end\n").unwrap();
    std::fs::write(root.join("later.rb"), "module OtherHelper; end\n").unwrap();
    let config = Config::load(&root, Default::default()).unwrap();
    let one_request = 2 * size_of::<usize>()
        + size_of::<SourceLoadRequest>()
        + literal_string("'first'").unwrap().capacity();
    for (limit, expected) in [
        (0, 0),
        (one_request - 1, 0),
        (one_request, 1),
        (2 * one_request, 2),
    ] {
        let mut files = DiscoveredFiles {
            definitions: vec![entry.clone()],
            ..DiscoveredFiles::default()
        };
        resolve_graph(
            &config,
            &ExcludeSet::default(),
            &mut files,
            (2, 1024),
            1024,
            limit,
        )
        .unwrap();
        assert_eq!(outcome(&files), (vec![1, 2], Vec::new()));
        let mut session =
            SourceExtractionSession::for_config(&config).with_dependencies(&files.dependencies);
        let copied = session.dependency_edges();
        let stored =
            |edge: &SourceDependency| matches!(edge.request, LoadRequestEvidence::Recorded(_));
        assert_eq!(
            files
                .dependencies
                .iter()
                .filter(|edge| stored(edge))
                .count(),
            expected
        );
        for (original, copied) in files.dependencies.iter().zip(copied) {
            assert_eq!(stored(original), stored(&copied));
            match (&original.request, &copied.request) {
                (
                    LoadRequestEvidence::Recorded(original),
                    LoadRequestEvidence::Recorded(copied),
                ) => {
                    assert!(Arc::ptr_eq(original, copied));
                }
                (LoadRequestEvidence::BudgetExceeded, LoadRequestEvidence::BudgetExceeded) => {}
                _ => panic!("cloning lost request evidence"),
            }
        }

        RUBY_ADAPTER
            .prepare_session(&files.definitions, &mut session)
            .unwrap();
        let mut definitions = Vec::new();
        for file in &files.definitions {
            let source = std::fs::read_to_string(&file.path).unwrap();
            definitions.extend(
                RUBY_ADAPTER
                    .extract_with_session(&source, file, &mut session)
                    .unwrap()
                    .definitions,
            );
        }
        let finalized = session
            .finalize(&files.definitions, &mut definitions)
            .unwrap();
        let complete = expected == 2;
        assert_eq!(definitions.len(), if complete { 2 } else { 0 }, "{limit}");
        assert_eq!(
            finalized.uncertainties.is_empty(),
            complete,
            "{finalized:?}"
        );
        if !complete {
            assert!(
                finalized.uncertainties.iter().any(|issue| issue
                    .message
                    .contains("source proof exceeded its mixin request metadata byte limit")),
                "{finalized:?}"
            );
        }
    }
}

/// Windows path components cannot replace the established drive or select a stream.
#[cfg(windows)]
#[test]
fn ruby_windows_load_path_normalization() {
    for (request, expected) in [
        (r"C:\suite\nested\..\helper.rb", Some(r"C:\suite\helper.rb")),
        (r"C:\suite\helper.v2", Some(r"C:\suite\helper.v2")),
        (r"C:\suite\helper.", Some(r"C:\suite\helper")),
        (r"C:\suite\helper./", Some(r"C:\suite\helper")),
        (
            r"\\server\share\dir\..\helper./",
            Some(r"\\server\share\helper"),
        ),
        (r"C:\suite\nested\C:\helper.rb", None),
        (r"C:\suite\nested\D:helper.rb", None),
        (r"C:\suite\nested\helper.rb:stream", None),
    ] {
        assert_eq!(
            lexical_load_path(Path::new(request)).as_deref(),
            expected.map(Path::new),
            "{request}"
        );
    }
}

/// CRuby selects the suffix after looking up the caller-relative final name on Windows.
#[cfg(windows)]
#[test]
fn windows_relative_source_selects_rubys_filename() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let Some(Component::Prefix(prefix)) = root.components().next() else {
        panic!("expected a temporary directory on a drive");
    };
    let std::path::Prefix::Disk(drive) = prefix.kind() else {
        panic!("expected a plain temporary drive");
    };
    // A dotfile still has an extension for CRuby's short-name check.
    std::fs::write(root.join(".bundle"), "").unwrap();
    std::fs::write(root.join(".BUNDLE.rb"), "").unwrap();
    std::fs::write(root.join("entry.rb"), "require_relative '.BUNDLE'").unwrap();
    let files = resolve_with(&root, &["entry.rb"], (2, 1024));
    assert_eq!(outcome(&files), (vec![1], vec![]));
    assert_eq!(files.dependencies[0].target, root.join(".BUNDLE.rb"));
    for (folder, filename, expected) in [
        ("lower", "helper.rb", "helper.rb"),
        ("upper", "HELPER.RB", "HELPER.RB.rb"),
        ("long", "longerhelpername.rb", "longerhelpername.rb.rb"),
    ] {
        let parent = root.join(folder);
        std::fs::create_dir(&parent).unwrap();
        for file in [filename.to_string(), format!("{filename}.rb")] {
            std::fs::write(parent.join(file), "# selected source").unwrap();
        }
        let drive = char::from(drive);
        let invalid = format!("{drive}:{}", parent.join(filename).display());
        std::fs::write(
            parent.join("entry.rb"),
            format!("require_relative '{}'", invalid.replace('\\', "/")),
        )
        .unwrap();
        let entry = format!("{folder}/entry.rb");
        assert!(resolve_with(&root, &[&entry], (2, 1024))
            .dependencies
            .is_empty());
        let upper = filename.to_uppercase();
        let uppercase_target = parent.join(&upper).is_file().then_some(expected);
        let exact_target = if filename.ends_with(".rb") {
            filename
        } else {
            expected
        };
        for (request, target) in [
            (filename.to_owned(), Some(exact_target)),
            (upper.clone(), uppercase_target),
            (format!("{upper}/"), uppercase_target),
            (
                format!("{}:{upper}", drive.to_ascii_lowercase()),
                uppercase_target,
            ),
        ] {
            std::fs::write(
                parent.join("entry.rb"),
                format!("require_relative '{request}'"),
            )
            .unwrap();
            let files = resolve_with(&root, &[&entry], (2, 1024));
            let targets: Vec<_> = files
                .dependencies
                .into_iter()
                .map(|edge| edge.target)
                .collect();
            let expected: Vec<_> = target
                .into_iter()
                .map(|name| canonical_platform_path(&parent.join(name)).unwrap())
                .collect();
            assert_eq!(targets, expected, "{request}");
        }
    }
}

/// Windows only admits files that Ruby can open with its read/write sharing contract.
#[cfg(windows)]
#[test]
fn windows_loads_skip_unreadable_native_candidates() {
    use std::os::windows::fs::OpenOptionsExt;
    use winsafe::co::{ACCESS_RIGHTS, FILE_SHARE, GENERIC};

    let temp = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(temp.path()).unwrap();
    let native = root.join(".so");
    let fallback = root.join(".so.rb");
    let keep = root.join("keep.rb");
    for path in [&native, &fallback, &keep] {
        std::fs::write(path, "").unwrap();
    }
    std::fs::write(
        root.join("entry.rb"),
        "require_relative '.so'\nrequire_relative 'keep'",
    )
    .unwrap();
    let targets = || {
        let files = resolve_with(&root, &["entry.rb"], (4, 1024));
        assert!(files.dependency_gaps.is_empty());
        files
            .dependencies
            .into_iter()
            .map(|edge| edge.target)
            .collect::<Vec<_>>()
    };
    let provider =
        || configured_provider_path(&root, ".so", &mut WorkBudget::new(5), &[], &[], None).unwrap();
    let shared = FILE_SHARE::READ | FILE_SHARE::WRITE | FILE_SHARE::DELETE;
    for (access, sharing) in [
        (GENERIC::WRITE.raw(), 0),
        (ACCESS_RIGHTS::DELETE.raw(), shared.raw()),
    ] {
        let mut options = std::fs::File::options();
        options.access_mode(access).share_mode(sharing);
        let handle = options.open(&native).unwrap();
        assert_eq!(targets(), [fallback.clone(), keep.clone()]);
        assert_eq!(provider().as_ref(), Some(&fallback));
        drop(handle);
        assert_eq!(targets().as_slice(), std::slice::from_ref(&keep));
        assert_eq!(provider(), None);
        let source_handle = options.open(&keep).unwrap();
        assert_eq!(targets(), Vec::<PathBuf>::new());
        assert_eq!(
            configured_provider_path(&root, "keep.rb", &mut WorkBudget::new(1), &[], &[], None)
                .unwrap(),
            None
        );
        drop(source_handle);
    }
}

/// An unsupported search candidate consumes the same allowance as a missing file.
#[cfg(windows)]
#[test]
fn windows_source_lookup_charges_refused_candidates() {
    let root = PathBuf::from(r"C:\suite");
    for request in ["bad:name", "bad:name.rb", "bad:name.so"] {
        let mut probes = WorkBudget::new(0);
        let result = request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            request,
            &mut probes,
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "dependency resolution exceeds the 0-candidate probe limit",
            "{request}"
        );
    }
}

/// A same-drive bare require searches the configured bases before accepting a source.
#[cfg(windows)]
#[test]
fn windows_drive_relative_require_uses_ordered_load_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(temp.path()).unwrap();
    let Some(Component::Prefix(prefix)) = root.components().next() else {
        panic!("expected a temporary drive");
    };
    let std::path::Prefix::Disk(letter) = prefix.kind() else {
        panic!("expected a plain drive");
    };
    let drive = char::from(letter);
    let first = root.join("first");
    let second = root.join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    for path in [
        root.join("helper.rb"),
        second.join("helper.rb"),
        second.join("HELPER.RB.rb"),
    ] {
        std::fs::write(path, "").unwrap();
    }
    let bases = [first.clone(), second.clone()];
    for (request, expected) in [
        (format!("{drive}:helper"), "helper.rb"),
        (
            format!("{}:helper.rb", drive.to_ascii_lowercase()),
            "helper.rb",
        ),
        (format!("{drive}:HELPER.RB"), "HELPER.RB.rb"),
        (format!("{drive}:missing/../helper"), "helper.rb"),
    ] {
        let found = request_target(
            source_roots(&root, None, &[], &[]),
            &bases,
            &request,
            &mut WorkBudget::new(8),
        )
        .unwrap();
        assert_eq!(
            found,
            Some(canonical_platform_path(&second.join(expected)).unwrap()),
            "{request}"
        );
    }
    std::fs::write(first.join("helper.rb"), "").unwrap();
    let request = format!("{drive}:helper");
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            &bases,
            &request,
            &mut WorkBudget::new(8)
        )
        .unwrap(),
        Some(first.join("helper.rb"))
    );
    let other = if drive.eq_ignore_ascii_case(&'Z') {
        'Y'
    } else {
        'Z'
    };
    let unknown = PathBuf::from(format!("{other}:/other"));
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            &[unknown, second],
            &request,
            &mut WorkBudget::new(8)
        )
        .unwrap(),
        None
    );
}

/// An unknown search base can hide a source or take precedence over the native fallback.
#[test]
fn unknown_load_bases_preserve_ruby_search_order() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let source = root.join("helper.rb");
    let native = root.join("helper.so");
    std::fs::write(&source, "").unwrap();
    std::fs::write(root.join("helper.so.rb"), "").unwrap();
    for (suffix, paths, expected) in [
        (FeatureSuffix::Ruby, [None, Some(source.clone())], None),
        (
            FeatureSuffix::Ruby,
            [Some(source.clone()), None],
            Some(source),
        ),
        (FeatureSuffix::Native, [Some(native), None], None),
    ] {
        let target = find_request_target(
            source_roots(&root, None, &[], &[]),
            suffix,
            paths.into_iter(),
            false,
            &mut WorkBudget::new(10),
        )
        .unwrap();
        assert_eq!(target, expected);
    }
}

/// Ordinary require uses the runtime home, whereas caller-relative loads keep a literal tilde.
#[test]
fn home_relative_requires_do_not_select_search_path_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(temp.path()).unwrap();
    for folder in ["~", "~unknown"] {
        std::fs::create_dir(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("helper.rb"), "").unwrap();
    }
    std::fs::write(root.join("helper.rb"), "").unwrap();
    std::fs::write(root.join(".cuke-dedup.json"), r#"{"rubyLoadPaths":["."]}"#).unwrap();
    for (request, expected) in [
        ("~/helper", None),
        ("~/../helper", None),
        ("~unknown/helper", None),
        ("./~/helper", Some(root.join("~/helper.rb"))),
        ("helper", Some(root.join("helper.rb"))),
    ] {
        std::fs::write(root.join("entry.rb"), format!("require '{request}'")).unwrap();
        let files = resolve_with(&root, &["entry.rb"], (2, 1024));
        let targets: Vec<_> = files
            .dependencies
            .into_iter()
            .map(|edge| edge.target)
            .collect();
        assert_eq!(
            targets,
            expected.into_iter().collect::<Vec<_>>(),
            "{request}"
        );
    }
    std::fs::write(root.join("entry.rb"), "require_relative '~/helper'").unwrap();
    let files = resolve_with(&root, &["entry.rb"], (2, 1024));
    assert_eq!(outcome(&files), (vec![1], vec![]));
    assert_eq!(files.dependencies[0].target, root.join("~/helper.rb"));
}

/// A canonical extended-length checkout keeps its directory name when selecting Ruby sources.
#[cfg(windows)]
#[test]
fn windows_inherited_verbatim_roots_preserve_ruby_sources() {
    let temp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("suite ").join("repo");
    let ordinary = base.join("suite").join("repo");
    for dir in [&root, &ordinary] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("helper.rb"), "").unwrap();
        std::fs::write(dir.join("HELPER.RB.rb"), "").unwrap();
    }
    assert_eq!(canonical_platform_path(&root).unwrap(), root);
    for (request, name) in [
        ("helper", "helper.rb"),
        ("missing/../helper", "helper.rb"),
        ("helper.", "helper.rb"),
        ("helper.rb/", "helper.rb"),
        ("HELPER.RB", "HELPER.RB.rb"),
    ] {
        std::fs::write(
            root.join("entry.rb"),
            format!("require_relative '{request}'"),
        )
        .unwrap();
        let files = resolve_with(&root, &["entry.rb"], (2, 1024));
        assert_eq!(outcome(&files), (vec![1], vec![]), "{request}");
        assert_eq!(files.dependencies[0].target, root.join(name), "{request}");
    }
    std::fs::write(root.join("native.so.rb"), "").unwrap();
    for (request, expected) in [
        ("./helper.rb", "helper.rb"),
        ("./missing/../helper.rb", "helper.rb"),
        ("./native.so", "native.so.rb"),
    ] {
        let target = request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            request,
            &mut WorkBudget::new(12),
        )
        .unwrap();
        assert_eq!(target, Some(root.join(expected)), "{request}");
    }
    std::fs::write(root.join("native.so"), "").unwrap();
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "./native.so",
            &mut WorkBudget::new(12)
        )
        .unwrap(),
        None
    );
    std::fs::create_dir(root.join("helpers.rb")).unwrap();
    std::fs::write(root.join("helpers.rb/.rb"), "").unwrap();
    let nested = request_target(
        source_roots(&root, None, &[], &[]),
        std::slice::from_ref(&root),
        "helpers.rb/",
        &mut WorkBudget::new(3),
    )
    .unwrap();
    assert_eq!(nested, Some(root.join("helpers.rb/.rb")));
    let target = request_target(
        source_roots(&root, None, &[], &[]),
        std::slice::from_ref(&root),
        "helper",
        &mut WorkBudget::new(3),
    )
    .unwrap();
    assert_eq!(target, Some(root.join("helper.rb")));
}

/// Relative library session roots retain the canonical alias of a configured assertion provider.
#[test]
fn configured_assertions_resolve_from_a_relative_session_root() {
    use crate::ruby::RubySession;
    use crate::source_adapter::SourceExtractionSession;

    let cwd = std::env::current_dir().unwrap();
    let fixture = Path::new("fixtures/ruby-parity/equivalent-handlers/module-constant-values");
    let parent_relative = Path::new("..").join(cwd.file_name().unwrap()).join(fixture);
    let provider = "providers/assertions";
    let expected =
        canonical_platform_path(&cwd.join(fixture).join("providers/assertions.rb")).unwrap();
    for root in [parent_relative, fixture.to_owned(), cwd.join(fixture)] {
        let mut session = SourceExtractionSession::with_options(&root, &[], &[provider.to_owned()]);
        let state = session.state::<RubySession>().unwrap();
        assert_eq!(
            state.assertion_modules,
            [provider, expected.to_str().unwrap()],
            "{}",
            root.display()
        );
    }
    let missing = fixture.join("absent-session-root");
    let mut session = SourceExtractionSession::with_options(&missing, &[], &[provider.to_owned()]);
    assert_eq!(
        session.state::<RubySession>().unwrap().assertion_modules,
        [provider]
    );
}

/// Both the session root and a configured provider path retain their filesystem identities.
#[cfg(unix)]
#[test]
fn configured_provider_aliases_follow_filesystem_roots_and_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(temp.path()).unwrap();
    let actual = root.join("actual");
    std::fs::create_dir_all(actual.join("child")).unwrap();
    std::os::unix::fs::symlink(actual.join("child"), root.join("alias")).unwrap();
    for directory in [&root, &actual] {
        std::fs::write(directory.join("provider.rb"), "").unwrap();
    }
    for (base, specifier) in [
        (root.join("alias/.."), "provider"),
        (root.clone(), "alias/../provider"),
        (root.clone(), "alias/../provider.rb"),
    ] {
        let mut session = crate::source_adapter::SourceExtractionSession::with_options(
            &base,
            &[],
            &[specifier.to_owned()],
        );
        let provider = actual.join("provider.rb");
        let state = session.state::<crate::ruby::RubySession>().unwrap();
        assert_eq!(
            state.assertion_modules,
            [specifier, provider.to_str().unwrap()],
            "{base:?} {specifier}"
        );
    }
}

/// Configured aliases permit a source fallback only after the native candidates have been checked.
#[test]
fn configured_provider_paths_skip_native_libraries() {
    let temp = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(temp.path()).unwrap();
    let fallback = root.join("provider.so.rb");
    std::fs::write(&fallback, "").unwrap();
    let error = configured_provider_path(
        &root,
        "provider.so",
        &mut WorkBudget::new(4),
        &[],
        &[],
        None,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "dependency resolution exceeds the 4-candidate probe limit"
    );
    assert_eq!(
        configured_provider_path(
            &root,
            "provider.so",
            &mut WorkBudget::new(5),
            &[],
            &[],
            None
        )
        .unwrap(),
        Some(fallback)
    );
    std::fs::write(root.join("provider.dll"), "").unwrap();
    assert_eq!(
        configured_provider_path(
            &root,
            "provider.so",
            &mut WorkBudget::new(5),
            &[],
            &[],
            None
        )
        .unwrap(),
        None
    );
}

/// Configured aliases resolve files from the project that owns the provider configuration.
#[test]
fn configured_aliases_require_an_admitted_source() {
    let temp = tempfile::tempdir().unwrap();
    let parent = canonical_platform_path(temp.path()).unwrap();
    let project = parent.join("project");
    let library = parent.join("library");
    for dir in [&project, &library] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("support.rb"), "").unwrap();
    }
    for (request, expected) in [
        ("support.rb", Some(project.join("support.rb"))),
        ("missing", None),
        ("../library/support.rb", None),
    ] {
        assert_eq!(
            configured_provider_path(&project, request, &mut WorkBudget::new(4), &[], &[], None)
                .unwrap(),
            expected
        );
    }
}

/// Search precedence distinguishes an unavailable library from one outside the selected roots.
#[test]
fn ruby_candidate_precedence_uses_the_selected_roots() {
    let temp = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(temp.path()).unwrap();
    let project = root.join("project");
    let library = root.join("library");
    let empty = project.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir(&library).unwrap();
    for base in [&project, &library] {
        std::fs::write(base.join("support.rb"), "").unwrap();
    }
    let sources = [library.clone()];
    for (paths, allowed, expected) in [
        (
            [empty, project.clone()],
            &[][..],
            Some(project.join("support.rb")),
        ),
        ([library.clone(), project.clone()], &[][..], None),
        (
            [library.clone(), project.clone()],
            sources.as_slice(),
            Some(library.join("support.rb")),
        ),
    ] {
        let resolved = request_target(
            source_roots(&project, None, allowed, &[]),
            &paths,
            "support",
            &mut WorkBudget::new(4),
        );
        assert_eq!(within_roots(resolved).unwrap(), expected);
    }
}

/// A separately selected library can supply a source through either spelling of a local link.
#[cfg(unix)]
#[test]
fn ruby_relative_library_links_preserve_the_selected_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let project = root.join("project");
    let first = root.join("first");
    let second = root.join("second");
    for base in [&project, &first, &second] {
        std::fs::create_dir(base).unwrap();
    }
    let source = second.join("source.rb");
    std::fs::write(&source, "").unwrap();
    for (name, target) in [
        ("relative.rb", Path::new("../second/source.rb")),
        ("absolute.rb", source.as_path()),
    ] {
        std::os::unix::fs::symlink(target, first.join(name)).unwrap();
        for (approved, wanted) in [
            (vec![first.clone()], None),
            (vec![first.clone(), second.clone()], Some(source.clone())),
        ] {
            let resolved = request_target(
                source_roots(&project, None, &approved, &[]),
                std::slice::from_ref(&first),
                name,
                &mut WorkBudget::new(4),
            );
            assert_eq!(within_roots(resolved).unwrap(), wanted, "{name}");
        }
    }
}

/// Alternate casing is accepted precisely when the filesystem identifies the selected directory.
#[test]
fn ruby_source_roots_follow_filesystem_case_identity() {
    let dir = tempfile::tempdir().unwrap();
    let parent = canonical_platform_path(dir.path()).unwrap();
    let root = parent.join("Suite");
    let alternate = parent.join("suite");
    std::fs::create_dir(&root).unwrap();
    let source = root.join("steps.rb");
    std::fs::write(&source, "").unwrap();
    let same = alternate.is_dir();
    if !same {
        std::fs::create_dir(&alternate).unwrap();
        std::fs::write(alternate.join("steps.rb"), "").unwrap();
    }
    let request = alternate.join("steps.rb");
    let actual = configured_provider_path(
        &root,
        request.to_str().unwrap(),
        &mut WorkBudget::new(4),
        &[],
        &[],
        None,
    )
    .unwrap();
    assert_eq!(actual, same.then_some(source));
}

/// File lookup uses the spelling returned by the filesystem when paths differ only in case.
#[test]
fn source_identity_matches_the_stored_filename() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let stored = root.join("Helper.rb");
    std::fs::write(&stored, "").unwrap();
    let alias = root.join("HELPER.rb");
    #[cfg(unix)]
    if !alias.exists() {
        std::os::unix::fs::symlink(&stored, &alias).unwrap();
    }
    let expected = canonical_platform_path(&alias).ok();
    let target =
        configured_provider_path(&root, "HELPER.rb", &mut WorkBudget::new(3), &[], &[], None)
            .unwrap();
    assert_eq!(target, expected);
}

/// Win32 expands canceled components before resolving ordinary configured provider aliases.
#[cfg(windows)]
#[test]
fn windows_provider_lookup_expands_ordinary_components() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let source = root.join("provider.rb");
    std::fs::write(&source, "").unwrap();
    for specifier in ["absent/../provider", "absent/../provider.rb"] {
        assert_eq!(
            configured_provider_path(&root, specifier, &mut WorkBudget::new(4), &[], &[], None)
                .unwrap(),
            Some(source.clone())
        );
    }
}

/// Extended source paths retain both a specially named root and an ordinary or special descendant.
#[cfg(windows)]
#[test]
fn windows_verbatim_descendants_keep_their_directory_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join("suite ");
    std::fs::create_dir(&root).unwrap();
    for name in ["support", "support ", "support."] {
        let library = root.join(name);
        std::fs::create_dir(&library).unwrap();
        let source = library.join("helper.rb");
        std::fs::write(&source, "").unwrap();
        let provider = source.to_str().unwrap();
        assert_eq!(
            configured_provider_path(&root, provider, &mut WorkBudget::new(4), &[], &[], None)
                .unwrap(),
            Some(source)
        );
    }
}

/// A name the filesystem cannot store misses its candidate; later loads keep resolving.
#[cfg(unix)]
#[test]
fn oversized_candidate_names_miss_and_keep_later_loads() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("first")).unwrap();
    std::fs::create_dir_all(root.join("second")).unwrap();
    std::fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["first","second"]}"#,
    )
    .unwrap();
    let long = "a".repeat(300);
    std::fs::write(
        root.join("entry.rb"),
        format!("require '{long}/helper'\nrequire 'helper'\ndef m\nend\n"),
    )
    .unwrap();
    std::fs::write(root.join("second/helper.rb"), "HELPER = 1\n").unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [2]);
}

/// A looping symlink inside a load directory misses its candidate for later directories.
#[cfg(unix)]
#[test]
fn contained_symlink_loops_permit_later_candidates() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("first")).unwrap();
    std::fs::create_dir_all(root.join("second")).unwrap();
    std::fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["first","second"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("entry.rb"), "require 'helper'\ndef m\nend\n").unwrap();
    std::os::unix::fs::symlink("helper.rb", root.join("first/helper.rb")).unwrap();
    std::fs::write(root.join("second/helper.rb"), "HELPER = 1\n").unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
}

/// An explicit load written through the operator-selected project alias still resolves.
#[cfg(unix)]
#[test]
fn operator_project_aliases_admit_explicit_loads() {
    let directory = tempfile::tempdir().unwrap();
    let parent = canonical_platform_path(directory.path()).unwrap();
    let target = parent.join("project");
    std::fs::create_dir_all(target.join("lib")).unwrap();
    std::fs::write(target.join("lib/helper.rb"), "HELPER = 1\n").unwrap();
    let alias = parent.join("link");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    std::fs::write(
        target.join("entry.rb"),
        format!("require '{}/lib/helper'\ndef m\nend\n", alias.display()),
    )
    .unwrap();
    let files = resolve_with(&alias, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&target.join("lib/helper.rb")).unwrap()
    );
}

/// A specifier that cannot name a Windows file misses its Ruby alias without dropping the rest.
#[cfg(windows)]
#[test]
fn non_path_provider_specifiers_keep_ruby_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let provider = root.join("provider.rb");
    std::fs::write(&provider, "").unwrap();
    assert_eq!(
        configured_provider_path(
            &root,
            "npm:custom-assertions",
            &mut WorkBudget::new(4),
            &[],
            &[],
            None
        )
        .unwrap(),
        None
    );
    assert_eq!(
        configured_provider_path(&root, "provider", &mut WorkBudget::new(4), &[], &[], None)
            .unwrap(),
        Some(provider)
    );
}

/// A provider name with an interior NUL misses its alias without clearing the configuration.
#[cfg(unix)]
#[test]
fn nul_provider_names_miss_without_clearing_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let provider = root.join("provider.rb");
    std::fs::write(&provider, "").unwrap();
    assert_eq!(
        configured_provider_path(
            &root,
            "bad\u{0}name",
            &mut WorkBudget::new(4),
            &[],
            &[],
            None
        )
        .unwrap(),
        None
    );
    assert_eq!(
        configured_provider_path(&root, "provider", &mut WorkBudget::new(4), &[], &[], None)
            .unwrap(),
        Some(provider)
    );
}

/// Source lookups honor the platform's symlink hop limit; Git inputs keep their own.
#[cfg(unix)]
#[test]
fn symlink_hops_match_the_platform_lookup_limit() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("first")).unwrap();
    std::fs::create_dir_all(root.join("second")).unwrap();
    std::fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["first","second"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("entry.rb"), "require 'helper'\ndef m\nend\n").unwrap();
    std::fs::write(root.join("second/helper.rb"), "HELPER = 1\n").unwrap();
    // A 33-hop chain resolves on Linux (limit 40) and fails with ELOOP on macOS (limit 32).
    std::fs::write(root.join("first/target.rb"), "HELPER = 1\n").unwrap();
    let mut link = root.join("first/target.rb");
    for index in (1..=32).rev() {
        let hop = root.join(format!("first/h{index}"));
        std::os::unix::fs::symlink(&link, &hop).unwrap();
        link = hop;
    }
    std::os::unix::fs::symlink(&link, root.join("first/helper.rb")).unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    let expected = if cfg!(target_os = "macos") {
        root.join("second/helper.rb")
    } else {
        root.join("first/target.rb")
    };
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&expected).unwrap()
    );
}

/// Descriptor exhaustion and uninspectable reparse points refuse their request without a gap.
#[test]
fn unwalkable_lookups_refuse_their_request_without_a_gap() {
    #[cfg(unix)]
    {
        let exhausted = anyhow::Error::new(std::io::Error::from_raw_os_error(libc::EMFILE));
        assert_eq!(within_roots(Err(exhausted)).unwrap(), None);
    }
    let reparse = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        crate::contained_read::input::UnsupportedLink,
    ));
    assert_eq!(within_roots(Err(reparse)).unwrap(), None);
    let blocked = anyhow::Error::new(std::io::Error::other(
        crate::contained_read::input::ParentUnavailable,
    ));
    assert_eq!(
        within_roots(Err(blocked)).unwrap(),
        None,
        "a blocked parent must refuse the request without a gap"
    );
    assert!(
        within_roots(Err(anyhow::anyhow!("parser produced no dependency tree"))).is_err(),
        "a work-budget error must still reach discovery's diagnostics"
    );
}

/// A symlink target that ends in a separator must name a directory, so a file target misses.
#[cfg(unix)]
#[test]
fn trailing_separator_link_targets_require_directories() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("first")).unwrap();
    std::fs::create_dir_all(root.join("second")).unwrap();
    std::fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["first","second"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("entry.rb"), "require 'helper'\ndef m\nend\n").unwrap();
    std::fs::write(root.join("first/target.rb"), "HELPER = 1\n").unwrap();
    std::os::unix::fs::symlink(root.join("first/target.rb/"), root.join("first/helper.rb"))
        .unwrap();
    std::fs::write(root.join("second/helper.rb"), "HELPER = 1\n").unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&root.join("second/helper.rb")).unwrap()
    );
}

/// A filename longer than Windows can address misses its candidate without stopping discovery.
#[cfg(windows)]
#[test]
fn oversized_windows_names_miss_without_stopping_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(dir.path()).unwrap();
    let provider = root.join("provider.rb");
    std::fs::write(&provider, "").unwrap();
    assert_eq!(
        configured_provider_path(
            &root,
            &"a".repeat(300),
            &mut WorkBudget::new(4),
            &[],
            &[],
            None
        )
        .unwrap(),
        None
    );
    assert_eq!(
        configured_provider_path(&root, "provider", &mut WorkBudget::new(4), &[], &[], None)
            .unwrap(),
        Some(provider)
    );
}

/// Resolves the selected files with an explicitly selected configuration file.
fn resolve_with_explicit_config(
    root: &Path,
    config_name: &str,
    selected: &[&str],
) -> DiscoveredFiles {
    let config = Config::load(
        root,
        crate::config::ConfigOverrides {
            config_file: Some(root.join(config_name)),
            ..Default::default()
        },
    )
    .unwrap();
    let mut files = DiscoveredFiles {
        definitions: selected
            .iter()
            .map(|name| SourceFile {
                path: root.join(name),
                language: crate::ruby::RUBY,
            })
            .collect(),
        ..DiscoveredFiles::default()
    };
    resolve_graph(
        &config,
        &ExcludeSet::default(),
        &mut files,
        (usize::MAX, usize::MAX),
        MAX_DEPENDENCY_CANDIDATE_PROBES,
        MAX_PROJECT_METADATA_BYTES,
    )
    .unwrap();
    files
}

/// A require_relative through a configured in-project alias spelling resolves to its load root.
#[cfg(unix)]
#[test]
fn configured_in_project_aliases_admit_relative_loads() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(external.path().join("lib")).unwrap();
    std::fs::write(external.path().join("lib/helper.rb"), "HELPER = 1\n").unwrap();
    std::os::unix::fs::symlink(external.path(), root.join("link")).unwrap();
    std::fs::write(root.join("cuke.json"), r#"{"rubyLoadPaths":["link/lib"]}"#).unwrap();
    std::fs::write(
        root.join("entry.rb"),
        "require_relative 'link/lib/helper'\ndef m\nend\n",
    )
    .unwrap();
    let files = resolve_with_explicit_config(&root, "cuke.json", &["entry.rb"]);
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&external.path().join("lib/helper.rb")).unwrap()
    );
}

/// Alias hops count toward the source lookup limit alongside the chain behind the alias.
#[cfg(unix)]
#[test]
fn configured_alias_hops_count_toward_the_lookup_limit() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::write(external.path().join("real.rb"), "HELPER = 1\n").unwrap();
    let mut link = external.path().join("real.rb");
    for index in (1..=39).rev() {
        let hop = external.path().join(format!("h{index}"));
        std::os::unix::fs::symlink(&link, &hop).unwrap();
        link = hop;
    }
    std::os::unix::fs::symlink(&link, external.path().join("helper.rb")).unwrap();
    let holder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(external.path(), holder.path().join("alias")).unwrap();
    std::fs::write(
        root.join("cuke.json"),
        serde_json::json!({"rubyLoadPaths": [holder.path().join("alias")]}).to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join("entry.rb"),
        format!(
            "require '{}/alias/helper'\ndef m\nend\n",
            holder.path().display()
        ),
    )
    .unwrap();
    // One alias hop plus the forty-link chain exceeds the kernel's lookup limit, so Ruby misses
    // the candidate and the resolver records no edge instead of trusting the shortened walk.
    let files = resolve_with_explicit_config(&root, "cuke.json", &["entry.rb"]);
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert!(edges.is_empty());
}

/// Lexical expansion skips interpolated requires, dot components, roots and unexpandable paths.
#[cfg(unix)]
#[test]
fn lexical_edge_requests_stay_unresolved_without_gaps() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(root.join("helper.rb"), "HELPER = 1\n").unwrap();
    std::fs::write(root.join("lib/helper.rb"), "HELPER = 1\n").unwrap();
    std::fs::write(
        root.join("entry.rb"),
        format!(
            "require \"#{{missing}}\"\nrequire_relative '././helper'\nrequire_relative 'lib/../helper'\nrequire '{}/lib/helper'\ndef m\nend\n",
            root.display()
        ),
    )
    .unwrap();
    let files = resolve_with(&root, &["entry.rb"], (8, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [2, 3, 4]);
    // A directory leaf is not a regular source: the request misses instead of erroring.
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "lib",
            &mut WorkBudget::new(4)
        )
        .unwrap(),
        None
    );
    // A parent-only spelling cannot be lexically expanded into a known candidate.
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "..",
            &mut WorkBudget::new(4)
        )
        .unwrap(),
        None
    );
}

/// The session initializer without configuration resolves no filesystem aliases.
#[cfg(unix)]
#[test]
fn session_initializer_without_config_resolves_no_aliases() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::write(root.join("provider.rb"), "PROVIDER = 1\n").unwrap();
    // The session root supplied through the symlink keeps its verified spelling for providers.
    let holder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(&root, holder.path().join("project")).unwrap();
    let alias = holder.path().join("project");
    let session =
        <crate::ruby::RubySession as crate::source_adapter::AdapterSessionState>::initialize(
            Some(&alias),
            &[],
            &[format!("{}/provider.rb", alias.display())],
        );
    assert_eq!(
        session.assertion_modules.len(),
        2,
        "the alias-derived canonical provider must resolve: {:?}",
        session.assertion_modules
    );
}

/// A missing analysis root reports the requested spelling in the access error.
#[test]
fn config_load_names_a_missing_root() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("gone");
    let error = Config::load(&missing, Default::default()).unwrap_err();
    assert!(error.to_string().contains("gone"), "{error}");
}

/// Authorized load roots admit nothing when a configured spelling cannot resolve to a directory,
/// so provider sessions stay fail-closed instead of trusting a stale configuration.
#[test]
fn authorized_load_roots_fail_closed_to_no_admission() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir(root.join("lib")).unwrap();
    std::fs::write(root.join("cuke.json"), r#"{"rubyLoadPaths":["lib"]}"#).unwrap();
    let config = Config::load(
        &root,
        crate::config::ConfigOverrides {
            config_file: Some(root.join("cuke.json")),
            ..Default::default()
        },
    )
    .unwrap();
    // A configured directory that disappears after admission resolves no load roots at all.
    std::fs::remove_dir(root.join("lib")).unwrap();
    assert!(super::authorized_load_roots(&config).is_empty());

    // A spelling that names a regular file cannot authorize a load directory.
    std::fs::write(root.join("helper.rb"), "HELPER = 1\n").unwrap();
    std::fs::write(root.join("cuke.json"), r#"{"rubyLoadPaths":["helper.rb"]}"#).unwrap();
    let config = Config::load(
        &root,
        crate::config::ConfigOverrides {
            config_file: Some(root.join("cuke.json")),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(super::authorized_load_roots(&config).is_empty());
}

/// A root-switch request whose target leaves the authorized roots stays unresolved, and an
/// explicit directory request walks to the tail and misses without erroring.
#[cfg(unix)]
#[test]
fn root_switch_and_directory_requests_stay_bounded() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(external.path().join("lib")).unwrap();
    std::fs::write(external.path().join("lib/helper.rb"), "HELPER = 1\n").unwrap();
    std::fs::write(external.path().join("helper.rb"), "HELPER = 1\n").unwrap();
    std::os::unix::fs::symlink(external.path(), root.join("link")).unwrap();
    std::fs::write(root.join("cuke.json"), r#"{"rubyLoadPaths":["link/lib"]}"#).unwrap();
    std::fs::write(
        root.join("entry.rb"),
        "require_relative 'link/lib/../helper'\ndef m\nend\n",
    )
    .unwrap();
    let files = resolve_with_explicit_config(&root, "cuke.json", &["entry.rb"]);
    // The lexical target resolves to the link destination's sibling, outside every authorized
    // root: the root-switch re-entry refuses it instead of adopting the escaped spelling.
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert!(edges.is_empty(), "expected no edges: {edges:?}");
    // An explicit directory request walks to the tail and misses without erroring.
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "./lib",
            &mut WorkBudget::new(4)
        )
        .unwrap(),
        None
    );
    // A dotted request that names a directory outright misses as a non-regular leaf.
    std::fs::create_dir(root.join("lib.rb")).unwrap();
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "./lib.rb",
            &mut WorkBudget::new(4)
        )
        .unwrap(),
        None
    );
    // A trailing-slash link target keeps its directory requirement and ends the walk on the
    // selected directory, which is not a regular source.
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::os::unix::fs::symlink("lib/", root.join("lnk.rb")).unwrap();
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "./lnk.rb",
            &mut WorkBudget::new(4)
        )
        .unwrap(),
        None
    );
    // A link target whose dots climb past the root rebases through the ancestor walk.
    std::fs::create_dir_all(root.join("deep/inner")).unwrap();
    std::fs::write(root.join("deep/helper.rb"), "HELPER = 1\n").unwrap();
    std::os::unix::fs::symlink("../../deep/helper.rb", root.join("climb.rb")).unwrap();
    let climbing = request_target(
        source_roots(&root, None, &[], &[]),
        std::slice::from_ref(&root),
        "./climb.rb",
        &mut WorkBudget::new(4),
    );
    assert!(
        matches!(climbing, Ok(None) | Err(_)),
        "a climb past the root stays unresolved: {climbing:?}"
    );
    // A root-switch request whose dots climb past the alias root refuses without adopting it.
    let escaped_switch = request_target(
        source_roots(&root, None, &[], &[]),
        std::slice::from_ref(&root),
        "./link/lib/../../helper.rb",
        &mut WorkBudget::new(4),
    )
    .expect_err("a dotted request beyond the roots refuses");
    assert!(
        escaped_switch.to_string().contains("outside"),
        "{escaped_switch}"
    );
    // An unreadable non-regular leaf misses on the admitted read-free handle.
    let fifo = root.join("pipe.rb");
    for command in [vec!["mkfifo"], vec!["chmod", "000"]] {
        let (program, args) = (&command[0], &command[1..]);
        let status = std::process::Command::new(program)
            .args(args)
            .arg(&fifo)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success(), "{command:?}");
    }
    assert_eq!(
        request_target(
            source_roots(&root, None, &[], &[]),
            std::slice::from_ref(&root),
            "./pipe.rb",
            &mut WorkBudget::new(4)
        )
        .unwrap(),
        None
    );
    // A request outside the project and its alias refuses instead of adopting a spelling.
    let escaped = format!("{}/helper.rb", external.path().display());
    let refused = request_target(
        source_roots(&root, Some(&root.join("link")), &[], &[]),
        std::slice::from_ref(&root),
        &escaped,
        &mut WorkBudget::new(4),
    )
    .expect_err("a request beyond the roots refuses");
    assert!(refused.to_string().contains("outside"), "{refused}");
}

/// A canonical load-root spelling costs no alias hops even when an alias is configured.
/// The forty-link chain asserts the Linux lookup budget; macOS refuses at 32, and the
/// chain's unix symlinks only exist where `cfg(unix)` does.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn canonical_load_root_spelling_charges_no_alias_hops() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::write(external.path().join("real.rb"), "HELPER = 1\n").unwrap();
    let mut link = external.path().join("real.rb");
    for index in (1..=39).rev() {
        let hop = external.path().join(format!("h{index}"));
        std::os::unix::fs::symlink(&link, &hop).unwrap();
        link = hop;
    }
    std::os::unix::fs::symlink(&link, external.path().join("helper.rb")).unwrap();
    let holder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(external.path(), holder.path().join("alias")).unwrap();
    std::fs::write(
        root.join("cuke.json"),
        serde_json::json!({"rubyLoadPaths": [holder.path().join("alias")]}).to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join("entry.rb"),
        format!(
            "require '{}/helper'\ndef m\nend\n",
            external.path().display()
        ),
    )
    .unwrap();
    // The require spells the canonical root, so the unused alias charges no hops and the
    // forty-link chain stays within the kernel limit.
    let files = resolve_with_explicit_config(&root, "cuke.json", &["entry.rb"]);
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
}

/// A session root supplied through a symlink keeps its verified spelling for providers.
#[cfg(unix)]
#[test]
fn session_without_config_keeps_the_project_alias() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::write(root.join("provider.rb"), "PROVIDER = 1\n").unwrap();
    let holder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(&root, holder.path().join("project")).unwrap();
    let alias = holder.path().join("project");
    let session = crate::ruby::RubySession::with_assertion_probe_limit(
        Some(&alias),
        &[format!("{}/provider", alias.display())],
        MAX_DEPENDENCY_CANDIDATE_PROBES,
        &[],
        &[],
        None,
    );
    assert_eq!(
        session.assertion_modules.len(),
        2,
        "the canonical provider path must join the configured name: {:?}",
        session.assertion_modules
    );
}

/// A configured load-root alias binds deeper than the project prefix through intermediate links.
#[cfg(unix)]
#[test]
fn configured_load_root_aliases_win_over_project_prefixes() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(external.path().join("lib")).unwrap();
    std::fs::write(external.path().join("lib/helper.rb"), "HELPER = 1\n").unwrap();
    // The project link points through an intermediate external symlink to the real tree.
    let middle = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(external.path(), middle.path().join("mid")).unwrap();
    std::os::unix::fs::symlink(middle.path().join("mid"), root.join("link")).unwrap();
    std::fs::write(root.join("cuke.json"), r#"{"rubyLoadPaths":["link/lib"]}"#).unwrap();
    std::fs::write(
        root.join("entry.rb"),
        "require_relative 'link/lib/helper'\ndef m\nend\n",
    )
    .unwrap();
    let files = resolve_with_explicit_config(&root, "cuke.json", &["entry.rb"]);
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&external.path().join("lib/helper.rb")).unwrap()
    );
}

/// An absolute link target rebases together with the request components that follow it.
#[cfg(unix)]
#[test]
fn absolute_target_rebases_with_the_remaining_request() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(root.join("lib/helper.rb"), "HELPER = 1\n").unwrap();
    std::os::unix::fs::symlink(root.join("lib"), root.join("alias")).unwrap();
    std::fs::write(
        root.join("entry.rb"),
        format!(
            "require_relative '{}/alias/helper'\ndef m\nend\n",
            root.display()
        ),
    )
    .unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&root.join("lib/helper.rb")).unwrap()
    );
}

/// A symlink target ending in an explicit directory dot still requires a directory.
#[cfg(unix)]
#[test]
fn trailing_directory_dot_link_targets_require_directories() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("first")).unwrap();
    std::fs::create_dir_all(root.join("second")).unwrap();
    std::fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["first","second"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("entry.rb"), "require 'helper'\ndef m\nend\n").unwrap();
    std::fs::write(root.join("first/target.rb"), "HELPER = 1\n").unwrap();
    std::os::unix::fs::symlink(root.join("first/target.rb/."), root.join("first/helper.rb"))
        .unwrap();
    std::fs::write(root.join("second/helper.rb"), "HELPER = 1\n").unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&root.join("second/helper.rb")).unwrap()
    );
}

/// A directory link whose target ends in a separator still loads the child file spelled after it.
#[cfg(unix)]
#[test]
fn trailing_separator_directory_links_keep_their_children() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(root.join("lib/helper.rb"), "HELPER = 1\n").unwrap();
    std::os::unix::fs::symlink(root.join("lib/"), root.join("alias")).unwrap();
    std::fs::write(
        root.join("entry.rb"),
        format!("require '{}/alias/helper.rb'\ndef m\nend\n", root.display()),
    )
    .unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert_eq!(edges, [1]);
    assert_eq!(
        canonical_platform_path(&files.dependencies[0].target).unwrap(),
        canonical_platform_path(&root.join("lib/helper.rb")).unwrap()
    );
}

/// An explicit spelling the kernel cannot address misses its probe even when it could resolve.
#[cfg(unix)]
#[test]
fn oversized_explicit_spellings_miss_their_direct_probe() {
    use rustix::fs::{mkdirat, openat, Mode, OFlags};
    use std::io::Write;

    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    // Build a tree whose absolute spelling exceeds PATH_MAX while every component stays short.
    let segment = "d".repeat(200);
    let mut spelling = root.as_os_str().as_encoded_bytes().len();
    let mut components = Vec::new();
    while spelling + 10 < libc::PATH_MAX as usize + 256 {
        components.push(segment.clone());
        spelling += segment.len() + 1;
    }
    let mut handle = std::fs::File::open(&root).unwrap();
    let mut deep = root.clone();
    for name in &components {
        mkdirat(&handle, name, Mode::from_raw_mode(0o755)).unwrap();
        handle = openat(
            &handle,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
        .into();
        deep.push(name);
    }
    let created = openat(
        &handle,
        "helper.rb",
        OFlags::WRONLY | OFlags::CREATE | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o644),
    )
    .unwrap();
    std::fs::File::from(created)
        .write_all(b"HELPER = 1\n")
        .unwrap();
    drop(handle);
    deep.push("helper.rb");
    assert!(deep.as_os_str().as_encoded_bytes().len() >= libc::PATH_MAX as usize);
    std::fs::write(
        root.join("entry.rb"),
        format!("require '{}'\ndef m\nend\n", deep.display()),
    )
    .unwrap();
    let files = resolve_with(&root, &["entry.rb"], (usize::MAX, usize::MAX));
    let (edges, gaps) = outcome(&files);
    assert!(gaps.is_empty(), "unexpected gaps: {gaps:?}");
    assert!(edges.is_empty());
}

/// Only a caller with a parent can anchor a plain require request during rechecking.
#[test]
fn mixin_target_recheck_needs_a_caller_parent() {
    let temp = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(temp.path()).unwrap();
    let target = root.join("helper.rb");
    std::fs::write(&target, "module Helper; end").unwrap();
    let request = SourceLoadRequest {
        method: "require",
        path: "./helper.rb".into(),
    };
    let roots = source_roots(&root, None, &[], &[]);
    for (caller, expected) in [(root.join("steps.rb"), true), (PathBuf::new(), false)] {
        let mut probes = WorkBudget::new(MAX_DEPENDENCY_CANDIDATE_PROBES);
        assert_eq!(
            current_load_target(&roots, &request, &target, &caller, &mut probes).unwrap(),
            expected
        );
    }
}
