use super::{commit_fixture, git, git_shim_command, outcome, Outcome, FEATURE};
use assert_cmd::Command;
use std::fs;
use std::os::unix::fs::symlink;

const RUBY_FEATURE: &str = "Feature: Ruby\n  Scenario: One\n    Given ruby\n# old\n";

/// Creates independently selected JS and Ruby suites with one native Ruby feature alias.
fn mixed_fixture() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("e2e")).unwrap();
    fs::create_dir_all(root.join("features")).unwrap();
    fs::write(root.join("e2e/control.feature"), FEATURE).unwrap();
    fs::write(root.join("ruby-target.data"), RUBY_FEATURE).unwrap();
    fs::write(root.join("ruby-alternate.data"), RUBY_FEATURE).unwrap();
    fs::write(root.join("unrelated.data"), "unrelated").unwrap();
    fs::hard_link(root.join("unrelated.data"), root.join("unrelated-hard")).unwrap();
    fs::write(root.join("steps.js"), "import { Given } from '@cucumber/cucumber';\nGiven('ready', () => first());\nGiven('ready', () => second());\n").unwrap();
    fs::write(
        root.join("features/steps.rb"),
        "Given('ruby') { first }\nGiven('ruby') { second }\n",
    )
    .unwrap();
    fs::write(
        root.join("cucumber.json"),
        r#"{"default":{"paths":["e2e/**/*.feature"]}}"#,
    )
    .unwrap();
    symlink("../ruby-target.data", root.join("features/alias.feature")).unwrap();
    commit_fixture(root);
    directory
}

/// Keeps the JS finding as a positive control while varying only Ruby alias evidence.
fn compare_mixed(kind: &str) -> Outcome {
    let directory = mixed_fixture();
    let root = directory.path();
    if kind == "shared" {
        symlink("../ruby-target.data", root.join("features/second.feature")).unwrap();
        git(root, &["add", "features/second.feature"]);
        git(root, &["commit", "-qm", "add second alias"]);
    }
    fs::write(
        root.join("e2e/control.feature"),
        format!("{FEATURE}# changed\n"),
    )
    .unwrap();
    change_mixed(root, kind);
    outcome(run_mixed(root))
}

/// Runs the mixed changed-path comparison for success and fatal-outcome controls.
fn run_mixed(root: &std::path::Path) -> std::process::Output {
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .arg(root)
        .args(["--changed-since", "HEAD", "--reporters", "jsonl"])
        .output()
        .unwrap()
}

/// Varies the conventional alias evidence after the shared Git base is committed.
fn change_mixed(root: &std::path::Path, kind: &str) {
    match kind {
        "target" | "staged-target" | "shared" => {
            let changed = RUBY_FEATURE.replace("# old", "# new");
            assert_eq!(changed.len(), RUBY_FEATURE.len());
            fs::write(root.join("ruby-target.data"), changed).unwrap();
            if kind == "staged-target" {
                git(root, &["add", "ruby-target.data"]);
            }
        }
        "alias" | "broken" => {
            fs::remove_file(root.join("features/alias.feature")).unwrap();
            let target = if kind == "alias" {
                "../ruby-alternate.data"
            } else {
                "../missing"
            };
            symlink(target, root.join("features/alias.feature")).unwrap();
        }
        "placeholder" => {
            git(root, &["config", "core.symlinks", "false"]);
            fs::remove_file(root.join("features/alias.feature")).unwrap();
            fs::write(root.join("features/alias.feature"), "../ruby-target.data").unwrap();
        }
        "hardlink" => fs::write(root.join("unrelated-hard"), "changed").unwrap(),
        "unchanged" => (),
        _ => panic!("unknown mixed fixture change: {kind}"),
    }
}

/// A mixed comparison follows related chains, preserves JS findings, and isolates omissions.
#[test]
fn mixed_feature_links_keep_owner_and_project_related_changes() {
    for (kind, ruby_selected, incomplete) in [
        ("target", true, false),
        ("staged-target", true, false),
        ("shared", true, false),
        ("alias", true, false),
        ("hardlink", false, false),
        ("unchanged", false, false),
        ("broken", false, true),
        ("placeholder", false, true),
    ] {
        let actual = compare_mixed(kind);
        let mut expected = vec!["e2e/control.feature".to_owned()];
        if ruby_selected {
            expected.push("features/alias.feature".to_owned());
            if kind == "shared" {
                expected.push("features/second.feature".to_owned());
            }
        }
        assert_eq!(actual.aliases, expected, "{kind}: {actual:?}");
        assert_eq!(
            actual.steps,
            if incomplete {
                1
            } else if kind == "shared" {
                3
            } else {
                2
            },
            "{kind}: {actual:?}"
        );
        assert_eq!(actual.incomplete, incomplete, "{kind}: {actual:?}");
        assert_eq!(actual.status, Some(1), "{kind}: {actual:?}");
    }
}

/// A rejected mixed chain cannot publish the otherwise valid framework finding.
#[test]
fn mixed_over_budget_feature_link_aborts_before_reporting() {
    assert_eq!(compare_mixed("target").aliases.len(), 2);
    let directory = mixed_fixture();
    let root = directory.path();
    fs::write(
        root.join("e2e/control.feature"),
        format!("{FEATURE}# changed\n"),
    )
    .unwrap();
    for index in (0..40).rev() {
        let next = if index == 39 {
            "../ruby-target.data".to_owned()
        } else {
            format!("hop{}", index + 1)
        };
        symlink(next, root.join(format!("features/hop{index}"))).unwrap();
    }
    fs::remove_file(root.join("features/alias.feature")).unwrap();
    symlink("hop0", root.join("features/alias.feature")).unwrap();
    let output = run_mixed(root);
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("too many links"),
        "{output:?}"
    );
}

/// Changes one selected native input after Git has listed it, without changing its feature steps.
fn mixed_post_projection_edit(kind: &str) -> std::process::Output {
    let directory = mixed_fixture();
    let root = directory.path();
    fs::write(
        root.join("e2e/control.feature"),
        format!("{FEATURE}# changed\n"),
    )
    .unwrap();
    fs::write(
        root.join("ruby-target.data"),
        RUBY_FEATURE.replace("# old", "# changed"),
    )
    .unwrap();
    let shim = tempfile::tempdir().unwrap();
    let script = shim.path().join("git");
    fs::write(
        &script,
        "#!/bin/sh\nfor argument in \"$@\"; do\n  case \"$argument\" in\n    ':(literal)'*)\n      PATH=\"$FIXTURE_GIT_PATH\" git \"$@\"\n      result=$?\n      if [ \"$FIXTURE_SWAP_KIND\" = source ]; then\n        cp \"$FIXTURE_LATE_FILE\" \"$FIXTURE_SOURCE\"\n      else\n        ln -sfn ../ruby-alternate.data \"$FIXTURE_ALIAS\"\n      fi\n      exit \"$result\"\n      ;;\n  esac\ndone\nPATH=\"$FIXTURE_GIT_PATH\" exec git \"$@\"\n",
    )
    .unwrap();
    fs::write(
        shim.path().join("late"),
        RUBY_FEATURE.replace("# old", "# after"),
    )
    .unwrap();
    git_shim_command(shim.path(), &script, root, "js")
        .env("FIXTURE_SWAP_KIND", kind)
        .env("FIXTURE_LATE_FILE", shim.path().join("late"))
        .env("FIXTURE_SOURCE", root.join("ruby-target.data"))
        .env("FIXTURE_ALIAS", root.join("features/alias.feature"))
        .output()
        .unwrap()
}

/// A mixed comparison cannot publish either suite after its pinned Ruby source or route changes.
#[test]
fn mixed_post_projection_edits_abort_before_any_report() {
    assert_eq!(compare_mixed("target").aliases.len(), 2);
    for kind in ["source", "alias"] {
        let output = mixed_post_projection_edit(kind);
        assert!(!output.status.success(), "{kind}: {output:?}");
        assert!(output.stdout.is_empty(), "{kind}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("changed after projection"),
            "{kind}: {output:?}"
        );
    }
}

/// Executes every mixed-suite Git selection and live-edit control for the Ruby evidence target.
pub(super) fn ruby_mixed_git_contracts() {
    mixed_feature_links_keep_owner_and_project_related_changes();
    mixed_over_budget_feature_link_aborts_before_reporting();
    mixed_post_projection_edits_abort_before_any_report();
}
