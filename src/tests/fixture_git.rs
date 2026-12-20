//! Git setup shared by Linux native feature-link comparison fixtures.

use std::path::Path;
use std::process::Command;

/// Runs Git without ambient repository, configuration or signing settings.
pub(crate) fn run(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("test PATH"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Commits the fixture's initial files without using runner identity or signing.
pub(crate) fn commit_all(root: &Path) {
    run(root, &["add", "."]);
    run(
        root,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "-qm",
            "initial",
        ],
    );
}
