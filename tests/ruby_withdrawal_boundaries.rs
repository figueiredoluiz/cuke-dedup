use assert_cmd::Command;
use serde_json::Value;
use std::fs;

const PAIR: &str = "Given('shared') { first() }\nThen('shared') { second() }\n";

// Directive, selected dependency source, closed load phase, unresolved dependency.
const LOADS: [(&str, Option<&str>, bool, bool); 4] = [
    ("", None, true, false),
    ("require 'qualification_unknown'", None, false, true),
    (
        "require_relative 'dependency'",
        Some("# ordinary dependency\n"),
        true,
        false,
    ),
    (
        "require_relative 'dependency'",
        Some("boot()\n"),
        false,
        false,
    ),
];

// Source whose containment requires closed loading, scenario-time usage uncertainty.
const CONTAINED: &[(&str, bool)] = &[
    ("def dormant(target); device.send(target); end", true),
    (
        "class RegistryClient; def invoke(target); device.send(target); end; end",
        true,
    ),
    (
        "class RegistryClient; def call(name, *args); remote.send(name, *args); end; end",
        true,
    ),
    (
        "module Helpers; def text; 'ok'; end; end\nclass RegistryClient; include Helpers; end",
        false,
    ),
    (
        "module Vendor; end\nclass Vendor::Service; def dormant(x); device.send(x); end; end",
        true,
    ),
    (
        "def dormant(text); expect(payload).to include(text); end",
        false,
    ),
];

// Source, retained definitions, incompleteness independent of an unresolved dependency.
const STABLE: &[(&str, u64, bool)] = &[
    ("# ordinary source", 2, false),
    (
        "module Options; VALUE='x'; end\nclass RegistryClient; def text; Options::VALUE; end; end",
        2,
        false,
    ),
    (
        "module RegistryHelper; def text; Vendor::DialectHelper.name; end; end",
        2,
        false,
    ),
    (
        "Then('independent') { expect(payload).to include('needle') }",
        3,
        false,
    ),
    ("Then('independent') { device.send(target) }", 3, true),
    ("Before { device.send(target) }", 2, true),
    (
        "case_group('outer') { expect(payload).to include('needle') }",
        0,
        true,
    ),
    (
        "Then('independent') { expect(payload).to include('needle') }.overridable",
        0,
        true,
    ),
    ("CustomStep('independent') { device.send(target) }", 0, true),
    ("device.send(target)", 0, true),
    (
        "class RegistryClient; include Vendor::Helpers; end",
        0,
        true,
    ),
    ("class RegistryClient; extend Forwardable; end", 0, true),
    ("class RegistryClient < Vendor::Base; end", 0, true),
    ("class Vendor::Service; end", 0, true),
];

/// Fresh helpers retain findings only while every selected load preserves their containment proof.
#[test]
fn ruby_contained_effects_require_a_closed_selected_load_graph() {
    for &(source, usage_incomplete) in CONTAINED {
        for (load, dependency, closed, _) in LOADS {
            for input in ruby_sources(source, load) {
                ruby_outcome(
                    &input,
                    dependency,
                    if closed { 2 } else { 0 },
                    !closed || usage_incomplete,
                );
            }
        }
    }
}

/// Missing dependencies preserve independent findings without trusting foreign callbacks or unknown owners.
#[test]
fn ruby_callback_and_owner_boundaries_keep_opposite_final_outcomes() {
    for &(source, definitions, incomplete) in STABLE {
        for (load, dependency, _, unresolved) in LOADS {
            for input in ruby_sources(source, load) {
                ruby_outcome(&input, dependency, definitions, incomplete || unresolved);
            }
        }
    }
}

/// Exercise every order of the source, dependency directive and independent registration pair.
fn ruby_sources(source: &str, load: &str) -> [String; 6] {
    [
        [source, load, PAIR],
        [load, source, PAIR],
        [PAIR, source, load],
        [PAIR, load, source],
        [source, PAIR, load],
        [load, PAIR, source],
    ]
    .map(|parts| parts.join("\n"))
}

/// Run a synthetic Ruby project through the public CLI with strict incompleteness enabled.
fn ruby_outcome(source: &str, dependency: Option<&str>, definitions: u64, incomplete: bool) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("steps.rb"), source).unwrap();
    if let Some(source) = dependency {
        fs::write(root.path().join("dependency.rb"), source).unwrap();
    }
    let output = Command::cargo_bin("cuke-dedup")
        .unwrap()
        .arg(root.path())
        .args([
            "--definitions",
            "*.rb",
            "--reporters",
            "jsonl",
            "--no-metrics",
            "--fail-on-incomplete",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        output.status.code(),
        Some(if incomplete { 2 } else { 1 }),
        "{source}: {stderr}"
    );
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    ruby_assert_summary(&rows, definitions, incomplete, dependency.is_some(), source);
    ruby_assert_pair(&rows, definitions > 0, source);
    ruby_assert_diagnostics(&stderr, definitions, source);
}

/// Check extraction and completeness separately so an empty or partially selected run cannot pass.
fn ruby_assert_summary(
    rows: &[Value],
    definitions: u64,
    incomplete: bool,
    dependency: bool,
    context: &str,
) {
    let summary = rows.last().unwrap();
    assert_eq!(summary["type"], "summary", "{context}");
    assert_eq!(
        summary["summary"]["definitionsAnalyzed"], definitions,
        "{context}"
    );
    assert_eq!(
        summary["corpus"]["definitionFiles"],
        1 + u64::from(dependency),
        "{context}"
    );
    assert_eq!(summary["corpus"]["incomplete"], incomplete, "{context}");
    assert_eq!(summary["findingsTruncated"], 0, "{context}");
}

/// Pin the rule and both locations of the live control, and reject every finding after withdrawal.
fn ruby_assert_pair(rows: &[Value], expected: bool, source: &str) {
    let findings: Vec<_> = rows.iter().filter(|row| row["type"] == "finding").collect();
    assert_eq!(findings.len(), usize::from(expected), "{source}");
    if let Some(finding) = findings.first() {
        let line = source
            .lines()
            .position(|line| line == "Given('shared') { first() }")
            .unwrap()
            + 1;
        assert_eq!(finding["rule"], "duplicate-matcher", "{source}");
        assert_eq!(finding["primary"]["path"], "steps.rb", "{source}");
        assert_eq!(finding["primary"]["line"], line, "{source}");
        assert_eq!(finding["related"].as_array().unwrap().len(), 1, "{source}");
        assert_eq!(finding["related"][0]["path"], "steps.rb", "{source}");
        assert_eq!(finding["related"][0]["line"], line + 1, "{source}");
    }
}

/// Require the located registry cause, distinguishing missing input from registration withdrawal.
fn ruby_assert_diagnostics(stderr: &str, definitions: u64, source: &str) {
    if definitions == 0 {
        let cause = stderr
            .lines()
            .find(|line| line.contains("Ruby DSL redefinition or metaprogramming"))
            .unwrap_or_else(|| panic!("{source}: {stderr}"));
        assert!(cause.contains("steps.rb:"), "{source}: {stderr}");
    }
    if let Some(line) = source
        .lines()
        .position(|line| line == "require 'qualification_unknown'")
    {
        let cause = stderr
            .lines()
            .find(|line| line.contains("Ruby source dependency is unresolved"))
            .unwrap_or_else(|| panic!("{source}: {stderr}"));
        let location = format!("steps.rb:{}:1:", line + 1);
        assert!(cause.contains(&location), "{source}: {stderr}");
    }
}
