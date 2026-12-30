use assert_cmd::Command;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Output};

const MISSING_SOURCES: &str = "automatic discovery found no supported step-definition source files";
const REQUIRED_SOURCES: &str =
    "no step definitions were extracted because no definition source files were discovered";

/// Builds an original unsupported fixture with optional supported definitions.
fn project(path: &str, source: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for (file, contents) in [
        (
            "steps/StoneSteps.java",
            include_str!("../fixtures/unsupported-java/steps/StoneSteps.java"),
        ),
        (
            "features/stones.feature",
            include_str!("../fixtures/unsupported-java/features/stones.feature"),
        ),
        (path, source),
    ] {
        if file.is_empty() {
            continue;
        }
        let destination = root.join(file);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::write(destination, contents).unwrap();
    }
    fs::write(
        root.join(".cuke-dedup.json"),
        json!({"rules": {
            "duplicate-matcher": "error", "ambiguous-step": "off",
            "unused-definition": "off", "duplicate-handler": "off",
            "overlapping-matcher": "off"
        }})
        .to_string(),
    )
    .unwrap();
    directory
}

/// Runs default discovery, optionally requiring extracted definitions.
fn analyze(root: &Path, required: bool) -> Output {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command
        .current_dir(root)
        .args([".", "--reporters", "jsonl", "--no-metrics"]);
    if required {
        command.arg("--require-definitions");
    }
    command.output().unwrap()
}

/// Checks the final census independently of findings and exit status.
fn assert_summary(summary: &Value, supported: bool) {
    let count = if supported { 2 } else { 0 };
    assert_eq!(summary["type"], "summary");
    assert_eq!(summary["summary"]["definitionsAnalyzed"], count);
    assert_eq!(summary["summary"]["featureStepsAnalyzed"], 1);
    assert_eq!(summary["summary"]["findings"], u32::from(supported));
    assert_eq!(
        summary["corpus"],
        json!({
            "definitionFiles": u32::from(supported),
            "definitionFilesWithDefinitions": u32::from(supported),
            "definitionsExtracted": count, "featureFiles": 1,
            "featureFilesParsed": 1, "featureFilesWithoutSteps": 0, "incomplete": false
        })
    );
    assert_eq!(summary["analysis"]["incomplete"], false);
    assert_eq!(summary["analysis"]["truncated"], false);
    assert_eq!(summary["findingsTruncated"], 0);
    assert_eq!(summary["truncated"], false);
}

/// Checks refusal diagnostics or the exact supported finding endpoints.
fn assert_outcome(output: Output, path: &str, line: u32, required: bool) {
    let supported = !path.is_empty();
    let expected_code = if supported {
        1
    } else if required {
        2
    } else {
        0
    };
    assert_eq!(output.status.code(), Some(expected_code), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.contains(MISSING_SOURCES), !supported, "{stderr}");
    assert_eq!(
        stderr.contains(REQUIRED_SOURCES),
        !supported && required,
        "{stderr}"
    );
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert_eq!(rows.len(), 1 + usize::from(supported));
    assert_summary(rows.last().unwrap(), supported);
    if supported {
        assert!(stderr.is_empty(), "{stderr}");
        let finding = &rows[0];
        assert_eq!(finding["type"], "finding");
        assert_eq!(finding["rule"], "duplicate-matcher");
        assert_eq!(finding["active"], true);
        assert_eq!(
            Path::new(finding["primary"]["path"].as_str().unwrap()),
            Path::new(path)
        );
        assert_eq!(finding["primary"]["line"], line);
        assert_eq!(finding["related"].as_array().unwrap().len(), 1);
        assert_eq!(
            Path::new(finding["related"][0]["path"].as_str().unwrap()),
            Path::new(path)
        );
        assert_eq!(finding["related"][0]["line"], line + 1);
    }
}

/// Separates unsupported Java extraction from parsed features and supported findings.
#[test]
fn unsupported_annotations_preserve_features_and_supported_findings() {
    for (path, source, line) in [
        ("", "", 0),
        (
            "steps.js",
            "import { Given } from '@cucumber/cucumber';\n\
             Given('I count {int} teal stones', () => first());\n\
             Given('I count {int} teal stones', () => second());\n",
            2,
        ),
        (
            "features/step_definitions/steps.rb",
            "Given('I count {int} teal stones') { first }\n\
             Given('I count {int} teal stones') { second }\n",
            1,
        ),
    ] {
        let directory = project(path, source);
        for required in [false, true] {
            assert_outcome(analyze(directory.path(), required), path, line, required);
        }
    }
}
