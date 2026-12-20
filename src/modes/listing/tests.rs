use super::{list_changed_files, literal_arguments, ChangedPathBudget};
use crate::config::canonical_platform_path;
use crate::modes::git_view::isolated_git;
use crate::modes::ChangedGit;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Runs fixture Git without inheriting repository or operator settings.
fn git(root: &Path, arguments: &[&str]) {
    let scratch = tempfile::tempdir().unwrap();
    let output = isolated_git(OsStr::new("git"), root, scratch.path())
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Builds a normal repository with a nested scope and both tracked and untracked changes.
fn listing_fixture() -> (tempfile::TempDir, PathBuf) {
    let checkout = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(checkout.path()).unwrap();
    let suite = root.join("suite");
    fs::create_dir(&suite).unwrap();
    fs::write(root.join(".gitignore"), "ignored\n").unwrap();
    fs::write(suite.join("content[1]"), "base").unwrap();
    fs::write(root.join("outside"), "base").unwrap();
    git(&root, &["init", "--quiet"]);
    git(&root, &["config", "--local", "core.excludesFile", ""]);
    git(&root, &["add", "--", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ],
    );
    fs::write(suite.join("content[1]"), "working tree").unwrap();
    fs::write(suite.join("content1"), "untracked").unwrap();
    fs::write(suite.join("ignored"), "ignored").unwrap();
    fs::write(root.join("outside"), "working tree").unwrap();
    (checkout, root)
}

/// Requires exact native spellings, the selected root and a shared listing allowance.
#[test]
fn working_tree_listing_keeps_literal_paths_within_scope() {
    let (_checkout, root) = listing_fixture();
    let scope = root.join("suite");
    let git = ChangedGit::new(&scope).unwrap();
    let query = |selected: Option<BTreeSet<PathBuf>>| {
        let mut limits = ChangedPathBudget {
            records: 1,
            bytes: 4096,
        };
        list_changed_files(&git, &scope, "HEAD", selected.as_ref(), &mut limits)
    };
    for (names, expected) in [
        (&["content[1]"][..], Some(scope.join("content[1]"))),
        (&["content1"][..], Some(scope.join("content1"))),
        (&["ignored"][..], None),
        (&[][..], None),
    ] {
        let result = query(Some(names.iter().map(PathBuf::from).collect())).unwrap();
        assert_eq!(result, expected.into_iter().collect());
    }
    for spelling in ["content1/", "content1/."] {
        let result = query(Some(BTreeSet::from([PathBuf::from(spelling)])));
        let error = result.unwrap_err();
        assert!(error.to_string().contains("invalid relative"), "{error}");
    }
    let error = query(None).unwrap_err();
    assert!(
        error.to_string().contains("record or byte limit"),
        "{error}"
    );
    assert_eq!(
        git.changed_files(&scope, "HEAD").unwrap(),
        BTreeSet::from([scope.join("content[1]"), scope.join("content1")])
    );
    assert!(git
        .changed_files(&root, "HEAD")
        .unwrap()
        .contains(&root.join("outside")));
}

/// Refuses an expanded directory pathspec while preserving results for a real leaf.
#[test]
fn working_tree_listing_refuses_expanded_directory_selection() {
    let (_checkout, root) = listing_fixture();
    let git = ChangedGit::new(&root).unwrap();
    let mut limits = ChangedPathBudget {
        records: 4,
        bytes: 4096,
    };
    let selected = BTreeSet::from([PathBuf::from("suite")]);
    let result = list_changed_files(&git, &root, "HEAD", Some(&selected), &mut limits);
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("outside the literal selection"),
        "{error}"
    );
    let leaf = BTreeSet::from([PathBuf::from("suite/content[1]")]);
    let matches = list_changed_files(&git, &root, "HEAD", Some(&leaf), &mut limits).unwrap();
    assert_eq!(matches, BTreeSet::from([root.join("suite/content[1]")]));
}

/// Checks argument size and relative path validation with a valid multi-component control.
#[test]
fn literal_git_queries_bound_the_native_arguments() {
    let relative = BTreeSet::from([PathBuf::from("nested").join("content[1]")]);
    assert_eq!(
        literal_arguments(&relative).unwrap(),
        [OsStr::new(":(literal)nested/content[1]")]
    );
    let backslash = BTreeSet::from([PathBuf::from(r"nested\content[1]")]);
    let expected = if cfg!(windows) {
        ":(literal)nested/content[1]"
    } else {
        r":(literal)nested\content[1]"
    };
    assert_eq!(
        literal_arguments(&backslash).unwrap(),
        [OsStr::new(expected)]
    );

    for (name, message) in [
        ("".to_owned(), "invalid relative"),
        ("../neighbor".to_owned(), "invalid relative"),
        ("nested//content[1]".to_owned(), "invalid relative"),
        ("nested/./content[1]".to_owned(), "invalid relative"),
        ("a\0b".to_owned(), "invalid relative"),
        ("a".repeat(10 * 1024), "command byte limit"),
    ] {
        let result = literal_arguments(&BTreeSet::from([name.into()]));
        let error = result.unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
    let total = BTreeSet::from([
        PathBuf::from("a".repeat(6 * 1024)),
        PathBuf::from("b".repeat(6 * 1024)),
    ]);
    for path in &total {
        assert!(literal_arguments(&BTreeSet::from([path.clone()])).is_ok());
    }
    let error = literal_arguments(&total).unwrap_err();
    assert!(error.to_string().contains("command byte limit"), "{error}");
}

/// Batches exact changed leaves, then refuses an undersized command or batch allowance.
#[cfg(target_os = "linux")]
#[test]
fn changed_leaf_queries_share_bounded_literal_batches() {
    let (_checkout, root) = listing_fixture();
    let git = ChangedGit::new(&root).unwrap();
    let oid = git.comparison_base(&root, "HEAD").unwrap();
    let first = root.join("suite/content[1]");
    let second = root.join("suite/content1");
    let inputs = BTreeSet::from([first.clone(), second.clone()]);
    let one_path_bytes = super::LITERAL_PATHSPEC.len() + "suite/content[1]".len() + 1;
    assert_eq!(
        git.changed_selected_with_limits(&oid, &inputs, one_path_bytes, 2)
            .unwrap(),
        inputs
    );
    let error = git
        .changed_selected_with_limits(&oid, &inputs, one_path_bytes, 1)
        .unwrap_err();
    assert!(error.to_string().contains("command limit"), "{error}");
    let error = git
        .changed_selected_with_limits(&oid, &inputs, one_path_bytes - 1, 2)
        .unwrap_err();
    assert!(error.to_string().contains("command byte limit"), "{error}");
    assert_eq!(
        git.changed_selected_at(&oid, &BTreeSet::from([first]))
            .unwrap(),
        BTreeSet::from([root.join("suite/content[1]")])
    );
    assert!(git
        .changed_selected_with_limits(&oid, &BTreeSet::new(), one_path_bytes, 2)
        .unwrap()
        .is_empty());
}

/// Preserves Git's type-change filter when regular tracked content becomes a symlink.
#[cfg(unix)]
#[test]
fn working_tree_listing_retains_type_changes() {
    let (_checkout, root) = listing_fixture();
    let scope = root.join("suite");
    let selected = scope.join("content[1]");
    fs::remove_file(&selected).unwrap();
    std::os::unix::fs::symlink("content1", &selected).unwrap();
    let git = ChangedGit::new(&scope).unwrap();
    let mut limits = ChangedPathBudget {
        records: 1,
        bytes: 4096,
    };
    let query = BTreeSet::from([PathBuf::from("content[1]")]);
    let result = list_changed_files(&git, &scope, "HEAD", Some(&query), &mut limits).unwrap();
    assert_eq!(result, BTreeSet::from([selected]));
}

/// Keeps index-backed ancestor ignores and negations under both ordinary and nested literal roots.
#[test]
fn literal_git_queries_preserve_index_backed_ancestor_ignores() {
    let (_checkout, root) = listing_fixture();
    let suite = root.join("suite");
    let ignored = suite.join("generated.feature");
    let visible = suite.join("visible.feature");
    fs::write(
        root.join(".gitignore"),
        "suite/generated.feature\n!suite/visible.feature\n",
    )
    .unwrap();
    git(&root, &["add", "--", ".gitignore"]);
    git(&root, &["update-index", "--skip-worktree", ".gitignore"]);
    fs::remove_file(root.join(".gitignore")).unwrap();
    fs::write(root.join(".git/info/exclude"), "visible.feature\n").unwrap();
    fs::write(&ignored, "ignored").unwrap();
    fs::write(&visible, "visible").unwrap();
    let git = ChangedGit::new(&root).unwrap();
    let ordinary = git.changed_files(&root, "HEAD").unwrap();
    assert!(ordinary.contains(&visible));
    assert!(!ordinary.contains(&ignored));

    for scope in [&root, &suite] {
        let query = [&ignored, &visible]
            .into_iter()
            .map(|path| path.strip_prefix(scope).unwrap().to_owned())
            .collect();
        let mut limits = ChangedPathBudget {
            records: 1,
            bytes: 4096,
        };
        let result = list_changed_files(&git, scope, "HEAD", Some(&query), &mut limits).unwrap();
        assert_eq!(result, BTreeSet::from([visible.clone()]), "{scope:?}");
    }
}

/// Rejects the slash-terminated directory record Git uses for an embedded repository.
#[test]
fn literal_git_queries_reject_an_embedded_git_repository() {
    let (_checkout, root) = listing_fixture();
    let scope = root.join("suite");
    let embedded = scope.join("embedded");
    fs::create_dir(&embedded).unwrap();
    git(&embedded, &["init", "--quiet"]);
    let git = ChangedGit::new(&scope).unwrap();
    assert!(git
        .changed_files(&scope, "HEAD")
        .unwrap()
        .contains(&embedded));
    let query = BTreeSet::from([PathBuf::from("embedded")]);
    let mut limits = ChangedPathBudget {
        records: 1,
        bytes: 4096,
    };
    let result = list_changed_files(&git, &scope, "HEAD", Some(&query), &mut limits);
    let error = result.unwrap_err();
    assert!(error.to_string().contains("directory record"), "{error}");
}
