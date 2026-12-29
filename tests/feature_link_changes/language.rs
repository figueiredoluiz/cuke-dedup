use assert_cmd::Command;
use std::{fs, path::Path};

/// Writes two conflicting handlers with the same matcher in the selected source language.
pub(super) fn write_steps(root: &Path, language: &str) {
    let source = match language {
        "js" => "import { Given } from '@cucumber/cucumber';\nGiven('ready', () => first());\nGiven('ready', () => second());\n",
        "rb" => "Given('ready') { first }\nGiven('ready') { second }\n",
        _ => panic!("unsupported fixture language: {language}"),
    };
    fs::write(root.join(format!("steps.{language}")), source).unwrap();
}

/// Selects Ruby inputs explicitly while preserving the existing JavaScript discovery controls.
pub(super) fn command(root: &Path, language: &str) -> Command {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command
        .arg(root)
        .args(["--changed-since", "HEAD", "--reporters", "jsonl"]);
    if language == "rb" {
        command.args(["--definitions", "steps.rb", "--features", "alias.feature"]);
    }
    command
}
