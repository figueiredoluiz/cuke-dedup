use super::{
    parse_base_entry, parse_base_header, parse_hash, small_git_output, ChangedGit, SnapshotKind,
};
use crate::config::canonical_platform_path;
use crate::tests::fixture_git;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Compares exact captured bytes under Git's native path filters and link mode.
#[test]
fn snapshot_blob_checks_use_pinned_base_and_path_filters() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    fixture_git::run(&root, &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "*.data text eol=lf\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored.data\n").unwrap();
    let source = root.join("name:part.data");
    let alias = root.join("alias.feature");
    fs::write(&source, b"Feature: Before\r\n").unwrap();
    symlink("name:part.data", &alias).unwrap();
    fixture_git::commit_all(&root);
    let git = ChangedGit::new(&root).unwrap();
    let oid = git.comparison_base(&root, "HEAD").unwrap();
    let regular = SnapshotKind::File { executable: false };
    let executable = SnapshotKind::File { executable: true };
    let differs = |path: &Path, bytes: &[u8], kind| {
        git.snapshot_differs_from_base(&oid, path, bytes, kind)
            .unwrap()
    };

    assert!(!differs(&source, b"Feature: Before\r\n", regular));
    assert!(differs(&source, b"Feature: After\r\n", regular));
    assert!(!differs(&alias, b"name:part.data", SnapshotKind::Link));
    assert!(differs(&alias, b"other.data", SnapshotKind::Link));
    assert!(differs(&alias, b"name:part.data", regular));

    let ignored = root.join("ignored.data");
    let untracked = root.join("untracked.data");
    fs::write(&ignored, b"ignored\n").unwrap();
    fs::write(&untracked, b"new\n").unwrap();
    assert!(!differs(&ignored, b"ignored\n", regular));
    assert!(differs(&untracked, b"new\n", regular));

    assert!(differs(&source, b"Feature: Before\r\n", executable));
    fixture_git::run(&root, &["config", "core.filemode", "false"]);
    let without_filemode = ChangedGit::new(&root).unwrap();
    assert!(!without_filemode
        .snapshot_differs_from_base(&oid, &source, b"Feature: Before\r\n", executable)
        .unwrap());
}

/// Provides a private Git view whose child reply can be made to fail deterministically.
fn git_with_stub() -> (tempfile::TempDir, ChangedGit, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    fixture_git::run(&root, &["init", "-q"]);
    let git = ChangedGit::new(&root).unwrap();
    let stub = root.join("git-stub");
    (directory, git, stub)
}

/// Replaces only the test Git executable while preserving the private view's inputs.
fn set_stub(git: &mut ChangedGit, path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    git.executable = path.to_owned();
}

/// A missing or malformed file-mode reply cannot certify a captured mode.
#[test]
fn snapshot_mode_policy_rejects_failed_git_replies() {
    let (_directory, mut git, stub) = git_with_stub();
    git.executable = stub.clone();
    assert!(git.tracks_filemode().is_err());
    set_stub(&mut git, &stub, "printf invalid");
    assert!(git
        .tracks_filemode()
        .unwrap_err()
        .to_string()
        .contains("invalid Git file-mode response"));
}

/// Ignore checks must reject spawn failures, extraneous output and failed status.
#[test]
fn snapshot_ignore_policy_rejects_failed_git_replies() {
    let (_directory, mut git, stub) = git_with_stub();
    git.executable = stub.clone();
    assert!(git.ignored_without_base(Path::new("missing")).is_err());
    set_stub(&mut git, &stub, "printf x");
    assert!(git
        .ignored_without_base(Path::new("missing"))
        .unwrap_err()
        .to_string()
        .contains("invalid Git ignore response"));
    set_stub(&mut git, &stub, "exit 2");
    assert!(git
        .ignored_without_base(Path::new("missing"))
        .unwrap_err()
        .to_string()
        .contains("Git ignore check failed"));
    set_stub(&mut git, &stub, "printf x");
    assert!(git
        .index_has_leaf(Path::new("missing"))
        .unwrap_err()
        .to_string()
        .contains("comparison index returned another path"));
}

/// Exact Git path and object framing rejects substitutions and oversized child output.
#[test]
fn snapshot_rejects_malformed_git_object_replies() {
    let path = Path::new("target.data");
    let oid = "a".repeat(40);
    let wrong = format!("100644 blob {oid}\tother.data\0");
    assert!(parse_base_entry(wrong.as_bytes(), path, 40).is_err());
    assert!(parse_base_header(format!("100644 bad {oid}").as_bytes(), 40).is_err());
    assert!(parse_base_header(format!("100644 blob {}", "z".repeat(40)).as_bytes(), 40).is_err());
    assert!(parse_hash(b"not-an-object\n", 40).is_err());
    let mut command = Command::new("sh");
    command.args(["-c", "printf 123456"]);
    assert!(small_git_output(&mut command, 3, "oversized Git reply")
        .unwrap_err()
        .to_string()
        .contains("exceeds its byte limit"));
}
