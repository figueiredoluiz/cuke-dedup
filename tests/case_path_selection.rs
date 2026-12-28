use assert_cmd::Command;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

/// Literal normalization retains a selected feature and an independent finding.
#[test]
fn cucumber_literal_path_normalization() {
    let directory = fixture();
    for selection in [
        "Suite/",
        "./Suite/",
        "Suite/Login.feature",
        "./Suite/Login.feature:3:4",
        "Suite\\Login.feature:3",
    ] {
        assert_selection(directory.path(), selection, &["Suite/Login.feature"]);
    }
}

/// Native case aliases select the same feature, while distinct filesystem names stay separate.
#[test]
fn cucumber_literal_path_native_case_aliases() {
    let directory = fixture();
    let root = directory.path();
    let native_alias = root.join("suite/login.feature").is_file();
    eprintln!("native case-insensitive alias available: {native_alias}");
    let expected = if native_alias {
        &["Suite/Login.feature"][..]
    } else {
        &[][..]
    };
    for selection in ["suite/", "Suite/login.feature", "suite/login.feature:3:4"] {
        assert_selection(root, selection, expected);
    }
}

/// Directory-form literals naming regular files cannot gain native file selection.
#[test]
fn cucumber_file_literals_preserve_directory_intent() {
    let directory = fixture();
    for selection in [
        "Suite/Login.feature/",
        "Suite/Login.feature//",
        "Suite/Login.feature/.",
        "Suite/Login.feature/./",
        "Suite\\Login.feature\\",
        "suite/login.feature/",
        "Suite/Login.feature/:3:4",
    ] {
        assert_selection(directory.path(), selection, &[]);
    }
    assert_selection(
        directory.path(),
        "Suite/Login.feature",
        &["Suite/Login.feature"],
    );
    assert_selection(directory.path(), "Suite/", &["Suite/Login.feature"]);
}

/// Case-only directory and basename renames preserve native spelling and exact-case controls.
#[test]
fn cucumber_literal_paths_follow_case_only_renames() {
    let directory = fixture();
    let root = directory.path();
    fs::rename(root.join("Suite"), root.join("Renaming")).unwrap();
    fs::rename(root.join("Renaming"), root.join("suite")).unwrap();
    let native_alias = root.join("Suite/Login.feature").is_file();
    let directory_selection = if native_alias {
        &["suite/Login.feature"][..]
    } else {
        &[][..]
    };
    assert_selection(root, "Suite/", directory_selection);
    assert_selection(root, "suite/", &["suite/Login.feature"]);
    fs::rename(
        root.join("suite/Login.feature"),
        root.join("suite/renaming"),
    )
    .unwrap();
    fs::rename(
        root.join("suite/renaming"),
        root.join("suite/login.feature"),
    )
    .unwrap();
    let leaf_selection = if native_alias {
        &["suite/login.feature"][..]
    } else {
        &[][..]
    };
    assert_selection(root, "Suite/Login.feature", leaf_selection);
    assert_selection(root, "suite/login.feature", &["suite/login.feature"]);
}

/// Wildcards stay case-sensitive even when the filesystem resolves literal aliases.
#[test]
fn cucumber_wildcards_keep_case_sensitive_selection() {
    let directory = fixture();
    for (selection, expected) in [
        ("suite/**/*.feature", &[][..]),
        ("Suite/*.FEATURE", &[][..]),
        ("Suite/*.feature", &["Suite/Login.feature"][..]),
        ("Suite/[Ll]ogin.feature", &["Suite/Login.feature"][..]),
    ] {
        assert_selection(directory.path(), selection, expected);
    }
}

/// An existing case-distinct sibling cannot inherit the other directory's selection.
#[test]
fn cucumber_case_distinct_directories_remain_separate() {
    let directory = fixture();
    let root = directory.path();
    if root.join("suite/Login.feature").exists() {
        assert_selection(root, "Suite/", &["Suite/Login.feature"]);
        return;
    }
    write(
        root,
        "suite/Other.feature",
        "Feature: distinct\n  Scenario: separate\n    Given control witness\n",
    );
    assert_selection(root, "Suite/", &["Suite/Login.feature"]);
    assert_selection(root, "suite/", &["suite/Other.feature"]);
}

/// Missing and ignored literals preserve the independent selected finding.
#[test]
fn cucumber_missing_and_ignored_literals_stay_unselected() {
    let directory = fixture();
    let root = directory.path();
    assert_selection(root, "Missing/", &[]);
    write(root, ".cuke-dedupignore", "Suite/\n");
    assert_selection(root, "Suite/", &[]);
}

/// Native normalization cannot override explicit feature selection or exclusion.
#[test]
fn cucumber_native_literals_preserve_explicit_selection() {
    let directory = fixture();
    let root = directory.path();
    let selection = if root.join("suite/Login.feature").is_file() {
        "suite/"
    } else {
        "Suite/"
    };
    for arguments in [
        ["--features", "Control/*.feature"],
        ["--exclude", "Suite/**"],
    ] {
        assert_selection(root, selection, &["Suite/Login.feature"]);
        assert_selection_with(root, selection, &[], &arguments);
    }
    assert_selection(root, selection, &["Suite/Login.feature"]);
    write(
        root,
        ".cuke-dedup.json",
        r#"{"features":["Control/*.feature"],"definitions":["steps.js"],"rules":{"ambiguous-step":"error"}}"#,
    );
    assert_selection(root, selection, &[]);
}

/// Cucumber literal spelling never changes Playwright-BDD's independent path rules.
#[test]
fn playwright_literals_keep_existing_case_sensitive_selection() {
    let directory = fixture();
    let root = directory.path();
    write(root, "playwright.config.js", "const {defineBddConfig} = require('playwright-bdd');\nconst testDir = defineBddConfig({features: ['suite/', 'Control/']});\nmodule.exports = {testDir};\n");
    assert_selection(root, "Suite/", &[]);
}

/// Literal aliases cannot select a feature by traversing a configured directory link.
#[cfg(unix)]
#[test]
fn cucumber_literal_directory_links_stay_unselected() {
    let directory = fixture();
    let root = directory.path();
    std::os::unix::fs::symlink(root.join("Suite"), root.join("Alias")).unwrap();
    assert_selection(root, "Alias/", &[]);
    assert_selection(root, "Suite/", &["Suite/Login.feature"]);
}

/// Literal file links retain their existing display spelling instead of selecting the target twice.
#[cfg(unix)]
#[test]
fn cucumber_literal_file_links_keep_independent_findings() {
    let directory = fixture();
    let root = directory.path();
    std::os::unix::fs::symlink(root.join("Suite/Login.feature"), root.join("Alias.feature"))
        .unwrap();
    assert_selection(root, "Alias.feature", &["Alias.feature"]);
    assert_selection(root, "Suite/Login.feature", &["Suite/Login.feature"]);
}

/// A denied literal directory cannot gain selection through spelling normalization.
#[cfg(unix)]
#[test]
fn cucumber_denied_literal_directory_stays_incomplete() {
    use std::os::unix::fs::PermissionsExt;
    let directory = fixture();
    let root = directory.path();
    let suite = root.join("Suite");
    fs::set_permissions(&suite, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&suite).is_err() {
        write(
            root,
            "cucumber.json",
            r#"{"default":{"paths":["suite/","Control/"]}}"#,
        );
        let output = selection_output(root, &[]);
        fs::set_permissions(&suite, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("failed while walking target directory"),
            "{stderr}"
        );
        assert!(stderr.contains("Permission denied"), "{stderr}");
    }
    fs::set_permissions(&suite, fs::Permissions::from_mode(0o755)).unwrap();
    assert_selection(root, "Suite/", &["Suite/Login.feature"]);
}

/// Native literal selection still enforces the feature input limit before reading.
#[test]
fn cucumber_native_literals_preserve_input_bounds() {
    let directory = fixture();
    let root = directory.path();
    let native_alias = root.join("suite/Login.feature").is_file();
    let selection = if native_alias { "suite/" } else { "Suite/" };
    let large = root.join("Suite/Large.feature");
    fs::File::create(&large)
        .unwrap()
        .set_len(8_388_609)
        .unwrap();
    configure_selection(root, selection);
    let output = selection_output(root, &[]);
    fs::remove_file(large).unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("exceeds the 8388608-byte input limit"),
        "{stderr}"
    );
    assert_selection(root, "Suite/", &["Suite/Login.feature"]);
}

/// A proven literal alias preserves independent JavaScript and conventional Ruby findings.
#[test]
fn cucumber_native_literals_preserve_mixed_suite_ownership() {
    let directory = fixture();
    let root = directory.path();
    write(
        root,
        ".cuke-dedup.json",
        r#"{"rules":{"ambiguous-step":"error"}}"#,
    );
    write(
        root,
        "features/ruby.feature",
        "Feature: ruby\n  Scenario: selected\n    Given ruby ruby\n",
    );
    write(
        root,
        "features/steps.rb",
        "Given('ruby {word}') { primary_work }\nGiven('{word} ruby') { other_work }\n",
    );
    let selection = if root.join("suite/Login.feature").is_file() {
        "suite/"
    } else {
        "Suite/"
    };
    for selection in ["Suite/", selection] {
        configure_selection(root, selection);
        let rows = selection_rows(root, &[]);
        assert_outcome(
            &rows,
            selection,
            &["Suite/Login.feature", "features/ruby.feature"],
            6,
        );
    }
}

/// Creates independent feature ambiguities so every row checks an observable finding.
fn fixture() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write(
        root,
        ".cuke-dedup.json",
        r#"{"definitions":["steps.js"],"rules":{"ambiguous-step":"error"}}"#,
    );
    write(root, "steps.js", "const {Given} = require('@cucumber/cucumber');\nGiven('primary {word}', () => primaryWork());\nGiven('{word} token', () => tokenWork());\nGiven('control {word}', () => controlWork());\nGiven('{word} witness', () => witnessWork());\n");
    write(
        root,
        "Suite/Login.feature",
        "Feature: primary\n  Scenario: selected\n    Given primary token\n",
    );
    write(
        root,
        "Control/control.feature",
        "Feature: control\n  Scenario: independent\n    Given control witness\n",
    );
    directory
}

/// Checks native display paths and final ambiguity outcomes without overriding framework selection.
fn assert_selection(root: &Path, selection: &str, selected: &[&str]) {
    assert_selection_with(root, selection, selected, &[]);
}

/// Runs a selection row with explicit CLI controls.
fn assert_selection_with(root: &Path, selection: &str, selected: &[&str], arguments: &[&str]) {
    configure_selection(root, selection);
    let rows = selection_rows(root, arguments);
    assert_outcome(&rows, selection, selected, 4);
}

/// Serializes the selected Cucumber path and its independent control.
fn configure_selection(root: &Path, selection: &str) {
    write(
        root,
        "cucumber.json",
        &json!({"default":{"paths":[selection,"Control/"]}}).to_string(),
    );
}

/// Runs the same CLI entry point for successful reports and fatal refusal controls.
fn selection_output(root: &Path, arguments: &[&str]) -> std::process::Output {
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .arg(root)
        .args(["--reporters", "jsonl", "--no-metrics"])
        .args(arguments)
        .output()
        .unwrap()
}

/// Runs the actual analyzer and decodes all final JSONL records.
fn selection_rows(root: &Path, arguments: &[&str]) -> Vec<Value> {
    let output = selection_output(root, arguments);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter()
        .collect::<Result<Vec<Value>, _>>()
        .expect("path-selection CLI must emit valid JSON records")
}

/// Pins exact finding paths, corpus counts and completeness for one selection row.
fn assert_outcome(rows: &[Value], selection: &str, selected: &[&str], definitions: usize) {
    let report = rows.last().unwrap();
    assert_eq!(report["type"], "summary", "{selection}: {rows:?}");
    let mut paths: Vec<_> = rows
        .iter()
        .filter(|finding| finding["rule"] == "ambiguous-step")
        .map(|finding| finding["primary"]["path"].as_str().unwrap())
        .collect();
    paths.sort_unstable();
    let mut expected = vec!["Control/control.feature"];
    expected.extend_from_slice(selected);
    expected.sort_unstable();
    assert_eq!(paths, expected, "{selection}: {rows:?}");
    assert_eq!(report["summary"]["featureStepsAnalyzed"], expected.len());
    assert_eq!(report["summary"]["definitionsAnalyzed"], definitions);
    assert_eq!(
        report["corpus"]["incomplete"], false,
        "{selection}: {rows:?}"
    );
}

/// Writes synthetic fixture content beneath its owned temporary root.
fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}
