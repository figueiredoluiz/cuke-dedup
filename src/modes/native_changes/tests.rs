use super::*;

/// Successful projection needs identity proof; exact, unrelated and outside paths retain their meaning.
#[test]
fn projection_requires_proof_and_preserves_selection() {
    let root = Path::new("root");
    let original = BTreeSet::from([
        root.join("a.feature"),
        root.join("A.feature"),
        root.join("exact"),
        PathBuf::from("outside/a.feature"),
    ]);
    let selected = [
        root.join("a.FEATURE"),
        root.join("exact"),
        root.join("other"),
        PathBuf::from("outside/A.feature"),
    ];
    for accepted in [false, true] {
        let mut changed = original.clone();
        let mut probes = Vec::new();
        project_with_limits(
            root,
            selected.iter().map(PathBuf::as_path),
            &mut changed,
            100,
            100,
            |record, selected, _| {
                assert_eq!(selected, Path::new("a.FEATURE"));
                probes.push(record.to_owned());
                Ok(accepted && record == Path::new("a.feature"))
            },
        )
        .unwrap();
        assert_eq!(
            probes,
            vec![PathBuf::from("A.feature"), PathBuf::from("a.feature")]
        );
        let mut expected = original.clone();
        if accepted {
            expected.insert(root.join("a.FEATURE"));
        }
        assert_eq!(changed, expected);
    }
}

/// Failure after admitting an alias cannot publish it; exact byte and work boundaries remain useful.
#[test]
fn projection_limits_are_atomic_and_charge_retained_aliases() {
    let root = Path::new("root");
    let selected = [root.join("A"), root.join("B")];
    let original = BTreeSet::from([root.join("a"), root.join("b")]);
    let total = 2 + root.join("A").as_os_str().len() + root.join("B").as_os_str().len();
    for (work, bytes, error) in [
        (0, total, true),
        (4, total, true),
        (6, 0, true),
        (6, total - 1, true),
        (6, total, false),
    ] {
        let mut changed = original.clone();
        let result = project_with_limits(
            root,
            selected.iter().map(PathBuf::as_path),
            &mut changed,
            work,
            bytes,
            |_, _, _| Ok(true),
        );
        assert_eq!(result.is_err(), error, "work={work}, bytes={bytes}");
        let expected = if error {
            original.clone()
        } else {
            BTreeSet::from([
                root.join("a"),
                root.join("b"),
                root.join("A"),
                root.join("B"),
            ])
        };
        assert_eq!(changed, expected);
    }
}

/// A later proof error and an empty query cannot publish partial or invented changed paths.
#[test]
fn projection_proof_failures_are_atomic() {
    let root = Path::new("root");
    let selected = [root.join("A"), root.join("B")];
    let original = BTreeSet::from([root.join("a"), root.join("b")]);
    let mut changed = original.clone();
    let error = project_with_limits(
        root,
        selected.iter().map(PathBuf::as_path),
        &mut changed,
        100,
        100,
        |_, selected, _| {
            anyhow::ensure!(selected != Path::new("B"), "synthetic proof failure");
            Ok(true)
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("synthetic proof failure"));
    assert_eq!(changed, original);
    let mut empty = BTreeSet::new();
    project_with_limits(
        root,
        selected.iter().map(PathBuf::as_path),
        &mut empty,
        0,
        0,
        |_, _, _| panic!("empty query cannot probe"),
    )
    .unwrap();
    assert!(empty.is_empty());
}

/// Native identity rejects distinct siblings, hard-link names and redirections instead of trusting folds.
#[cfg(unix)]
#[test]
fn projection_checks_native_entries_and_rejects_links() {
    use std::fs;
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(directory.path()).unwrap();
    fs::write(root.join("entry"), "content").unwrap();
    let native = root.join("ENTRY").exists();
    if !native {
        fs::write(root.join("ENTRY"), "different").unwrap();
    }
    let original = BTreeSet::from([root.join("entry")]);
    let mut changed = original.clone();
    project_native_changes(&root, [root.join("ENTRY").as_path()], &mut changed).unwrap();
    assert_eq!(changed.contains(&root.join("ENTRY")), native);
    if !native {
        fs::remove_file(root.join("ENTRY")).unwrap();
        fs::hard_link(root.join("entry"), root.join("ENTRY")).unwrap();
        let mut changed = original.clone();
        project_native_changes(&root, [root.join("ENTRY").as_path()], &mut changed).unwrap();
        assert_eq!(changed, original);
        fs::remove_file(root.join("ENTRY")).unwrap();
        std::os::unix::fs::symlink("entry", root.join("ENTRY")).unwrap();
        let mut changed = original.clone();
        project_native_changes(&root, [root.join("ENTRY").as_path()], &mut changed).unwrap();
        assert_eq!(changed, original);
    }
    let mut changed = BTreeSet::from([root.join("missing")]);
    project_native_changes(&root, [root.join("MISSING").as_path()], &mut changed).unwrap();
    assert_eq!(changed, BTreeSet::from([root.join("missing")]));
}
