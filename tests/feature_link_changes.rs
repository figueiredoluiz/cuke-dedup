#![cfg(target_os = "linux")]

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command as GitCommand;

const FEATURE: &str = "Feature: Linked\n  Scenario: One\n    Given ready\n";

/// Runs a fixture-owned Git command without the caller's repository environment.
fn git(root: &Path, args: &[&str]) {
    let mut command = GitCommand::new("git");
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
    let output = command.current_dir(root).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Commits a completed fixture so change filters compare against a stable base.
fn commit_fixture(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "initial"]);
}

/// Creates a selected two-link chain and a distinct hard-linked control.
fn fixture(language: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(root.join("target.data"), FEATURE).unwrap();
    fs::write(root.join("alternate.data"), FEATURE).unwrap();
    fs::write(root.join("unrelated.data"), "other").unwrap();
    fs::hard_link(root.join("unrelated.data"), root.join("unrelated-hard")).unwrap();
    language::write_steps(root, language);
    symlink("target.data", root.join("middle")).unwrap();
    symlink("middle", root.join("alias.feature")).unwrap();
    commit_fixture(root);
    directory
}

/// Changes one Git input while keeping the feature's matcher outcome fixed.
fn change(root: &Path, kind: &str) {
    match kind {
        "target" | "staged-target" => change_target(root, kind == "staged-target"),
        "mode" | "mode-untracked" | "mode-owner" | "mode-group" | "mode-other" | "mode-both" => {
            change_mode(root, kind);
        }
        "middle" | "alias" | "materialized" | "placeholder" | "outside" => {
            change_alias(root, kind);
        }
        "denied" => {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join("target.data"), fs::Permissions::from_mode(0o000))
                .unwrap();
        }
        "near-budget" | "over-budget" => change_budget(root, kind == "over-budget"),
        "hardlink" => fs::write(root.join("unrelated-hard"), "changed").unwrap(),
        "unchanged" => (),
        _ => panic!("unknown fixture change: {kind}"),
    }
}

/// Changes the target's executable bit under Git's selected file-mode policy.
fn change_mode(root: &Path, kind: &str) {
    use std::os::unix::fs::PermissionsExt;
    let (tracked, mode) = match kind {
        "mode" => (true, 0o755),
        "mode-untracked" => (false, 0o755),
        "mode-owner" => (true, 0o744),
        "mode-group" => (true, 0o654),
        "mode-other" => (true, 0o645),
        "mode-both" => (true, 0o655),
        _ => panic!("unknown mode change: {kind}"),
    };
    if !tracked {
        git(root, &["config", "core.filemode", "false"]);
    }
    fs::set_permissions(root.join("target.data"), fs::Permissions::from_mode(mode)).unwrap();
}

/// Changes the terminal content and optionally stages the same Git record.
fn change_target(root: &Path, staged: bool) {
    fs::write(root.join("target.data"), format!("{FEATURE}# changed\n")).unwrap();
    if staged {
        git(root, &["add", "target.data"]);
    }
}

/// Replaces one route entry or materializes the selected alias.
fn change_alias(root: &Path, kind: &str) {
    let path = root.join(if kind == "middle" {
        "middle"
    } else {
        "alias.feature"
    });
    if kind == "placeholder" {
        git(root, &["config", "core.symlinks", "false"]);
    }
    fs::remove_file(&path).unwrap();
    match kind {
        "middle" | "alias" => symlink("alternate.data", path).unwrap(),
        "materialized" => fs::write(path, FEATURE).unwrap(),
        "placeholder" => fs::write(path, "middle").unwrap(),
        "outside" => symlink("../outside.feature", path).unwrap(),
        _ => panic!("unknown alias change: {kind}"),
    }
}

/// Constructs a chain at or beyond the native Git hop allowance.
fn change_budget(root: &Path, exceeded: bool) {
    let count = if exceeded { 40 } else { 39 };
    fs::remove_file(root.join("alias.feature")).unwrap();
    for index in (0..count).rev() {
        let target = if index + 1 == count {
            "target.data".to_owned()
        } else {
            format!("hop{}", index + 1)
        };
        symlink(target, root.join(format!("hop{index}"))).unwrap();
    }
    symlink("hop0", root.join("alias.feature")).unwrap();
}

/// Observable finding selection and corpus state for one Git fixture.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    aliases: Vec<String>,
    steps: u64,
    incomplete: bool,
    status: Option<i32>,
}

/// Runs the final CLI comparison for one independently initialized Git state.
fn compare(kind: &str, language: &str) -> Outcome {
    let directory = fixture(language);
    let root = directory.path();
    change(root, kind);
    let output = language::command(root, language).output().unwrap();
    assert!(
        !output.stdout.is_empty(),
        "{kind}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    outcome(output)
}

/// A privileged runner may open mode-000 files, so that row cannot prove denial there.
fn denied_open_is_blocked() -> bool {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("denied.feature");
    fs::write(&path, FEATURE).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    fs::File::open(&path).is_err()
}

/// Reads the report's finding locations and completeness, including a contrary result.
fn outcome(output: std::process::Output) -> Outcome {
    let records: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let summary = records.last().unwrap_or_else(|| {
        panic!(
            "CLI emitted no JSONL summary (status {:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    Outcome {
        aliases: records
            .iter()
            .filter(|row| row["type"] == "finding" && row["rule"] == "ambiguous-step")
            .map(|row| row["primary"]["path"].as_str().unwrap().to_owned())
            .collect(),
        steps: summary["summary"]["featureStepsAnalyzed"].as_u64().unwrap(),
        incomplete: summary["corpus"]["incomplete"].as_bool().unwrap(),
        status: output.status.code(),
    }
}

/// Changed chain entries select alias findings; unchanged and unrelated edits do not.
fn actual_chain_outcomes(denied_is_testable: bool, language: &str) -> Vec<(&'static str, Outcome)> {
    [
        "target",
        "staged-target",
        "mode",
        "mode-untracked",
        "mode-owner",
        "mode-group",
        "mode-other",
        "mode-both",
        "middle",
        "alias",
        "materialized",
        "placeholder",
        "outside",
        "denied",
        "near-budget",
        "hardlink",
        "unchanged",
    ]
    .into_iter()
    .filter(|kind| *kind != "denied" || denied_is_testable)
    .map(|kind| (kind, compare(kind, language)))
    .collect()
}

/// Changed chain entries select alias findings; unchanged and unrelated edits do not.
#[test]
fn changed_feature_link_chain_projects_only_related_findings() {
    assert_chain_outcomes("js");
}

/// Checks selected, omitted and unrelated chain outcomes for one source language.
fn assert_chain_outcomes(language: &str) {
    let denied_is_testable = denied_open_is_blocked();
    if !denied_is_testable {
        eprintln!("skipping only the denied-input row: this runner can open mode-000 files");
    }
    let actual = actual_chain_outcomes(denied_is_testable, language);
    let expected: Vec<_> = [
        ("target", true),
        ("staged-target", true),
        ("mode", true),
        ("mode-untracked", false),
        ("mode-owner", true),
        ("mode-group", false),
        ("mode-other", false),
        ("mode-both", false),
        ("middle", true),
        ("alias", true),
        ("materialized", true),
        ("placeholder", false),
        ("outside", false),
        ("denied", false),
        ("near-budget", true),
        ("hardlink", false),
        ("unchanged", false),
    ]
    .into_iter()
    .filter(|(kind, _)| *kind != "denied" || denied_is_testable)
    .map(|(kind, selected)| {
        (
            kind,
            Outcome {
                aliases: if selected {
                    vec!["alias.feature".to_owned()]
                } else {
                    Vec::new()
                },
                steps: u64::from(!matches!(kind, "placeholder" | "outside" | "denied")),
                incomplete: matches!(kind, "placeholder" | "outside" | "denied"),
                status: Some(i32::from(selected)),
            },
        )
    })
    .collect();
    assert_eq!(actual, expected);
}

/// Makes Git see the base input and restores the changed input before extraction.
fn compare_during_reversible_edit(kind: &str, language: &str) -> std::process::Output {
    let directory = fixture(language);
    let root = directory.path();
    change(root, kind);
    let shim = tempfile::tempdir().unwrap();
    let script = shim.path().join("git");
    fs::write(
        &script,
        "#!/bin/sh\nfor argument in \"$@\"; do\n  if [ \"$argument\" = diff ]; then\n    if [ \"$FIXTURE_SWAP_KIND\" = target ]; then\n      cp \"$FIXTURE_BASE_FILE\" \"$FIXTURE_TARGET\"\n    elif [ \"$FIXTURE_SWAP_KIND\" = mode ]; then\n      chmod 0644 \"$FIXTURE_TARGET\"\n    else\n      ln -sfn target.data \"$FIXTURE_TARGET\"\n    fi\n    PATH=\"$FIXTURE_GIT_PATH\" git \"$@\"\n    result=$?\n    if [ \"$FIXTURE_SWAP_KIND\" = target ]; then\n      cp \"$FIXTURE_CHANGED_FILE\" \"$FIXTURE_TARGET\"\n    elif [ \"$FIXTURE_SWAP_KIND\" = mode ]; then\n      chmod 0755 \"$FIXTURE_TARGET\"\n    else\n      ln -sfn alternate.data \"$FIXTURE_TARGET\"\n    fi\n    exit \"$result\"\n  fi\ndone\nPATH=\"$FIXTURE_GIT_PATH\" exec git \"$@\"\n",
    )
    .unwrap();
    fs::write(shim.path().join("base"), FEATURE).unwrap();
    fs::write(shim.path().join("changed"), format!("{FEATURE}# changed\n")).unwrap();
    git_shim_command(shim.path(), &script, root, language)
        .env("FIXTURE_SWAP_KIND", kind)
        .env(
            "FIXTURE_TARGET",
            root.join(if matches!(kind, "target" | "mode") {
                "target.data"
            } else {
                "middle"
            }),
        )
        .env("FIXTURE_BASE_FILE", shim.path().join("base"))
        .env("FIXTURE_CHANGED_FILE", shim.path().join("changed"))
        .output()
        .unwrap()
}

/// Runs changed-mode CLI controls with an isolated Git shim on the executable path.
fn git_shim_command(shim: &Path, script: &Path, root: &Path, language: &str) -> Command {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
    let original_path = std::env::var_os("PATH").unwrap();
    let mut path = shim.as_os_str().to_os_string();
    path.push(":");
    path.push(&original_path);
    let mut command = language::command(root, language);
    command
        .env("PATH", path)
        .env("FIXTURE_GIT_PATH", original_path);
    command
}

/// A reversible source or link edit during Git's query cannot yield a complete clean report.
#[test]
fn reversible_git_query_edits_cannot_hide_linked_feature_findings() {
    assert_reversible_query_outcomes("js");
}

/// Checks that transient query edits cannot publish a report for one source language.
fn assert_reversible_query_outcomes(language: &str) {
    for kind in ["middle", "target", "mode"] {
        assert_eq!(compare(kind, language).aliases, vec!["alias.feature"]);
        let output = compare_during_reversible_edit(kind, language);
        assert!(
            !output.status.success(),
            "{kind}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            output.stdout.is_empty(),
            "{kind}: unexpected partial report"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("changed while Git queried"),
            "{kind}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(compare("unchanged", language).aliases.is_empty());
}

/// A force-added ignored target stays changed even if it disappears during Git's live query.
#[test]
fn ignored_indexed_target_cannot_hide_a_linked_finding() {
    assert_ignored_target_outcomes("js");
}

/// Checks selected and disappearing indexed targets for one source language.
fn assert_ignored_target_outcomes(language: &str) {
    let directory = fixture(language);
    let root = directory.path();
    fs::write(root.join(".gitignore"), "ignored.data\n").unwrap();
    fs::remove_file(root.join("middle")).unwrap();
    symlink("ignored.data", root.join("middle")).unwrap();
    git(root, &["add", ".gitignore", "middle"]);
    git(root, &["commit", "-qm", "base with an unresolved link"]);
    fs::write(root.join("ignored.data"), FEATURE).unwrap();
    git(root, &["add", "-f", "ignored.data"]);
    let positive = language::command(root, language).output().unwrap();
    assert_eq!(outcome(positive).aliases, vec!["alias.feature"]);

    let shim = tempfile::tempdir().unwrap();
    let script = shim.path().join("git");
    fs::write(&script, "#!/bin/sh\nfor argument in \"$@\"; do\n  if [ \"$argument\" = diff ]; then\n    mv \"$FIXTURE_TARGET\" \"$FIXTURE_HOLD\"\n    PATH=\"$FIXTURE_GIT_PATH\" git \"$@\"\n    result=$?\n    mv \"$FIXTURE_HOLD\" \"$FIXTURE_TARGET\"\n    exit \"$result\"\n  fi\ndone\nPATH=\"$FIXTURE_GIT_PATH\" exec git \"$@\"\n").unwrap();
    let output = git_shim_command(shim.path(), &script, root, language)
        .env("FIXTURE_TARGET", root.join("ignored.data"))
        .env("FIXTURE_HOLD", shim.path().join("hold"))
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("changed while Git queried"));
}

/// A chain beyond the Git hop allowance reports the cause and emits no partial findings.
#[test]
fn over_budget_feature_link_fails_before_reporting() {
    let directory = fixture("js");
    let root = directory.path();
    change(root, "over-budget");
    let output = language::command(root, "js").output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("too many links"));
}

/// Compares one nested root while changing either the target or an unrelated sibling.
fn compare_nested(related: bool, language: &str) -> Outcome {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path();
    let project = repository.join("project");
    let shared = repository.join("shared");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("target.data"), FEATURE).unwrap();
    fs::write(project.join("unrelated.txt"), "before").unwrap();
    language::write_steps(&project, language);
    symlink("../shared/target.data", project.join("alias.feature")).unwrap();
    git(repository, &["init", "-q"]);
    git(repository, &["config", "user.email", "test@example.com"]);
    git(repository, &["config", "user.name", "Test"]);
    git(repository, &["add", "."]);
    git(repository, &["commit", "-qm", "initial"]);
    if related {
        fs::write(shared.join("target.data"), format!("{FEATURE}# changed\n")).unwrap();
    } else {
        fs::write(project.join("unrelated.txt"), "after").unwrap();
    }
    let output = language::command(&project, language).output().unwrap();
    outcome(output)
}

/// A nested target change selects its alias; an unrelated child does not select the directory.
#[test]
fn changed_feature_link_uses_repository_scope_for_nested_roots() {
    assert_nested_outcomes("js");
}

/// Checks related and unrelated nested-root changes for one source language.
fn assert_nested_outcomes(language: &str) {
    let actual = [
        compare_nested(true, language),
        compare_nested(false, language),
    ];
    assert_eq!(
        actual,
        [
            Outcome {
                aliases: vec!["alias.feature".to_owned()],
                steps: 1,
                incomplete: false,
                status: Some(1),
            },
            Outcome {
                aliases: Vec::new(),
                steps: 1,
                incomplete: false,
                status: Some(0),
            },
        ]
    );
}

#[path = "feature_link_changes/mixed.rs"]
mod mixed;

#[path = "feature_link_changes/language.rs"]
mod language;

/// Ruby selections retain exact chain findings and abort on live input changes beside JS controls.
#[test]
fn ruby_git_feature_link_change_contracts() {
    assert_chain_outcomes("rb");
    assert_nested_outcomes("rb");
    assert_reversible_query_outcomes("rb");
    assert_ignored_target_outcomes("rb");
    mixed::ruby_mixed_git_contracts();
}
