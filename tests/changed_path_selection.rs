use assert_cmd::Command;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[path = "common/git_fixture.rs"]
mod git_fixture;

struct Case {
    from: &'static str,
    to: &'static str,
    feature: &'static str,
    definition: &'static str,
    source: bool,
}

const CASES: [Case; 4] = [
    Case {
        from: "Features/Login.feature",
        to: "Features/Login.feature",
        feature: "Features/Login.feature",
        definition: "Bindings/steps.js",
        source: false,
    },
    Case {
        from: "Features/Login.feature",
        to: "Features/login.feature",
        feature: "Features/login.feature",
        definition: "Bindings/steps.js",
        source: false,
    },
    Case {
        from: "Features",
        to: "features",
        feature: "features/Login.feature",
        definition: "Bindings/steps.js",
        source: false,
    },
    Case {
        from: "Bindings/steps.js",
        to: "Bindings/Steps.js",
        feature: "Features/Login.feature",
        definition: "Bindings/Steps.js",
        source: true,
    },
];

/// Native Git spellings retain changed feature and related-definition findings in both index states.
#[test]
fn changed_mode_projects_native_feature_and_definition_spellings() {
    let mut failed = Vec::new();
    for case in &CASES {
        for edited in [false, true] {
            for staged in [false, true] {
                if std::panic::catch_unwind(|| exercise(case, edited, staged)).is_err() {
                    failed.push(format!(
                        "{} -> {}; edited={edited}, staged={staged}",
                        case.from, case.to
                    ));
                }
            }
        }
    }
    assert!(failed.is_empty(), "failed matrix rows: {failed:?}");
}

/// Checks an independent positive before comparing a renamed or unchanged source against Git.
fn exercise(case: &Case, edited: bool, staged: bool) {
    let directory = fixture();
    let root = directory.path().join("Project");
    let native_alias = case.from == case.to || root.join(case.to).exists();
    let revision = git_fixture::snapshot(directory.path());
    git_fixture::run(
        directory.path(),
        &[
            "config",
            "core.ignorecase",
            if native_alias { "true" } else { "false" },
        ],
    );
    prepare_case(&root, case, native_alias, edited);
    append(&root.join("Control/witness.feature"), "# control edit\n");
    if staged {
        git_fixture::run(directory.path(), &["add", "--all"]);
    }
    eprintln!(
        "{} -> {}; native={native_alias}, edited={edited}, staged={staged}",
        case.from, case.to
    );
    assert_report(&root, None, &[case.feature]);
    let primary = edited || !native_alias;
    let selected = [case.feature];
    assert_report(
        &root,
        Some(&revision),
        if primary { &selected } else { &[] },
    );
}

/// Renames the selected entry and updates only the fixture bytes required by this matrix row.
fn prepare_case(root: &Path, case: &Case, native_alias: bool, edited: bool) {
    if case.from != case.to {
        let intermediate = root.join("renaming-entry");
        fs::rename(root.join(case.from), &intermediate).unwrap();
        fs::rename(intermediate, root.join(case.to)).unwrap();
    }
    configure(
        root,
        if native_alias {
            "Features/Login.feature"
        } else {
            case.feature
        },
    );
    if edited {
        let target = if case.source {
            case.definition
        } else {
            case.feature
        };
        append(
            &root.join(target),
            if case.source {
                "// source edit\n"
            } else {
                "# feature edit\n"
            },
        );
    }
}

/// Changed-path aliases cannot re-admit features excluded by explicit selection or ignore policy.
#[test]
fn changed_native_spellings_preserve_selection() {
    let directory = fixture();
    let root = directory.path().join("Project");
    let revision = git_fixture::snapshot(directory.path());
    fs::rename(
        root.join("Features/Login.feature"),
        root.join("renaming-entry"),
    )
    .unwrap();
    fs::rename(
        root.join("renaming-entry"),
        root.join("Features/login.feature"),
    )
    .unwrap();
    configure(&root, "Features/login.feature");
    append(&root.join("Features/login.feature"), "# feature edit\n");
    append(&root.join("Control/witness.feature"), "# control edit\n");
    assert_report(&root, None, &["Features/login.feature"]);
    for arguments in [
        vec!["--features", "Control/*.feature"],
        vec!["--exclude", "Features/**"],
    ] {
        check_report(&root, None, &[], &arguments, [4, 1]);
        check_report(&root, Some(&revision), &[], &arguments, [4, 1]);
    }
    fs::write(root.join(".cuke-dedupignore"), "Features/**\n").unwrap();
    check_report(&root, Some(&revision), &[], &[], [4, 1]);
    fs::remove_file(root.join(".cuke-dedupignore")).unwrap();
    assert_report(&root, Some(&revision), &["Features/login.feature"]);
}

/// Ruby and JavaScript retain separate changed findings after a native Ruby feature rename.
#[test]
fn changed_native_spelling_projects_ruby_alongside_javascript() {
    let directory = fixture();
    let root = directory.path().join("Project");
    fs::rename(root.join("Features"), root.join("JsSpec")).unwrap();
    configure(&root, "JsSpec/Login.feature");
    fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rules":{"ambiguous-step":"error"}}"#,
    )
    .unwrap();
    fs::create_dir(root.join("features")).unwrap();
    fs::write(
        root.join("features/ruby.feature"),
        "Feature: Ruby\n  Scenario: main\n    Given ruby 8\n",
    )
    .unwrap();
    fs::write(
        root.join("features/steps.rb"),
        "Given('ruby {int}') { ruby_first() }\nGiven('{word} 8') { ruby_second() }\n",
    )
    .unwrap();
    let revision = git_fixture::snapshot(directory.path());
    fs::rename(
        root.join("features/ruby.feature"),
        root.join("renaming-entry"),
    )
    .unwrap();
    fs::rename(
        root.join("renaming-entry"),
        root.join("features/Ruby.feature"),
    )
    .unwrap();
    append(&root.join("features/Ruby.feature"), "# feature edit\n");
    append(&root.join("Control/witness.feature"), "# control edit\n");
    check_report(
        &root,
        None,
        &["JsSpec/Login.feature", "features/Ruby.feature"],
        &[],
        [6, 3],
    );
    check_report(
        &root,
        Some(&revision),
        &["features/Ruby.feature"],
        &[],
        [6, 3],
    );
}

/// Root spelling changes preserve Git's own classification in both staging states.
#[test]
fn changed_native_root_renames_preserve_git_selection() {
    for rename in [false, true] {
        for edited in [false, true] {
            for staged in [false, true] {
                exercise_root(rename, edited, staged);
            }
        }
    }
}

/// Compares final findings with independent Git records after an optional analysis-root rename.
fn exercise_root(rename: bool, edited: bool, staged: bool) {
    let directory = fixture();
    let mut root = directory.path().join("Project");
    let revision = git_fixture::snapshot(directory.path());
    if rename {
        let intermediate = directory.path().join("renaming-root");
        fs::rename(&root, &intermediate).unwrap();
        root = directory.path().join("project");
        fs::rename(intermediate, &root).unwrap();
    }
    if edited {
        append(&root.join("Features/Login.feature"), "# feature edit\n");
    }
    append(&root.join("Control/witness.feature"), "# control edit\n");
    if staged {
        git_fixture::run(directory.path(), &["add", "--all"]);
    }
    assert_report(&root, None, &["Features/Login.feature"]);
    let primary = ["Features/Login.feature"];
    assert_report(
        &root,
        Some(&revision),
        if git_selects_primary(&root, &revision) {
            &primary
        } else {
            &[]
        },
    );
}

/// Owned ASCII fixture names make direct NUL-delimited Git records an independent finding oracle.
fn git_selects_primary(root: &Path, revision: &str) -> bool {
    [
        git_fixture::run(
            root,
            &[
                "diff",
                "--relative",
                "--name-only",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=dirty",
                "--diff-filter=ACMRT",
                revision,
                "--",
            ],
        ),
        git_fixture::run(
            root,
            &["ls-files", "--others", "--exclude-standard", "-z", "--"],
        ),
    ]
    .iter()
    .any(|listing| {
        listing
            .split('\0')
            .any(|path| matches!(path, "Features/Login.feature" | "Bindings/steps.js"))
    })
}

/// Supplies unrelated feature ambiguities and one definition source inside a nested analysis root.
fn fixture() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Project");
    for child in ["Bindings", "Features", "Control"] {
        fs::create_dir_all(root.join(child)).unwrap();
    }
    for (name, contents) in [
        (".cuke-dedup.json", r#"{"definitions":["Bindings/*.js"],"rules":{"ambiguous-step":"error"}}"#),
        ("Bindings/steps.js", "const {Given} = require('@cucumber/cucumber');\nGiven('selected {int}', () => firstAction());\nGiven('{word} 42', () => secondAction());\nGiven('control {int}', () => thirdAction());\nGiven('{word} 17', () => fourthAction());\n"),
        ("Features/Login.feature", "Feature: selected\n  Scenario: main\n    Given selected 42\n"),
        ("Control/witness.feature", "Feature: independent\n  Scenario: control\n    Given control 17\n"),
    ] {
        fs::write(root.join(name), contents).unwrap();
    }
    configure(&root, "Features/Login.feature");
    directory
}

/// Keeps literal feature admission explicit while exercising native or case-sensitive Git behavior.
fn configure(root: &Path, primary: &str) {
    fs::write(
        root.join("cucumber.json"),
        json!({"default":{"paths":[primary,"Control/witness.feature"]}}).to_string(),
    )
    .unwrap();
}

/// Changes Git-visible bytes without changing the analyzer's finding or source location.
fn append(path: &Path, text: &str) {
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

/// Checks final finding paths, complete corpus counts and the independent changed control.
fn assert_report(root: &Path, revision: Option<&str>, primary: &[&str]) {
    check_report(root, revision, primary, &[], [4, 2]);
}

/// Verifies selected final outcomes and counts with optional explicit feature policy.
fn check_report(
    root: &Path,
    revision: Option<&str>,
    primary: &[&str],
    arguments: &[&str],
    counts: [u64; 2],
) {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command
        .arg(root)
        .args(["--reporters", "jsonl", "--no-metrics"])
        .args(arguments);
    if let Some(revision) = revision {
        command.args(["--changed-since", revision]);
    }
    let output = command.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let decoder = serde_json::Deserializer::from_reader(output.stdout.as_slice());
    let rows = decoder
        .into_iter::<Value>()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    let paths = rows
        .iter()
        .filter(|row| row["rule"] == "ambiguous-step")
        .map(|row| PathBuf::from(row["primary"]["path"].as_str().unwrap()))
        .collect::<BTreeSet<_>>();
    let expected = std::iter::once("Control/witness.feature")
        .chain(primary.iter().copied())
        .map(PathBuf::from)
        .collect::<BTreeSet<_>>();
    assert_eq!(paths, expected, "{revision:?}: {rows:?}");
    let summary = rows.last().unwrap();
    assert_eq!(summary["type"], "summary");
    assert_eq!(summary["summary"]["definitionsAnalyzed"], counts[0]);
    assert_eq!(summary["summary"]["featureStepsAnalyzed"], counts[1]);
    assert_eq!(summary["corpus"]["incomplete"], false);
}
