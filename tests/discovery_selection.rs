use assert_cmd::Command;
use serde_json::Value;
use std::fs;

/// Conventional Ruby discovery keeps the same final finding with automatic or explicit source selection.
#[test]
fn conventional_selection_preserves_cli_findings() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write_conventional_fixture(root);

    for (name, definitions, expected_exit, expected_definitions, expected_unused) in [
        ("automatic", None, 1, 2, true),
        ("explicit-matching", Some("features/**/*.rb"), 1, 2, true),
        ("explicit-conflicting", Some("other/**/*.rb"), 0, 0, false),
    ] {
        assert_selection(
            root,
            name,
            definitions,
            expected_exit,
            expected_definitions,
            expected_unused,
        );
    }
}

/// Creates one matched and one unused Ruby step definition.
fn write_conventional_fixture(root: &std::path::Path) {
    fs::create_dir(root.join("features")).unwrap();
    fs::write(
        root.join("features/only.feature"),
        "Feature: selected\n  Scenario: one\n    Given ready\n",
    )
    .unwrap();
    fs::write(
        root.join("features/steps.rb"),
        "Given('ready') { work }\nGiven('orphan') { work }\n",
    )
    .unwrap();
}

/// Checks final CLI findings and summary counts for one source-selection policy.
fn assert_selection(
    root: &std::path::Path,
    name: &str,
    definitions: Option<&str>,
    expected_exit: i32,
    expected_definitions: i32,
    expected_unused: bool,
) {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command.arg(root).args(["--reporters", "jsonl"]);
    if let Some(pattern) = definitions {
        command.args(["--definitions", pattern]);
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "{name}: {stderr}; {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let records: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let summary = records.last().unwrap();
    assert_eq!(summary["type"], "summary", "{name}: {records:?}");
    assert_eq!(summary["summary"]["featureStepsAnalyzed"], 1, "{name}");
    assert_eq!(
        summary["summary"]["definitionsAnalyzed"], expected_definitions,
        "{name}"
    );
    let unused: Vec<_> = records
        .iter()
        .filter(|record| record["rule"] == "unused-definition")
        .collect();
    assert_eq!(
        unused.len(),
        usize::from(expected_unused),
        "{name}: {records:?}"
    );
    if expected_unused {
        assert_eq!(unused[0]["primary"]["path"], "features/steps.rb", "{name}");
        assert_eq!(unused[0]["primary"]["line"], 2, "{name}");
    }
}
