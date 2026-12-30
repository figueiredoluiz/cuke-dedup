#![cfg(any(unix, windows))]

use assert_cmd::Command;
use serde_json::{json, Value};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::symlink_file as symlink;
use std::path::{Path, PathBuf};
use std::process::Output;

#[path = "common/git_fixture.rs"]
mod git_fixture;

const RUBY: &str = "Feature: Ruby\n  Scenario: one\n    Given ruby\n";
const JS: &str = "import { Given } from '@cucumber/cucumber';\nGiven('ready', () => first());\nGiven('ready', () => second());\n";
const NEW_JS: &str = "Given('fresh', () => third());\nGiven('fresh', () => fourth());\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum History {
    Materialized,
    Native,
    Missing,
    External,
    Absent,
}

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    revision: String,
}

/// Creates owned mixed suites and freezes history before introducing an independent new finding.
fn ruby_fixture(history: History, explicit: bool) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("project");
    fs::create_dir_all(root.join("features")).unwrap();
    fs::create_dir(root.join("e2e")).unwrap();
    write_sources(&root, explicit);
    fs::write(directory.path().join("outside.data"), RUBY).unwrap();
    let alias = root.join("features/alias.feature");
    historical_alias(history, &alias);
    let revision = git_fixture::snapshot(&root);
    if matches!(
        history,
        History::Missing | History::External | History::Absent
    ) {
        if history != History::Absent {
            fs::remove_file(&alias).unwrap();
        }
        link("../ruby.data", &alias);
    }
    fs::write(root.join("steps.js"), format!("{JS}{NEW_JS}")).unwrap();
    Fixture {
        _directory: directory,
        root,
        revision,
    }
}

/// Varies historical alias evidence without changing the selected live corpus.
fn historical_alias(history: History, alias: &Path) {
    let target = match history {
        History::Materialized => {
            fs::write(alias, RUBY).unwrap();
            return;
        }
        History::Absent => return,
        History::Missing => "../absent.data",
        History::External => "../../outside.data",
        History::Native => "../ruby.data",
    };
    link(target, alias);
}

/// Gives each language its own old duplicate and the configured suite a separate feature.
fn write_sources(root: &Path, explicit: bool) {
    fs::write(root.join("ruby.data"), RUBY).unwrap();
    fs::write(
        root.join("features/steps.rb"),
        "Given('ruby') { first }\nGiven('ruby') { second }\n",
    )
    .unwrap();
    fs::write(root.join("steps.js"), JS).unwrap();
    fs::write(
        root.join("e2e/control.feature"),
        "Feature: JS\n  Scenario: one\n    Given ready\n",
    )
    .unwrap();
    let mut paths = vec!["e2e/**/*.feature"];
    if explicit {
        paths.push("features/alias.feature");
    }
    fs::write(
        root.join("cucumber.json"),
        json!({"default":{"paths":paths}}).to_string(),
    )
    .unwrap();
    fs::write(root.join(".cuke-dedup.json"), json!({"rules":{"duplicate-matcher":"error","ambiguous-step":"off","unused-definition":"off","duplicate-handler":"off","overlapping-matcher":"off"}}).to_string()).unwrap();
}

/// Requires every native fixture to execute; unavailable link creation fails the test.
fn link(target: &str, alias: &Path) {
    let target: PathBuf = Path::new(target).components().collect();
    symlink(target, alias).expect("cannot create required native feature fixture");
}

/// Executes the real CLI with one frozen reference and optional changed-path or strict policy.
fn run(fixture: &Fixture, reference: bool, extra: &[&str]) -> Output {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command
        .arg(&fixture.root)
        .args(["--reporters", "jsonl", "--no-metrics"])
        .args(extra);
    if reference {
        command.args(["--baseline-from-ref", &fixture.revision]);
    }
    command.output().unwrap()
}

/// Decodes every finding and summary only after asserting the expected process outcome.
fn rows(output: &Output, status: i32) -> Vec<Value> {
    assert_eq!(
        output.status.code(),
        Some(status),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

/// Checks current selection separately from historical completeness and final subtraction.
fn assert_selected(rows: &[Value], definitions: u64, steps: u64, incomplete: bool) {
    let summary = rows.last().unwrap();
    assert_eq!(summary["type"], "summary");
    assert_eq!(summary["summary"]["definitionsAnalyzed"], definitions);
    assert_eq!(summary["summary"]["featureStepsAnalyzed"], steps);
    assert_eq!(summary["corpus"]["incomplete"], incomplete);
}

/// Requires a real new JS finding while old findings from both languages are subtracted.
fn assert_new_finding(rows: &[Value]) {
    let findings = rows
        .iter()
        .filter(|row| row["rule"] == "duplicate-matcher" && row["active"] == true)
        .collect::<Vec<_>>();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["primary"]["path"], "steps.js");
    assert_eq!(findings[0]["primary"]["line"], 4);
    assert_eq!(rows.last().unwrap()["summary"]["findings"], 1);
}

/// Requires an active Ruby finding before comparison, independently of JavaScript controls.
fn ruby_finding(rows: &[Value]) {
    assert!(rows.iter().any(|row| {
        row["rule"] == "duplicate-matcher"
            && row["active"] == true
            && row["primary"]["path"] == "features/steps.rb"
    }));
}

/// References preserve native live selection and subtract proven scoped evidence beside omissions.
#[test]
fn reference_feature_links_keep_current_selection_and_partial_scopes() {
    for explicit in [false, true] {
        for history in [
            History::Materialized,
            History::Native,
            History::Missing,
            History::External,
        ] {
            let fixture = ruby_fixture(history, explicit);
            let plain = rows(&run(&fixture, false, &[]), 1);
            let (steps, incomplete) = current_counts(explicit, history, false);
            assert_selected(&plain, 6, steps, incomplete);
            ruby_finding(&plain);
            assert_eq!(
                plain
                    .iter()
                    .filter(|row| row["rule"] == "duplicate-matcher")
                    .count(),
                3
            );
            for changed in [false, true] {
                let arguments = if changed {
                    vec!["--changed-since", fixture.revision.as_str()]
                } else {
                    vec![]
                };
                let output = run(&fixture, true, &arguments);
                let report = rows(&output, 1);
                let (steps, incomplete) = current_counts(explicit, history, changed);
                assert_selected(&report, 6, steps, incomplete);
                assert_new_finding(&report);
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert_eq!(
                    stderr.contains("is incomplete"),
                    explicit || history != History::Materialized,
                    "{history:?}, explicit={explicit}: {stderr}"
                );
            }
        }
    }
}

/// Strict historical omissions reject while complete materialized references still retain new findings.
#[test]
fn reference_feature_links_keep_strict_and_missing_scope_refusals() {
    for history in [
        History::Materialized,
        History::Native,
        History::Missing,
        History::Absent,
    ] {
        let fixture = ruby_fixture(history, false);
        let output = run(&fixture, true, &["--fail-on-incomplete"]);
        if history == History::Materialized {
            let report = rows(&output, 1);
            assert_selected(&report, 6, 2, false);
            assert_new_finding(&report);
        } else {
            rows(&output, 2);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("baseline revision") && stderr.contains("incomplete"),
                "{history:?}: {stderr}"
            );
            if history == History::Absent {
                assert!(
                    stderr.contains("skipped the conventional source suite"),
                    "{stderr}"
                );
            }
        }
    }
}

/// Incomplete selected live aliases preserve independent findings and cannot replace a baseline file.
#[test]
fn reference_feature_links_keep_incomplete_update_refusal() {
    let fixture = ruby_fixture(History::Native, true);
    let alias = fixture.root.join("features/alias.feature");
    fs::remove_file(&alias).unwrap();
    link("../absent.data", &alias);
    let baseline = fixture.root.join("baseline.json");
    let original = b"{\"schemaVersion\":3,\"fingerprints\":{}}\n";
    fs::write(&baseline, original).unwrap();
    let output = run(
        &fixture,
        false,
        &["--baseline", "baseline.json", "--update-baseline"],
    );
    let report = rows(&output, 1);
    assert_selected(&report, 6, 1, true);
    assert!(report
        .iter()
        .any(|row| row["rule"] == "duplicate-matcher" && row["primary"]["path"] == "steps.js"));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("was not updated because analysis is incomplete"));
    assert_eq!(fs::read(baseline).unwrap(), original);
}

/// Many sibling targets share literal batches, preserving tracked negatives and untracked positives.
#[cfg(target_os = "linux")]
#[test]
fn feature_link_queries_batch_many_sibling_targets() {
    for tracked in [false, true] {
        let fixture = sibling_fixture(tracked);
        let plain = rows(&run(&fixture, false, &[]), 1);
        assert_selected(&plain, 2, 66, false);
        assert_eq!(
            plain
                .iter()
                .filter(|row| row["rule"] == "ambiguous-step")
                .count(),
            66
        );
        let output = run(&fixture, false, &["--changed-since", &fixture.revision]);
        let report = rows(&output, 1);
        assert_selected(&report, 2, 66, false);
        let findings = report
            .iter()
            .filter(|row| row["rule"] == "ambiguous-step")
            .collect::<Vec<_>>();
        assert_eq!(findings.len(), if tracked { 1 } else { 66 });
        assert!(findings
            .iter()
            .any(|row| row["primary"]["path"] == "control.feature"));
    }
}

/// Zero remaining findings still requires comparable current and historical evidence in both scopes.
#[test]
fn reference_feature_links_subtract_unchanged_complete_and_partial_scopes() {
    for explicit in [false, true] {
        for history in [History::Materialized, History::Native] {
            let fixture = ruby_fixture(history, explicit);
            fs::write(fixture.root.join("steps.js"), JS).unwrap();
            let plain = rows(&run(&fixture, false, &[]), 1);
            let (steps, incomplete) = current_counts(explicit, history, false);
            assert_selected(&plain, 4, steps, incomplete);
            assert!(plain.iter().any(|row| row["rule"] == "duplicate-matcher"
                && row["primary"]["path"] == "features/steps.rb"));
            let output = run(&fixture, true, &[]);
            let report = rows(&output, 0);
            assert_selected(&report, 4, steps, incomplete);
            assert!(!report
                .iter()
                .any(|row| row["rule"] == "duplicate-matcher" && row["active"] == true));
            assert_eq!(
                String::from_utf8_lossy(&output.stderr).contains("is incomplete"),
                explicit || history == History::Native
            );
        }
    }
}

/// An omitted-only reference stays unusable while a complete Ruby reference can subtract findings.
#[test]
fn reference_feature_links_reject_zero_comparable_features() {
    for history in [History::Materialized, History::Native] {
        let fixture = ruby_fixture(history, true);
        let arguments = [
            "--definitions",
            "features/*.rb",
            "--features",
            "features/*.feature",
        ];
        let plain = rows(&run(&fixture, false, &arguments), 1);
        assert_selected(&plain, 2, 1, false);
        assert!(plain.iter().any(|row| row["rule"] == "duplicate-matcher"
            && row["primary"]["path"] == "features/steps.rb"));
        let output = run(&fixture, true, &arguments);
        if history == History::Materialized {
            let report = rows(&output, 0);
            assert_selected(&report, 2, 1, false);
            assert!(!report
                .iter()
                .any(|row| row["rule"] == "duplicate-matcher" && row["active"] == true));
        } else {
            rows(&output, 2);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("baseline revision") && stderr.contains("incomplete"),
                "{stderr}"
            );
            assert!(output.stdout.is_empty());
        }
    }
}

/// Builds many checkout-relative literal leaves under one analysis scope.
#[cfg(target_os = "linux")]
fn sibling_fixture(tracked: bool) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path();
    let root = repository.join("suite");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("steps.js"), JS).unwrap();
    fs::write(
        root.join("control.feature"),
        "Feature: JS\n  Scenario: one\n    Given ready\n",
    )
    .unwrap();
    fs::write(root.join(".cuke-dedup.json"), json!({"rules":{"ambiguous-step":"error","duplicate-matcher":"off","unused-definition":"off"}}).to_string()).unwrap();
    for i in 0..65 {
        let shared = repository.join(format!("shared-{i}"));
        fs::create_dir(&shared).unwrap();
        if tracked {
            fs::write(
                shared.join("content[1].data"),
                "Feature: JS\n  Scenario: one\n    Given ready\n",
            )
            .unwrap();
        }
        link(
            &format!("../shared-{i}/content[1].data"),
            &root.join(format!("alias-{i}.feature")),
        );
    }
    let revision = git_fixture::snapshot(repository);
    if !tracked {
        for i in 0..65 {
            fs::write(
                repository.join(format!("shared-{i}/content[1].data")),
                "Feature: JS\n  Scenario: one\n    Given ready\n",
            )
            .unwrap();
        }
    }
    fs::write(
        root.join("control.feature"),
        "Feature: JS\n  Scenario: one\n    Given ready\n# changed\n",
    )
    .unwrap();
    Fixture {
        _directory: directory,
        root,
        revision,
    }
}

/// Mirrors the documented ownership withdrawal and conservative non-Linux changed-link policy.
fn current_counts(explicit: bool, history: History, changed: bool) -> (u64, bool) {
    let incomplete =
        explicit || (changed && !cfg!(target_os = "linux") && history != History::Materialized);
    (if incomplete { 1 } else { 2 }, incomplete)
}

/// New Ruby findings survive native and materialized link comparisons in both Git modes.
#[test]
fn ruby_reference_and_changed_links_preserve_new_findings() {
    for history in [History::Materialized, History::Native] {
        let fixture = ruby_fixture(history, false);
        fs::write(fixture.root.join("steps.js"), JS).unwrap();
        let ruby = fixture.root.join("features/steps.rb");
        let source = fs::read_to_string(&ruby).unwrap();
        fs::write(
            &ruby,
            format!("{source}Given('fresh') {{ third }}\nGiven('fresh') {{ fourth }}\n"),
        )
        .unwrap();
        for reference in [false, true] {
            let output = run(&fixture, reference, &["--changed-since", &fixture.revision]);
            let report = rows(&output, 1);
            let (steps, incomplete) = current_counts(false, history, true);
            assert_selected(&report, 6, steps, incomplete);
            ruby_finding(&report);
            assert!(report.iter().any(|row| row["rule"] == "duplicate-matcher"
                && row["active"] == true
                && row["primary"]["path"] == "features/steps.rb"
                && row["primary"]["line"] == 3));
            assert_eq!(
                report.last().unwrap()["summary"]["findings"],
                if reference { 1 } else { 2 }
            );
        }
    }
}
