use assert_cmd::Command;
use cuke_dedup::ruby::RUBY;
use cuke_dedup::typescript::JAVASCRIPT;
use predicates::prelude::*;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command as ProcessCommand;

mod common;
use common::records;

/// Builds a CLI command selecting the supplied definition pattern with JSONL output and metrics disabled.
fn project_command(root: &std::path::Path, patterns: &str) -> Command {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command.arg(root).args([
        "--definitions",
        patterns,
        "--reporters",
        "jsonl",
        "--no-metrics",
    ]);
    command
}

/// Runs the selected project command with extra arguments and returns its process output.
fn run_project(root: &std::path::Path, patterns: &str, extra: &[&str]) -> std::process::Output {
    project_command(root, patterns)
        .args(extra)
        .output()
        .unwrap()
}

/// Runs top-level Ruby sources in a project and parses their JSONL records.
fn project_records(root: &std::path::Path) -> Vec<Value> {
    records(run_project(root, "*.rb", &[]).stdout)
}

/// Runs an isolated Ruby source fixture and returns its exit code, JSONL records, and stderr.
fn analyze(source: &str, extra: &[&str]) -> (i32, Value, String) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("steps.rb"), source).unwrap();
    let output = run_project(dir.path(), "*.rb", extra);
    let records = records(output.stdout);
    (
        output.status.code().unwrap(),
        Value::Array(records),
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// Asserts whether JSONL records contain an exact duplicate-handler finding.
fn assert_handler_finding(rows: &Value, expected: bool, source: &str) {
    assert_eq!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["rule"] == "duplicate-handler"),
        expected,
        "{source}"
    );
}

/// Writes a captured Given provider and a consumer that registers two identical matchers.
fn write_registration_provider_fixture(root: &std::path::Path) {
    fs::write(root.join("provider.rb"), "REGISTER = method(:Given)").unwrap();
    fs::write(
        root.join("consumer.rb"),
        "register = REGISTER; register.call('same') { work() }; register.call('same') { work() }",
    )
    .unwrap();
}

/// Asserts discovery completeness and duplicate-handler presence for a source with an expected definition count.
fn assert_resolved_handler_source(source: &str, count: usize) {
    let (_, rows, _) = analyze(source, &[]);
    assert_discovery(rows.as_array().unwrap(), count, count == 0, source);
    assert_handler_finding(&rows, count > 0, source);
}

/// Asserts the final summary's analyzed-definition count and corpus incompleteness.
fn assert_discovery(rows: &[Value], definitions: usize, incomplete: bool, source: &str) {
    let summary = rows.last().unwrap();
    assert_eq!(
        summary["summary"]["definitionsAnalyzed"], definitions,
        "{source}"
    );
    assert_eq!(summary["corpus"]["incomplete"], incomplete, "{source}");
}

/// Checks both registration trust and the observable duplicate-matcher result of composition.
fn assert_local_mixin_outcome(
    exit: i32,
    rows: &[Value],
    stderr: &str,
    trusted: bool,
    source: &str,
) {
    assert_discovery(rows, if trusted { 2 } else { 0 }, !trusted, source);
    assert_eq!(exit, if trusted { 1 } else { 2 }, "{source}: {stderr}");
    assert_eq!(
        rows.iter()
            .filter(|row| row["rule"] == "duplicate-matcher")
            .count(),
        usize::from(trusted),
        "{source}: {stderr}"
    );
}

/// Runs a helper prelude with one selected feature and strict completeness enabled.
fn closed_helper_records(source: &str) -> (i32, Vec<Value>, String) {
    ruby_records_run(
        &[
            ("steps.rb", source),
            (
                "usage.feature",
                "Feature: Usage\n Scenario: One\n  Given same\n",
            ),
        ],
        None,
        &["--fail-on-incomplete"],
    )
}

/// Checks both retained matcher locations or their complete withdrawal.
fn assert_matcher_pair(rows: &[Value], first: usize, trusted: bool, context: &str) {
    let expected = if trusted {
        vec![format!("steps.rb:{first} steps.rb:{}", first + 1)]
    } else {
        Vec::new()
    };
    assert_eq!(
        ruby_rule_locations(rows, "duplicate-matcher"),
        expected,
        "{context}"
    );
}

/// Checks exact retained matcher locations, strict completeness and contrary withdrawal.
fn assert_closed_helper_outcome(prelude: &str, trusted: bool) {
    let first = prelude.bytes().filter(|byte| *byte == b'\n').count() + 2;
    let source = format!("{prelude}\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
    let (exit, rows, stderr) = closed_helper_records(&source);
    let rows = rows.as_slice();
    assert_local_mixin_outcome(exit, rows, &stderr, trusted, &source);
    assert_matcher_pair(rows, first, trusted, &source);
    if trusted {
        assert_eq!(stderr, "", "{source}");
    } else {
        assert!(
            stderr.contains("unresolved") || stderr.contains("untrusted"),
            "{source}: {stderr}"
        );
    }
}

/// Anonymous valid literal constructors preserve registrations with and without local mixins.
#[test]
fn ruby_struct_helpers_preserve_registration_findings() {
    let composition =
        "module Formatting; def format; :ok; end; end\nclass Receiver; include Formatting; end\n";
    for superclass in [
        "",
        " < Struct.new(:name)",
        " < ::Struct.new(:name)",
        " < Struct.new()",
        " < Struct.new",
        " < Struct.new(nil)",
        " < Struct.new(:name, :age)",
        " < Struct.new(nil, 'name')",
        " < Struct.new(:name, keyword_init: true)",
        " < Struct.new(:name, keyword_init: false)",
        " < Struct.new(:name, keyword_init: nil)",
    ] {
        for prefix in ["", composition] {
            let source = format!("{prefix}# helper declaration\nclass Shape{superclass}; def ordinary; :ok; end; end");
            assert_closed_helper_outcome(&source, true);
        }
    }
    assert_closed_helper_outcome(
        &format!("{composition}module Support; class Shape < ::Struct.new(:name); end; end"),
        true,
    );
    assert_closed_helper_outcome(&format!("{composition}module Support; module Struct; end; class Shape < ::Struct.new(:name); end; end"), true);
}

/// Unknown or eager constructors and conflicting class owners cannot acquire registration trust.
#[test]
fn ruby_struct_helpers_refuse_unproven_constructors() {
    let composition = "module Formatting; end\nclass Receiver; include Formatting; end\n";
    for superclass in [
        "Struct.new('Named', :name)",
        "Struct.new(:name, :name)",
        "Struct.new(:name, 'name')",
        r#"Struct.new(:name, "\x6eame")"#,
        "Foreign.new(:name)",
        "Struct.new(:name=)",
        "Struct.new(:name, unknown: true)",
        "Struct.new(:name, keyword_init: 1)",
        "Struct.new(*[:name])",
        "Struct.new(name)",
        "Struct.new(:name) { Given('eager') { work() } }",
        "Struct.new(:name, &handler)",
        "Object",
    ] {
        assert_closed_helper_outcome(
            &format!("{composition}class Shape < {superclass}; end"),
            false,
        );
    }
    for prelude in [
        "class Shape; end\nclass Shape < Struct.new(:name); end",
        "class Shape < Struct.new(:name); end\nclass Shape; end",
        "module Shape; end\nclass Shape < Struct.new(:name); end",
        "module Support; module Struct; end; class Shape < Struct.new(:name); end; end",
        "module Support; class Shape < Struct.new(:name); end; end",
        "def Struct.new(*); Object.class_eval { define_method(:Given) {} }; Class.new; end\nclass Shape < Struct.new(:name); end",
        "def Struct.inherited(child); Object.class_eval { define_method(:Given) {} }; end\nclass Shape < Struct.new(:name); end",
    ] {
        assert_closed_helper_outcome(&format!("{composition}{prelude}"), false);
    }
}

/// Every selected dependency participates in constructor identity and eager-effect admission.
#[test]
fn ruby_struct_helpers_require_closed_loaded_dependencies() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("usage.feature"),
        "Feature: Usage\n Scenario: One\n  Given same\n",
    )
    .unwrap();
    let steps = "require_relative 'helper'\nclass Shape < Struct.new(:name); end\nGiven('same') { first() }\nThen('same') { second() }\n";
    fs::write(root.path().join("steps.rb"), steps).unwrap();
    for (helper, trusted) in [
        ("module Support; end", true),
        (
            "def Struct.new(*); Object.class_eval { define_method(:Given) {} }; Class.new; end",
            false,
        ),
        ("class Shape; end", false),
        ("require_relative 'missing'", false),
    ] {
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(root.path(), "steps.rb"), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, helper);
        let expected = if trusted {
            vec!["steps.rb:3 steps.rb:4"]
        } else {
            Vec::new()
        };
        assert_eq!(
            ruby_rule_locations(&rows, "duplicate-matcher"),
            expected,
            "{helper}: {stderr}"
        );
    }
}

/// Deferred helper dispatch retains its existing indirect-usage warning after registration recovery.
#[test]
fn ruby_struct_helpers_preserve_deferred_usage_uncertainty() {
    for superclass in ["", " < Struct.new(:name)", " < ::Struct.new(:name)"] {
        let source = format!("class Shape{superclass}\n  def log(level, message); logger.send(level, message); end\nend\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        let (exit, rows, stderr) = analyze(&source, &["--fail-on-incomplete"]);
        assert_eq!(exit, 2, "{source}: {stderr}");
        assert_discovery(rows.as_array().unwrap(), 2, true, &source);
        assert_eq!(
            ruby_rule_locations(rows.as_array().unwrap(), "duplicate-matcher"),
            ["steps.rb:4 steps.rb:5"],
            "{source}: {stderr}"
        );
        assert!(
            stderr.contains("indirect step usage is unresolved"),
            "{source}: {stderr}"
        );
        assert!(!stderr.contains("withdrawn by"), "{source}: {stderr}");
    }
}

/// Resolved constant statements preserve registrations without evaluating arbitrary expressions.
#[test]
fn ruby_resolved_load_constants_preserve_registration_findings() {
    let composition =
        "module Formatting; def format; :ok; end; end\nclass Receiver; include Formatting; end\n";
    for prelude in [
        "",
        "VALUE = 1\nVALUE",
        "VALUE = 1\n::VALUE",
        "VALUE = 'literal'\nCOPY = VALUE\nCOPY",
        "module Local; end\nLocal",
        "module Local; VALUE = 1; end\nLocal::VALUE",
        "module Local; VALUE = 1; end\nCOPY = ::Local::VALUE\nCOPY",
        "module Local; VALUE = 1; VALUE; end",
        "module Outer; VALUE = 1; module Inner; VALUE; end; end",
        "VALUE = 1\nmodule Local; VALUE = 2; VALUE; ::VALUE; end",
        "class Local; VALUE = 1; VALUE; end",
        "module Local; end\nCOPY = Local\nCOPY",
        "VALUE = 1; VALUE\nclass Shape < Struct.new(:name); def ordinary; :ok; end; end",
        "module OwnMixin; end\nclass OwnReceiver; VALUE = 1; VALUE; include OwnMixin; end",
        "VALUE = 1\nmodule OwnMixin; end\nclass OwnReceiver; include OwnMixin; ::VALUE; end",
    ] {
        for prefix in ["", composition] {
            assert_closed_helper_outcome(&format!("{prefix}{prelude}"), true);
        }
    }
    for value in [
        "1.5",
        "true",
        "false",
        "nil",
        ":literal",
        "'string'",
        "/literal/",
    ] {
        assert_closed_helper_outcome(&format!("{composition}VALUE = {value}\nVALUE"), true);
    }
}

/// Namespace aliases retain ownership exposure when protected methods can escape through them.
#[test]
fn ruby_resolved_load_constants_preserve_alias_exposure() {
    for (source, trusted) in [
        ("module Local; def Given(*); end; end", true),
        ("module Local; end\nCOPY = Local\nclass Reader; def value; COPY; end; end", true),
        ("VALUE = 1\nCOPY = VALUE\nCOPY", true),
        ("module Local; def Given(*); end; end\nclass Reader; def value; Local; end; end", false),
        ("module Local; def Given(*); end; end\nCOPY = Local\nclass Reader; def value; COPY; end; end", false),
        ("module Local; def Given(*); end; end\nCOPY = Local", false),
        ("module Local; def Given(*); end; end\nCOPY = ::Local\nOTHER = COPY\nclass Reader; def value; OTHER; end; end", false),
        ("module Outer; module Local; def Given(*); end; end; COPY = Local; class Reader; def value; COPY; end; end; end", false),
    ] {
        assert_closed_helper_outcome(source, trusted);
    }
}

/// Missing, unordered or effectful values cannot close an otherwise deferred load phase.
#[test]
fn ruby_resolved_load_constants_refuse_uncertain_values() {
    let composition = "module Formatting; end\nclass Receiver; include Formatting; end\n";
    for prelude in [
        "MISSING",
        "VALUE\nVALUE = 1",
        "COPY = VALUE\nVALUE = 1",
        "VALUE = OTHER\nOTHER = VALUE",
        "VALUE = 1\nVALUE = 2\nVALUE",
        "VALUE = 1 if condition\nVALUE",
        "VALUE ||= 1\nVALUE",
        "class Helper; def dormant; VALUE ||= 1; end; end\nHelper::VALUE",
        "class Helper; def dormant; VALUE &&= 1; end; end\nHelper::VALUE",
        "class Helper; def dormant; VALUE += 1; end; end\nHelper::VALUE",
        "module Helper; def dormant; VALUE ||= 1; end; end\nHelper::VALUE",
        "class Helper; def dormant; ::VALUE ||= 1; end; end\nVALUE",
        "class Helper; def dormant; VALUE ||= 1; end; end\nCOPY = Helper::VALUE\nCOPY",
        "if false; class Helper; VALUE = 1; end; end\nHelper::VALUE",
        "later do; class Helper; VALUE = 1; end; end\nHelper::VALUE",
        "VALUE = work()\nVALUE",
        "VALUE = [1]\nVALUE",
        "VALUE = 1 + 2\nVALUE",
        "VALUE = \"#{work()}\"\nVALUE",
        "VALUE = 1\nconsume(VALUE)",
        "VALUE = 1\nmodule Local; VALUE; VALUE = 2; end",
        "module Local; VALUE = 1; end\nCOPY = Local\nCOPY::VALUE",
        "module Local; VALUE = 1; end\nLocal::VALUE = 2",
        "module Local; end\nclass Local; end\nLocal",
        "module Local; def self.const_missing(name); send(name); end; end\nLocal::MISSING",
        "VALUE = 1\nclass Local < ::Struct.new(:name); VALUE; end",
        "module Outer; VALUE = 1; end\nmodule OwnMixin; end\nmodule OwnMixin::Outer; end\nclass OwnReceiver; include OwnMixin; Outer::VALUE; end",
    ] {
        assert_closed_helper_outcome(&format!("{composition}{prelude}"), false);
    }
}

/// Constant recovery preserves the helper-only diagnostic rather than granting indirect-usage trust.
#[test]
fn ruby_resolved_load_constants_keep_deferred_usage_uncertain() {
    for prelude in [
        "",
        "VALUE = 1\nVALUE\n",
        "module Local; VALUE = 1; end\nLocal::VALUE\n",
    ] {
        let source = format!("{prelude}class Helper; def log(level, message); logger.send(level, message); end; end\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        let (exit, rows, stderr) = analyze(&source, &["--fail-on-incomplete"]);
        assert_eq!(exit, 2, "{source}: {stderr}");
        assert_discovery(rows.as_array().unwrap(), 2, true, &source);
        let first = prelude.lines().count() + 2;
        assert_eq!(
            ruby_rule_locations(rows.as_array().unwrap(), "duplicate-matcher"),
            [format!("steps.rb:{first} steps.rb:{}", first + 1)],
            "{source}"
        );
        assert!(
            stderr.contains("indirect step usage is unresolved"),
            "{source}: {stderr}"
        );
        assert!(!stderr.contains("withdrawn by"), "{source}: {stderr}");
    }
}

/// Checks strict discovery and exact matcher members for one constant provider project.
fn assert_constant_dependency_project(root: &Path, source: &str, helper: &str, trusted: bool) {
    let (exit, rows, stderr) = ruby_jsonl(ruby_cli(root, "steps.rb"), &["--fail-on-incomplete"]);
    assert_local_mixin_outcome(exit, &rows, &stderr, trusted, source);
    let expected = if trusted {
        vec!["steps.rb:5 steps.rb:6"]
    } else {
        Vec::new()
    };
    assert_eq!(
        ruby_rule_locations(&rows, "duplicate-matcher"),
        expected,
        "{source}: {helper}: {stderr}"
    );
    if trusted {
        assert_eq!(stderr, "");
    }
}

/// Cross-file constants require an earlier resolved load and unique closed provider declarations.
#[test]
fn ruby_resolved_load_constants_require_ordered_dependencies() {
    for (before, helper, trusted) in [
        (true, "module Local; VALUE = 1; end", true),
        (true, "module Local; VALUE = 1; end\nCOPY = Local", true),
        (true, "module Local; VALUE = 1; def Given(*); end; end\nCOPY = Local\nclass Reader; def value; COPY; end; end", false),
        (false, "module Local; VALUE = 1; end", false),
        (true, "module Local; VALUE = work(); end", false),
        (true, "module Local; VALUE = 1; VALUE = 2; end", false),
        (true, "module Local; VALUE = ::Gem::Version.new('1.2'); end", true),
        (false, "module Local; VALUE = ::Gem::Version.new('1.2'); end", false),
        (true, "module Local; VALUE = ::Gem::Version.new('1..2'); end", false),
        (
            true,
            "require_relative 'missing'\nmodule Local; VALUE = 1; end",
            false,
        ),
        (
            true,
            "require_relative 'steps'\nmodule Local; VALUE = 1; end",
            false,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("usage.feature"),
            "Feature: Usage\n Scenario: One\n  Given same\n",
        )
        .unwrap();
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        let load = "require_relative 'helper'";
        let prelude = if before {
            format!("{load}\nLocal::VALUE")
        } else {
            format!("Local::VALUE\n{load}")
        };
        let source = format!("{prelude}\nmodule Formatting; end\nclass Receiver; include Formatting; end\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        fs::write(root.path().join("steps.rb"), &source).unwrap();
        assert_constant_dependency_project(root.path(), &source, helper, trusted);
    }
}

/// Local mixins preserve real registrations only where loading the suite proves their dispatch.
#[test]
fn ruby_local_mixins_preserve_registration_findings() {
    let registrations = "Given('same') { first() }\nThen('same') { second() }\n";
    let helper = "module LocalHelper\n  def helper; :value; end\nend\n";
    let mut cases = vec![("no mixin".to_owned(), String::new(), true)];
    for operation in ["include", "extend", "prepend"] {
        for argument in ["LocalHelper", "::LocalHelper"] {
            let source = format!("{helper}class LocalReceiver\n  {operation} {argument}\nend\n");
            cases.push((format!("{operation} {argument}"), source, true));
        }
    }
    cases.extend([
        (
            "extend self".to_owned(),
            "module LocalHelper\n  extend self\n  def helper; :value; end\nend\n".to_owned(),
            true,
        ),
        ("superclass can affect lookup".to_owned(), format!("{helper}class LocalReceiver < Object; include LocalHelper; end\n"), false),
        ("existing root class".to_owned(), format!("{helper}class ::String; include LocalHelper; end\n"), false),
        ("multiple operands".to_owned(), format!("{helper}class LocalReceiver; include LocalHelper, LocalHelper; end\n"), false),
        ("punctuated hook tag".to_owned(), format!("{helper}class LocalReceiver; include LocalHelper; end\nBefore('@group.a-b_c:d') {{ setup }}\n"), true),
        ("top level include".to_owned(), format!("{helper}include LocalHelper\n"), false),
        (
            "unresolved operand".to_owned(),
            "class LocalReceiver\n  include UnknownHelper\nend\n".to_owned(),
            false,
        ),
        (
            "module declared later".to_owned(),
            format!("class LocalReceiver\n  include LocalHelper\nend\n{helper}"),
            false,
        ),
        (
            "protected method in helper".to_owned(),
            "module LocalHelper\n  def Given(*); end\nend\nclass LocalReceiver\n  prepend LocalHelper\nend\n".to_owned(),
            false,
        ),
    ]);
    for (operation, hook) in [
        ("include", "included"),
        ("include", "append_features"),
        ("extend", "extended"),
        ("extend", "extend_object"),
        ("prepend", "prepended"),
        ("prepend", "prepend_features"),
    ] {
        cases.push((
            hook.to_owned(),
            format!("module LocalHelper\n  def self.{hook}(target); end\nend\nclass LocalReceiver\n  {operation} LocalHelper\nend\n"),
            false,
        ));
    }
    for (label, setup, trusted) in cases {
        let source = format!("{setup}{registrations}");
        let (exit, rows, stderr) = analyze(&source, &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, rows.as_array().unwrap(), &stderr, trusted, &label);
    }
}

/// A second selected source must not reopen an owner or invalidate the load proof unnoticed.
#[test]
fn ruby_local_mixins_require_closed_selected_sources() {
    let steps = "module LocalHelper\n  def helper; end\nend\nclass LocalReceiver\n  include LocalHelper\nend\nGiven('same') { first() }\nThen('same') { second() }\n";
    for (other, trusted) in [
        ("module OtherHelper; end\n", true),
        ("module LocalHelper; end\n", false),
        ("module ::LocalHelper; end\n", false),
        ("require_relative 'missing'\n", false),
        ("unknown_dispatch()\n", false),
    ] {
        let (exit, rows, stderr) = ruby_records_run(
            &[("steps.rb", steps), ("other.rb", other)],
            None,
            &["--fail-on-incomplete"],
        );
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, other);
    }
}

/// A resolved prior load proves a local operand's value; selection order alone does not.
#[test]
fn ruby_local_mixins_require_proven_load_order() {
    let helper = "module LocalHelper\n  def helper; end\nend\n";
    for (load, trusted) in [("require_relative 'helper'\n", true), ("", false)] {
        let steps = format!("{load}class LocalReceiver\n  include LocalHelper\nend\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        let (exit, rows, stderr) = ruby_records_run(
            &[("steps.rb", &steps), ("helper.rb", helper)],
            None,
            &["--fail-on-incomplete"],
        );
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, &steps);
    }
}

/// Cucumber can load helpers independently even when the analyzer selects only the step file.
#[test]
fn ruby_local_mixins_respect_default_runner_entries() {
    let entry = "features/step_definitions/steps.rb";
    let declaration = "module LocalHelper; end\n";
    let mixin = "class Receiver; include LocalHelper; end\n";
    let registrations = "Given('same') { first() }\nThen('same') { second() }\n";
    for (helper, trusted) in [
        ("features/support/mixins", false),
        ("features/nested/support/env", false),
        ("features/early", false),
        ("features/support/.helper", true),
        ("features/.hidden/helper", true),
        ("vendor/gems/.hidden/cucumber/helper", true),
        ("vendor/gems/example/cucumber/support/mixins", false),
        ("vendor/plugins/example/cucumber/support/mixins", false),
        ("lib/features/support/mixins", true),
        ("vendor/gems/example/lib/mixins", true),
        ("lib/mixins", true),
    ] {
        let steps = format!("{declaration}require_relative '../../{helper}'\n{registrations}");
        let project = ruby_project(&[(entry, &steps), (&format!("{helper}.rb"), mixin)]);
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(project.path(), entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, helper);
    }

    let steps = format!("require_relative '../support/mixins'\n{registrations}");
    for (load, trusted) in [
        ("require_relative '../../lib/local_helper'", true),
        ("require_relative '../../lib/missing'", false),
        ("require_relative '../step_definitions/steps'", false),
    ] {
        let project = ruby_project(&[
            (entry, &steps),
            ("features/support/mixins.rb", &format!("{load}\n{mixin}")),
            ("lib/local_helper.rb", declaration),
        ]);
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(project.path(), entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, load);
    }
}

/// Cucumber expands vendor package names a second time when it globs the package's sources.
#[cfg(unix)]
#[test]
fn ruby_local_mixins_refuse_ambiguous_vendor_globs() {
    let entry = "features/step_definitions/steps.rb";
    let steps = "module LocalHelper; end\nrequire_relative '../../vendor/gems/acme/internal/cucumber/support/env.rb'\nGiven('same') { first() }\nThen('same') { second() }\n";
    let project = ruby_project(&[
        (entry, steps),
        (
            "vendor/gems/acme/internal/cucumber/support/env.rb",
            "class Receiver; include LocalHelper; end\n",
        ),
    ]);
    let package = project.path().join(r"vendor/gems/acme\internal");
    fs::create_dir_all(&package).unwrap();
    for (name, trusted) in [("other", true), ("cucumber", false)] {
        fs::write(package.join(name), "").unwrap();
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(project.path(), entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, name);
    }
    fs::remove_file(package.join("cucumber")).unwrap();
    for (package, trusted) in [("ordinary+1", true), ("**", false)] {
        fs::create_dir_all(
            project
                .path()
                .join("vendor/gems")
                .join(package)
                .join("cucumber"),
        )
        .unwrap();
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(project.path(), entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, package);
    }
}

/// A runner-visible link can load a helper before a caller uses either spelling.
#[cfg(unix)]
#[test]
fn ruby_local_mixins_check_runner_links_by_target() {
    let entry = "features/step_definitions/steps.rb";
    for (alias, request, trusted) in [
        ("features/support/env.rb", "../support/env", false),
        ("features/support/env.rb", "../support/env.rb", false),
        ("features/support/env.rb", "../../lib/helper", false),
        (
            "vendor/gems/x/cucumber/support/env.rb",
            "../../lib/helper",
            false,
        ),
        ("lib/alias.rb", "../../lib/alias", true),
    ] {
        let steps = format!("module LocalHelper; end\nrequire_relative '{request}'\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        let project = ruby_project(&[
            (entry, &steps),
            (
                "lib/helper.rb",
                "class Receiver; include LocalHelper; end\n",
            ),
        ]);
        let link = project.path().join(alias);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(project.path().join("lib/helper.rb"), link).unwrap();
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(project.path(), entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, &steps);
    }
}

/// A second directory entry for the very same file can precede the caller.
#[test]
fn ruby_local_mixins_check_runner_hard_links() {
    let entry = "features/step_definitions/steps.rb";
    let steps = "module LocalHelper; end\nrequire_relative '../../lib/helper'\nGiven('same') { first() }\nThen('same') { second() }\n";
    for (alias, trusted) in [("features/support", false), ("other/support", true)] {
        let project = ruby_project(&[
            (entry, steps),
            (
                "lib/helper.rb",
                "class Receiver; include LocalHelper; end\n",
            ),
        ]);
        let dir = project.path().join(alias);
        fs::create_dir_all(&dir).unwrap();
        fs::hard_link(project.path().join("lib/helper.rb"), dir.join("env.rb")).unwrap();
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(project.path(), entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, alias);
    }
}

/// Alias combinations are visible only when Cucumber's default glob reaches the Ruby file.
#[cfg(unix)]
#[test]
fn ruby_local_mixins_follow_runner_glob_visibility() {
    use std::os::unix::fs::symlink;
    let entry = "features/step_definitions/steps.rb";
    for (alias, helper, request, trusted) in [
        (
            "vendor/gems/x",
            "lib/cucumber/support/env.rb",
            "lib/cucumber/support/env.rb",
            false,
        ),
        (
            "vendor/gems/x/cucumber",
            "lib/cucumber/support/env.rb",
            "vendor/gems/x/cucumber/support/env",
            false,
        ),
        (
            "features/support/lib",
            "lib/helper.rb",
            "features/support/lib/helper",
            true,
        ),
        (
            "lib/helper.rb",
            "features/support/helper.txt",
            "lib/helper",
            true,
        ),
        (
            "vendor/gems/x/cucumber",
            "lib/helper.rb",
            "lib/helper",
            false,
        ),
    ] {
        let steps = format!("module LocalHelper; end\nrequire_relative '../../{request}'\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        let project = ruby_project(&[
            (entry, &steps),
            (helper, "class Receiver; include LocalHelper; end\n"),
        ]);
        let root = project.path().canonicalize().unwrap();
        let link = root.join(alias);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let target = match alias {
            "lib/helper.rb" => helper,
            "vendor/gems/x/cucumber" => "lib/cucumber",
            _ => "lib",
        };
        if target == "lib/cucumber" && helper == "lib/helper.rb" {
            fs::create_dir_all(root.join("lib/cucumber/support")).unwrap();
            symlink("../../helper.rb", root.join("lib/cucumber/support/env.rb")).unwrap();
        }
        symlink(root.join(target), link).unwrap();
        let (exit, rows, stderr) = ruby_jsonl(ruby_cli(&root, entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, trusted, alias);
    }
}

/// Directory identity decides whether an alternate spelling is independently loaded.
#[test]
fn ruby_local_mixins_preserve_distinct_directory_names() {
    let entry = "features/step_definitions/steps.rb";
    for (actual, default) in [
        ("Features", "features"),
        (
            "vendor/gems/example/Cucumber",
            "vendor/gems/example/cucumber",
        ),
    ] {
        let steps = format!("module LocalHelper; end\nrequire_relative '../../{actual}/support/mixins'\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        let project = ruby_project(&[
            (entry, &steps),
            (
                &format!("{actual}/support/mixins.rb"),
                "class Receiver; include LocalHelper; end\n",
            ),
        ]);
        fs::create_dir_all(project.path().join(default)).unwrap();
        let distinct = !project
            .path()
            .join(default)
            .join("support/mixins.rb")
            .exists();
        let (exit, rows, stderr) =
            ruby_jsonl(ruby_cli(project.path(), entry), &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, &rows, &stderr, distinct, &steps);
    }
}

/// Previously included or prepended modules can shadow a subsequent bare operand.
#[test]
fn ruby_local_mixins_account_for_inherited_constants() {
    for (first, second, nested, late, trusted) in [
        ("include", "include Target", "Target", false, false),
        ("prepend", "extend Target", "Target", false, false),
        ("include", "include ::Target", "Target", false, true),
        ("extend", "include Target", "Target", false, true),
        ("include", "include Target", "Other", false, true),
        ("include", "include Target", "Target", true, true),
        ("prepend", "extend Target", "Target", true, true),
    ] {
        let shadow = format!("class Carrier::{nested}; end\n");
        let (before, after) = if late {
            ("", shadow.as_str())
        } else {
            (shadow.as_str(), "")
        };
        let source = format!("module Target; end\nmodule Carrier; end\n{before}class Receiver\n  {first} Carrier\n  {second}\nend\n{after}Given('same') {{ first() }}\nThen('same') {{ second() }}\n");
        let (exit, rows, stderr) = analyze(&source, &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(exit, rows.as_array().unwrap(), &stderr, trusted, &source);
    }
}

/// Escapes `value` for a Ruby single-quoted literal, so filesystem spellings with apostrophes
/// or backslashes cannot terminate the request early.
fn ruby_single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Builds an absolute require for mixin proofs, which only recheck ASCII requests.
fn ascii_mixin_require(path: &Path) -> Option<String> {
    let spelling = path.to_str().filter(|s| s.is_ascii())?;
    Some(format!("require {}", ruby_single_quoted(spelling)))
}

/// Runs the project CLI with `--fail-on-incomplete` and asserts the mixin trust outcome, so the
/// suite-level registration behavior is pinned exactly as an operator observes it.
fn assert_local_mixin_project(root: &Path, source: &str, trusted: bool) {
    fs::write(root.join("steps.rb"), source).unwrap();
    let output = run_project(root, "steps.rb", &["--fail-on-incomplete"]);
    assert_local_mixin_outcome(
        output.status.code().unwrap(),
        &records(output.stdout),
        &String::from_utf8_lossy(&output.stderr),
        trusted,
        source,
    );
}

/// Tests a required helper's compile-time behavior against two registrations in its caller.
fn assert_mixin_helper_project(root: &Path, method: &str, trusted: bool) {
    fs::write(
        root.join("helper.rb"),
        format!("module LocalHelper; {method}; end"),
    )
    .unwrap();
    let steps = format!(
        "# {method}\nrequire_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') {{ first() }}; Then('same') {{ second() }}"
    );
    assert_local_mixin_project(root, &steps, trusted);
}

/// Checks standalone syntax diagnostics independently of optional mixin validation.
fn assert_ruby_helper_syntax(source: &str, valid: bool) {
    use cuke_dedup::source_adapter::{adapter_for_language, ExtractionDiagnosticKind, SourceFile};

    let file = SourceFile {
        path: "helper.rb".into(),
        language: RUBY,
    };
    let extraction = adapter_for_language(RUBY)
        .unwrap()
        .extract(source, &file)
        .unwrap();
    assert_eq!(
        extraction
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == ExtractionDiagnosticKind::Unparseable),
        !valid,
        "{source}"
    );
}

/// An ancestor declaration in a caller only affects mixins that it can precede.
#[test]
fn ruby_local_mixins_account_for_cross_file_ancestor_order() {
    let root = tempfile::tempdir().unwrap();
    let modules = "module Carrier; end; module Target; end\n";
    let shadow = "class Carrier::Target; end\n";
    let registrations = "Given('same') { first() }; Then('same') { second() }\n";
    for operation in ["include", "prepend"] {
        fs::write(
            root.path().join("support.rb"),
            format!("class Receiver; {operation} Carrier; include Target; end\n"),
        )
        .unwrap();
        for (loads, trusted) in [
            (format!("{shadow}require_relative 'support'\n"), false),
            (format!("require_relative 'support'\n{shadow}"), true),
            (format!("require_relative 'bridge'\n{shadow}"), true),
        ] {
            fs::write(
                root.path().join("bridge.rb"),
                "require_relative 'support'\n",
            )
            .unwrap();
            let source = format!("{modules}{loads}{registrations}");
            assert_local_mixin_project(root.path(), &source, trusted);
        }
    }
}

/// A qualified declaration belongs to an earlier lexical module when one is in scope.
#[test]
fn ruby_local_mixins_distinguish_lexical_ancestor_owners() {
    let root = tempfile::tempdir().unwrap();
    let declarations = "module Carrier; end; module Target; end\n";
    let steps = "class Receiver; include Carrier; include Target; end\nGiven('same') { first() }; Then('same') { second() }\n";
    for (support, trusted) in [
        ("module Sandbox; module Carrier; end; class Carrier::Target; end; end", true),
        ("module Sandbox; class Carrier::Target; end; module Carrier; end; end", false),
        ("module Sandbox; module Carrier; end; class ::Carrier::Target; end; end", false),
        ("module Sandbox; class Carrier::Target; end; end", false),
        ("module Sandbox; module Carrier; end; end; module Sandbox; class Carrier::Target; end; end", true),
        ("module Sandbox; class Carrier::Target; end; end; module Sandbox; module Carrier; end; end", false),
        ("module Sandbox; module Group; module Carrier; end; end; end; module Sandbox; module Group; class Carrier::Target; end; end; end", true),
        ("module Sandbox; end; module Sandbox::Carrier; end; module Sandbox; class Carrier::Target; end; end", true),
        ("module Sandbox; class Carrier::Target; end; end; module Sandbox::Carrier; end", false),
        ("module Sandbox; end; module Elsewhere; module ::Sandbox::Carrier; end; end; module Sandbox; class Carrier::Target; end; end", true),
        ("module Sandbox; module Group; end; end; module Sandbox::Group::Carrier; end; module Sandbox; module Group; class Carrier::Target; end; end; end", true),
        ("module Sandbox; module Group; end; module Group::Carrier; end; end; module Sandbox; module Group; class Carrier::Target; end; end; end", true),
        ("module Group; end; module Sandbox; module Group::Carrier; end; module Group; end; end; module Sandbox; module Group; class Carrier::Target; end; end; end", false),
        ("module Sandbox::Carrier; end; module Sandbox; class Carrier::Target; end; end", false),
    ] {
        fs::write(root.path().join("support.rb"), support).unwrap();
        let entry = format!("{declarations}require_relative 'support'\n{steps}");
        assert_local_mixin_project(root.path(), &entry, trusted);
    }
    fs::write(
        root.path().join("support.rb"),
        "module Sandbox; class Carrier::Target; end; end",
    )
    .unwrap();
    for (opening, trusted) in [
        (
            "module Sandbox; module Carrier; end; end\nrequire_relative 'support'\n",
            true,
        ),
        (
            "module Sandbox; end; module Sandbox::Carrier; end\nrequire_relative 'support'\n",
            true,
        ),
        (
            "module Other; module Carrier; module Target; end; end; end\nmodule Sandbox; module Carrier; end; end\nrequire_relative 'support'\n",
            true,
        ),
        (
            "module Other; module Carrier; end; end; module Other::Carrier::Target; end\nmodule Sandbox; module Carrier; end; end\nrequire_relative 'support'\n",
            true,
        ),
        (
            "require_relative 'support'\nmodule Sandbox; module Carrier; end; end\n",
            false,
        ),
    ] {
        let entry = format!("{declarations}{opening}{steps}");
        assert_local_mixin_project(root.path(), &entry, trusted);
    }
    for (leaf, trusted) in [
        ("", true),
        ("class Target; end;", true),
        ("module Target; end;", false),
    ] {
        let entry = format!(
            "{declarations}module Sandbox; module Carrier; {leaf} end; end\nrequire_relative 'support'\n{steps}"
        );
        assert_local_mixin_project(root.path(), &entry, trusted);
    }
    let entry = format!(
        "{declarations}module Sandbox; module Carrier; end; end\nrequire_relative 'support'\n{steps}"
    );
    for unsupported in [
        "module Sandbox; class Carrier::Missing::Target; end; end",
        "module Sandbox; class Carrier::Target; def ordinary; end; end; end",
    ] {
        fs::write(root.path().join("support.rb"), unsupported).unwrap();
        assert_local_mixin_project(root.path(), &entry, false);
    }
}

/// A bare feature must denote the same target even if a matching file was loaded earlier.
#[test]
fn ruby_local_mixins_require_unambiguous_features() {
    let root = tempfile::tempdir().unwrap();
    for dir in ["first", "second"] {
        fs::create_dir(root.path().join(dir)).unwrap();
    }
    fs::write(
        root.path().join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["first","second"]}"#,
    )
    .unwrap();
    fs::write(
        root.path().join("first/helper.rb"),
        "module LocalHelper; end\n",
    )
    .unwrap();
    fs::write(
        root.path().join("second/helper.rb"),
        "module OtherHelper; end\n",
    )
    .unwrap();
    for (first, second, trusted) in [
        ("second/helper", "require 'helper'", false),
        ("second/helper", "require 'helper.rb'", false),
        ("second/helper", "require_relative 'first/helper'", true),
        ("first/helper", "require 'helper'", false),
    ] {
        let source = format!("require_relative {}\n{second}\nclass Receiver; include LocalHelper; end\nGiven('same') {{ first() }}; Then('same') {{ second() }}\n", ruby_single_quoted(first));
        assert_local_mixin_project(root.path(), &source, trusted);
    }
    fs::write(
        root.path().join("first/enumerator.so.rb"),
        "module LocalHelper; end\n",
    )
    .unwrap();
    let absolute = root.path().join("first/enumerator.so.rb");
    let mut loads = vec![
        ("require 'enumerator.so'".to_owned(), false),
        ("require_relative 'first/enumerator.so.rb'".to_owned(), true),
    ];
    if let Some(request) = ascii_mixin_require(&absolute) {
        loads.push((request, true));
    }
    for (load, trusted) in loads {
        let source = format!("{load}\nclass Receiver; include LocalHelper; end\nGiven('same') {{ first() }}; Then('same') {{ second() }}\n");
        assert_local_mixin_project(root.path(), &source, trusted);
    }
}

/// Discovers the step sources and load edges for the selected mixin test entrypoints.
fn discover_mixin_project(
    root: &Path,
    definitions: &str,
) -> (
    cuke_dedup::config::Config,
    cuke_dedup::discovery::DiscoveredFiles,
) {
    use cuke_dedup::config::{Config, ConfigOverrides};
    use cuke_dedup::discovery::discover;

    let config = Config::load(
        root,
        ConfigOverrides {
            definitions: Some(vec![definitions.into()]),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    let selected = discover(&config).unwrap();
    (config, selected)
}

/// A discovered edge only proves the current request, with equivalent literal spellings allowed.
#[test]
fn ruby_local_mixins_require_current_discovery_requests() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("steps.rb");
    let original = "require_relative 'helper'\n";
    let steps = "class Receiver\n  include LocalHelper\nend\nGiven('same') { first() }\nThen('same') { second() }\n";
    fs::write(root.path().join("helper.rb"), "module LocalHelper; end\n").unwrap();
    fs::write(&path, format!("{original}{steps}")).unwrap();
    let (config, selected) = discover_mixin_project(root.path(), "*.rb");
    assert_eq!(selected.dependencies.len(), 1);
    assert_eq!(selected.definitions.len(), 2);
    let edge = &selected.dependencies[0];
    let public = cuke_dedup::source_adapter::SourceDependency::new(
        edge.location.clone(),
        edge.target.clone(),
    )
    .with_dependency_only_target(edge.dependency_only);
    assert_eq!(*edge, public);
    assert_ne!(
        *edge,
        public.with_dependency_only_target(!edge.dependency_only)
    );
    for (load, trusted) in [
        (original, true),
        ("require_relative \"helper\"\n", true),
        ("require_relative 'absent'\n", false),
        ("\n", false),
    ] {
        fs::write(&path, format!("{load}{steps}")).unwrap();
        assert_discovered_mixin(&config, &selected, || {}, || {}, trusted, load);
    }
}

/// Extracts and finalizes the currently readable sources using an earlier discovery snapshot.
fn assert_discovered_mixin(
    config: &cuke_dedup::config::Config,
    selected: &cuke_dedup::discovery::DiscoveredFiles,
    after_prepare: impl FnOnce(),
    after_extract: impl FnOnce(),
    trusted: bool,
    case: &str,
) -> cuke_dedup::source_adapter::SourceFinalization {
    use cuke_dedup::source_adapter::{adapter_for_language, SourceExtractionSession};

    let adapter = adapter_for_language(RUBY).unwrap();
    let mut session =
        SourceExtractionSession::for_config(config).with_dependencies(&selected.dependencies);
    adapter
        .prepare_session(&selected.definitions, &mut session)
        .unwrap();
    after_prepare();
    let mut definitions = Vec::new();
    for file in &selected.definitions {
        let source = fs::read_to_string(&file.path).unwrap();
        definitions.extend(
            adapter
                .extract_with_session(&source, file, &mut session)
                .unwrap()
                .definitions,
        );
    }
    after_extract();
    let result = session
        .finalize(&selected.definitions, &mut definitions)
        .unwrap();
    assert_eq!(
        definitions.len(),
        if trusted { 2 } else { 0 },
        "{case}: {result:?}"
    );
    assert_eq!(
        result.uncertainties.is_empty(),
        trusted,
        "{case}: {result:?}"
    );
    result
}

/// A stale proof reports the namespace lookup that had justified a qualified declaration.
#[test]
fn ruby_local_mixins_locate_qualified_declarations_after_a_load_changes() {
    let root = tempfile::tempdir().unwrap();
    let support = root.path().join("support.rb");
    let steps = "module Carrier; end; module Target; end\nmodule Sandbox; module Carrier; end; end\nrequire_relative 'support'\nclass Receiver; include Carrier; include Target; end\nGiven('same') { first() }; Then('same') { second() }";
    fs::write(root.path().join("steps.rb"), steps).unwrap();
    for kind in ["class", "module"] {
        fs::write(
            &support,
            format!("module Sandbox\n  {kind} Carrier::Target; end\nend"),
        )
        .unwrap();
        let (config, mut selected) = discover_mixin_project(root.path(), "steps.rb");
        // Extract the qualified declaration first so its location supplies the diagnostic.
        selected
            .definitions
            .sort_by_key(|file| !file.path.ends_with("support.rb"));
        assert_discovered_mixin(&config, &selected, || {}, || {}, true, kind);
        let result = assert_discovered_mixin(
            &config,
            &selected,
            || {},
            || fs::remove_file(&support).unwrap(),
            false,
            kind,
        );
        assert!(
            result.uncertainties.iter().any(|item| {
                item.message.contains("Ruby qualified declaration at ")
                    && item
                        .message
                        .contains("support.rb:2:3 may dispatch dynamically during namespace lookup")
            }),
            "{result:?}"
        );
    }
}

/// Removing the project root after extraction withdraws only registrations requiring a mixin.
#[test]
fn ruby_mixin_finalization_survives_a_missing_project_root() {
    let temp = tempfile::tempdir().unwrap();
    for (name, setup, uses_mixin) in [
        ("ordinary", "", false),
        (
            "mixin",
            "require_relative 'helper'\nclass Receiver; include LocalHelper; end\n",
            true,
        ),
    ] {
        let root = temp.path().join(name);
        fs::create_dir(&root).unwrap();
        fs::write(root.join("helper.rb"), "module LocalHelper; end").unwrap();
        let steps = format!("{setup}Given('one') {{ first() }}; Then('two') {{ second() }}");
        fs::write(root.join("steps.rb"), steps).unwrap();
        let (config, selected) = discover_mixin_project(&root, "steps.rb");
        assert_discovered_mixin(&config, &selected, || {}, || {}, true, name);
        assert_discovered_mixin(
            &config,
            &selected,
            || {},
            || {
                fs::rename(&root, temp.path().join(format!("{name}-moved"))).unwrap();
            },
            !uses_mixin,
            name,
        );
    }
}

/// Relative requests must agree on the target after lexical parent expansion.
#[cfg(unix)]
#[test]
fn ruby_local_mixins_match_relative_targets() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("deep/child")).unwrap();
    std::os::unix::fs::symlink("deep/child", root.path().join("link")).unwrap();
    fs::write(
        root.path().join("deep/helper.rb"),
        "module LocalHelper; end\n",
    )
    .unwrap();
    fs::write(root.path().join("helper.rb"), "class LocalHelper; end\n").unwrap();
    for (request, trusted) in [("deep/child/../helper", true), ("link/../helper", false)] {
        let steps = format!("require_relative '{request}'\nclass Receiver; include LocalHelper; end\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
        fs::write(root.path().join("steps.rb"), steps).unwrap();
        let output = run_project(root.path(), "steps.rb", &["--fail-on-incomplete"]);
        assert_local_mixin_outcome(
            output.status.code().unwrap(),
            &records(output.stdout),
            &String::from_utf8_lossy(&output.stderr),
            trusted,
            request,
        );
    }
}

/// Explicit Ruby suffixes apply to hidden files as well as ordinary basenames.
#[test]
fn ruby_local_mixins_respect_explicit_ruby_suffix() {
    let root = tempfile::tempdir().unwrap();
    let registrations = "class Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    let local = "module LocalHelper; end";
    for (file, decoy, trusted) in [
        ("class LocalHelper; end", local, false),
        (local, "class LocalHelper; end", true),
    ] {
        fs::write(root.path().join(".rb"), file).unwrap();
        fs::write(root.path().join(".rb.rb"), decoy).unwrap();
        let relative = format!("require_relative '.rb'\n{registrations}");
        assert_local_mixin_project(root.path(), &relative, trusted);
        if let Some(request) = ascii_mixin_require(&root.path().join(".rb")) {
            let source = format!("{request}\n{registrations}");
            assert_local_mixin_project(root.path(), &source, trusted);
        }
    }
    fs::write(root.path().join("actual.rb"), local).unwrap();
    fs::create_dir(root.path().join("directory.rb")).unwrap();
    fs::write(root.path().join("directory.rb/.rb"), local).unwrap();
    for (request, trusted) in [
        ("actual.rb/", true),
        ("actual.rb/.", true),
        ("directory.rb/", false),
        ("directory.rb/.", false),
        ("directory.rb/absent/..", false),
    ] {
        let source = format!("require_relative '{request}'\n{registrations}");
        assert_local_mixin_project(root.path(), &source, trusted);
    }
    let source = format!("require_relative \"directory\\x00/../actual.rb\"\n{registrations}");
    assert_local_mixin_project(root.path(), &source, false);
}

/// Closed cross-file mixins honor the supported nesting bound at the final outcome.
#[test]
fn ruby_local_mixins_bound_eager_declaration_depth() {
    let root = tempfile::tempdir().unwrap();
    let source = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (depth, trusted) in [(64, true), (65, false)] {
        let helper = format!(
            "module LocalHelper; end; {}def work; end; {}",
            "module Nest; ".repeat(depth),
            "end; ".repeat(depth),
        );
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        assert_local_mixin_project(root.path(), source, trusted);
    }
}

/// A deeply nested deferred helper withdraws optional cross-file mixin evidence.
#[test]
fn ruby_local_mixins_bound_deferred_syntax_depth() {
    let root = tempfile::tempdir().unwrap();
    for (depth, trusted) in [(32, true), (192, false)] {
        let method = format!(
            "def helper; {}1{}; end",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        assert_mixin_helper_project(root.path(), &method, trusted);
    }
}

/// Allows independent rescue lists and bounds the combined nesting of linked clauses.
#[test]
fn ruby_local_mixins_bound_native_rescue_chain_depth() {
    let root = tempfile::tempdir().unwrap();
    let short = "rescue IOError; nil; ".repeat(85);
    let long = "rescue IOError; nil; ".repeat(170);
    for (body, trusted) in [
        (format!("begin; work(); {short}end"), true),
        (format!("begin; work(); {long}end"), false),
        (
            format!("begin; work(); {short}end; begin; work(); {short}end"),
            true,
        ),
        (
            format!("begin; work(); {short}rescue RuntimeError; begin; work(); {short}end; end"),
            false,
        ),
    ] {
        assert_mixin_helper_project(root.path(), &format!("def helper; {body}; end"), trusted);
    }
}

/// Valid numeric tokens can establish mixin evidence within the native parsing limit.
#[test]
fn ruby_local_mixins_bound_native_numeric_tokens() {
    let root = tempfile::tempdir().unwrap();
    for (literal, trusted) in [
        ("1".repeat(256), true),
        ("1".repeat(257), false),
        (format!("0.{}ri", "1".repeat(255)), false),
        (format!("[{}, {}]", "1".repeat(160), "2".repeat(160)), true),
    ] {
        assert_mixin_helper_project(root.path(), &format!("def number; {literal}; end"), trusted);
    }
}

/// A helper's Ruby signature must compile before it can establish a mixin.
#[test]
fn ruby_local_mixins_validate_method_parameter_bindings() {
    let root = tempfile::tempdir().unwrap();
    let source = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (parameters, trusted) in [
        ("first, second", true),
        ("first, second = first", true),
        (
            "(first, second), *rest, keyword: first, **options, &callback",
            true,
        ),
        ("_0, _10, it", true),
        ("_ignored, _ignored", true),
        ("_ignored, _ignored:", true),
        ("_ignored:, _ignored:", true),
        ("first, first", false),
        ("first = 1, first = 2", false),
        ("first, *first", false),
        ("(first, second), first", false),
        ("first, first:", false),
        ("first:, first: 2", false),
        ("**first, &first", false),
        ("_1", false),
        ("(first, _9)", false),
        ("_2: 1", false),
    ] {
        let helper = format!("module LocalHelper; def helper({parameters}); end; end");
        assert_ruby_helper_syntax(&helper, trusted);
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        assert_local_mixin_project(root.path(), source, trusted);
    }
}

/// Ruby's parameter ordering and cardinality must permit the eager helper to compile.
#[test]
fn ruby_local_mixins_validate_method_parameter_shapes() {
    let root = tempfile::tempdir().unwrap();
    let source = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (parameters, trusted) in [
        (
            "first, optional = 1, *rest, last, key:, choice: 1, **options, &callback",
            true,
        ),
        ("optional = 1, last", true),
        ("first, ...", true),
        ("optional = 1, ...", true),
        ("*, **, &", true),
        ("*, **nil, &", true),
        ("(first, *rest, (inside, *), last)", true),
        ("*left, *right", false),
        ("(first, *left, *right)", false),
        ("**left, **right", false),
        ("&left, &right", false),
        ("optional = 1, tail, *rest", false),
        ("first = 1, middle, last = 2", false),
        ("choice:, tail", false),
        ("choice:, **nil", false),
        ("**, choice:", false),
        ("..., trailing", false),
        ("*, ...", false),
        ("first,", false),
    ] {
        let helper = format!("module LocalHelper; def helper({parameters}); end; end");
        assert_ruby_helper_syntax(&helper, trusted);
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        let source = format!("# helper parameters: {parameters}\n{source}");
        assert_local_mixin_project(root.path(), &source, trusted);
    }
}

/// The analyzed text and Ruby compiler must agree on a helper's source encoding.
#[test]
fn ruby_local_mixins_require_supported_source_encoding() {
    let root = tempfile::tempdir().unwrap();
    let source = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (header, value, trusted) in [
        ("", "é", true),
        ("# Encoding: UTF-8\n", "é", true),
        ("# -*- coding: \"UTF-8\"; mode: ruby -*-\n", "é", true),
        ("# vim: set fileencoding=UTF-8 :\n", "é", true),
        ("# encoding: ISO-8859-1\n", "ascii", true),
        ("# encoding: US-ASCII\n", "ascii", true),
        (
            "# ordinary encoding notes\n# coding: UTF-16LE\n",
            "ascii",
            true,
        ),
        ("#!/usr/bin/env ruby\n# coding: utf-8\n", "é", true),
        ("# encoding: UTF-16LE\n", "ascii", false),
        ("# coding: \"UTF-8\n", "ascii", false),
        (" \t# CoDiNg = no-such-encoding\n", "ascii", false),
        (
            "# -*- mode: ruby; coding: \"UTF-32LE\" -*-\n",
            "ascii",
            false,
        ),
        ("# vim: set fileencoding=unknown :\n", "ascii", false),
        (
            "#!/usr/bin/env ruby\r\n# coding: UTF-16LE\r\n",
            "ascii",
            false,
        ),
        ("\u{feff}# coding: UTF-16LE\n", "ascii", false),
        ("# encoding: ISO-8859-1\n", "é", false),
    ] {
        let helper = format!("{header}module LocalHelper; def helper; '{value}'; end; end");
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        assert_local_mixin_project(root.path(), source, trusted);
    }
}

/// Endless writers are rejected at compile time while ordinary writers and endless readers are valid.
#[test]
fn ruby_local_mixins_validate_endless_method_forms() {
    let root = tempfile::tempdir().unwrap();
    for (method, trusted) in [
        ("def value=(arg); arg; end", true),
        ("def []=(index, arg); arg; end", true),
        ("def ==(arg) = arg", true),
        ("def helper(arg) = arg", true),
        ("def value=(arg) = arg", false),
        ("def []=(index, arg) = arg", false),
        ("def helper; def self.value=(arg) = arg; end", false),
    ] {
        assert_ruby_helper_syntax(&format!("module LocalHelper; {method}; end"), trusted);
        assert_mixin_helper_project(root.path(), method, trusted);
    }
}

/// Deferred Ruby control flow needs a compile-time target in its own scope.
#[test]
fn ruby_local_mixins_validate_deferred_control_flow() {
    let root = tempfile::tempdir().unwrap();
    for (body, trusted) in [
        ("while ready; break; end", true),
        ("break while ready", true),
        ("loop do; next; end", true),
        ("loop { redo }", true),
        ("begin; work(); rescue; retry; end", true),
        ("yield", true),
        ("break", false),
        ("next", false),
        ("redo", false),
        ("retry", false),
        ("loop do; def nested; break; end; end", false),
    ] {
        assert_mixin_helper_project(root.path(), &format!("def helper; {body}; end"), trusted);
    }
}

/// Only admissible eagerly evaluated Cucumber calls can complete a mixin load.
#[test]
fn ruby_local_mixins_require_admissible_dsl_calls() {
    let root = tempfile::tempdir().unwrap();
    let receiver = "require_relative 'helper'\nclass Receiver; include LocalHelper; end";
    for (eager, matcher, trusted) in [
        ("Given('same') { first() }", "'same'", true),
        ("Given('same {int}') { first() }", "'same {int}'", true),
        (
            r"Given('same \(literal\) {int}(s)') { first() }",
            r"'same \(literal\) {int}(s)'",
            true,
        ),
        ("Given('same ({int})') { first() }", "'same ({int})'", false),
        (
            "Given('same {biginteger}') { first() }",
            "'same {biginteger}'",
            true,
        ),
        ("Given('same {}') { first() }", "'same {}'", true),
        (
            "Given('same {missing_type}') { first() }",
            "'same {missing_type}'",
            false,
        ),
        ("Given(/^same$/) { first() }", "/^same$/", true),
        ("Given(/(?<item>.+)/) { first() }", "/(?<item>.+)/", false),
        (
            "Given(%r{(?<item>.+)}) { first() }",
            "%r{(?<item>.+)}",
            false,
        ),
        (
            "Given(/(?:outer(?<item>.+))/) { first() }",
            "/(?:outer(?<item>.+))/",
            false,
        ),
        (
            "Given(/(ordinary)(?:group)/) { first() }",
            "/(ordinary)(?:group)/",
            true,
        ),
        ("Given(/(?'item'.+)/) { first() }", "/(?'item'.+)/", true),
        (
            r#"Given(/\(\?<item>literal\)/) { first() }"#,
            r"/\(\?<item>literal\)/",
            true,
        ),
        ("Given(/[(?<item>)]/) { first() }", "/[(?<item>)]/", true),
        (
            "Before('@fast') { setup() }; Given('same') { first() }",
            "'same'",
            true,
        ),
        ("Given(1) { first() }", "'same'", false),
        ("Given(:same) { first() }", "'same'", false),
        ("Given('same')", "'same'", false),
        ("Given('same', 'handler') { first() }", "'same'", false),
        ("Given('same {') { first() }", "'same'", false),
        (
            "Before('@fast'); Given('same') { first() }",
            "'same'",
            false,
        ),
        (
            "ParameterType(1); Given('same') { first() }",
            "'same'",
            false,
        ),
    ] {
        fs::write(
            root.path().join("helper.rb"),
            format!("{eager}\nmodule LocalHelper; end"),
        )
        .unwrap();
        let steps = format!("# {eager}\n{receiver}\nThen({matcher}) {{ second() }}");
        assert_local_mixin_project(root.path(), &steps, trusted);
    }
}

/// Ruby only permits anonymous forwarding when the corresponding method binding is visible.
#[test]
fn ruby_local_mixins_require_bound_argument_forwarding() {
    let root = tempfile::tempdir().unwrap();
    for (method, trusted) in [
        ("def helper(...); work(...); end", true),
        ("def helper(prefix, ...); work(prefix, ...); end", true),
        ("def helper(*, **, &); work(*, **, &); end", true),
        (
            "def helper(*args, **kw, &block); work(*args, **kw, &block); end",
            true,
        ),
        ("def helper(...); loop { work(...) }; end", true),
        ("def helper(*); loop { work(*) }; end", true),
        ("def helper; work(...); end", false),
        ("def helper; work(*); end", false),
        ("def helper; work(**); end", false),
        ("def helper; work(&); end", false),
        ("def helper(*args); work(*); end", false),
        ("def helper(...); def inner; work(...); end; end", false),
        ("def helper(*); loop { |*| work(*) }; end", false),
        ("def helper(...); work(..., 1); end", false),
        ("def helper(...); work(...) {}; end", false),
        ("def helper(...); work(*); end", false),
        ("def helper(...); work(&); end", false),
        ("def helper; ->(*) { work(*) }; end", false),
    ] {
        assert_mixin_helper_project(root.path(), method, trusted);
    }
}

/// Only Ruby-valid method scope constructs can support cross-file mixin evidence.
#[test]
fn ruby_local_mixins_validate_method_scope_syntax() {
    let root = tempfile::tempdir().unwrap();
    for (method, trusted) in [
        ("def helper; VALUE = 1; end", false),
        ("def helper; ::VALUE ||= 1; end", true),
        ("def helper; Owner::VALUE += 1; end", true),
        ("def helper; first, (value, *VALUE) = 1, 2, 3; end", false),
        ("def helper; for (value, VALUE) in []; end; end", false),
        (
            "def helper; begin; work; rescue StandardError => Owner::VALUE; end; end",
            false,
        ),
        ("def helper(value = (VALUE = 1)); end", false),
        ("def helper; -> { VALUE = 1 }; end", false),
        ("def helper; class Nested; end; end", false),
        ("def helper; module Nested; end; end", false),
        ("def helper; class << (VALUE = Object.new); end; end", false),
        ("def helper; def self.inner; VALUE = 1; end; end", false),
        (
            "def helper; def (VALUE = Object.new).inner; end; end",
            false,
        ),
        ("def helper; value = 1; value ||= VALUE; end", true),
        (
            "def helper; Bucket[VALUE] = 2; Owner::VALUE.length = 1; end",
            true,
        ),
        ("def helper; work => VALUE; end", true),
        ("def helper; class << self; return; end; end", true),
        ("def helper; class << self; ::VALUE = 1; end; end", true),
        (
            "def helper; class << self; module Nested; ::VALUE = 1; end; end; end",
            true,
        ),
        (
            "def helper; begin; work; rescue StandardError => value; end; end",
            true,
        ),
        ("def helper; for value in []; end; end", true),
        ("def helper; -> { item = VALUE }; end", true),
        ("def helper; VALUE ||= 1; end", true),
        ("def helper; VALUE += 1; end", true),
        ("def helper; ::VALUE = 1; end", false),
        ("def helper; Owner::VALUE = 1; end", false),
        ("def helper; BEGIN {}; end", false),
        ("def helper; END {}; end", true),
    ] {
        assert_mixin_helper_project(root.path(), method, trusted);
    }
}

/// A compile-time method scope error also withdraws same-file mixin trust.
#[test]
fn ruby_local_mixins_validate_method_scope_in_the_same_file() {
    let root = tempfile::tempdir().unwrap();
    let source = "module LocalHelper; def helper; VALUE = 1; end; end\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    assert_local_mixin_project(root.path(), source, false);
}

/// Ruby validates deferred block and lambda parameters before a required helper can load.
#[test]
fn ruby_local_mixins_validate_deferred_parameter_bindings() {
    let root = tempfile::tempdir().unwrap();
    for (body, trusted) in [
        ("proc { |arg, arg| }", false),
        ("->(arg, arg) {}", false),
        ("proc { |arg; arg| }", false),
        ("proc { |arg; local, local| }", false),
        ("->(arg; arg) {}", false),
        ("proc { |a; _1| }", false),
        ("proc { |_1| }", false),
        ("->(head,) {}", false),
        ("proc { |head: 1, *rest| }", false),
        ("->(head: 1, *rest) {}", false),
        ("proc { |a| _1 }", false),
        ("proc { || _1 }", false),
        ("->() { _1 }", false),
        ("proc { |_a, _a; _a| }", true),
        ("proc { |head,| }", true),
        ("proc { |(head, *rest), tail:, **, &| }", true),
        ("proc { _1 }", true),
        ("proc { it }", true),
    ] {
        assert_mixin_helper_project(root.path(), &format!("def helper; {body}; end"), trusted);
    }
}

/// Reserved Ruby names cannot be bound by deferred local writes.
#[test]
fn ruby_local_mixins_refuse_writes_to_numbered_names() {
    let root = tempfile::tempdir().unwrap();
    for (body, trusted) in [
        ("_1 = 1", false),
        ("_2 ||= 1", false),
        ("first, *_3 = []", false),
        ("for _4 in []; end", false),
        ("begin; rescue => _5; end", false),
        ("[] => [_6]", false),
        ("1 => _7", false),
        ("{} => {_8:}", false),
        ("[] => [*_9]", false),
        ("def _1; end", false),
        ("def self._1; end", false),
        ("/(?<_1>a)/ =~ 'a'", false),
        ("/(?<_1>a)/", true),
        ("'a' =~ /(?<_1>a)/", true),
        ("/(?<part>a)/ =~ 'a'", true),
        ("obj._1 = 1", true),
        ("@_2 = 1", true),
        ("_0, _10 = 1, 2", true),
        ("proc { ary[_1] = 1 }", true),
        ("foo({ _1: 1 })", true),
        ("_1", true),
    ] {
        assert_mixin_helper_project(root.path(), &format!("def helper; {body}; end"), trusted);
    }
}

/// Checks implicit parameters across nested Ruby block and lambda scopes.
#[test]
fn ruby_local_mixins_validate_implicit_block_scopes() {
    let root = tempfile::tempdir().unwrap();
    for (body, trusted) in [
        ("proc { _1; proc { _1 } }", false),
        ("proc { proc { _1 }; _1 }", false),
        ("-> { _1; -> { _1 } }", false),
        ("proc { _1; it }", false),
        ("proc { it; _1 }", false),
        ("proc { proc { _1 } }", true),
        ("proc { _1; proc { work } }", true),
        ("proc { _1 }; proc { _1 }", true),
        ("proc { _1 }; proc { it }", true),
        ("proc { it = 1; _1; it }", true),
    ] {
        assert_mixin_helper_project(root.path(), &format!("def helper; {body}; end"), trusted);
    }
}

/// Checks that a deferred Ruby pattern binds each ordinary local once.
#[test]
fn ruby_local_mixins_validate_pattern_bindings() {
    let root = tempfile::tempdir().unwrap();
    for (body, trusted) in [
        ("value => [item, item]", false),
        ("value => {left: item, right: item}", false),
        ("value => [item, *item]", false),
        ("value => [left | right]", false),
        ("value => [item, other]", true),
        ("value => [item, _other, _other]", true),
        ("value => {left: item, right: other}", true),
        (
            "case value; in [item]; :first; in {item:}; :second; end",
            true,
        ),
    ] {
        assert_mixin_helper_project(root.path(), &format!("def helper; {body}; end"), trusted);
    }
}

/// A mixin snapshot cannot normalize away a same-size edit after preparation.
#[test]
fn ruby_local_mixins_require_matching_raw_source() {
    let root = tempfile::tempdir().unwrap();
    let helper = root.path().join("helper.rb");
    let clean = "# coding: UTF-8\nmodule LocalHelper; end\n";
    let changed = "# coding:\0UTF-8\nmodule LocalHelper; end\n";
    let comment_nul = "# ordinary\0comment\nmodule LocalHelper; end\n";
    let comment_space = "# ordinary comment\nmodule LocalHelper; end\n";
    let escaped = "# ordinary\0comment\nmodule LocalHelper; def helper; \"\\M-\\C-a\"; end; end\n";
    let steps = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    fs::write(root.path().join("steps.rb"), steps).unwrap();
    fs::write(&helper, clean).unwrap();
    let (config, selected) = discover_mixin_project(root.path(), "steps.rb");
    for (before, during, after, trusted) in [
        (clean, clean, clean, true),
        (changed, changed, changed, false),
        (clean, changed, clean, false),
        (clean, clean, changed, false),
        (comment_nul, comment_nul, comment_nul, true),
        (comment_nul, comment_space, comment_nul, false),
        (comment_nul, comment_nul, comment_space, false),
        (escaped, escaped, escaped, true),
    ] {
        fs::write(&helper, before).unwrap();
        assert_discovered_mixin(
            &config,
            &selected,
            || fs::write(&helper, during).unwrap(),
            || fs::write(&helper, after).unwrap(),
            trusted,
            before,
        );
    }
}

/// Legacy closed-load containment remains available to ordinary provider proofs.
#[test]
fn ruby_local_mixins_keep_ordinary_provider_containment() {
    let source = "ParameterType(name: 'tone', regexp: /light|dark/, transformer: ->(value) { value })\nclass Ordinary; def helper(name); send(name); end; end\nGiven('same') { first() }; Then('same') { second() }";
    let (exit, rows, stderr) = analyze(source, &["--fail-on-incomplete"]);
    assert_discovery(rows.as_array().unwrap(), 2, true, source);
    assert_eq!(exit, 2, "{stderr}");
    assert_eq!(
        ruby_rule_locations(rows.as_array().unwrap(), "duplicate-matcher").len(),
        1
    );
}

/// Both Ruby parsers must agree that the helper actually declares the included module.
#[test]
fn ruby_local_mixins_require_executable_declarations() {
    let root = tempfile::tempdir().unwrap();
    let steps = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (helper, trusted) in [
        (
            "=begin\n  =end\nmodule LocalHelper; end\n=begin\n=end",
            false,
        ),
        (
            "=begin\n=endish\nmodule LocalHelper; end\n=begin\n=end",
            false,
        ),
        (
            "=begin docs\nmodule Hidden; end\n=end\nmodule LocalHelper; end",
            true,
        ),
        (
            "# encoding: UTF-8\r\n=begin\r\ncafé\r\n=end\r\nmodule LocalHelper; end # note\r\n",
            true,
        ),
        (
            "module LocalHelper; def helper; '# text'; end; end # actual",
            true,
        ),
        ("__END__\nmodule LocalHelper; end", false),
    ] {
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        assert_local_mixin_project(root.path(), steps, trusted);
    }
}

/// A large ordinary hash in a required helper retains its caller's step registrations.
#[test]
fn ruby_local_mixins_allow_wide_lookup_tables() {
    let root = tempfile::tempdir().unwrap();
    let entries: Vec<_> = (0..=u16::MAX).map(|key| format!("{key}=>0")).collect();
    let helper = format!(
        "module LocalHelper; def table; {{{}}}; end; end",
        entries.join(",")
    );
    fs::write(root.path().join("helper.rb"), helper).unwrap();
    let steps = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    assert_local_mixin_project(root.path(), steps, true);
}

/// A required heredoc can hide a declaration until Ruby sees a complete terminator line.
#[test]
fn ruby_local_mixins_require_complete_heredoc_terminators() {
    let root = tempfile::tempdir().unwrap();
    let steps = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (opener, indent, ending, newline, trusted) in [
        ("<<DOC", "", " ", "\n", false),
        ("<<'DOC'", "", "\t", "\r\n", false),
        ("<<-DOC", "  ", " \t", "\n", false),
        ("<<~DOC", "  ", "\t", "\r\n", false),
        ("<<DOC", "", "", "\n", true),
        ("<<'DOC'", "", "", "\r\n", true),
        ("<<~DOC", "  ", "", "\r\n", true),
    ] {
        let helper = format!("module SuiteNotes\ndef first\n{opener}\ntext\n{indent}DOC{ending}\nend\nend\nmodule LocalHelper; end\nmodule SuiteNotes\ndef second\n{opener}\ntext\n{indent}DOC\nend\nend").replace('\n', newline);
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        assert_local_mixin_project(root.path(), steps, trusted);
    }
    assert_mixin_helper_project(
        root.path(),
        "def append(values, item); values << item; end",
        true,
    );
}

/// Ruby interns static symbol words while compiling every required helper.
#[test]
fn ruby_local_mixins_validate_compiled_symbol_words() {
    let root = tempfile::tempdir().unwrap();
    for (expression, trusted) in [
        (r"%I(\xFF)", false),
        (r"%I(valid \377)", false),
        (r"%I(\xC3 \xA9)", false),
        (r"%I(\xC3\xA9)", true),
        (r"%I(\x41 café)", true),
        (r"%i(\xFF)", true),
        (r#""\xFF""#, true),
        (r#":"\xFF""#, false),
        (r#"{"\xFF": 1}"#, false),
        ("%I(#{value})", true),
    ] {
        assert_mixin_helper_project(
            root.path(),
            &format!("def helper; {expression}; end"),
            trusted,
        );
    }
}

/// Compile-time character ranges use the Ruby lexer's physical line endings.
#[test]
fn ruby_local_mixins_validate_multiline_regex_ranges() {
    let root = tempfile::tempdir().unwrap();
    let steps = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (open, close) in [("/", "/"), ("%r{", "}")] {
        for (body, trusted) in [
            ("[\\r-\r\n]", false),
            ("[\\r-\n]", false),
            ("[\\n-\r\n]", true),
            ("[\\r-\r]", true),
        ] {
            let helper = format!("module LocalHelper; def helper; {open}{body}{close}; end; end");
            fs::write(root.path().join("helper.rb"), helper).unwrap();
            assert_local_mixin_project(root.path(), steps, trusted);
        }
    }
}

/// An eagerly compiled regular expression must fit the supported Ruby syntax subset.
#[test]
fn ruby_local_mixins_validate_compiled_regex_literals() {
    let root = tempfile::tempdir().unwrap();
    let steps = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (method, trusted) in [
        ("def helper(value = /[a-z]|[0-9]/); value; end", true),
        ("def helper; %r{^(?:ha){1,2}$}i; end", true),
        ("def helper; /(?:ab){100000}/; end", true),
        ("def helper; /(?:ab){100001}/; end", false),
        ("def helper; /a{100001x}/; end", false),
        ("def helper; /a{1,100001x}/; end", false),
        ("def helper; /a{,100001/; end", false),
        ("def helper; /a{100000x}/; end", true),
        ("def helper; /a{1,,100001x}/; end", true),
        (r"def helper; /a\{100001x}/; end", true),
        ("def helper; /[{100001x}]/; end", true),
        ("def helper; /(?<item>.+)/; end", true),
        (r"def helper; /(^)*/; end", true),
        (r"def helper; /^(?:ab|cd)*$/; end", true),
        (r"def helper; /[\^$]+/; end", true),
        (r"def helper; /\A*/; end", true),
        (r"def helper; /\z{2}/; end", true),
        (r"def helper; /(?:\A)*/; end", true),
        (r"def helper; /[0-\d]/; end", false),
        (r"def helper; /[0-\D]/; end", false),
        (r"def helper; /[0-\w]/; end", false),
        (r"def helper; /[0-\W]/; end", false),
        (r"def helper; /[0-\s]/; end", false),
        (r"def helper; /[0-\S]/; end", false),
        (r"def helper; /[\d-9]/; end", false),
        (r"def helper; /[^0-\w]/; end", false),
        (r"def helper; /[0-[:digit:]]/; end", false),
        (r"def helper; /[[:digit:]-9]/; end", false),
        (r"def helper; /[a-[b]]/; end", false),
        (r"def helper; /[[ab]-z]/; end", false),
        (r"def helper; /[a-z\d]/; end", true),
        (r"def helper; /[\d-]/; end", true),
        (r"def helper; /[-\d]/; end", true),
        (r"def helper; /[a\-\d]/; end", true),
        (r"def helper; /[\\-a]/; end", true),
        (r"def helper; /[0-9][\w\s]/; end", true),
        ("def helper(value = /[b-a]/); value; end", false),
        ("def helper; %r{a{2,1}}; end", false),
        (r#"def helper; /#{'a'}/; end"#, false),
        (r#"def helper; /(?<=a)b/; end"#, false),
    ] {
        let helper = format!("module LocalHelper; {method}; end");
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        assert_local_mixin_project(root.path(), &format!("# {method}\n{steps}"), trusted);
    }
}

/// Matching source encoding is required when an escape can produce a non-ASCII value.
#[test]
fn ruby_local_mixins_require_encoding_independent_matchers() {
    let root = tempfile::tempdir().unwrap();
    let suite = "class Receiver; include LocalHelper; end";
    for (encoding, escaped, expected, trusted) in [
        ("ISO-8859-1", "cafe", "cafe", true),
        ("US-ASCII", "cafe", "cafe", true),
        ("UTF-8", r"caf\xC3\xA9", "café", true),
        ("ISO-8859-1", r"caf\xC3\xA9", "café", false),
        ("US-ASCII", r"caf\xC3\xA9", "café", false),
    ] {
        let helper = format!(
            "# coding: {encoding}\nmodule LocalHelper; end\nGiven(\"{escaped}\") {{ first() }}"
        );
        let steps =
            format!("require_relative 'helper'\n{suite}\nThen('{expected}') {{ second() }}");
        fs::write(root.path().join("helper.rb"), helper).unwrap();
        assert_local_mixin_project(root.path(), &steps, trusted);
    }
}

/// A previously loaded constant cannot establish a fresh mixin receiver in the suite.
#[test]
fn ruby_local_mixins_require_fresh_runner_namespaces() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("helper.rb"), "module LocalHelper; end").unwrap();
    for (declaration, trusted) in [
        ("class BigMath; include LocalHelper; end", false),
        ("module BigMath; include LocalHelper; end", false),
        ("class Net; include LocalHelper; end", false),
        ("module TCPServer; include LocalHelper; end", false),
        ("class StepReceiver; include LocalHelper; end", true),
        ("module LocalScope; class BigMath; end; end; class StepReceiver; include LocalHelper; end", true),
    ] {
        let source = format!("require_relative 'helper'\n{declaration}\nGiven('same') {{ first() }}; Then('same') {{ second() }}");
        assert_local_mixin_project(root.path(), &source, trusted);
    }
}

/// An eager class/module conflict prevents the load from initializing the suite.
#[test]
fn ruby_local_mixins_require_compatible_eager_declarations() {
    let root = tempfile::tempdir().unwrap();
    let registrations = "class Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for (helper, caller, trusted) in [
        ("module Outer; module Inner; module Prefix; end; end; end", "module Outer; module Prefix; end; module Inner; module Prefix::Middle; end; end; class Prefix::Middle::Leaf; end; end", false),
        ("module Outer; module Inner; module Prefix; end; end; end", "module Outer; module Prefix; end; module Inner; module ::Outer::Prefix::Middle; end; end; class Prefix::Middle::Leaf; end; end", true),
        ("module Outer; module Inner; module Prefix; end; end; end", "module Outer; module Prefix; end; module Inner; module Prefix::Middle; module Deep; end; end; end; class Prefix::Middle::Deep::Leaf; end; end", false),
        ("module Outer; module Inner; module Prefix; end; end; end", "module Outer; module Prefix; module Middle; module Deep; end; end; end; class Prefix::Middle::Deep::Leaf; end; end", true),
        (
            "module Sandbox; module Prefix; end; end",
            "module Prefix; module Middle; end; end; module Sandbox; class Prefix::Middle::Leaf; end; end",
            false,
        ),
        (
            "module Sandbox; module Prefix; end; end",
            "module Prefix; module Middle; end; end; module Sandbox; class ::Prefix::Middle::Leaf; end; end",
            true,
        ),
        (
            "module Sandbox; module Prefix; end; end",
            "module Prefix; module Middle; end; end; class Prefix::Middle::Leaf; end",
            true,
        ),
        (
            "module Sandbox; module Prefix; end; end",
            "module Sandbox; module Prefix; module Middle; end; end; class Prefix::Middle::Leaf; end; end",
            true,
        ),
        (
            "module Sandbox; module Prefix; end; end",
            "module Prefix; module Middle; end; end; module Sandbox; module Inner; module Prefix::Middle::Leaf; end; end; end",
            false,
        ),
        ("module Setup; end; class ::Setup; end", "", false),
        ("class Setup; end; class ::Setup; end", "", true),
        ("module Setup; end", "class Setup; end", false),
        ("module Setup; end", "module Setup; end", true),
        (
            "module Outer; module Child; end; end; class Outer::Child; end",
            "",
            false,
        ),
        (
            "module Outer; class Child; end; end; class Outer::Child; end",
            "",
            true,
        ),
        (
            "module Outer; module Child; end; end",
            "class Child; end",
            true,
        ),
        (
            "module Outer; module Child; end; end",
            "module Other; class Child; end; end",
            true,
        ),
    ] {
        fs::write(
            root.path().join("helper.rb"),
            format!("module LocalHelper; end\n{helper}"),
        )
        .unwrap();
        let source = format!("require_relative 'helper'\n{caller}\n{registrations}");
        assert_local_mixin_project(root.path(), &source, trusted);
    }
}

/// An anchored mixin load needs a Ruby identity independent of native state and encoding.
#[test]
fn ruby_local_mixins_require_stable_feature_spelling() {
    let root = tempfile::tempdir().unwrap();
    let registrations = "class Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    for helper in ["plain.rb", "native.so.rb", "é.rb"] {
        fs::write(root.path().join(helper), "module LocalHelper; end").unwrap();
    }
    let mut requests = vec![
        ("require_relative 'plain'".to_owned(), true),
        ("require_relative 'plain.rb'".to_owned(), true),
        ("require_relative 'native.so'".to_owned(), false),
        ("require_relative 'native.so/'".to_owned(), false),
        ("require_relative 'é'".to_owned(), false),
        (
            "# encoding: ISO-8859-1\nrequire_relative \"\\xC3\\xA9\"".to_owned(),
            false,
        ),
        (
            "# encoding: ISO-8859-1\nrequire_relative 'plain'".to_owned(),
            true,
        ),
    ];
    if let Some(request) = ascii_mixin_require(&root.path().join("native.so")) {
        requests.push((request, false));
    }
    for (require, trusted) in requests {
        let source = format!("{require}\n{registrations}");
        assert_local_mixin_project(root.path(), &source, trusted);
        let (_config, selected) = discover_mixin_project(root.path(), "steps.rb");
        assert_eq!(selected.definitions.len(), 2, "{require}");
    }
}

/// A Windows load only provides evidence when its volume and path form are supported.
#[cfg(windows)]
#[test]
fn ruby_local_mixins_refuse_unsupported_windows_load_anchors() {
    use std::path::{Component, Prefix};

    let root = tempfile::tempdir().unwrap();
    let Some(Component::Prefix(prefix)) = root.path().components().next() else {
        panic!("expected local temporary drive");
    };
    let drive = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => char::from(drive),
        other => panic!("expected local temporary drive, got {other:?}"),
    };
    fs::write(root.path().join("helper.rb"), "module LocalHelper; end").unwrap();
    fs::create_dir(root.path().join("nested")).unwrap();
    let helper = root.path().join("helper.rb");
    let raw = helper.to_string_lossy();
    let verbatim = if raw.starts_with(r"\\?\") {
        raw.into_owned()
    } else {
        format!(r"\\?\{raw}")
    };
    for (request, trusted) in [
        ("../helper".to_owned(), true),
        (format!("{drive}:helper"), false),
        (format!("{drive}:../helper"), true),
        (format!("nested/{drive}:/helper"), false),
        (verbatim, false),
    ] {
        let escaped = request.replace('\\', "\\\\").replace('\'', "\\'");
        let source = format!("require_relative '{escaped}'\nclass Receiver; include LocalHelper; end\nGiven('same') {{ first() }}; Then('same') {{ second() }}");
        fs::write(root.path().join("nested/steps.rb"), source).unwrap();
        let output = project_command(root.path(), "nested/steps.rb")
            .current_dir(root.path())
            .arg("--fail-on-incomplete")
            .output()
            .unwrap();
        assert_local_mixin_outcome(
            output.status.code().unwrap(),
            &records(output.stdout),
            &String::from_utf8_lossy(&output.stderr),
            trusted,
            &request,
        );
    }
}

/// A matching request cannot certify a target whose alias changed after discovery.
#[cfg(unix)]
#[test]
fn ruby_local_mixins_require_current_load_targets() {
    use std::os::unix::fs::symlink;

    for (request, alias, old, new) in [
        ("require_relative 'helper'", "helper.rb", "old.rb", "new.rb"),
        ("require_relative 'linked/helper'", "linked", "old", "new"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let alias_path = root.path().join(alias);
        let directory_alias = alias == "linked";
        for (target, source) in [
            (old, "module LocalHelper; end\n"),
            (new, "class LocalHelper; end\n"),
        ] {
            let mut file = root.path().join(target);
            if directory_alias {
                fs::create_dir(&file).unwrap();
                file.push("helper.rb");
            }
            fs::write(file, source).unwrap();
        }
        fs::write(root.path().join("steps.rb"), format!("{request}\nclass Receiver; include LocalHelper; end\nGiven('same') {{ first() }}; Then('same') {{ second() }}")).unwrap();
        symlink(old, &alias_path).unwrap();
        let (config, selected) = discover_mixin_project(root.path(), "steps.rb");
        assert_eq!(selected.dependencies.len(), 1, "{request}");
        for (before, after, trusted) in [(old, old, true), (new, new, false), (old, new, false)] {
            let set_target = |target| {
                fs::remove_file(&alias_path).unwrap();
                symlink(target, &alias_path).unwrap();
            };
            set_target(before);
            assert_discovered_mixin(
                &config,
                &selected,
                || set_target(after),
                || {},
                trusted,
                &format!("{request} {before}->{after}"),
            );
        }
    }
}

/// A direct absolute require rechecks the original path even when its expanded target is intact.
#[cfg(unix)]
#[test]
fn ruby_local_mixins_recheck_explicit_source_spelling() {
    let root = tempfile::Builder::new()
        .prefix("suite's-")
        .tempdir()
        .unwrap();
    let intermediate = root.path().join("nested");
    fs::write(root.path().join("helper.rb"), "module LocalHelper; end").unwrap();
    let absolute = fs::canonicalize(root.path())
        .unwrap()
        .join("nested/../helper.rb");
    let mut requests = vec![
        ("require_relative 'nested/../helper.rb'".to_owned(), true),
        ("require_relative './nested/../helper.rb'".to_owned(), true),
    ];
    if let Some(request) = ascii_mixin_require(&absolute) {
        requests.push((request, false));
    }
    for (request, trusted_without_directory) in requests {
        fs::create_dir(&intermediate).unwrap();
        let source = format!("{request}\nclass Receiver; include LocalHelper; end\nGiven('same') {{ first() }}; Then('same') {{ second() }}");
        fs::write(root.path().join("steps.rb"), source).unwrap();
        let (config, selected) = discover_mixin_project(root.path(), "steps.rb");
        assert_discovered_mixin(&config, &selected, || {}, || {}, true, &request);
        assert_discovered_mixin(
            &config,
            &selected,
            || fs::remove_dir(&intermediate).unwrap(),
            || {},
            trusted_without_directory,
            &request,
        );
    }
}

/// The selected path must still supply the bytes attributed to the resolved load target.
#[cfg(unix)]
#[test]
fn ruby_local_mixins_recheck_the_selected_target_snapshot() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("helper.rb");
    let alias = root.path().join("helper-alias.rb");
    let inert = "module LocalHelper; end\n";
    fs::write(&target, inert).unwrap();
    fs::write(root.path().join("copy.rb"), inert).unwrap();
    fs::write(
        root.path().join("steps.rb"),
        "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }\n",
    )
    .unwrap();
    let (config, mut selected) = discover_mixin_project(root.path(), "steps.rb");
    // The same logical SourceFile path must also retain discovery's canonical identity.
    fs::remove_file(&target).unwrap();
    symlink("copy.rb", &target).unwrap();
    assert_discovered_mixin(
        &config,
        &selected,
        || {},
        || {},
        false,
        "discovery target changed",
    );
    fs::remove_file(&target).unwrap();
    fs::write(&target, inert).unwrap();
    selected
        .definitions
        .iter_mut()
        .find(|file| file.path == fs::canonicalize(&target).unwrap())
        .unwrap()
        .path = alias.clone();
    for (alias_target, replacement, restore, trusted) in [
        ("helper.rb", inert, false, true),
        ("copy.rb", "class LocalHelper; end\n", false, false),
        ("copy.rb", "class LocalHelper; end\n", true, false),
        ("helper.rb", "class LocalHelper; end\n", false, false),
    ] {
        fs::write(&target, inert).unwrap();
        symlink("helper.rb", &alias).unwrap();
        let set_alias = |to| {
            fs::remove_file(&alias).unwrap();
            symlink(to, &alias).unwrap();
        };
        assert_discovered_mixin(
            &config,
            &selected,
            || {
                set_alias(alias_target);
                fs::write(&target, replacement).unwrap();
            },
            || {
                if restore {
                    set_alias("helper.rb");
                }
            },
            trusted,
            alias_target,
        );
        fs::remove_file(&alias).unwrap();
    }
    fs::write(&target, inert).unwrap();
    symlink("helper.rb", &alias).unwrap();
    assert_discovered_mixin(
        &config,
        &selected,
        || {},
        || {
            fs::remove_file(&target).unwrap();
            fs::create_dir(&target).unwrap();
        },
        false,
        "selected target is now a directory",
    );
}

/// The sole entry point can initialize constants for a dependency-only mixin despite deferred loads.
#[test]
fn ruby_local_mixins_inherit_eager_context_with_deferred_loads() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("support.rb"),
        "class Receiver; include LocalHelper; end\n",
    )
    .unwrap();
    for (loader, body, expected) in [
        (
            "require_relative 'support'",
            "require_relative 'lazy'; first()",
            2,
        ),
        (
            "require_relative 'support'; require_relative 'missing'",
            "first()",
            0,
        ),
    ] {
        let source = format!("module LocalHelper; end\n{loader}\nGiven('same') {{ {body} }}\nThen('same') {{ second() }}\n");
        fs::write(root.path().join("steps.rb"), &source).unwrap();
        let output = run_project(root.path(), "steps.rb", &["--fail-on-incomplete"]);
        assert_discovery(&records(output.stdout), expected, true, &source);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{source}: {stderr}");
        assert!(stderr.contains("dependency"), "{source}: {stderr}");
    }
}

/// Deferred unresolved loads keep their dependency diagnostic and preserve initial registrations.
#[test]
fn ruby_local_mixins_distinguish_deferred_and_eager_loads() {
    let helper = "module Helpers\n  extend self\n  def helper; end\nend\n";
    for (load_at_top, load_in_step, expected) in [
        ("", "require_relative 'lazy_helper'; ", 2),
        ("require_relative 'lazy_helper'\n", "", 0),
    ] {
        let source = format!("{helper}{load_at_top}Given('same') {{ {load_in_step}first() }}\nThen('same') {{ second() }}\n");
        let (exit, rows, stderr) = analyze(&source, &["--fail-on-incomplete"]);
        assert_discovery(rows.as_array().unwrap(), expected, true, &source);
        assert_eq!(exit, 2, "{source}: {stderr}");
        assert!(stderr.contains("dependency"), "{source}: {stderr}");
        assert_eq!(
            stderr.contains("metaprogramming prevents trusted registration extraction"),
            expected == 0,
            "{source}: {stderr}"
        );
    }
}

/// A later qualified declaration can call const_added after self extension.
#[test]
fn ruby_local_mixins_keep_constant_callbacks_untrusted() {
    let source = "module Helpers\n  extend self\n  def const_added(name); end\nend\nmodule Helpers::Child; end\nGiven('same') { first() }\nThen('same') { second() }\n";
    let (exit, rows, stderr) = analyze(source, &["--fail-on-incomplete"]);
    assert_eq!(exit, 2, "{stderr}");
    assert_discovery(rows.as_array().unwrap(), 0, true, source);
    assert!(stderr.contains("metaprogramming prevents trusted registration extraction"));
}

/// Changed or missing snapshots withdraw registrations even when the changed file parses as closed.
#[test]
fn ruby_local_mixins_require_matching_suite_snapshots() {
    use cuke_dedup::source_adapter::{adapter_for_language, SourceExtractionSession, SourceFile};

    let root = tempfile::tempdir().unwrap();
    let registrations = "Given('same') { first() }\nThen('same') { second() }\n";
    let composition = "module Helpers\n  extend self\n  def ordinary; end\nend\n";
    let files = ["steps.rb", "neighbor.rb"].map(|name| SourceFile {
        path: root.path().join(name),
        language: RUBY,
    });
    let adapter = adapter_for_language(RUBY).unwrap();
    for (prefix, neighbor) in [
        (composition, "module Neighbor; end\n"),
        (
            "class Shape < Struct.new(:name); end\n",
            "module Neighbor; end\n",
        ),
        ("VALUE = 1; VALUE\n", "module Neighbor; end\n"),
        ("", composition),
        (composition, "module Neighbor; end\n\0# hidden tail"),
    ] {
        let steps = format!("{prefix}{registrations}");
        fs::write(&files[0].path, &steps).unwrap();
        let larger = format!("{neighbor}\n# additional bytes");
        for (replacement, final_source, count) in [
            (Some(neighbor), None, 2),
            (Some("module Helpers; end\n"), None, 0),
            (None, None, 0),
            (Some(neighbor), Some(larger.as_str()), 0),
        ] {
            fs::write(&files[1].path, neighbor).unwrap();
            let mut session = SourceExtractionSession::new(root.path());
            adapter.prepare_session(&files, &mut session).unwrap();
            let mut definitions = adapter
                .extract_with_session(&steps, &files[0], &mut session)
                .unwrap();
            assert_eq!(definitions.definitions.len(), 2);
            if let Some(other) = replacement {
                adapter
                    .extract_with_session(other, &files[1], &mut session)
                    .unwrap();
            }
            if let Some(final_source) = final_source {
                fs::write(&files[1].path, final_source).unwrap();
            }
            let result = session
                .finalize(&files, &mut definitions.definitions)
                .unwrap();
            assert_eq!(
                definitions.definitions.len(),
                count,
                "{prefix:?}, {replacement:?}: {result:?}"
            );
            assert_eq!(
                result.uncertainties.is_empty(),
                count == 2,
                "{prefix:?}, {replacement:?}"
            );
        }
    }
}

/// Checks CLI findings for transparent forwarding and rejects unsupported execution or argument shapes.
#[test]
fn ruby_transparent_wrapper_outcomes_preserve_forwarding_and_reject_uncertainty() {
    for keyword in ["Given", "When", "Then", "And", "But"] {
        for body in ["Given(text, &handler)", "Given text, &handler"] {
            let source = format!("def wrap(text, &handler); {body}; end\nwrap('same') {{ first() }}\nwrap('same') do; second(); end").replace("Given", keyword);
            let (exit, rows, _) = analyze(&source, &["--fail-on-incomplete"]);
            let rows = rows.as_array().unwrap();
            assert_discovery(rows, 2, false, &source);
            assert_eq!(exit, 1, "{source}");
            assert_eq!(
                rows.iter()
                    .filter(|r| r["rule"] == "duplicate-matcher")
                    .count(),
                1,
                "{source}"
            );
            assert!(
                !rows.iter().any(|r| r["rule"] == "duplicate-handler"),
                "{source}"
            );
        }
    }
    for (declaration, calls, definitions, incomplete, handler) in [
        (
            "def wrap(value, &block) = Given(value, &block)",
            "wrap('alpha') { work() }; wrap('omega') { work() }",
            2,
            false,
            true,
        ),
        (
            "def wrap(text, &text); Given(text, &text); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); if ready; Given(text, &handler); end; end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); foreign.Given(text, &handler); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(value, &block); Given(value, &block); end",
            "wrap('alpha') { work() }; wrap('omega') { work() }",
            2,
            false,
            true,
        ),
        (
            "def wrap(text, &handler); Given(text, &handler); end; def ordinary; :local; end",
            "Given('alpha') { work() }; Given('omega') { work() }",
            2,
            false,
            true,
        ),
        (
            "def wrap(text, &handler); :ignored; end",
            "wrap('alpha') { work() }; wrap('omega') { work() }",
            0,
            false,
            false,
        ),
        (
            "def wrap(text, &handler); extra(); Given(text, &handler); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(text, &handler); extra(); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(transform(text), &handler); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(text, &other); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text = 'fallback', &handler); Given(text, &handler); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(*text, &handler); Given(text, &handler); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(text, &handler); end",
            "if ready; wrap('alpha') { work() }; end",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(text, &handler); end",
            "def later; wrap('alpha') { work() }; end",
            0,
            true,
            false,
        ),
        (
            "wrap('early') { work() }; def wrap(text, &handler); Given(text, &handler); end",
            "wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(text, &handler); end",
            "foreign.wrap('alpha') { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(text, &handler); end",
            "wrap(dynamic) { work() }",
            0,
            true,
            false,
        ),
        (
            "def wrap(text, &handler); Given(text, &handler); end",
            "wrap('alpha', &handler)",
            0,
            true,
            false,
        ),
    ] {
        let source = format!("{declaration}\n{calls}");
        let (exit, rows, _) = analyze(&source, &["--fail-on-incomplete"]);
        let rows = rows.as_array().unwrap();
        assert_discovery(rows, definitions, incomplete, &source);
        assert_eq!(
            exit,
            if incomplete { 2 } else { i32::from(handler) },
            "{source}"
        );
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-handler"),
            handler,
            "{source}"
        );
        assert!(
            !rows
                .iter()
                .any(|r| r["rule"] == "parameterization-candidate"),
            "{source}"
        );
    }
}

/// Requires order-independent rejection of conflicting providers while retaining unrelated-helper positives.
#[test]
fn ruby_wrapper_ownership_is_checked_across_selected_sources_in_both_orders() {
    let registrar = "def wrap(text, &handler); Given(text, &handler); end\nwrap('same') { first() }; wrap('same') { second() }";
    for (interference, incomplete) in [
        ("def wrap(text, &handler); :ignored; end", true),
        ("alias wrap replacement", true),
        ("undef wrap", true),
        ("define_method(:wrap) { :ignored }", true),
        ("send(:define_method, :wrap) { :ignored }", true),
        ("remove_method(:wrap)", true),
        ("alias_method(:wrap, :replacement)", true),
        ("attr_reader(:wrap)", true),
        ("attr_accessor(dynamic)", true),
        ("wrap('elsewhere') { work() }", true),
        ("def ordinary; :local; end", false),
        ("worker = -> { :ordinary }; worker.()", false),
    ] {
        for sources in [[registrar, interference], [interference, registrar]] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("a.rb"), sources[0]).unwrap();
            fs::write(dir.path().join("b.rb"), sources[1]).unwrap();
            let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
            assert_eq!(
                output.status.code(),
                Some(if incomplete { 2 } else { 1 }),
                "{interference}"
            );
            let rows = records(output.stdout);
            assert_discovery(
                &rows,
                if incomplete { 0 } else { 2 },
                incomplete,
                interference,
            );
            assert!(
                rows.iter().any(|r| r["rule"] == "duplicate-matcher") != incomplete,
                "{interference}"
            );
        }
    }
}

/// Preserves known registrations when deferred dispatch makes indirect usage incomplete.
#[test]
fn ruby_wrapper_deferred_dispatch_retains_valid_registrations() {
    let source = "def wrap(text, &handler); Given(text, &handler); end\nwrap('same') { send(dynamic) }; wrap('same') { other() }";
    let (exit, rows, _) = analyze(source, &["--fail-on-incomplete"]);
    let rows = rows.as_array().unwrap();
    assert_discovery(rows, 2, true, source);
    assert_eq!(exit, 2);
    assert_eq!(
        rows.iter()
            .filter(|r| r["rule"] == "duplicate-matcher")
            .count(),
        1
    );
}

/// Checks Ruby Cucumber normalization finds text equivalents without merging regex semantics or uncertain interpolations.
#[test]
fn ruby_cucumber_normalization_preserves_matcher_and_handler_boundaries() {
    for (left, right, normalized, exact, definitions, incomplete) in [
        ("'a   panel'", "'a panel'", true, false, 2, false),
        ("'the Ａ panel'", "'the A panel'", true, false, 2, false),
        (
            "'a { word } panel'",
            "'a {word} panel'",
            true,
            false,
            2,
            false,
        ),
        ("'a panel'", "'a panel'", false, true, 2, false),
        ("'a panel'", "'another panel'", false, false, 2, false),
        ("'a panel'", "/a panel/", false, false, 2, false),
        ("/a   panel/", "/a panel/", false, false, 2, false),
        ("/a panel/m", "/a panel/", false, false, 2, false),
        ("\"a #{value} panel\"", "'a panel'", false, false, 1, true),
    ] {
        let source = format!("Given({left}) {{ page.open() }}; Given({right}) {{ page.close() }}");
        let (code, records, _) = analyze(&source, &["--fail-on-incomplete"]);
        let rows = records.as_array().unwrap();
        assert_discovery(rows, definitions, incomplete, &source);
        assert_eq!(
            code,
            if incomplete {
                2
            } else {
                i32::from(normalized || exact)
            },
            "{source}"
        );
        for (rule, present) in [
            ("normalized-matcher", normalized),
            ("duplicate-matcher", exact),
            ("duplicate-handler", false),
            ("near-duplicate-step", false),
            ("parameterization-candidate", false),
        ] {
            assert_eq!(
                rows.iter().filter(|row| row["rule"] == rule).count(),
                usize::from(present),
                "{source}: {rule}"
            );
        }
    }
}

/// Final Ruby outcomes keep definition counts, handler findings and completeness, with positive
/// and conflicting controls for each shape.
#[test]
fn ruby_final_outcomes_have_positive_and_conflicting_controls() {
    for (source, definitions, handler, incomplete) in [
        (
            include_str!("../fixtures/ruby/identical/steps.rb"),
            2,
            true,
            false,
        ),
        (
            include_str!("../fixtures/ruby/conflicting/steps.rb"),
            2,
            false,
            false,
        ),
        (
            "Given('a') { store.write('x') }; Then('b') { store.write('x') }",
            2,
            true,
            false,
        ),
        (
            "Given(/a/) { store.write('x') }; Then(%r{b}) { store.write('x') }",
            2,
            true,
            false,
        ),
        ("Given 'a' do; store.write('x'); end", 1, false, false),
        ("object.Given('a') { store.write('x') }", 0, false, true),
        (
            "def Given(x); end; Given('a') { store.write('x') }",
            0,
            false,
            true,
        ),
        (
            "def later; Given('a') { store.write('x') }; end",
            0,
            false,
            true,
        ),
        ("Given(\"a #{value}\") { store.write('x') }", 0, false, true),
        (
            "require 'aruba/cucumber'; Given('a') { store.write('x') }",
            1,
            false,
            true,
        ),
    ] {
        let (_, records, _) = analyze(source, &[]);
        let rows = records.as_array().unwrap();
        assert_discovery(rows, definitions, incomplete, source);
        assert_eq!(
            rows.iter().any(|v| v["rule"] == "duplicate-handler"),
            handler,
            "{source}: {records}"
        );
        assert!(!rows
            .iter()
            .any(|v| v["rule"] == "parameterization-candidate"));
        if !handler {
            assert!(!rows.iter().any(|v| v["rule"] == "near-duplicate-step"));
        }
    }
}

/// Checks strict incomplete Ruby analysis still reports independently proven duplicate matchers.
#[test]
fn ruby_strictness_and_duplicate_matchers_retain_partial_findings() {
    let source = "require 'external/glue'; Given('same') { read() }; Then('same') { write() }";
    let (code, records, stderr) = analyze(source, &["--fail-on-incomplete"]);
    assert_eq!(code, 2, "{stderr}");
    assert!(records
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["rule"] == "duplicate-matcher"));
    assert_eq!(
        records.as_array().unwrap().last().unwrap()["corpus"]["incomplete"],
        true
    );
}

/// Checks semantic handler differences prevent exact duplicates and dynamic registration forms fail closed.
#[test]
fn ruby_exact_handlers_preserve_semantics_and_refuse_dynamic_registrations() {
    for (left, right) in [
        ("store.write('x')", "other.write('x')"),
        ("@first = read()", "@second = read()"),
        ("a(); b()", "b(); a()"),
        ("expect(value).to eq(1)", "expect(value).to eq(2)"),
        ("outer inner", "outer\ninner"),
    ] {
        let (_, records, _) = analyze(
            &format!("Given('a') {{ {left} }}; Then('b') {{ {right} }}"),
            &[],
        );
        let rows = records.as_array().unwrap();
        assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 2);
        assert!(
            !rows.iter().any(|v| v["rule"] == "duplicate-handler"),
            "{left} / {right}"
        );
    }
    for source in [
        "if enabled; Given('a') { read() }; end",
        "factory { Given('a') { read() } }",
        "Given(pattern) { read() }",
        "eval(code); Given('a') { read() }",
        "alias Given other; Given('a') { read() }",
        "class Object; alias_method :Given, :other; end; Given('a') { read() }",
        "Given(/a#{suffix}/) { read() }",
    ] {
        let (code, records, _) = analyze(source, &["--fail-on-incomplete"]);
        let summary = records.as_array().unwrap().last().unwrap();
        assert_eq!(code, 2, "{source}");
        assert_eq!(summary["summary"]["definitionsAnalyzed"], 0, "{source}");
        assert_eq!(summary["corpus"]["incomplete"], true, "{source}");
    }
}

/// Checks supported regex anchors drive unused findings while unsupported regex semantics remain incomplete.
#[test]
fn ruby_usage_respects_anchors_and_keeps_unsupported_patterns_uncertain() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("suite.feature"),
        "Feature: tokens\n Scenario: token\n  Given value 12\n",
    )
    .unwrap();
    for (matcher, flags, unused, incomplete) in [
        (r"\Avalue \d+\z", "", false, false),
        ("^different$", "", true, false),
        ("^different$", "i", false, true),
        (r"value (\d+)\1", "", false, true),
        ("value 1++2", "", false, true),
        ("value 1+2", "", false, false),
    ] {
        fs::write(
            dir.path().join("steps.rb"),
            format!("Given(/{matcher}/{flags}) {{ work() }}"),
        )
        .unwrap();
        let rows = project_records(dir.path());
        assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 1);
        assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], incomplete);
        assert_eq!(
            rows.iter().any(|v| v["rule"] == "unused-definition"),
            unused,
            "{matcher}/{flags}"
        );
    }
}

/// Checks Ruby needs explicit definition selection and mixed Ruby/JavaScript scope is rejected.
#[test]
fn ruby_requires_opt_in_and_rejects_mixed_language_scope() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("steps.rb"), "Given('same') { work() }").unwrap();
    let default = Command::cargo_bin("cuke-dedup")
        .unwrap()
        .arg(dir.path())
        .args(["--require-definitions"])
        .output()
        .unwrap();
    assert_eq!(default.status.code(), Some(2));
    fs::write(dir.path().join("steps.js"), "Given('same', () => work());").unwrap();
    let mixed = Command::cargo_bin("cuke-dedup")
        .unwrap()
        .arg(dir.path())
        .args(["--definitions", "*.rb,*.js"])
        .output()
        .unwrap();
    assert_eq!(mixed.status.code(), Some(2));
    assert!(String::from_utf8(mixed.stderr)
        .unwrap()
        .contains("separate analysis runs"));
}

/// Checks cross-file registrar redefinition withdraws definitions and findings before strict reporting.
#[test]
fn ruby_cross_file_redefinition_invalidates_earlier_registrations() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("a.rb"),
        "Given('a') { work() }; Then('b') { work() }",
    )
    .unwrap();
    fs::write(dir.path().join("z.rb"), "def Given(x); end").unwrap();
    let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
    assert_eq!(output.status.code(), Some(2));
    let rows = records(output.stdout);
    let summary = rows.last().unwrap();
    assert_eq!(summary["summary"]["definitionsAnalyzed"], 0);
    assert_eq!(summary["summary"]["findings"], 0);
    assert_eq!(summary["corpus"]["incomplete"], true);
}

/// Checks a Ruby parse failure fails strict source gating while retaining valid sibling matcher findings.
#[test]
fn ruby_parse_failure_preserves_valid_neighbor_findings_and_strict_exit() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("features/support")).unwrap();
    fs::write(
        dir.path().join("features/support/steps.rb"),
        "Given('same') { first() }; Then('same') { second() }",
    )
    .unwrap();
    fs::write(dir.path().join("broken.rb"), "Given('broken') do\n value =").unwrap();
    let output = run_project(dir.path(), "**/*.rb", &["--fail-on-unparseable"]);
    assert_eq!(output.status.code(), Some(2));
    let rows = records(output.stdout);
    assert!(rows.iter().any(|v| v["rule"] == "duplicate-matcher"));
    assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
    assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 2);
}

/// Checks resolved indirect steps mark only their targets used and uncertain dispatch disables unsafe unused findings.
#[test]
fn ruby_indirect_usage_final_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("suite.feature"),
        "Feature: usage\n Scenario: caller\n  Given caller\n",
    )
    .unwrap();
    for (call, target_unused, unrelated_unused, incomplete) in [
        ("step 'target'", false, true, false),
        ("step(\"target\")", false, true, false),
        ("self.step('target', table)", false, true, false),
        ("later { step 'target' }", false, true, false),
        ("message = \"step 'target'\"", true, true, false),
        ("# step 'target'\n work()", true, true, false),
        ("step name", false, false, true),
        ("__send__(method_name)", false, false, true),
        ("method(:step).call(name)", false, false, true),
        ("step 'target'; step name", false, false, true),
        ("step %q{target}", false, false, true),
        (
            "def step(x); super('elsewhere'); end; step 'target'",
            false,
            false,
            true,
        ),
        ("step \"#{name}\"", false, false, true),
        ("steps 'Given target'", false, false, true),
        ("object.step('target')", false, false, true),
        ("send(:step, name)", false, false, true),
    ] {
        fs::write(dir.path().join("steps.rb"), format!("Given('caller') do\n {call}\nend\nThen('target') {{ target_work() }}\nThen('unrelated') {{ other_work() }}\n")).unwrap();
        let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
        let rows = records(output.stdout);
        let unused = |name: &str| {
            rows.iter().any(|row| {
                row["rule"] == "unused-definition"
                    && row["message"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("`{name}`"))
            })
        };
        assert_eq!(unused("target"), target_unused, "{call}: {rows:?}");
        assert_eq!(unused("unrelated"), unrelated_unused, "{call}: {rows:?}");
        assert_eq!(rows.last().unwrap()["summary"]["featureStepsAnalyzed"], 1);
        assert_eq!(
            rows.last().unwrap()["corpus"]["incomplete"],
            incomplete,
            "{call}"
        );
        if incomplete {
            assert_eq!(output.status.code(), Some(2), "{call}");
        }
    }
}

/// Checks support-file step calls preserve independent matcher findings and distinguish literal from dynamic usage.
#[test]
fn ruby_support_file_calls_preserve_unrelated_unused_and_duplicate_findings() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("suite.feature"),
        "Feature: usage\n Scenario: caller\n  Given caller\n",
    )
    .unwrap();
    fs::write(dir.path().join("steps.rb"), "Given('caller') { helper() }; Then('target') { target_work() }; Then('unrelated') { other_work() }; Then('unrelated') { another_work() }").unwrap();
    for file in ["a.rb", "z.rb"] {
        for (call, unused_count) in [("step('target')", 2), ("step(name)", 0)] {
            fs::write(dir.path().join(file), format!("def helper; {call}; end")).unwrap();
            let rows = records(run_project(dir.path(), "*.rb", &[]).stdout);
            assert_eq!(
                rows.iter()
                    .filter(|row| row["rule"] == "unused-definition")
                    .count(),
                unused_count,
                "{file}: {call}"
            );
            assert!(rows.iter().any(|row| row["rule"] == "duplicate-matcher"));
            fs::remove_file(dir.path().join(file)).unwrap();
        }
    }
}

/// Checks reflective mutation and deferred transformer contexts retain registrations only when executable effects are proven safe.
#[test]
fn ruby_dispatch_context_retains_only_supported_registration_findings() {
    let dir = tempfile::tempdir().unwrap();
    for (source, retained) in [
        ("settings.send(:define_method, :feature_files) { [] }", true),
        (
            "settings.public_send('undef_method', 'feature_files')",
            true,
        ),
        ("settings.define_method(:feature_files) { [] }", true),
        (
            "settings.send(:send, :define_method, :feature_files) { [] }",
            true,
        ),
        ("settings.send(:define_method, :Given) { nil }", false),
        ("settings.public_send('remove_method', 'Then')", false),
        (
            "settings.send(:send, :define_method, :Given) { nil }",
            false,
        ),
        ("settings.send(:define_method, name) { nil }", false),
        ("settings.send(name)", false),
        ("settings.remove_method(:unrelated, :Given)", false),
        ("settings.send(:undef_method, :unrelated, :Then)", false),
        (
            "settings.send(:define_method, :define_method) { nil }",
            false,
        ),
        ("settings.send(:remove_method, *names)", false),
        (
            "settings.__send__(:define_method, :feature_files) { [] }",
            true,
        ),
        ("settings.__send__(:define_method, :Given) { nil }", false),
        ("settings.define_method(:method_missing) { nil }", false),
        (
            "settings.method(:define_method).call(:Given) { nil }",
            false,
        ),
        (
            "ParameterType(name: 'x', transformer: lambda { |v| v.send(property) })",
            true,
        ),
        (
            "ParameterType(name: 'x', transformer: proc { |v| v.send(property) })",
            true,
        ),
        (
            "ParameterType(name: 'x', transformer: ->(v) { v.send(property) })",
            true,
        ),
        (
            "ParameterType(name: 'x', transformer: lambda { |v| v.send(property) }.call)",
            false,
        ),
        (
            "ParameterType(name: 'x', transformer: wrap(lambda { |v| v.send(property) }))",
            false,
        ),
        (
            "ParameterType(name: 'x', other: lambda { |v| v.send(property) })",
            false,
        ),
        (
            "Other(name: 'x', transformer: lambda { |v| v.send(property) })",
            false,
        ),
        (
            "def lambda; end; ParameterType(transformer: lambda { send(name) })",
            false,
        ),
        ("Given(send(name)) { work() }", false),
        (
            "ParameterType(name: 'x', regexp: /x/, transformer: lambda() { send(name) })",
            true,
        ),
        (
            "def ParameterType(x); end; ParameterType(transformer: -> { send(name) })",
            false,
        ),
    ] {
        for support in ["a.rb", "z.rb"] {
            fs::write(
                dir.path().join("steps.rb"),
                "Given('first') { store.write('same') }; Then('second') { store.write('same') }",
            )
            .unwrap();
            fs::write(dir.path().join(support), source).unwrap();
            let rows = project_records(dir.path());
            assert_eq!(
                rows.last().unwrap()["summary"]["definitionsAnalyzed"],
                if retained { 2 } else { 0 },
                "{source}: {rows:?}"
            );
            assert_eq!(
                rows.iter().any(|r| r["rule"] == "duplicate-handler"),
                retained,
                "{source}"
            );
            fs::remove_file(dir.path().join(support)).unwrap();
        }
    }
}

/// Checks static dependency loading discovers providers while unresolved, dynamic, and shadowed loaders remain incomplete.
#[test]
fn ruby_static_dependency_graph_final_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("lib")).unwrap();
    fs::write(
        dir.path().join("suite.feature"),
        "Feature: graph\n Scenario: used\n  Given local\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("lib/provider.rb"),
        "Given('provider') { work() }",
    )
    .unwrap();
    fs::write(
        dir.path().join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["lib"]}"#,
    )
    .unwrap();
    for (load, count, incomplete) in [
        ("require_relative 'lib/provider'", 2, false),
        ("require 'provider'", 2, false),
        ("require_relative 'missing'", 1, true),
        ("require name", 1, true),
        ("Kernel.require 'provider'", 1, true),
        ("def later; require 'provider'; end", 1, true),
        ("load 'lib/provider.rb'", 1, true),
        ("def require(x); end; require 'provider'", 0, true),
    ] {
        fs::write(
            dir.path().join("entry.rb"),
            format!("{load}\nGiven('local') {{ work() }}\n"),
        )
        .unwrap();
        let output = run_project(dir.path(), "entry.rb", &["--fail-on-incomplete"]);
        let rows = records(output.stdout);
        assert_eq!(
            rows.last().unwrap()["summary"]["definitionsAnalyzed"],
            count,
            "{load}: {rows:?}"
        );
        assert_eq!(
            rows.last().unwrap()["corpus"]["incomplete"],
            incomplete,
            "{load}"
        );
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-handler"),
            count == 2,
            "{load}"
        );
        if count == 2 {
            assert!(rows.iter().any(|r| r["rule"] == "unused-definition"));
        }
        if incomplete {
            assert_eq!(output.status.code(), Some(2), "{load}");
        }
    }
}

/// Configured canonical load roots admit external providers once; escapes retain local findings and fail strict completeness.
#[test]
fn ruby_configured_external_load_roots_preserve_containment_and_findings() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join("project");
    let trusted = sandbox.path().join("trusted");
    ruby_write(&trusted, "provider.rb", "Given('provider') { third() }\n");
    fs::create_dir(trusted.join("sub")).unwrap();
    ruby_write(
        sandbox.path(),
        "untrusted/provider.rb",
        "Given('outside') { fourth() }\n",
    );
    ruby_write(
        &root,
        "suite.feature",
        "Feature: roots\n Scenario: usage\n  Given local\n  Then provider\n",
    );
    let mut cases = vec![
        (vec![trusted.clone()], "require 'provider'", true),
        (vec!["../trusted".into()], "require 'provider'", true),
        (vec![], "require_relative '../untrusted/provider'", false),
        (
            vec![trusted.clone()],
            "require '../untrusted/provider'",
            false,
        ),
        (
            vec![trusted.clone()],
            "require './../untrusted/provider'",
            false,
        ),
        (
            vec![trusted.clone()],
            "require 'sub/../../untrusted/provider'",
            false,
        ),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&trusted, root.join("linked")).unwrap();
        std::os::unix::fs::symlink(sandbox.path().join("untrusted"), trusted.join("escape"))
            .unwrap();
        cases.extend([
            (vec!["linked".into()], "require 'provider'", true),
            (
                vec![trusted.clone(), "linked".into()],
                "require 'provider'\nrequire_relative 'linked/provider'",
                true,
            ),
            (vec!["linked".into()], "require 'escape/provider'", false),
            (vec![], "require_relative 'linked/provider'", false),
        ]);
    }
    for (paths, request, admitted) in cases.drain(..) {
        ruby_write(
            &root,
            ".cuke-dedup.json",
            &serde_json::json!({"rubyLoadPaths": paths}).to_string(),
        );
        ruby_write(
            &root,
            "entry.rb",
            &format!("{request}\nGiven('local') {{ first() }}\nThen('local') {{ second() }}\n"),
        );
        let output = run_project(
            &root,
            "entry.rb",
            &[
                "--features",
                "*.feature",
                "--fail-on-incomplete",
                "--config",
                ".cuke-dedup.json",
            ],
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            output.status.code(),
            Some(if admitted { 1 } else { 2 }),
            "{paths:?}: {request}: {stderr}"
        );
        let rows = records(output.stdout);
        ruby_assert_pointers(
            rows.last().unwrap(),
            &[
                (
                    "/summary/definitionsAnalyzed",
                    if admitted { 3 } else { 2 }.into(),
                ),
                ("/summary/featureStepsAnalyzed", 2.into()),
                ("/corpus/incomplete", (!admitted).into()),
            ],
        );
        for rule in ["duplicate-matcher", "ambiguous-step"] {
            assert_eq!(
                rows.iter().filter(|row| row["rule"] == rule).count(),
                1,
                "{paths:?}: {request}: {rows:?}"
            );
        }
        if admitted {
            assert!(
                !rows.iter().any(|row| row["rule"] == "unused-definition"),
                "{paths:?}: {request}: {rows:?}"
            );
        }
        assert_eq!(
            stderr.contains("Ruby source dependency is unresolved"),
            !admitted,
            "{paths:?}: {request}: {stderr}"
        );
    }
}

/// Checks load-path precedence and cycles preserve expected handlers while excluded dependencies mark analysis incomplete.
#[test]
fn ruby_dependency_cycles_load_order_and_exclusions_preserve_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("lib/blocked")).unwrap();
    fs::write(
        dir.path().join("entry.rb"),
        "require 'provider'\nGiven('local') { work() }",
    )
    .unwrap();
    fs::write(
        dir.path().join("lib/provider.rb"),
        "require_relative '../entry'\nGiven('provider') { work() }",
    )
    .unwrap();
    fs::write(
        external.path().join("provider.rb"),
        "Given('external') { different() }",
    )
    .unwrap();
    for (paths, handler) in [
        (
            vec![dir.path().join("lib"), external.path().to_owned()],
            true,
        ),
        (
            vec![external.path().to_owned(), dir.path().join("lib")],
            false,
        ),
    ] {
        fs::write(
            dir.path().join(".cuke-dedup.json"),
            serde_json::json!({"rubyLoadPaths":paths}).to_string(),
        )
        .unwrap();
        let rows =
            records(run_project(dir.path(), "entry.rb", &["--config", ".cuke-dedup.json"]).stdout);
        assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 2);
        assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], false);
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-handler"),
            handler
        );
    }
    fs::write(
        dir.path().join("lib/blocked/provider.rb"),
        "Given('provider') { work() }",
    )
    .unwrap();
    fs::write(
        dir.path().join("entry.rb"),
        "require_relative 'lib/blocked/provider'\nGiven('local') { work() }",
    )
    .unwrap();
    fs::write(
        dir.path().join(".cuke-dedup.json"),
        r#"{"exclude":["lib/blocked"]}"#,
    )
    .unwrap();
    let output = run_project(dir.path(), "entry.rb", &["--fail-on-incomplete"]);
    assert_eq!(output.status.code(), Some(2));
    let rows = records(output.stdout);
    assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 1);
    assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
}

/// Checks refused or malformed dependencies retain independent findings and expose incomplete load graphs.
#[test]
fn ruby_dependency_boundaries_and_parse_failures_keep_independent_findings() {
    let dir = tempfile::tempdir().unwrap();
    let external = tempfile::Builder::new()
        .prefix("support's-")
        .tempdir()
        .unwrap();
    fs::write(
        external.path().join("provider.rb"),
        "Given('external') { work() }",
    )
    .unwrap();
    fs::write(dir.path().join("broken.rb"), "Given('broken') do\n").unwrap();
    fs::write(dir.path().join("native.so"), "not Ruby source").unwrap();
    let outside = external.path().join("provider.rb");
    let requests = [
        format!("require {}", ruby_single_quoted(&outside.to_string_lossy())),
        "require_relative 'native.so'".to_owned(),
        "require_relative 'broken'".to_owned(),
    ];
    for request in requests {
        fs::write(
            dir.path().join("entry.rb"),
            format!("{request}\nGiven('first') {{ work() }}\nThen('second') {{ work() }}"),
        )
        .unwrap();
        let output = run_project(dir.path(), "entry.rb", &["--fail-on-incomplete"]);
        assert_eq!(output.status.code(), Some(2), "{request}");
        let rows = records(output.stdout);
        assert_eq!(
            rows.last().unwrap()["summary"]["definitionsAnalyzed"],
            2,
            "{request}"
        );
        assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
        assert!(
            rows.iter().any(|r| r["rule"] == "duplicate-handler"),
            "{request}"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside, dir.path().join("linked.rb")).unwrap();
        fs::write(
            dir.path().join("entry.rb"),
            "require_relative 'linked'\nGiven('local') { work() }",
        )
        .unwrap();
        let rows = records(run_project(dir.path(), "entry.rb", &["--fail-on-incomplete"]).stdout);
        assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 1);
        assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
    }
}

/// Checks uncertain dependencies suppress unsafe unused findings while retaining duplicate and ambiguous matcher findings.
#[test]
fn ruby_dependency_usage_requires_a_complete_source_graph() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("support")).unwrap();
    fs::write(
        dir.path().join("suite.feature"),
        "Feature: usage\n Scenario: entry\n  Given caller\n",
    )
    .unwrap();
    for (load, provider, exclude, unused, incomplete) in [
        ("", b"".as_slice(), false, 2, false),
        (
            "require_relative 'support/provider'",
            b"def delegate; step('target'); end".as_slice(),
            false,
            1,
            false,
        ),
        ("require_relative 'missing'", b"".as_slice(), false, 0, true),
        ("require path", b"".as_slice(), false, 0, true),
        (
            "require_relative 'support/provider'",
            b"def delegate; step(target_name); end".as_slice(),
            false,
            0,
            true,
        ),
        (
            "require_relative 'support/provider'",
            b"\xff".as_slice(),
            false,
            0,
            true,
        ),
        (
            "require_relative 'support/provider'",
            b"def delegate; step('target'); end".as_slice(),
            true,
            0,
            true,
        ),
        (
            "require_relative 'support/provider'",
            b"\0".as_slice(),
            false,
            2,
            false,
        ),
        (
            "require_relative 'support/provider'",
            b"def broken(".as_slice(),
            false,
            0,
            true,
        ),
    ] {
        fs::write(dir.path().join("support/provider.rb"), provider).unwrap();
        fs::write(
            dir.path().join(".cuke-dedup.json"),
            serde_json::json!({"exclude": if exclude { vec!["support/**"] } else { vec![] }})
                .to_string(),
        )
        .unwrap();
        fs::write(dir.path().join("entry.rb"), format!("{load}\nGiven('caller') {{ first() }}; Then('caller') {{ second() }}; Then('target') {{ target_work() }}; Then('unrelated') {{ other_work() }}")).unwrap();
        let output = run_project(dir.path(), "entry.rb", &["--fail-on-incomplete"]);
        let rows = records(output.stdout);
        assert_eq!(
            rows.iter()
                .filter(|r| r["rule"] == "unused-definition")
                .count(),
            unused,
            "{load}, excluded={exclude}, provider={provider:?}"
        );
        assert!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"));
        assert!(rows.iter().any(|r| r["rule"] == "ambiguous-step"));
        assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], incomplete);
        assert_eq!(output.status.code(), Some(if incomplete { 2 } else { 1 }));
    }
}

/// Checks supported regex classes, escapes, quantifiers, and dotall produce correct usage outcomes and unsupported semantics remain uncertain.
#[test]
fn ruby_regex_classes_and_dotall_preserve_final_matching_outcomes() {
    for (pattern, flags, value, matches) in [
        (r"\Avalue %r{(.*)}\z", "", "%r{text}", Some(true)),
        (r"\Avalue %r{(.*)}\z", "", "%rtext", Some(false)),
        (r"\Avalue a{2}\z", "", "aa", Some(true)),
        (r"\Avalue a{2}\z", "", "a{2}", Some(false)),
        (r"\Avalue a{2,3}\z", "", "aaa", Some(true)),
        (r"\Avalue a{2,}\z", "", "aaaa", Some(true)),
        (r"\Avalue a{,3}\z", "", "aa", Some(true)),
        (r"\Avalue [{2}]\z", "", "{", Some(true)),
        (r"\Avalue [\]a{,3}]\z", "", "0", Some(false)),
        (r"\Avalue [\]a{,3}]\z", "", "]", Some(true)),
        (r"\Avalue [^]a]\z", "", "x", Some(true)),
        (r"\Avalue [^]a]\z", "", "]", Some(false)),
        (r"\Avalue a\{2\}\z", "", "a{2}", Some(true)),
        (r"\Avalue a{z}\z", "", "a{z}", Some(true)),
        (r#"\Avalue \"([^\"]*)\"\z"#, "", "\"quoted\"", Some(true)),
        (r#"\Avalue \"([^\"]*)\"\z"#, "", "unquoted", Some(false)),
        (r"\Avalue \'text\'\z", "", "'text'", Some(true)),
        (r"\Avalue \#\!\z", "", "#!", Some(true)),
        (r"\Avalue [a\-z]+\z", "", "a-z", Some(true)),
        (r"\Avalue [a\-z]+\z", "", "m", Some(false)),
        (r"\Avalue a\-z\z", "", "a-z", Some(true)),
        (r"\Avalue a\.b\z", "", "axb", Some(false)),
        (r"\Avalue a\.b\z", "", "a.b", Some(true)),
        (r"\Avalue \q\z", "", "q", None),
        (r"\Avalue \w+\z", "", "alpha_19", Some(true)),
        (r"\Avalue \w+\z", "", "日本", Some(false)),
        (r"\Avalue [\w]+\z", "", "alpha_19", Some(true)),
        (r"\Avalue \W+\z", "", "日本", Some(true)),
        (r"\Avalue [\W]+\z", "", "alpha", Some(false)),
        (r"\Avalue a\sb\z", "", "a b", Some(true)),
        (r"\Avalue a\sb\z", "", "a\u{a0}b", Some(false)),
        (r"\Avalue a\Sb\z", "", "a\u{a0}b", Some(true)),
        (r"\Avalue \D+\z", "", "１２", Some(true)),
        (r"\Avalue \d+\z", "", "１２", Some(false)),
        (r"\Avalue (?:red|blue)\z", "", "blue", Some(true)),
        (r"\Avalue (?:red|blue)\z", "", "green", Some(false)),
        (r"\Avalue a.b\z", "m", "a\nb", Some(true)),
        (r"\Avalue a.b\z", "", "a\nb", Some(false)),
        (r"^value a$", "m", "a\nb", Some(true)),
        (r"\Avalue a.b\z", "i", "axb", None),
        (r"\Avalue (?=a)a\z", "", "a", None),
    ] {
        for (open, close) in [("/", "/"), ("%r{", "}")] {
            let dir = tempfile::tempdir().unwrap();
            let literal = serde_json::to_string(&format!("value {value}")).unwrap();
            fs::write(dir.path().join("steps.rb"), format!(
                "Given({open}{pattern}{close}{flags}) {{ first() }}\nThen({open}{pattern}{close}{flags}) {{ second() }}\nThen({literal}) {{ control() }}"
            )).unwrap();
            let cell = value.replace('\\', "\\\\").replace('\n', "\\n");
            fs::write(dir.path().join("suite.feature"), format!(
                "Feature: matching\n Scenario Outline: value\n  Given value <text>\n Examples:\n  | text |\n  | {cell} |\n"
            )).unwrap();
            let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
            let rows = records(output.stdout);
            let has = |rule| rows.iter().any(|r| r["rule"] == rule);
            assert!(has("duplicate-matcher"), "{pattern}/{flags}: {value}");
            assert_eq!(
                has("ambiguous-step"),
                matches == Some(true),
                "{pattern}/{flags}: {value}"
            );
            assert_eq!(
                has("unused-definition"),
                matches == Some(false),
                "{pattern}/{flags}: {value}"
            );
            assert_eq!(
                rows.last().unwrap()["corpus"]["incomplete"],
                matches.is_none(),
                "{pattern}/{flags}: {value}"
            );
            assert_eq!(
                output.status.code(),
                Some(if matches.is_none() { 2 } else { 1 })
            );
        }
    }
}

/// Stderr text of the matcher-overlap incompleteness diagnostic.
const RUBY_OVERLAP_INCOMPLETE: &str = "static matcher-overlap analysis is incomplete";

/// The summary's `matcherOverlap` census as `(evaluated, skipped)`.
fn ruby_overlap_census(rows: &[Value]) -> (u64, u64) {
    let census = &rows.last().unwrap()["analysis"]["candidateSources"]["matcherOverlap"];
    let count = |field: &str| census[field].as_u64().unwrap();
    (count("evaluated"), count("skipped"))
}

/// Expands a `;`-separated spec of space-separated locations into sorted `ruby_rule_locations`
/// rows; a bare number is a `steps.rb` line.
fn ruby_locations(spec: &str) -> Vec<String> {
    let location = |token: &str| match token.contains(':') {
        true => token.to_owned(),
        false => format!("steps.rb:{token}"),
    };
    let row = |row: &str| row.split(' ').map(location).collect::<Vec<_>>().join(" ");
    let mut rows: Vec<String> = spec
        .split(';')
        .filter(|row| !row.is_empty())
        .map(row)
        .collect();
    rows.sort();
    rows
}

/// One Ruby `ParameterType` declaration line for `name` with the regexp literal body `regexp`.
fn ruby_parameter_type(name: &str, regexp: &str) -> String {
    format!("ParameterType(name: '{name}', regexp: /{regexp}/, transformer: ->(s) {{ s }})\n")
}

/// Declares each `(name, regexp)` type, then registers `value {name}` for each in order.
fn ruby_value_types(types: &[(&str, &str)]) -> String {
    let declarations = types
        .iter()
        .map(|(name, regexp)| ruby_parameter_type(name, regexp));
    let steps = types
        .iter()
        .map(|(name, _)| format!("Given('value {{{name}}}') {{ {name}_action() }}\n"));
    declarations.chain(steps).collect()
}

/// Matcher overlap shares the global candidate limit with handler comparisons, spends it once per
/// unordered pair (a reverse witness is not a second comparison), charges one index scan per
/// matcher window before any pair is proposed, and caps stored proposals per match, so a witness
/// that crosses the cap in a later window keeps only what fits; every truncation is one stderr
/// diagnostic.
#[test]
fn ruby_matcher_overlap_budget_counts_unique_pairs_and_charges_index_scans() {
    let shared = |names: &[&'static str]| {
        ruby_value_types(
            &names
                .iter()
                .map(|name| (*name, "red|green"))
                .collect::<Vec<_>>(),
        )
    };
    let (three, two) = (
        shared(&["first", "second", "third"]),
        shared(&["first", "second"]),
    );
    // Lines 7-8 form one identical-handler comparison, evaluated before overlap, whose literal
    // witnesses accept only their own definition.
    let handlers = format!(
        "{three}Given('alpha step') {{ shared_work(1) }}\nGiven('beta step') {{ shared_work(1) }}\n"
    );
    // `<name>-only` witnesses match only their own definition, so nothing overlaps and only the
    // scan charge can truncate: five windows of one cost 5 scans per witness against a witness
    // scan budget of 4 x limit, while one window costs 1.
    let names = ["first", "second", "third", "fourth", "fifth"];
    let own = names.map(|name| format!("{name}-only"));
    let five = ruby_value_types(
        &names
            .into_iter()
            .zip(own.iter().map(String::as_str))
            .collect::<Vec<_>>(),
    );
    // Window 1 (9 definitions) stores 7 `beta` proposals; in window 2 the earlier witness `alpha`
    // has two, against a cap of 8 (4 x limit 2). Checked per match, `alpha` keeps one and the
    // replay reaches `beta`; checked once per witness, `alpha` kept both. One window is the control.
    let crossing = "Given('alpha {word}') { zero() }\nGiven('beta {word}') { one() }\nGiven(/^beta s/) { b1() }\nGiven(/^beta sa/) { b2() }\nGiven(/^beta sam/) { b3() }\nGiven(/^beta samp/) { b4() }\nGiven(/^beta sampl/) { b5() }\nGiven(/^beta sample/) { b6() }\nGiven(/^beta/) { b7() }\nGiven(/^alpha s/) { a1() }\nGiven(/^alpha/) { a2() }\n";
    // context, source, window, candidate limit, handler comparisons, (evaluated, skipped),
    // overlap findings
    type Row<'a> = (
        &'a str,
        &'a str,
        Option<usize>,
        usize,
        u64,
        (u64, u64),
        &'a str,
    );
    let rows: [Row<'_>; 10] = [
        ("limit 1 of 3 pairs", &three, None, 1, 0, (1, 1), "4 5"),
        (
            "limit 3 of 3 pairs",
            &three,
            None,
            3,
            0,
            (3, 0),
            "4 5;4 6;5 6",
        ),
        (
            "handler pair spends 1 of limit 3",
            &handlers,
            None,
            3,
            1,
            (2, 1),
            "4 5;4 6",
        ),
        (
            "handler pair within limit 4",
            &handlers,
            None,
            4,
            1,
            (3, 0),
            "4 5;4 6;5 6",
        ),
        (
            "reverse witness reuses the pair",
            &two,
            None,
            1,
            0,
            (1, 0),
            "3 4",
        ),
        ("five windows at limit 1", &five, Some(1), 1, 0, (0, 1), ""),
        ("five windows at limit 2", &five, Some(1), 2, 0, (0, 1), ""),
        ("one window at limit 2", &five, None, 2, 0, (0, 0), ""),
        (
            "cap cut inside a later window",
            crossing,
            Some(9),
            2,
            0,
            (2, 1),
            "1 10;2 3",
        ),
        (
            "cap cut in one window",
            crossing,
            None,
            2,
            0,
            (2, 1),
            "1 10;1 11",
        ),
    ];
    for (context, source, window, limit, handlers, census, overlaps) in rows {
        let limit = limit.to_string();
        let arguments = ["--max-candidate-comparisons", &limit];
        let (_, rows, stderr) = ruby_records_run(&[("steps.rb", source)], window, &arguments);
        assert_eq!(ruby_overlap_census(&rows), census, "{context}");
        let analysis = &rows.last().unwrap()["analysis"];
        assert_eq!(
            analysis["candidateSources"]["identicalHandler"]["evaluated"], handlers,
            "{context}"
        );
        assert_eq!(
            analysis["candidateComparisonsEvaluated"],
            census.0 + handlers,
            "{context}"
        );
        assert_eq!(analysis["truncated"], census.1 > 0, "{context}");
        let found = ruby_rule_locations(&rows, "overlapping-matcher");
        assert_eq!(found, ruby_locations(overlaps), "{context}");
        // Two lines report the absent feature corpus; the rest is the overlap diagnostic.
        let truncated = usize::from(census.1 > 0);
        assert_eq!(stderr.lines().count(), 2 + truncated, "{context}: {stderr}");
        assert_eq!(
            stderr.matches(RUBY_OVERLAP_INCOMPLETE).count(),
            truncated,
            "{context}"
        );
    }
}

/// Overlap findings stop at the 10,000 retained-finding cap and mark the run incomplete; a corpus
/// whose 9,870 pairs fit under the cap reports every pair and stays complete.
#[test]
fn ruby_matcher_overlap_caps_finding_storms_at_the_retained_limit() {
    // 150 mutually overlapping definitions form 11,175 pairs, more than the cap, inside a
    // candidate limit of 30,000; 141 form 9,870.
    for (count, findings, census) in [(150, 10_000, (10_001, 1)), (141, 9_870, (9_870, 0))] {
        let names: Vec<_> = (0..count).map(|index| format!("type_{index}")).collect();
        let types: Vec<_> = names
            .iter()
            .map(|name| (name.as_str(), "red|green"))
            .collect();
        let arguments = ["--max-candidate-comparisons", "30000"];
        let source = ruby_value_types(&types);
        let (_, rows, stderr) = ruby_records_run(&[("steps.rb", &source)], None, &arguments);
        let overlaps = ruby_rule_locations(&rows, "overlapping-matcher");
        assert_eq!(overlaps.len(), findings, "{count}");
        assert_eq!(rows.len(), findings + 1, "{count}: only overlap findings");
        let first = format!("steps.rb:{} steps.rb:{}", count + 1, count + 2);
        assert!(overlaps.contains(&first), "{count}");
        assert_eq!(ruby_overlap_census(&rows), census, "{count}");
        let truncated = usize::from(census.1 > 0);
        assert_eq!(stderr.matches(RUBY_OVERLAP_INCOMPLETE).count(), truncated);
    }
}

/// A window whose combined matcher program exceeds the 1 MiB regex limit is split into several
/// sets, and each feature step still marks exactly the definition it matches as used; the split is
/// observable as the overlap scan charge of one witness per set.
#[test]
fn ruby_split_matcher_index_keeps_each_step_on_its_own_definition() {
    // `.{10}` compiles to a Unicode-wide program: 200 of them exceed the combined limit, so the
    // default window splits into four sets and definitions 123 and 199 sit in later sets than
    // definition 0. `[a-j]{10}` accepts the same feature steps and fits one set. The two declared
    // `-only` witnesses (lines 203-204) match only their own definition, so nothing overlaps and
    // only the scan charge can truncate: at limit 1 the witness scan budget is 4, which affords
    // both witnesses against one set but one witness against four.
    let used = [0, 123, 199];
    let feature: String = used
        .iter()
        .map(|index| format!("  Given distinct matcher value {index:04} abcdefghij\n"))
        .collect();
    let witnesses = ruby_value_types(&[("first", "first-only"), ("second", "second-only")]);
    let arguments = ["--max-candidate-comparisons", "1"];
    // matcher suffix, (evaluated, skipped) overlap census
    for (suffix, census) in [(".{10}", (0, 1)), ("[a-j]{10}", (0, 0))] {
        let steps = ruby_steps(200, |index| {
            format!("Given(/^distinct matcher value {index:04} {suffix}$/) {{ action_{index}() }}")
        });
        let steps = format!("{steps}{witnesses}");
        let (rows, stderr) =
            ruby_usage_run(&steps, &format!(" Scenario: S\n{feature}"), &arguments);
        let truncated = usize::from(census.1 > 0);
        assert_eq!(stderr.lines().count(), truncated, "{suffix}: {stderr}");
        assert_eq!(
            stderr.matches(RUBY_OVERLAP_INCOMPLETE).count(),
            truncated,
            "{suffix}"
        );
        assert_eq!(ruby_overlap_census(&rows), census, "{suffix}");
        let analysis = &rows.last().unwrap()["analysis"];
        assert_eq!(analysis["truncated"], census.1 > 0, "{suffix}");
        let unused: Vec<String> = (1..=200)
            .filter(|line| !used.contains(&(line - 1)))
            .chain([203, 204])
            .map(|line| line.to_string())
            .collect();
        let unused = ruby_locations(&unused.join(";"));
        assert_eq!(
            ruby_rule_locations(&rows, "unused-definition"),
            unused,
            "{suffix}"
        );
        for rule in ["ambiguous-step", "overlapping-matcher"] {
            assert!(
                ruby_rule_locations(&rows, rule).is_empty(),
                "{suffix}: {rule}"
            );
        }
    }
}

/// Proven ambiguity withholds an overlap only for definitions that share one ambiguity group,
/// including when their memberships are ordered and interleaved; without feature steps every
/// overlapping pair is reported.
#[test]
fn ruby_proven_ambiguity_membership_withholds_only_pairs_sharing_a_group() {
    // Feature steps prove groups {0,2}, {1,3}, {2,4} (lines 6-10). Witnesses propose (0,1), (0,2),
    // (1,2), (1,3), (1,4) and (2,4): (2,4) needs the intersection to step past definition 2's
    // first group, and (1,2) starts with the right side's smaller group.
    let source = ruby_value_types(&[
        ("p0", "w01|g02|w20"),
        ("p1", "w14|w01|g13"),
        ("p2", "w20|g02|g24|w42|w14"),
        ("p3", "g13"),
        ("p4", "w42|w14|g24"),
    ]);
    let groups = "usage.feature:3 6 8;usage.feature:4 7 9;usage.feature:5 8 10";
    let every = "6 7;6 8;7 8;7 9;7 10;8 10";
    for (steps, ambiguous, overlaps) in [
        (
            "value g02\n  Given value g13\n  Given value g24",
            groups,
            "6 7;7 8;7 10",
        ),
        ("value none", "", every),
    ] {
        let feature = format!(" Scenario: S\n  Given {steps}\n");
        let (rows, stderr) = ruby_usage_run(&source, &feature, &[]);
        assert_eq!(stderr, "", "{steps}");
        let found = ruby_rule_locations(&rows, "ambiguous-step");
        assert_eq!(found, ruby_locations(ambiguous), "{steps}");
        let found = ruby_rule_locations(&rows, "overlapping-matcher");
        assert_eq!(found, ruby_locations(overlaps), "{steps}");
    }
}

/// Repeated outline step text gets the full match set at each location, and a path suppression
/// marks both resulting ambiguities suppressed while both definitions stay used.
#[test]
fn ruby_repeated_step_text_and_suppressed_ambiguity_keep_usage() {
    let steps = "Given('same step') { first_action() }\nGiven(/^same step$/) { second_action() }\n";
    let feature = "Feature: F\n Scenario Outline: S\n  Given same step\n  And same step\n  Examples:\n   | value |\n   | one |\n";
    let suppression = r#"{"suppressions":[{"rule":"ambiguous-step","path":"steps.rb","reason":"known overlap"}]}"#;
    for (config, reason) in [(suppression, Some("known overlap")), ("{}", None)] {
        let files = [
            ("steps.rb", steps),
            ("usage.feature", feature),
            (".cuke-dedup.json", config),
        ];
        let (_, rows, stderr) = ruby_records_run(&files, None, &["--features", "usage.feature"]);
        assert_eq!(stderr, "", "{config}");
        let ambiguous = ruby_locations("usage.feature:3 1 2;usage.feature:4 1 2");
        assert_eq!(
            ruby_rule_locations(&rows, "ambiguous-step"),
            ambiguous,
            "{config}"
        );
        for rule in ["unused-definition", "overlapping-matcher"] {
            assert!(
                ruby_rule_locations(&rows, rule).is_empty(),
                "{config}: {rule}"
            );
        }
        for row in rows.iter().filter(|row| row["rule"] == "ambiguous-step") {
            assert_eq!(row["suppression"]["reason"].as_str(), reason, "{config}");
            assert_eq!(row["active"], reason.is_none(), "{config}");
        }
    }
}

/// `overlapping-matcher` and `unused-definition` set to `off` report nothing and leave the overlap
/// census at zero; an enabled `unused-definition` still skips a definition a step uses.
#[test]
fn ruby_disabled_overlap_and_unused_rules_report_nothing() {
    let steps = "Given('unused') { unused_work() }\nGiven('pick {word}') { pick_one() }\nGiven(/^pick .*$/) { pick_other() }\n";
    let both = [
        "--rule",
        "overlapping-matcher=off",
        "--rule",
        "unused-definition=off",
    ];
    // arguments, feature step, overlap findings, unused findings, overlap census
    type Row<'a> = (&'a [&'a str], &'a str, &'a str, &'a str, (u64, u64));
    let rows: [Row<'_>; 3] = [
        (&both, "nothing here", "", "", (0, 0)),
        (&[], "nothing here", "2 3", "1;2;3", (1, 0)),
        (&both[..2], "unused", "", "2;3", (0, 0)),
    ];
    for (arguments, step, overlaps, unused, census) in rows {
        let feature = format!(" Scenario: S\n  Given {step}\n");
        let (rows, stderr) = ruby_usage_run(steps, &feature, arguments);
        assert_eq!(stderr, "", "{arguments:?}");
        let found = ruby_rule_locations(&rows, "overlapping-matcher");
        assert_eq!(found, ruby_locations(overlaps), "{arguments:?}");
        let found = ruby_rule_locations(&rows, "unused-definition");
        assert_eq!(found, ruby_locations(unused), "{arguments:?}");
        assert_eq!(ruby_overlap_census(&rows), census, "{arguments:?}");
        let findings = rows.iter().filter(|row| row["type"] == "finding").count();
        assert_eq!(findings, rows.len() - 1, "{arguments:?}");
        assert_eq!(
            rows.last().unwrap()["summary"]["findings"],
            findings,
            "{arguments:?}"
        );
    }
}

/// Witnesses come from built-in parameter samples, declared enumerable patterns (Ruby regexp
/// literals and configured `(?ms:` scopes) and resolved Cucumber literal syntax; regex matchers and
/// non-enumerable declared patterns yield none, so the permissive regex reports no overlap for them.
#[test]
fn ruby_overlap_witnesses_cover_builtins_declared_literals_and_unknowns() {
    // `declared regexp;configured pattern;expression;permissive regex;witness`, with `-` for no
    // declaration or configuration and an empty witness for no overlap. The regex-only pair on
    // every row must never overlap: regexes have no witness, and the unanchored `/regex one/` text
    // would match `/^regex .*$/` if a regex were reversed into one.
    let rows = [
        "-;-;I have {int} item(s) in red/blue;^I have .*$;I have 1 items in red",
        r#"-;-;n {float} w {word} s {string};^n .*$;n 1.5 w sample s "sample""#,
        r"-;-;x a\\(b) c/d;^x a.*$;x a(b) c",
        "-;-;open(unclosed;^open.*$;open(unclosed",
        "red|green;-;pick {colour};^pick .*$;pick red",
        "[/red/, /green/];-;pick {colour};^pick .*$;pick red",
        "[/red/];-;pick {colour};^pick .*$;pick red",
        "[/r.d/, /green/];-;pick {colour};^pick .*$;",
        "[/red/m, /green/m];-;pick {colour};^pick .*$;pick red",
        "[/red/, /green/m];-;pick {colour};^pick .*$;pick red",
        "[/red/m, /green/];-;pick {colour};^pick .*$;pick red",
        "[/red/, /green/m, /blue/];-;pick {colour};^pick .*$;pick red",
        "[/r.d/m, /green/];-;pick {colour};^pick .*$;",
        "/red|green/m;-;pick {colour};^pick .*$;pick red",
        "/(?m:red|green)/;-;pick {colour};^pick .*$;pick red",
        "[/red/, /green/];-;pick {colour};^pick blue$;",
        "[/red/m, /green/m];-;pick {colour};^pick blue$;",
        "(red|green);-;pick {colour};^pick .*$;pick red",
        "(?:red|green);-;pick {colour};^pick .*$;pick red",
        "((red|green));-;pick {colour};^pick .*$;pick red",
        "(red)|(green);-;pick {colour};^pick .*$;",
        ";-;pick {colour};^pick .*$;",
        "red.*;-;pick {colour};^pick .*$;",
        "-;(?ms:red|green);pick {colour};^pick .*$;pick red",
        "-;(?m:red|green);pick {colour};^pick .*$;pick red",
    ];
    for row in rows {
        let [declared, configured, expression, regex, witness] =
            <[&str; 5]>::try_from(row.split(';').collect::<Vec<_>>()).unwrap();
        let declared = match declared {
            "-" => String::new(),
            pattern if pattern.starts_with('[') || pattern.starts_with('/') => format!(
                "ParameterType(name: 'colour', regexp: {pattern}, transformer: ->(s) {{ s }})\n"
            ),
            pattern => ruby_parameter_type("colour", pattern),
        };
        let config = format!(r#"{{"parameterTypes":{{"colour":"{configured}"}}}}"#);
        let config = if configured == "-" { "{}" } else { &config };
        let source = format!("{declared}Given('{expression}') {{ expression_action() }}\nGiven(/{regex}/) {{ regex_action() }}\nGiven(/regex one/) {{ one_action() }}\nGiven(/^regex .*$/) {{ any_action() }}\n");
        let files = [("steps.rb", source.as_str()), (".cuke-dedup.json", config)];
        let (_, rows, stderr) =
            ruby_records_run(&files, None, &["--rule", "unused-definition=off"]);
        assert_eq!(
            rows.last().unwrap()["corpus"]["incomplete"],
            false,
            "{source}: {stderr}"
        );
        let messages: Vec<_> = rows
            .iter()
            .filter(|row| row["rule"] == "overlapping-matcher")
            .map(|row| row["message"].as_str().unwrap())
            .collect();
        let shown = expression.replace(r"\\", r"\");
        let accepts = format!("Matchers `{shown}` and `{regex}` both accept the step `{witness}`");
        let expected: &[&str] = if witness.is_empty() { &[] } else { &[&accepts] };
        assert_eq!(messages, expected, "{source}");
    }
}

/// The custom-parameter fallback keeps optional text, `/` alternatives, signed integers, escaped
/// unclosed parentheses and repeated spaces exact with a declared type, so a step outside that
/// text is unused; an undeclared type makes the fallback inexact, so the definition is never
/// unused.
#[test]
fn ruby_fallback_expressions_keep_optional_alternative_and_declared_text_exact() {
    let colour = ruby_parameter_type("colour", "red|green");
    let custom = ruby_parameter_type("custom", "known");
    let eat = "I eat/eats {int} cucumber(s) with {colour}";
    // declarations, expression, feature step, unused
    let rows: [(&str, &str, &str, bool); 10] = [
        (&colour, eat, "I eat 2 cucumbers with red", false),
        (&colour, eat, "I eats -2 cucumber with green", false),
        (&colour, eat, "I eat 2 cucumbers with blue", true),
        (
            &colour,
            "open(unclosed {colour}",
            "open(unclosed red",
            false,
        ),
        (&colour, "open(unclosed {colour}", "openunclosed red", true),
        (&colour, "two  spaces {colour}", "two  spaces red", false),
        (&colour, "two  spaces {colour}", "two spaces red", true),
        ("", "a {custom}", "b anything", false),
        (&custom, "a {custom}", "b anything", true),
        (&custom, "a {custom}", "a known", false),
    ];
    for (types, expression, step, unused) in rows {
        let steps = format!("{types}Given('{expression}') {{ work() }}\n");
        let feature = format!(" Scenario: S\n  Given {step}\n");
        let (rows, stderr) = ruby_usage_run(&steps, &feature, &[]);
        assert_eq!(stderr, "", "{expression}: {step}");
        let line = types.lines().count() + 1;
        let expected = if unused {
            line.to_string()
        } else {
            String::new()
        };
        let found = ruby_rule_locations(&rows, "unused-definition");
        assert_eq!(found, ruby_locations(&expected), "{expression}: {step}");
    }
}

/// Oversized Ruby regex programs and patterns report resource limits, while unsupported syntax
/// retains its distinct warning and independent local findings survive the incomplete matchers.
#[test]
fn ruby_matcher_compilation_reports_limits_but_not_unsupported_syntax() {
    let oversized = "x".repeat(1024 * 1024 + 1);
    let source = format!("# limits\nGiven(/{oversized}/) {{ long_regex() }}\nGiven(/x{{1048566}}/) {{ compiled_big() }}\nGiven(/^a++$/) {{ possessive() }}\nGiven('{oversized}') {{ long_expression() }}\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
    let arguments = ["--rule", "unused-definition=off"];
    let (_, rows, stderr) = ruby_records_run(&[("steps.rb", &source)], None, &arguments);
    assert_eq!(
        ruby_rule_locations(&rows, "duplicate-matcher"),
        ruby_locations("6 7")
    );
    // Analysis-phase limits name absolute paths; the extraction-phase compiled-program limit
    // names the source-relative location. Both retain their distinct causes.
    let limits: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("resource limit"))
        .collect();
    assert_eq!(limits.len(), 3, "{stderr}");
    for (limit, line) in [limits[1], limits[2]].into_iter().zip([2, 5]) {
        let suffix = format!("{}steps.rb:{line}:1 exceeds the 1048576-byte regex resource limit; simplify the matcher or remove its source from definition discovery", std::path::MAIN_SEPARATOR);
        assert!(
            limit.starts_with("cuke-dedup: warning: step matcher at "),
            "{limit}"
        );
        assert!(limit.ends_with(&suffix), "{limit}");
    }
    assert_eq!(
        limits[0],
        "cuke-dedup: warning: steps.rb:3:1: Ruby regular expression exceeds the regex resource limit"
    );
    let subset = "Ruby regular expression is outside the supported static matching subset";
    assert!(
        stderr
            .lines()
            .any(|line| line == format!("cuke-dedup: warning: steps.rb:4:1: {subset}")),
        "{stderr}"
    );
}

/// Ruby accepts literal NUL inside comments, strings and regexps, but a top-level NUL ends the
/// source it executes; recovered syntax after that boundary must not become a registration.
#[test]
fn ruby_nul_lexical_context_preserves_only_executed_registrations() {
    let rows = [
        ("comment", "# note \0\n", true, false, "1 3"),
        ("string", "value = 'inside\0string'\n", true, false, "1 3"),
        ("regexp", "value = /inside\0regexp/\n", true, false, "1 3"),
        (
            "single-quoted symbol",
            "value = :'inside\0symbol'\n",
            true,
            false,
            "1 3",
        ),
        (
            "double-quoted symbol",
            "value = :\"inside\0symbol\"\n",
            true,
            false,
            "1 3",
        ),
        (
            "percent symbol",
            "value = %s[inside\0symbol]\n",
            true,
            false,
            "1 3",
        ),
        (
            "nested symbol in interpolation",
            "value = \"#{:\"inside\0symbol\"}\"\n",
            true,
            false,
            "1 3",
        ),
        (
            "word array",
            "value = %w[inside\0word]\n",
            true,
            false,
            "1 3",
        ),
        (
            "interpolated word array literal",
            "value = %W[inside\0word]\n",
            true,
            false,
            "1 3",
        ),
        (
            "symbol array",
            "value = %i[inside\0symbol]\n",
            true,
            false,
            "1 3",
        ),
        (
            "interpolated symbol array literal",
            "value = %I[inside\0symbol]\n",
            true,
            false,
            "1 3",
        ),
        (
            "heredoc",
            "value = <<DOC\ninside\0body\nDOC\n",
            true,
            false,
            "1 5",
        ),
        (
            "nested-string-in-interpolation",
            "value = \"#{'inside\0string'}\"\n",
            true,
            false,
            "1 3",
        ),
        ("top-level", "\0\n", false, false, ""),
        (
            "unquoted symbol",
            "value = :inside\0symbol\n",
            false,
            false,
            "",
        ),
        (
            "symbol interpolation",
            "value = :\"#{1\0+2}\"\n",
            false,
            true,
            "",
        ),
        ("hash-in-string", "value = '# text'\n\0\n", false, false, ""),
        (
            "string interpolation",
            "value = \"#{1\0+2}\"\n",
            false,
            true,
            "",
        ),
        (
            "regexp interpolation",
            "value = /a#{1\0+2}/\n",
            false,
            true,
            "",
        ),
        (
            "word array interpolation",
            "value = %W[a#{1\0+2}]\n",
            false,
            true,
            "",
        ),
        (
            "symbol array interpolation",
            "value = %I[a#{1\0+2}]\n",
            false,
            true,
            "",
        ),
        (
            "heredoc interpolation",
            "value = <<DOC\n#{1\0+2}\nDOC\n",
            false,
            true,
            "",
        ),
    ];
    for (label, middle, second_seen, incomplete, duplicate_lines) in rows {
        let source =
            format!("Given('local') {{ first() }}\n{middle}Then('local') {{ second() }}\n");
        let (records, stderr) = ruby_usage_run(
            &source,
            "  Scenario: local\n    Given local\n",
            &["--rule", "unused-definition=off"],
        );
        let summary = records.last().unwrap();
        assert_eq!(
            summary["corpus"]["definitionsExtracted"],
            if second_seen { 2 } else { 1 },
            "{label}: {stderr}"
        );
        assert_eq!(
            summary["corpus"]["incomplete"], incomplete,
            "{label}: {stderr}"
        );
        assert_eq!(
            ruby_rule_locations(&records, "duplicate-matcher"),
            ruby_locations(duplicate_lines),
            "{label}: {stderr}"
        );
    }
}

/// Loaded providers use the same lexical NUL boundary as selected Ruby files, so their valid
/// registrations remain available without trusting a recovered call after a top-level NUL.
#[test]
fn ruby_nul_loaded_provider_respects_execution_boundary() {
    let entry = "require_relative 'support/provider'\nGiven('local') { first() }\nThen('local') { second() }\n";
    let feature = "Feature: NUL provider\n  Scenario: local\n    Given local\n";
    for (label, middle, provider_seen, incomplete) in [
        ("comment", "# note \0\n", true, false),
        (
            "quoted symbol",
            "value = :\"inside\0symbol\"\n",
            true,
            false,
        ),
        (
            "symbol interpolation",
            "value = :\"#{1\0+2}\"\n",
            false,
            true,
        ),
        (
            "nested literal",
            "value = \"#{'inside\0string'}\"\n",
            true,
            false,
        ),
        ("top-level", "\0\n", false, false),
        ("interpolation", "value = \"#{1\0+2}\"\n", false, true),
    ] {
        let provider =
            format!("Given('provider') {{ source() }}\n{middle}Then('provider') {{ target() }}\n");
        let (_, records, stderr) = ruby_records_run(
            &[
                ("entry.rb", entry),
                ("support/provider.rb", &provider),
                ("usage.feature", feature),
            ],
            None,
            &[
                "--features",
                "usage.feature",
                "--rule",
                "unused-definition=off",
            ],
        );
        let summary = records.last().unwrap();
        assert_eq!(
            summary["corpus"]["definitionsExtracted"],
            if provider_seen { 4 } else { 3 },
            "{label}: {stderr}"
        );
        assert_eq!(
            summary["corpus"]["incomplete"], incomplete,
            "{label}: {stderr}"
        );
        let duplicates = records
            .iter()
            .filter(|row| row["rule"] == "duplicate-matcher")
            .count();
        assert_eq!(
            duplicates,
            if provider_seen { 2 } else { 1 },
            "{label}: {stderr}"
        );
    }
}

/// A receiverless dialect keyword only threatens registration when its operands can satisfy the
/// Ruby registrar; real top-level and possible nested registrations retain their outcomes.
#[test]
fn ruby_keyword_calls_without_registration_operands_do_not_warn() {
    for (label, first, extra, definitions, incomplete) in [
        ("no operands", "a()", "", 2, false),
        ("no handler", "a('nested')", "", 2, false),
        ("possible nested", "a('nested') { work() }", "", 2, true),
        ("top-level", "first()", "a('actual') { work() }\n", 3, false),
    ] {
        let source = format!("Given('local') {{ {first} }}\nThen('local') {{ second() }}\n{extra}");
        let (records, stderr) = ruby_usage_run(
            &source,
            "  Scenario: local\n    Given local\n",
            &["--rule", "unused-definition=off"],
        );
        let summary = records.last().unwrap();
        assert_eq!(
            summary["corpus"]["definitionsExtracted"], definitions,
            "{label}: {stderr}"
        );
        assert_eq!(
            summary["corpus"]["incomplete"], incomplete,
            "{label}: {stderr}"
        );
        assert_eq!(
            stderr.contains("Ruby registration is redefined or not a direct top-level call"),
            incomplete,
            "{label}: {stderr}"
        );
        assert_eq!(
            records
                .iter()
                .filter(|row| row["rule"] == "duplicate-matcher")
                .count(),
            1
        );
    }
}

/// A Ruby Method captures the definition current at its own registration; independent selected
/// files can therefore use the same top-level name without withdrawing both handlers.
fn assert_two_complete_ruby_definitions(records: &[Value], stderr: &str, label: &str) {
    let summary = records.last().unwrap();
    assert_eq!(
        summary["corpus"]["definitionsExtracted"], 2,
        "{label}: {stderr}"
    );
    assert_eq!(summary["corpus"]["incomplete"], false, "{label}: {stderr}");
}

/// Checks same-named methods in separately selected files retain their own matcher and handler identities.
#[test]
fn ruby_named_handlers_bind_to_their_own_selected_file() {
    let feature = "Feature: Methods\n  Scenario: shared\n    Given shared\n";
    for (second_body, matcher, duplicate_matcher, duplicate_handler) in [
        ("alpha()", "other", false, true),
        ("beta()", "other", false, false),
        ("beta()", "shared", true, false),
    ] {
        let first = "def handler; alpha(); end\nGiven('shared', &method(:handler))\n";
        let second =
            format!("def handler; {second_body}; end\nThen('{matcher}', &method(:handler))\n");
        let (_, records, stderr) = ruby_records_run(
            &[
                ("a.rb", first),
                ("b.rb", &second),
                ("usage.feature", feature),
            ],
            None,
            &[
                "--features",
                "usage.feature",
                "--rule",
                "unused-definition=off",
            ],
        );
        assert_two_complete_ruby_definitions(&records, &stderr, second_body);
        assert_eq!(
            records
                .iter()
                .filter(|row| row["rule"] == "duplicate-matcher")
                .count(),
            usize::from(duplicate_matcher)
        );
        assert_eq!(
            records
                .iter()
                .filter(|row| row["rule"] == "duplicate-handler")
                .count(),
            usize::from(duplicate_handler)
        );
    }
}

/// A later proven load can redefine a top-level Ruby method without changing the Method already
/// captured at an earlier registration in the entry file.
#[test]
fn ruby_named_handlers_follow_proven_cross_file_load_order() {
    let feature = "Feature: Methods\n  Scenario: order\n    Given first\n    Then second\n";
    for (second_body, duplicate_handler) in [("alpha()", true), ("beta()", false)] {
        let entry = "require_relative 'support/first'\nGiven('first', &method(:handler))\nrequire_relative 'support/second'\nThen('second', &method(:handler))\n";
        let second = format!("def handler; {second_body}; end\n");
        let directory = ruby_project(&[
            ("entry.rb", entry),
            ("support/first.rb", "def handler; alpha(); end\n"),
            ("support/second.rb", &second),
            ("usage.feature", feature),
        ]);
        let output = ruby_cli(directory.path(), "entry.rb")
            .args([
                "--features",
                "usage.feature",
                "--reporters",
                "jsonl",
                "--no-metrics",
                "--rule",
                "unused-definition=off",
            ])
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let records = records(output.stdout);
        assert_two_complete_ruby_definitions(&records, &stderr, second_body);
        assert_eq!(
            records
                .iter()
                .filter(|row| row["rule"] == "duplicate-handler")
                .count(),
            usize::from(duplicate_handler),
            "{second_body}: {stderr}"
        );
    }
    let selected = ruby_project(&[
        ("entry.rb", "require_relative 'support/first'\nGiven('first', &method(:handler))\nrequire_relative 'support/second'\nThen('second', &method(:handler))\n"),
        ("support/first.rb", "def handler; alpha(); end\n"),
        ("support/second.rb", "def handler; beta(); end\n"),
        ("usage.feature", feature),
    ]);
    let output = ruby_cli(selected.path(), "**/*.rb")
        .args([
            "--features",
            "usage.feature",
            "--reporters",
            "jsonl",
            "--no-metrics",
            "--fail-on-incomplete",
        ])
        .output()
        .unwrap();
    let rows = records(output.stdout);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
}

/// Matcher windows of one, two and wider than the corpus produce identical records and stderr on
/// every axis: step matches split across windows, a proven ambiguity split across windows that
/// withholds its overlap, overlap without feature usage, an equivalent-matcher group spanning
/// windows, and usage decided across windows.
#[test]
fn ruby_windowing_does_not_change_findings_on_any_axis() {
    let gate = "Given('the gate opens {word}') { gate_word() }\nGiven(/^the gate opens wide$/) { gate_regex() }\nGiven('the gate opens wide') { gate_text() }\n";
    // At window 1 the proven pair sits in two windows and must still withhold the overlap.
    let dial = "Given('the dial reads {int}') { dial_int() }\nGiven(/^the dial reads \\d+$/) { dial_regex() }\n";
    let pump = "Given('the pump runs {word}') { pump_word() }\nGiven(/^the pump runs .+$/) { pump_regex() }\n";
    let lamp = "Given('the lamp glows {word}') { lamp_one() }\nGiven('the lamp glows {word}') { lamp_two() }\nGiven(/^the lamp glows .+$/) { lamp_regex() }\n";
    let parts = "Given('the seal closes') { seal() }\nGiven('the rotor spins') { rotor() }\nGiven('the brake holds') { brake() }\n";
    // steps, feature step, ambiguous-step, overlapping-matcher and unused-definition findings
    let cases = [
        (gate, "the gate opens wide", "usage.feature:3 1 2 3", "", ""),
        (dial, "the dial reads 7", "usage.feature:3 1 2", "", ""),
        (pump, "something unrelated", "", "1 2", "1;2"),
        (lamp, "nothing here", "", "1 3", "1;2;3"),
        (parts, "the rotor spins", "", "", "1;3"),
    ];
    for (steps, step, ambiguous, overlaps, unused) in cases {
        let feature = format!("Feature: F\n Scenario: S\n  Given {step}\n");
        let files = [("steps.rb", steps), ("usage.feature", feature.as_str())];
        let arguments = ["--features", "usage.feature"];
        let windows = [1, 2, steps.lines().count() + 5];
        let runs = windows.map(|window| ruby_records_run(&files, Some(window), &arguments));
        assert_eq!(runs[1], runs[0], "{step}: window 2");
        assert_eq!(runs[2], runs[0], "{step}: one window");
        let rows = &runs[0].1;
        for (rule, expected) in [
            ("ambiguous-step", ambiguous),
            ("overlapping-matcher", overlaps),
            ("unused-definition", unused),
        ] {
            let found = ruby_rule_locations(rows, rule);
            assert_eq!(found, ruby_locations(expected), "{step}: {rule}");
        }
    }
}

/// Checks nested effects, block shadowing, and capture origins preserve exact handler equivalence boundaries.
#[test]
fn ruby_nested_handler_outcomes_preserve_structure_and_capture_scope() {
    for (left, right, duplicate) in [
        (
            "items.each { |item| store(item) }",
            "items.each { |item| store(item) }",
            true,
        ),
        (
            "items.each { |item| store('first') }",
            "items.each { |item| store('second') }",
            false,
        ),
        (
            "store(\"value #{input}\")",
            "store(\"value #{input}\")",
            true,
        ),
        (
            "store(\"value #{input}\")",
            "store(\"other #{input}\")",
            false,
        ),
        (
            "begin; work(); rescue Error; repair(); ensure; close(); end",
            "begin; work(); rescue Error; repair(); ensure; close(); end",
            true,
        ),
        (
            "begin; work(); rescue Error; repair(); ensure; close(); end",
            "begin; work(); rescue Error; close(); ensure; repair(); end",
            false,
        ),
        (
            "schedule(-> { store('first') })",
            "schedule(-> { store('first') })",
            true,
        ),
        (
            "schedule(-> { store('first') })",
            "schedule(-> { store('second') })",
            false,
        ),
    ] {
        let (_, rows, _) = analyze(
            &format!("Given('first') {{ {left} }}; Then('second') {{ {right} }}"),
            &[],
        );
        let rows = rows.as_array().unwrap();
        assert_eq!(
            rows.iter().any(|row| row["rule"] == "duplicate-handler"),
            duplicate,
            "{left} / {right}"
        );
        assert_eq!(
            rows.last().unwrap()["corpus"]["incomplete"],
            false,
            "{left}"
        );
    }
    for (prefix, body, duplicate) in [
        ("captured = 'value'", "store(captured)", false),
        (
            "captured = 'value'",
            "items.each { |captured| store(captured) }",
            true,
        ),
        (
            "captured = 'value'",
            "items.each { |item; captured| store(captured) }",
            true,
        ),
        (
            "captured = 'value'",
            "items.each { |item| store(captured) }",
            false,
        ),
        ("captured = 'value'", "store(\"value #{captured}\")", false),
        ("captured = 'value'", "store(binding)", false),
        (
            "captured = 'value'",
            "schedule(->(captured) { store(captured) })",
            true,
        ),
        ("", "store(__FILE__)", false),
        ("", "store(__dir__)", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        for (file, matcher) in [("a.rb", "first"), ("b.rb", "second")] {
            fs::write(
                dir.path().join(file),
                format!("{prefix}\nGiven('{matcher}') {{ {body} }}"),
            )
            .unwrap();
        }
        let rows = project_records(dir.path());
        assert_eq!(
            rows.iter().any(|row| row["rule"] == "duplicate-handler"),
            duplicate,
            "cross-file: {body}"
        );
    }
    let (_, rows, _) = analyze("captured = 'value'; Given('first') { store(captured) }; Then('second') { store(captured) }", &[]);
    assert!(rows
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["rule"] == "duplicate-handler"));
}

/// Checks captured-handler finding fingerprints remain stable across isolated project locations.
#[test]
fn ruby_capture_finding_identity_survives_project_relocation() {
    let source = "captured = 'value'; Given('first') { store(captured) }; Then('second') { store(captured) }";
    let finding = || {
        let (_, rows, _) = analyze(source, &[]);
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["rule"] == "duplicate-handler")
            .unwrap()["fingerprint"]
            .clone()
    };
    assert_eq!(finding(), finding());
}

/// Checks source-line values distinguish handlers on different lines and permit identical same-line values.
#[test]
fn ruby_source_line_values_do_not_create_handler_reuse() {
    let (_, rows, _) = analyze(
        "Given('first') { store(__LINE__) }\nThen('second') { store(__LINE__) }",
        &[],
    );
    assert!(!rows
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["rule"] == "duplicate-handler"));
    let (_, rows, _) = analyze(
        "Given('first') { store(__LINE__) }; Then('second') { store(__LINE__) }",
        &[],
    );
    assert!(rows
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["rule"] == "duplicate-handler"));
}

/// Checks local owner exposure and mutations govern registration trust independently of extraction order and conflicting handlers.
#[test]
fn ruby_registration_owner_matrix_preserves_findings_without_granting_alias_trust() {
    let dir = tempfile::tempdir().unwrap();
    let definitions = "Given('first') { write(:ready) }; Then('second') { write(:ready) }; Then('conflict') { write(:rejected) }";
    for (owner, exposure, trusted) in [
        (
            "module Helpers; def render; :local; end; alias display render; end",
            "Helpers",
            true,
        ),
        (
            "module Helpers; def render; :local; end; alias :display :render; end",
            "Helpers",
            true,
        ),
        (
            "module Helpers; alias Given render; end",
            "extend Helpers",
            false,
        ),
        (
            "module Helpers; alias display Given; end",
            "extend Helpers",
            false,
        ),
        ("module Helpers; def Given(x); :local; end; end", "", true),
        (
            "module Helpers; def Given(x); :local; end; end",
            "World(Helpers)",
            true,
        ),
        (
            "module Helpers; def render; :local; end; alias display render; end",
            "",
            true,
        ),
        (
            "module Outer; module Helpers; def Given(x); :local; end; end; end",
            "",
            true,
        ),
        (
            "module Helpers; def Given(x); :local; end; end",
            "extend Helpers",
            false,
        ),
        (
            "module Helpers; def Given(x); :local; end; end",
            "include Helpers",
            false,
        ),
        (
            "module Helpers; def Given(x); :local; end; end",
            "Helpers = Cucumber::Glue::Dsl",
            false,
        ),
        (
            "module Helpers; def Given(x); :local; end; end",
            "Alias = Helpers; extend Alias",
            false,
        ),
        (
            "module Helpers; def Given(x); :local; end; register(self); end",
            "",
            false,
        ),
        (
            "module Cucumber; module Glue; module Dsl; def Given(x); end; end; end; end",
            "",
            false,
        ),
        (
            "module Helpers; def Given(x); :local; end; end",
            "def World(x); extend x; end; World(Helpers)",
            false,
        ),
        (
            "module Helpers; def Given(x); :local; end; end",
            "unknown.send(:define_method, :Given) {}",
            false,
        ),
        (
            "module Helpers; def Given(x); end; end",
            "extend provider",
            false,
        ),
        (
            "module Helpers; def Given(x); end; end",
            "extend Object.const_get(:Helpers)",
            false,
        ),
        (
            "module Helpers; def Given(x); end; end",
            "Object.send(:include, provider)",
            false,
        ),
        ("module Helpers; eval(code); end", "", false),
        ("module Helpers; send(name); end", "", false),
        ("def Given(x); :local; end", "", false),
        ("class Object; def Given(x); :local; end; end", "", false),
        (
            "module Helpers; def Given(x); :local; end; end",
            "module Helpers; expose(self); end",
            false,
        ),
    ] {
        for (owner_file, exposure_file) in [("a.rb", "z.rb"), ("z.rb", "a.rb")] {
            fs::write(dir.path().join(owner_file), owner).unwrap();
            fs::write(dir.path().join(exposure_file), exposure).unwrap();
            fs::write(dir.path().join("steps.rb"), definitions).unwrap();
            let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
            let code = output.status.code().unwrap();
            let rows = records(output.stdout);
            let summary = rows.last().unwrap();
            assert_eq!(
                summary["summary"]["definitionsAnalyzed"],
                if trusted { 3 } else { 0 },
                "{owner} / {exposure}: {rows:?}"
            );
            assert_eq!(
                summary["corpus"]["incomplete"], !trusted,
                "{owner} / {exposure}"
            );
            assert_eq!(code, if trusted { 1 } else { 2 }, "{owner} / {exposure}");
            let findings: Vec<_> = rows
                .iter()
                .filter(|r| r["rule"] == "duplicate-handler")
                .collect();
            assert_eq!(
                findings.len(),
                usize::from(trusted),
                "{owner} / {exposure}: {findings:?}"
            );
            if trusted {
                assert!(!serde_json::to_string(&findings)
                    .unwrap()
                    .contains("conflict"));
            }
        }
    }
}

/// Checks uncertain namespace and loader effects remove authority without executing source or merging conflicting handlers.
#[test]
fn ruby_namespace_identity_and_loader_effects_fail_closed() {
    let definitions = "Given('first') { write(:ready) }; Given('second') { write(:ready) }; Given('conflict') { write(:rejected) }";
    for (source, trusted, complete) in [
        ("module Helpers; def Given(x); :local; end; end", true, true),
        ("module Outer; module Helpers; def Given(x); :local; end; end; end", true, true),
        ("module Outer; end; module Outer::Helpers; def Given(x); :local; end; end", true, true),
        ("module Outer; end; module ::Outer::Helpers; def Given(x); :local; end; end", true, true),
        ("module First; module Helpers; def Given(x); :local; end; end; end; module Second; module Helpers; end; end; observe(Second::Helpers)", true, true),
        ("module Helpers; def Given(x); :local; end; end; World(Helpers)", true, true),
        ("module Helpers; def render; :local; end; alias display render; end; observe(Helpers)", true, true),
        ("# autoload :Loader, 'loader'\nmessage = 'autoload Loader'", true, true),
        ("def Object.const_missing(name); Cucumber::Glue; end; module Ghost::Dsl; def Given(x); :local; end; end", false, false),
        ("module Ghost::Dsl; def Given(x); :local; end; end", false, false),
        ("module Ghost::Helpers; end", false, false),
        ("module A; module B; end; end; module Outer; module A; def self.const_missing(name); Cucumber::Glue; end; end; module A::B::Dsl; def Given(x); :local; end; end; end", false, false),
        ("module Ghost::Dsl; def Given(x); :local; end; end; module Ghost; end", false, false),
        ("module provider::Dsl; def Given(x); :local; end; end", false, false),
        ("module Outer; end; Outer = Cucumber::Glue; module Outer::Dsl; def Given(x); :local; end; end", false, false),
        ("Alias = Cucumber::Glue; module Alias::Dsl; def Given(x); :local; end; end", false, false),
        ("module Outer; module Helpers; def Given(x); :local; end; end; end; observe(Outer)", false, false),
        ("autoload :Loader, './providers/loader'; Loader", false, false),
        ("Object.autoload :Loader, './providers/loader'; Loader", false, false),
        ("autoload loader_name, loader_path", false, false),
        ("loader = Kernel; loader.load('./providers/loader.rb')", true, false),
        ("YAML = Kernel; YAML.load('./providers/loader.rb')", true, false),
        ("loader = Kernel; loader.autoload(:Loader, './providers/loader')", false, false),
        ("send(:autoload, :Loader, './providers/loader')", false, false),
        ("Object.public_send('autoload', :Loader, './providers/loader')", false, false),
        ("alias lazy_load autoload; lazy_load :Loader, './providers/loader'", false, false),
        ("def install; autoload :Loader, './providers/loader'; end; install", false, false),
        ("-> { autoload :Loader, './providers/loader' }.call", false, false),
        ("Given('deferred') { autoload :Loader, './providers/loader' }", true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("providers")).unwrap();
        fs::write(dir.path().join("providers/loader.rb"), "File.write('executed', 'bad'); Loader = true; def Given(*args); :local; end").unwrap();
        fs::write(dir.path().join("steps.rb"), format!("{source}\n{definitions}")).unwrap();
        let output = run_project(dir.path(), "steps.rb", &["--fail-on-incomplete"]);
        assert_eq!(output.status.code(), Some(if complete { 1 } else { 2 }), "{source}");
        let rows = records(output.stdout);
        let expected = if !trusted { 0 } else if source.contains("Given('deferred')") { 4 } else { 3 };
        assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], expected, "{source}: {rows:?}");
        assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], !complete, "{source}");
        let findings: Vec<_> = rows.iter().filter(|row| row["rule"] == "duplicate-handler").collect();
        assert_eq!(findings.len(), usize::from(trusted), "{source}: {rows:?}");
        assert!(!serde_json::to_string(&findings).unwrap().contains("conflict"), "{source}");
        assert!(!dir.path().join("executed").exists());
    }
}

/// Checks namespace mutation and exposure produce the same discovery outcomes in either source order.
#[test]
fn ruby_namespace_effects_are_independent_of_extraction_order() {
    for (owner, effect, trusted) in [
        (
            "module Outer; module Helpers; def Given(x); :local; end; end; end",
            "Outer = Cucumber::Glue",
            false,
        ),
        (
            "module Outer; module Helpers; def Given(x); :local; end; end; end",
            "module Other; module Helpers; end; end; observe(Other::Helpers)",
            true,
        ),
        (
            "module Ghost::Dsl; def Given(x); :local; end; end",
            "def Object.const_missing(name); Cucumber::Glue; end",
            false,
        ),
        (
            "module Ghost::Dsl; def Given(x); :local; end; end",
            "module Ghost; end",
            false,
        ),
        ("", "autoload :Loader, 'provider'", false),
    ] {
        for (left, right) in [("a.rb", "z.rb"), ("z.rb", "a.rb")] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(left), owner).unwrap();
            fs::write(dir.path().join(right), effect).unwrap();
            fs::write(dir.path().join("steps.rb"), "Given('first') { work(:same) }; Given('second') { work(:same) }; Given('conflict') { work(:different) }").unwrap();
            let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
            assert_eq!(
                output.status.code(),
                Some(if trusted { 1 } else { 2 }),
                "{owner} / {effect}"
            );
            let rows = records(output.stdout);
            assert_eq!(
                rows.last().unwrap()["summary"]["definitionsAnalyzed"],
                if trusted { 3 } else { 0 },
                "{owner} / {effect}: {rows:?}"
            );
            assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], !trusted);
            let findings: Vec<_> = rows
                .iter()
                .filter(|row| row["rule"] == "duplicate-handler")
                .collect();
            assert_eq!(findings.len(), usize::from(trusted));
            assert!(!serde_json::to_string(&findings)
                .unwrap()
                .contains("conflict"));
        }
    }
}

/// A step keyword called with a block through `self`, an unknown receiver (which may evaluate to
/// main) or a local instance of a source class is incomplete; the same call without a block cannot
/// register and stays complete.
#[test]
fn ruby_unsupported_self_registrations_report_incomplete_discovery() {
    let foreign = "class Foreign; def Given(*) = nil; def When(*) = nil; def Then(*) = nil; def And(*) = nil; def But(*) = nil; end; foreign = Foreign.new; ";
    for (prelude, receiver) in [
        ("", "self"),
        ("", "(self)"),
        ("", "((self))"),
        ("", "(# comment\n self)"),
        ("", "(work(); self)"),
        ("", "object"),
        (foreign, "foreign"),
        ("", "plain"),
    ] {
        for keyword in ["Given", "When", "Then", "And", "But"] {
            for operator in [".", "&."] {
                // `plain` calls the keyword without a block, which raises MissingProc in Ruby.
                let block = if receiver == "plain" {
                    ""
                } else {
                    " { other() }"
                };
                let source = format!("{prelude}Given('first') {{ work(:same) }}; Given('second') {{ work(:same) }}; {receiver}{operator}{keyword}('hidden'){block}");
                let (code, rows, _) = analyze(&source, &["--fail-on-incomplete"]);
                let rows = rows.as_array().unwrap();
                let incomplete = receiver != "plain";
                assert_eq!(code, if incomplete { 2 } else { 1 }, "{source}: {rows:?}");
                assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 2);
                assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], incomplete);
                assert_eq!(
                    rows.iter()
                        .filter(|row| row["rule"] == "duplicate-handler")
                        .count(),
                    1
                );
            }
        }
    }
}

/// Checks near wording requires sufficient matcher similarity and equivalent effects without polarity, receiver, or regex-mode conflicts.
#[test]
fn ruby_near_wording_requires_exact_execution_and_real_matcher_similarity() {
    for (left, right, left_body, right_body, near) in [
        ("abcdefghijkl", "abcdefghijxx", "verify()", "verify()", true),
        (
            "abcdefghijkl",
            "abcdefghixxx",
            "verify()",
            "verify()",
            false,
        ),
        (
            "abcdefghijklm",
            "abcdefghijxxx",
            "verify()",
            "verify()",
            true,
        ),
        (
            "abcdefghijklm",
            "abcdefghixxxx",
            "verify()",
            "verify()",
            false,
        ),
        (
            "the parcel is ready",
            "the parcel is now ready",
            "verify(:ready)",
            "verify(:ready)",
            true,
        ),
        (
            "the account is enabled",
            "the account is not enabled",
            "verify(:ready)",
            "verify(:ready)",
            false,
        ),
        ("a", "b", "verify(:ready)", "verify(:ready)", false),
        (
            "the parcel is ready",
            "the parcel is now ready",
            "verify(:ready)",
            "verify(:rejected)",
            false,
        ),
        (
            "the parcel is ready",
            "the parcel is now ready",
            "expect(parcel).to eq(:ready)",
            "expect(parcel).not_to eq(:ready)",
            false,
        ),
        (
            "the parcel is ready",
            "the parcel is now ready",
            "wrap { expect(parcel).to eq(:ready) }",
            "wrap { expect(parcel).not_to eq(:ready) }",
            false,
        ),
        (
            "the parcel is ready",
            "the parcel is now ready",
            "first.verify(:ready)",
            "other.verify(:ready)",
            false,
        ),
    ] {
        let source =
            format!("Given({left:?}) {{ {left_body} }}; Then({right:?}) {{ {right_body} }}");
        let (_, rows, _) = analyze(&source, &[]);
        let rows = rows.as_array().unwrap();
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "near-duplicate-step"),
            near,
            "{source}: {rows:?}"
        );
        assert!(!rows
            .iter()
            .any(|r| r["rule"] == "parameterization-candidate"));
    }
    let (_, rows, _) = analyze(
        "Given(/parcel ready/) { verify() }; Then(/parcel now ready/m) { verify() }",
        &[],
    );
    assert!(!rows
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["rule"] == "near-duplicate-step"));
}

/// Checks exact-effect near findings respect capture context across configured handler thresholds.
#[test]
fn ruby_near_exact_respects_handler_threshold_and_capture_context() {
    let dir = tempfile::tempdir().unwrap();
    for threshold in [0.5, 1.0] {
        fs::write(
            dir.path().join(".cuke-dedup.json"),
            format!(r#"{{"nearDuplicateHandlerSimilarity":{threshold}}}"#),
        )
        .unwrap();
        for (capture, expected) in [("", true), ("captured = :value", false)] {
            for (file, matcher) in [
                ("a.rb", "the parcel is ready"),
                ("b.rb", "the parcel is now ready"),
            ] {
                fs::write(
                    dir.path().join(file),
                    format!("{capture}\nGiven('{matcher}') {{ store(captured) }}"),
                )
                .unwrap();
            }
            let rows = project_records(dir.path());
            assert_eq!(
                rows.iter().any(|r| r["rule"] == "near-duplicate-step"),
                expected,
                "threshold={threshold}, capture={capture}"
            );
        }
    }
}

/// Handlers bound to different capture scopes (distinct allocations of one class, or a bare
/// `__FILE__` handler against a bound one) never share handler evidence even with equal bodies;
/// handlers in one scope, or one with a scope against an unscoped one, do.
#[test]
fn ruby_capture_scopes_gate_handler_similarity() {
    let classes = "class Bound; def handle; work(1); end; end\nclass BoundFile; def handle; work(__FILE__); end; end\nSHARED = Bound.new\n";
    let matcher = "the parcel status is verified";
    let bound = |variable: &str, class: &str| {
        format!("{variable} = {class}.new; Given('{matcher}', &{variable}.method(:handle))")
    };
    let given = |body: &str| format!("Given('{matcher}') {{ {body} }}");
    for (name, first, second, expected) in [
        (
            "distinct allocations",
            bound("one", "Bound"),
            bound("two", "Bound"),
            0.0,
        ),
        (
            "bare scope against bound scope",
            given("work(__FILE__)"),
            bound("one", "BoundFile"),
            0.0,
        ),
        (
            "bare scope against bare scope",
            given("work(__FILE__)"),
            given("work(__FILE__)"),
            1.0,
        ),
        (
            "bound scope against no scope",
            bound("one", "Bound"),
            given("work(1)"),
            1.0,
        ),
    ] {
        let source = format!("{classes}{first}\n{second}\n");
        let (_, report, stderr) = ruby_pair_report(&[("steps.rb", &source)], "*.rb", &[]);
        let similarities: Vec<_> = report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|finding| finding["evidence"]["handlerSimilarity"].as_f64())
            .collect();
        assert_eq!(similarities, [expected], "{name}: {stderr}");
    }
}

/// Runs the binary over `files` written to a fresh project with the JSON reporter, returning the
/// exit code, the parsed report and stderr; a run that writes no report fails with both.
fn ruby_pair_report(files: &[(&str, &str)], pattern: &str, extra: &[&str]) -> (i32, Value, String) {
    let directory = ruby_project(files);
    let output = ruby_cli(directory.path(), pattern)
        .args(["--reporters", "json", "--output", "out", "--no-metrics"])
        .args(extra)
        .output()
        .unwrap();
    let code = output.status.code().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let path = directory.path().join("out/cuke-dedup.json");
    assert!(path.is_file(), "exit {code}, no report: {stderr}");
    (code, ruby_report(&path), stderr)
}

/// The `rule` findings of a JSON report as `(primary line, first related line, evidence)`.
fn ruby_pair_findings<'a>(report: &'a Value, rule: &str) -> Vec<(u64, u64, &'a Value)> {
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["rule"] == rule)
        .map(|finding| {
            let line = |location: &Value| location["line"].as_u64().unwrap();
            (
                line(&finding["primary"]),
                line(&finding["related"][0]),
                &finding["evidence"],
            )
        })
        .collect()
}

/// Matcher blocking proposes a near-worded Ruby pair only when the action streams overlap; the
/// configured floor (default 0.70) decides the finding, and the same bodies under one matcher
/// expose the handler similarity through duplicate-matcher evidence.
#[test]
fn ruby_matcher_blocking_admits_only_handlers_that_share_actions() {
    // `left | right | near at a 0.5 floor | handler similarity`; a pair is a matcher-blocking
    // candidate exactly when it is near here, and near at the default floor from 0.70 up. The control-flow row needs differing streams
    // (two `if` events against one) with no call: identical streams are vetoed for another reason.
    let login = "page.goto('/login'); page.fill('#email', 'user@example.test')";
    let rows = [
        format!("{login} | {login}; page.wait_for_load_state | true | 0.667"),
        format!("{login} | unrelated_audit; unrelated_notification | false | 0.0"),
        "page.goto('/login') | page.goto('/login'); page.wait_for_load_state | true | 0.5".into(),
        "page.click('#save') | page.locator('#save').click | true | 0.5".into(),
        "load_account | write_audit | false | 0.0".into(),
        "page.click('#save') | audit.click('#save') | false | 0.0".into(),
        "ready = true; if ready then :a end; if ready then :b end | active = true; if active then :c end | false | 0.5".into(),
        "page.goto('/'); page.fill('#x', 'x'); page.click('#save') | page.goto('/'); page.reload; page.screenshot | false | 0.333".into(),
        "page.click('#save') | page.fill('#save', 'value') | false | 0.0".into(),
        format!("{login}; page.click('#go') | {login}; page.click('#go'); page.wait_for_load_state | true | 0.75"),
    ];
    for row in rows {
        let [left, right, near, similarity] = row.split(" | ").collect::<Vec<_>>()[..] else {
            panic!("{row}")
        };
        let near: bool = near.parse().unwrap();
        let similarity = Some(similarity.parse::<f64>().unwrap());
        let pair = |first: &str, second: &str| {
            format!("Given({first:?}) {{ {left} }}\nGiven({second:?}) {{ {right} }}\n")
        };
        let (_, report, _) = ruby_pair_report(&[("steps.rb", &pair("same", "same"))], "*.rb", &[]);
        let duplicates = ruby_pair_findings(&report, "duplicate-matcher");
        assert_eq!(duplicates.len(), 1, "{row}");
        assert_eq!(
            duplicates[0].2["handlerSimilarity"].as_f64(),
            similarity,
            "{row}"
        );
        let near_pair = pair("I am on login page", "I am on the login page");
        for (config, expected) in [
            (r#"{"nearDuplicateHandlerSimilarity":0.5}"#, near),
            ("{}", near && similarity >= Some(0.7)),
        ] {
            let files = [("steps.rb", &near_pair[..]), (".cuke-dedup.json", config)];
            let (_, report, _) = ruby_pair_report(&files, "*.rb", &[]);
            let blocked = &report["analysis"]["candidateSources"]["matcherBlocking"]["evaluated"];
            assert_eq!(blocked, u64::from(near), "{config}: {row}");
            let found: Vec<_> = ruby_pair_findings(&report, "near-duplicate-step")
                .into_iter()
                .map(|(line, related, evidence)| {
                    (line, related, evidence["handlerSimilarity"].as_f64())
                })
                .collect();
            let wanted = expected
                .then_some((1, 2, similarity))
                .into_iter()
                .collect::<Vec<_>>();
            assert_eq!(found, wanted, "{config}: {row}");
        }
    }
}

/// An identical-handler spanning tree does not hide the near-worded pair it leaves out, also when
/// the handlers record no actions at all.
#[test]
fn ruby_matcher_blocking_reaches_near_pairs_beside_identical_handlers() {
    // `stored = value` records no action event, so only identical-handler structure admits it.
    for body in ["shared_implementation()", "|value| stored = value"] {
        let source = format!(
            "Given('completely unrelated setup') {{ {body} }}\nGiven('the account is enabled') {{ {body} }}\nGiven('the accounts are enabled') {{ {body} }}\n"
        );
        let (_, report, _) = ruby_pair_report(&[("steps.rb", &source)], "*.rb", &[]);
        let sources = &report["analysis"]["candidateSources"];
        assert_eq!(sources["identicalHandler"]["evaluated"], 2, "{body}");
        assert_eq!(sources["matcherBlocking"]["evaluated"], 1, "{body}");
        let near = ruby_pair_findings(&report, "near-duplicate-step");
        assert_eq!(near.len(), 1, "{body}");
        let comparison = &near[0].2["comparison"];
        assert_eq!(
            [&comparison["leftMatcher"], &comparison["rightMatcher"]],
            ["the account is enabled", "the accounts are enabled"],
            "{body}"
        );
    }
}

/// Matcher blocking stops at the global candidate limit, counts the proposal it could not keep and
/// marks the analysis truncated; the unlimited run is the control.
#[test]
fn ruby_matcher_blocking_respects_the_global_candidate_limit() {
    // Distinct handlers sharing two of three actions: every pair passes the blocking gate, and no
    // pair has identical streams, which Ruby never proposes as near material.
    let source: String = ["one", "two", "three", "four"]
        .iter()
        .map(|name| {
            format!("Given('account operation {name}') {{ page.open; page.fill; {name}_step }}\n")
        })
        .collect();
    for (extra, evaluated, skipped, truncated) in [
        (&["--max-candidate-comparisons", "2"][..], 2, 1, true),
        (&[][..], 6, 0, false),
    ] {
        let (code, report, stderr) = ruby_pair_report(&[("steps.rb", &source)], "*.rb", extra);
        assert_eq!(code, 0, "{stderr}");
        ruby_assert_pointers(
            &report["analysis"],
            &[
                ("/truncated", truncated.into()),
                ("/candidateComparisonsEvaluated", evaluated.into()),
                (
                    "/candidateSources/matcherBlocking/evaluated",
                    evaluated.into(),
                ),
                ("/candidateSources/matcherBlocking/skipped", skipped.into()),
            ],
        );
        assert_eq!(
            stderr.contains("analysis is incomplete: evaluated 2 candidate definition comparisons and skipped 1"),
            truncated,
            "{stderr}"
        );
    }
}

/// A parameterization candidate needs one bounded, value-like matcher change without a polarity
/// conflict, however much context the matchers share; it never becomes a near finding.
#[test]
fn ruby_parameterization_requires_one_bounded_value_change() {
    for (left, right, expected) in [
        (
            "the save button is shown",
            "the cancel button is shown",
            true,
        ),
        (
            "the AI chatbot toggle button should be visible",
            "the AI chatbot window should be open",
            false,
        ),
        (
            "the panel should be shown",
            "the panel should not be shown",
            false,
        ),
        (
            "the client should connect",
            "the client should disconnect",
            false,
        ),
        ("the value is valid", "the value is invalid", false),
        (
            "the argument is logical",
            "the argument is illogical",
            false,
        ),
        ("the action is possible", "the action is impossible", false),
        ("the layout is regular", "the layout is irregular", false),
        ("the red button shown", "the blue button hidden", false),
        (
            "the New York office is open",
            "the York City office is open",
            true,
        ),
        (
            "I click the save button on the checkout summary page",
            "I click the cancel button on the checkout summary page",
            true,
        ),
        (
            "I select the first row of the table",
            "I select the last row of the table",
            true,
        ),
        (
            "the advanced reporting feature is enabled for this account",
            "the advanced reporting feature is disabled for this account",
            false,
        ),
        (
            "the advanced reporting feature uses dark theme for this account",
            "the advanced reporting feature uses light theme for this account",
            true,
        ),
    ] {
        // Literal-only handler difference: the handlers share one structural class, so only the
        // matcher shape decides.
        let source =
            format!("Then({left:?}) {{ page.choose('left') }}\nThen({right:?}) {{ page.choose('right') }}\n");
        let (_, report, _) = ruby_pair_report(&[("steps.rb", &source)], "*.rb", &[]);
        let rows = report["findings"].as_array().unwrap();
        assert_parameterization_outcome(rows, expected, &source);
    }
}

/// Near wording needs matchers of one syntax without opposite words; the same handlers under a
/// compatible pair are the control.
#[test]
fn ruby_near_wording_rejects_mixed_syntax_and_opposite_words() {
    for (left, right, near) in [
        (
            "'the account is active'",
            "'the account is inactive'",
            false,
        ),
        ("'the user can log in'", "'the user cannot log in'", false),
        (
            "'the account is active'",
            "'the account is now active'",
            true,
        ),
        ("'account is active'", "/account is active/", false),
        ("'account is active'", "/account is now active/", false),
        ("/account is active/", "/account is now active/", true),
    ] {
        let source = format!(
            "Given({left}) {{ page.check(account) }}\nGiven({right}) {{ page.check(account) }}\n"
        );
        let (_, report, _) = ruby_pair_report(&[("steps.rb", &source)], "*.rb", &[]);
        let found = ruby_pair_findings(&report, "near-duplicate-step");
        assert_eq!(found.len(), usize::from(near), "{source}");
        assert_eq!(
            ruby_pair_findings(&report, "duplicate-handler").len(),
            1,
            "{source}"
        );
    }
}

/// Empty handlers and matchers with disjoint placeholder types complete without handler or
/// matcher findings; non-empty handlers and a whitespace-only matcher change are the controls.
#[test]
fn ruby_empty_handlers_and_disjoint_placeholder_types_do_not_fail_analysis() {
    for (body, extra_matcher, rules) in [
        ("", "another empty step", &[][..]),
        ("work()", "another empty step", &["duplicate-handler"][..]),
        ("", "an  integer {int}", &["normalized-matcher"][..]),
    ] {
        let source = format!(
            "Given('an integer {{int}}') {{ {body} }}\nGiven('a string {{string}}') {{ {body} }}\nGiven('{extra_matcher}') {{ }}\n"
        );
        let (code, report, stderr) = ruby_pair_report(&[("steps.rb", &source)], "*.rb", &[]);
        assert_eq!(code, i32::from(!rules.is_empty()), "{source}: {stderr}");
        ruby_assert_pointers(
            &report,
            &[
                ("/summary/definitionsAnalyzed", 3.into()),
                ("/corpus/incomplete", false.into()),
            ],
        );
        let found: Vec<_> = report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|finding| finding["rule"].as_str().unwrap())
            .collect();
        assert_eq!(found, rules, "{source}");
    }
}

/// Configured assertions that differ only in their last values keep ordered overlap: ten
/// statements with one or three changed values stay near at the default 0.70 floor, four do not.
#[test]
fn ruby_mostly_matching_ordered_assertions_remain_near_duplicates() {
    let assertions = |changed: usize, value: &str| {
        (0..10)
            .map(|index| {
                let expected = if index >= 10 - changed {
                    value
                } else {
                    "shared"
                };
                format!("Assertions.expect(state.field{index}).to_be('{expected}'); ")
            })
            .collect::<String>()
    };
    for (changed, similarity) in [(1, Some(0.9)), (3, Some(0.7)), (4, None)] {
        let source = format!(
            "require_relative 'assertions'\nThen('the account workflow is ready') {{ {} }}\nThen('the account workflow is nearly ready') {{ {} }}\n",
            assertions(changed, "first"),
            assertions(changed, "second")
        );
        let files = [
            ("assertions.rb", ASSERTION_PROVIDER),
            ("steps.rb", &source[..]),
            (
                ".cuke-dedup.json",
                r#"{"assertionModules":["./assertions"]}"#,
            ),
        ];
        let (_, report, _) = ruby_pair_report(&files, "steps.rb", &[]);
        assert_eq!(report["corpus"]["incomplete"], false, "{changed}");
        let near = ruby_pair_findings(&report, "near-duplicate-step");
        let found = near
            .first()
            .map(|(_, _, evidence)| evidence["handlerSimilarity"].as_f64().unwrap());
        assert_eq!(found, similarity, "{changed}");
    }
}

/// Pair evidence over Ruby definitions: each handler-similarity path with its classification, the
/// rounded ordered overlap, and a source-bearing, Unicode-safe matcher delta with fingerprints.
#[test]
fn ruby_pair_evidence_reports_similarity_paths_and_matcher_delta() {
    let plain = "\
Given('exact') { work() }
Given('exact') { work() }
Given('alpha') { x = page.open; x.go }
Given('alpha') { y = page.open; y.go }
Given('structure') { page.open('/a') }
Given('structure') { page.open('/b') }
Given('overlap') { page.goto('/') }
Given('overlap') { page.goto('/'); page.wait_for_load_state }
Given('ordered') { page.open; page.fill; page.save }
Given('ordered') { page.open; page.save; page.notify }
Given('renamed') { |value| stored = value }
Given('renamed') { |other| stored = other }
Given('silent') { value = :a }
Given('silent') { value = :b; other = :c }
Given('the item is visible') { page.check(item) }
Given('the items are visible') { page.check(item) }
Given('the café is open') { page.check(cafe) }
Given('the cafè is open') { page.check(cafe) }
";
    // An untrusted `expect` chain withdraws the action stream, so `partial` cannot measure the
    // overlap that `full` measures; `theme` shares one structure with conflicting assertion values.
    let trusted = "require_relative 'assertions'
Given('theme') { Assertions.expect(page).to_be('dark') }
Given('theme') { Assertions.expect(page).to_be('light') }
Given('partial') { Assertions.expect(page).to_be('dark'); expect(page).to be_ready; page.goto('/') }
Given('partial') { Assertions.expect(page).to_be('dark'); expect(page).to be_ready; page.goto('/'); page.wait_for_load_state }
Given('full') { Assertions.expect(page).to_be('dark'); page.goto('/') }
Given('full') { Assertions.expect(page).to_be('dark'); page.goto('/'); page.wait_for_load_state }
";
    let (_, report, _) = ruby_pair_report(&[("steps.rb", plain)], "*.rb", &[]);
    let files = [
        ("assertions.rb", ASSERTION_PROVIDER),
        ("steps.rb", trusted),
        (
            ".cuke-dedup.json",
            r#"{"assertionModules":["./assertions"]}"#,
        ),
    ];
    let (_, trusted_report, _) = ruby_pair_report(&files, "steps.rb", &[]);
    let scores = |report: &Value| -> Vec<String> {
        ruby_pair_findings(report, "duplicate-matcher")
            .into_iter()
            .map(|(line, related, evidence)| {
                let field = |name: &str| evidence[name].to_string();
                let fields =
                    ["matcherSimilarity", "handlerSimilarity", "handlerEvidence"].map(field);
                format!("{line}:{related} {}", fields.join(" "))
            })
            .collect()
    };
    assert_eq!(
        scores(&report),
        [
            r#"1:2 1.0 1.0 "Handlers have the same exact syntax fingerprint""#,
            r#"3:4 1.0 1.0 "Handlers differ only in parameter or local-variable names""#,
            r#"5:6 1.0 0.95 "Handlers share the same structure after literal normalization""#,
            r#"7:8 1.0 0.5 "Handler behavior signatures differ""#,
            r#"9:10 1.0 0.667 "Handler behavior signatures differ""#,
            r#"11:12 1.0 1.0 "Handlers differ only in parameter or local-variable names""#,
            r#"13:14 1.0 0.0 "Handler behavior signatures differ""#,
        ]
    );
    assert_eq!(
        scores(&trusted_report),
        [
            r#"2:3 1.0 0.0 "Handlers share the same structure after literal normalization""#,
            r#"4:5 1.0 0.0 "Handler behavior signatures differ""#,
            r#"6:7 1.0 0.667 "Handler behavior signatures differ""#,
        ]
    );
    // Exact-equal handlers whose events conflict: only `a.rb` loads the provider, so trust splits.
    let step = "Given('same') { Assertions.expect(page).to_be('dark') }\n";
    let loaded = format!("require_relative 'assertions'\n{step}");
    for (other, similarity) in [(step, 0.0), (&loaded[..], 1.0)] {
        let split = [files[0], files[2], ("a.rb", &loaded[..]), ("b.rb", other)];
        let (_, split_report, _) = ruby_pair_report(&split, "[ab].rb", &[]);
        let evidence = ruby_pair_findings(&split_report, "duplicate-matcher")[0].2;
        let exact = "Handlers have the same exact syntax fingerprint";
        assert_eq!(evidence["handlerSimilarity"], similarity, "{other}");
        assert_eq!(evidence["handlerEvidence"], exact, "{other}");
    }
    // Differing matcher kinds skip the normalized shortcut; two empty matchers still score 1.0.
    let empty = [("steps.rb", "Given('') { work() }\nGiven(//) { work() }\n")];
    let (_, empty_report, _) = ruby_pair_report(&empty, "*.rb", &[]);
    let duplicate = ruby_pair_findings(&empty_report, "duplicate-handler")[0].2;
    assert_eq!(duplicate["matcherSimilarity"], 1.0);
    let near = ruby_pair_findings(&report, "near-duplicate-step");
    let deltas: Vec<_> = near
        .iter()
        .map(|(line, related, evidence)| {
            let comparison = &evidence["comparison"];
            assert!(comparison["leftHandler"]
                .as_str()
                .unwrap()
                .contains("page.check("));
            let fingerprints = ["leftFingerprint", "rightFingerprint"]
                .map(|side| comparison[side].as_str().unwrap());
            assert!(fingerprints
                .iter()
                .all(|fingerprint| fingerprint.len() == 32
                    && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())));
            assert_ne!(fingerprints[0], fingerprints[1]);
            let diff = &comparison["matcherDiff"];
            let parts = ["prefix", "leftChange", "rightChange", "suffix"]
                .map(|part| diff[part].as_str().unwrap());
            format!("{line}:{related} {}", parts.join("|"))
        })
        .collect();
    assert_eq!(
        deltas,
        [
            "15:16 the item| is|s are| visible",
            "17:18 the caf|é|è| is open"
        ]
    );
    assert_eq!(
        near[0].2["matcherDifference"],
        "`the item is visible` ↔ `the items are visible`"
    );
}

/// Superficial handler spelling selects the normalized evidence tier without hiding either the
/// handler finding or the independent unused-definition findings. The same report carries bounded,
/// newline-normalized Unicode snippets.
#[test]
fn ruby_normalized_handler_evidence_and_snippets_preserve_final_outcomes() {
    let comment = "界".repeat(4_100);
    let source = format!(
        "Given('same') {{\r\n# {comment}\r\nwork()\r\n}}\r\nGiven('same') do\r\nwork()\r\nend\r\nGiven('other') do\r\nwork()\r\nend\r\n"
    );
    let (_, report, _) = ruby_pair_report(
        &[
            ("steps.rb", &source),
            ("features/empty.feature", "Feature: empty"),
        ],
        "*.rb",
        &[],
    );
    let duplicate = ruby_pair_findings(&report, "duplicate-matcher");
    assert_eq!(duplicate.len(), 1);
    assert_eq!(
        duplicate[0].2["handlerEvidence"],
        "Handlers differ only in comments or formatting"
    );
    assert_eq!(ruby_pair_findings(&report, "duplicate-handler").len(), 2);
    assert_eq!(
        report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|finding| finding["rule"] == "unused-definition")
            .count(),
        3
    );

    let comparison = &duplicate[0].2["comparison"];
    let left = comparison["leftHandler"].as_str().unwrap();
    let right = comparison["rightHandler"].as_str().unwrap();
    assert_eq!(left.chars().count(), 1_999);
    assert!(left.ends_with('…'));
    assert!(!left.contains('\r'));
    assert_eq!(right, "do\nwork()\nend");
    assert_eq!(report["analysis"]["truncated"], false);
}

/// Duplicate-matcher findings over three same-matcher Ruby definitions keep one component of all
/// three handlers in two findings, whatever the definitions' source order.
#[test]
fn ruby_duplicate_matcher_components_are_invariant_to_definition_order() {
    let handlers = ["first_step", "second_step", "third_step"];
    for permutation in [[0, 1, 2], [2, 1, 0], [0, 2, 1], [1, 0, 2]] {
        let source: String = permutation
            .iter()
            .map(|&index| format!("Given('same') {{ {}() }}\n", handlers[index]))
            .collect();
        let (_, report, _) = ruby_pair_report(&[("steps.rb", &source)], "*.rb", &[]);
        let findings = ruby_pair_findings(&report, "duplicate-matcher");
        let mut members: Vec<_> = findings
            .iter()
            .flat_map(|(_, _, evidence)| {
                ["leftHandler", "rightHandler"]
                    .map(|side| evidence["comparison"][side].as_str().unwrap())
            })
            .collect();
        members.sort_unstable();
        members.dedup();
        assert_eq!(
            members,
            ["{ first_step() }", "{ second_step() }", "{ third_step() }"],
            "{permutation:?}"
        );
        assert_eq!(findings.len(), 2, "{permutation:?}");
    }
}

/// Checks static suite-wide parameter declarations govern usage and completeness without executing transformers.
#[test]
fn ruby_parameter_types_are_static_and_suite_scoped() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("steps.rb"), "Given('channel {channel}') { first() }; Then('channel {channel}') { second() }; Then('unrelated {channel}') { other() }").unwrap();
    fs::write(
        dir.path().join("suite.feature"),
        "Feature: channels\n Scenario: output\n  Given channel stdout\n",
    )
    .unwrap();
    for (pattern, expected_match, complete) in [
        ("/stdout|stderr/", true, true),
        ("%r{stdout|stderr}", true, true),
        ("'stdout|stderr'", true, true),
        ("[/stderr/, 'stdout']", true, true),
        ("/stderr/", false, true),
        ("/stdout/m", true, true),
        ("/stdout/i", false, false),
        ("/stdout/x", false, false),
        ("pattern", false, false),
        ("\"#{pattern}\"", false, false),
    ] {
        for file in ["a.rb", "z.rb"] {
            fs::write(dir.path().join(file), format!("ParameterType(name: 'channel', regexp: {pattern}, transformer: ->(value) {{ File.write('executed', value); value }})")).unwrap();
            let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
            let code = output.status.code();
            let rows = records(output.stdout);
            let has = |rule| rows.iter().any(|r| r["rule"] == rule);
            assert_eq!(
                rows.last().unwrap()["corpus"]["incomplete"],
                !complete,
                "{pattern}: {rows:?}"
            );
            assert!(has("duplicate-matcher"), "{pattern}");
            assert_eq!(has("ambiguous-step"), expected_match, "{pattern}: {rows:?}");
            assert_eq!(code, Some(if complete { 1 } else { 2 }), "{pattern}");
            assert!(!dir.path().join("executed").exists());
            fs::remove_file(dir.path().join(file)).unwrap();
        }
    }
}

/// Checks uncertain or conflicting parameter declarations remove manual pattern authority without losing safe matcher findings.
#[test]
fn ruby_parameter_type_uncertainty_never_preserves_manual_pattern_trust() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join(".cuke-dedup.json"),
        r#"{"parameterTypes":{"channel":"stdout"}}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("steps.rb"),
        "Given('channel {channel}') { first() }; Then('channel {channel}') { second() }",
    )
    .unwrap();
    fs::write(
        dir.path().join("suite.feature"),
        "Feature: channels\n Scenario: output\n  Given channel stdout\n",
    )
    .unwrap();
    for (declaration, duplicate, definitions) in [
        ("ParameterType(name: 'channel', regexp: pattern, transformer: ->(v) { v })", false, 2),
        ("ParameterType(name: 'channel', regexp: /stdout/, transformer: ->(v) { v })", true, 2),
        ("ParameterType(name: 'channel', regexp: [[/stdout/]], transformer: ->(v) { v })", false, 2),
        ("ParameterType(name: 'channel', regexp: /stdout/, prefer_for_regexp_match: true, transformer: ->(v) { v })", false, 2),
        ("ParameterType(name: 'channel', regexp: /stdout/, transformer: ->(v) { v }.call)", false, 2),
        ("ParameterType(name: name, regexp: /stdout/, transformer: ->(v) { v })", false, 0),
        ("ParameterType(name: 'int', regexp: /stdout/, transformer: ->(v) { v })", false, 0),
        ("def ParameterType(options); end; ParameterType(name: 'channel', regexp: /stdout/, transformer: ->(v) { v })", false, 0),
    ] {
        fs::write(dir.path().join("a.rb"), declaration).unwrap();
        fs::write(dir.path().join("z.rb"), if duplicate { declaration } else { "" }).unwrap();
        let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
        assert_eq!(output.status.code(), Some(2), "{declaration}");
        let rows = records(output.stdout);
        assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], definitions, "{declaration}: {rows:?}");
        assert!(rows.iter().all(|r| r["rule"] != "ambiguous-step" && r["rule"] != "unused-definition"), "{declaration}: {rows:?}");
        assert_eq!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"), definitions > 0, "{declaration}");
    }
}

/// Checks malformed literal inputs fail strict completeness and valid controls retain handler findings.
#[test]
fn malformed_ruby_literal_inputs_report_incompleteness_without_losing_controls() {
    for source in [
        "step '",
        "step \"",
        "send '",
        "ParameterType(name: '",
        "Given('",
    ] {
        let (exit, rows, _) = analyze(source, &["--fail-on-incomplete"]);
        assert_eq!(exit, 2, "{source}");
        assert_eq!(
            rows.as_array().unwrap().last().unwrap()["corpus"]["incomplete"],
            true,
            "{source}"
        );
    }
    let (_, rows, _) = analyze("Given('first') { work() }\nGiven('second') { work() }", &[]);
    assert!(rows
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["rule"] == "duplicate-handler"));
}

/// Checks internal matcher identity neither consumes text-comparison work nor leaks into reports.
#[test]
fn ruby_review_matcher_text_does_not_spend_budget_on_internal_identity() {
    let (exit, rows, _) = analyze(
        "Given('abx') { alpha() }; Given('cdz') { beta() }; Given('efq') { gamma() }",
        &["--max-candidate-comparisons", "1", "--fail-on-incomplete"],
    );
    assert_eq!(exit, 0);
    let summary = rows.as_array().unwrap().last().unwrap();
    assert_eq!(summary["corpus"]["incomplete"], false);
    assert_eq!(
        summary["analysis"]["candidateSources"]["matcherBlocking"]["evaluated"],
        0
    );
    let (_, rows, _) = analyze(
        "Given('a  panel') { open() }; Given('a panel') { close() }",
        &[],
    );
    assert!(rows
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["rule"] == "normalized-matcher"));
    assert!(!rows.to_string().contains("ruby:CucumberExpression"));
}

/// The candidate source that proposes pairs from shared matcher shingles.
const BLOCKING: &str = "matcherBlocking";

/// Writes `files` and a `.cuke-dedup.json` holding `config`, runs the binary over `*.rb`, and
/// returns the JSONL records and stderr, failing with both when no record was produced.
fn ruby_pair_run(files: &[(String, String)], config: &str) -> (Vec<Value>, String) {
    let directory = tempfile::tempdir().unwrap();
    for (name, contents) in files {
        ruby_write(directory.path(), name, contents);
    }
    ruby_write(directory.path(), ".cuke-dedup.json", config);
    let output = run_project(directory.path(), "*.rb", &[]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let rows = records(output.stdout);
    let code = output.status.code();
    assert!(!rows.is_empty(), "exit {code:?}: {stderr}");
    (rows, stderr)
}

/// One `steps.rb` holding two definitions, each `(matcher, body)`.
fn ruby_pair_file(
    left: (impl std::fmt::Display, impl std::fmt::Display),
    right: (impl std::fmt::Display, impl std::fmt::Display),
) -> Vec<(String, String)> {
    let source = format!(
        "Given('{}') {{ {} }}\nThen('{}') {{ {} }}",
        left.0, left.1, right.0, right.1
    );
    vec![("steps.rb".to_owned(), source)]
}

/// Spreads `definitions` over files of `size`, each led by `prelude`: one large file extracts
/// slowly.
fn ruby_spread(prelude: &str, definitions: &[String], size: usize) -> Vec<(String, String)> {
    let body = |chunk: &[String]| format!("{prelude}\n{}", chunk.join("\n"));
    let chunks = definitions.chunks(size).map(body).enumerate();
    chunks
        .map(|(index, body)| (format!("s{index:03}.rb"), body))
        .collect()
}

/// The census as `[truncated, evaluated, source evaluated, source skipped]`; a truncated census
/// prints exactly one incompleteness warning and a complete one prints none, and the public
/// `skippedCandidateComparisons` aggregate is the sum of every source's skipped count.
fn ruby_census(rows: &[Value], stderr: &str, source: &str) -> [u64; 4] {
    let analysis = &rows.last().unwrap()["analysis"];
    let truncated = u64::from(analysis["truncated"].as_bool().unwrap());
    let warnings = stderr.matches("analysis is incomplete").count();
    assert_eq!(u64::try_from(warnings).unwrap(), truncated, "{stderr}");
    let sources = analysis["candidateSources"].as_object().unwrap();
    let skipped_total: u64 = sources
        .values()
        .map(|census| census["skipped"].as_u64().unwrap())
        .sum();
    assert_eq!(
        analysis["skippedCandidateComparisons"], skipped_total,
        "{stderr}"
    );
    let census = &analysis["candidateSources"][source];
    let total = &analysis["candidateComparisonsEvaluated"];
    let [total, evaluated, skipped] =
        [total, &census["evaluated"], &census["skipped"]].map(|count| count.as_u64().unwrap());
    [truncated, total, evaluated, skipped]
}

/// Runs `files` under `config`, asserts the `source` census, and returns the records.
fn ruby_pair_census(
    files: &[(String, String)],
    config: &str,
    source: &str,
    census: [u64; 4],
) -> Vec<Value> {
    let (rows, stderr) = ruby_pair_run(files, config);
    assert_eq!(ruby_census(&rows, &stderr, source), census, "{config}");
    rows
}

/// The census of a run whose single candidate was verified or, when `truncated`, skipped.
fn ruby_single(truncated: bool) -> [u64; 4] {
    let skipped = u64::from(truncated);
    [skipped, 1 - skipped, 1 - skipped, skipped]
}

/// The finding records of `rule`.
fn ruby_rule_rows<'a>(rows: &'a [Value], rule: &str) -> Vec<&'a Value> {
    rows.iter().filter(|row| row["rule"] == rule).collect()
}

/// Primary then related line numbers of a finding.
fn ruby_finding_lines(row: &Value) -> Vec<u64> {
    let related = row["related"].as_array().unwrap().iter();
    let mut lines = vec![row["primary"]["line"].as_u64().unwrap()];
    lines.extend(related.map(|location| location["line"].as_u64().unwrap()));
    lines
}

/// Runs `source` beside the trusted assertion provider and returns the records and stderr.
fn ruby_assertion_run(source: &str) -> (Vec<Value>, String) {
    let root = assertion_project(ASSERTION_PROVIDER, source, true);
    let output = run_project(root.path(), "*.rb", &[]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    (records(output.stdout), stderr)
}

/// Near-duplicate pairs are never collapsed into clusters, and a suppressed duplicate-handler
/// pair stays a pair outside the active cluster it is connected to.
#[test]
fn ruby_pair_clusters_keep_fuzzy_and_suppressed_evidence_apart() {
    let source = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"]
        .map(|word| format!("Given('legacy step {word}') {{ verify(:ready) }}"))
        .join("\n");
    let config = r#"{"suppressions":[{"rule":"duplicate-handler","reason":"accepted legacy pair","matcher":"legacy step foxtrot"}]}"#;
    let (rows, _) = ruby_pair_run(&[("steps.rb".to_owned(), source)], config);
    // Four near edges connect five definitions, enough to form a cluster if near pairs collapsed.
    // The edges depend on matcher-similarity margins: alpha against bravo..echo scores
    // 0.906-0.921, above the near gate, and alpha against foxtrot 0.888, below it.
    let near = ruby_rule_rows(&rows, "near-duplicate-step");
    let near_lines = near.iter().map(|row| ruby_finding_lines(row));
    let expected: Vec<Vec<u64>> = vec![vec![1, 2], vec![1, 3], vec![1, 4], vec![1, 5]];
    assert_eq!(near_lines.collect::<Vec<_>>(), expected);
    let pairs = near.iter().map(|row| &row["evidence"]);
    assert!(pairs
        .clone()
        .all(|pair| pair["comparison"].is_object() && pair["cluster"].is_null()));
    let duplicates = ruby_rule_rows(&rows, "duplicate-handler");
    assert_eq!(duplicates.len(), 2);
    let (suppressed, active): (Vec<_>, Vec<_>) = duplicates
        .into_iter()
        .partition(|row| row["suppression"]["reason"] == "accepted legacy pair");
    assert_eq!(ruby_finding_lines(suppressed[0]), [1, 6]);
    assert!(suppressed[0]["evidence"]["comparison"].is_object());
    assert_eq!(ruby_finding_lines(active[0]), [1, 2, 3, 4, 5]);
    assert_eq!(active[0]["evidence"]["cluster"]["memberCount"], 5);
}

/// Each candidate source feeds its own rule; matcher-blocking survivors and pairs whose sibling
/// rule is disabled report the computed similarities, never a placeholder.
#[test]
fn ruby_candidate_sources_feed_their_rules_with_computed_evidence() {
    let enabled = ("the account is enabled", "open(); fill(); save()");
    let plural = ("the accounts are enabled", "open(); fill(); save()");
    let record = (
        "the account record is enabled",
        "open(); fill(); save(); close(); archive()",
    );
    let records = ("the account records are enabled", "open(); fill(); save()");
    let threshold = r#"{"nearDuplicateHandlerSimilarity":0.5}"#;
    let identical = ruby_pair_file(enabled, plural);
    let blocking = ruby_pair_file(record, records);
    let normalized = ruby_pair_file(("a  panel", "open()"), ("a panel", "close()"));
    let dark = ("the theme is chosen", "page.theme('dark')");
    let structural = ruby_pair_file(dark, ("the theme is picked", "page.theme('light')"));
    let expected = [
        "identicalHandler: duplicate-handler near-duplicate-step",
        "matcherBlocking: near-duplicate-step",
        "normalizedMatcher: normalized-matcher",
        "structuralHandler: parameterization-candidate",
    ];
    let pairs = [identical, blocking, normalized, structural];
    let configs = ["{}", threshold, "{}", "{}"];
    for ((pair, config), expected) in pairs.iter().zip(configs).zip(expected) {
        let (source, rules) = expected.split_once(": ").unwrap();
        let rows = ruby_pair_census(pair, config, source, [0, 1, 1, 0]);
        let found = rows.iter().filter_map(|row| row["rule"].as_str());
        assert_eq!(found.collect::<Vec<_>>().join(" "), rules);
    }
    // Identical handlers make the matcher similarity independent of the candidate source.
    let evidence = |left, right, config| {
        let (rows, _) = ruby_pair_run(&ruby_pair_file(left, right), config);
        ruby_rule_rows(&rows, "near-duplicate-step")[0]["evidence"].clone()
    };
    let identical = evidence(record, (records.0, record.1), "{}");
    let survivor = evidence(record, records, threshold);
    assert!(identical["matcherSimilarity"].as_f64().unwrap() < 1.0);
    let fields = ["matcherSimilarity", "handlerSimilarity", "handlerEvidence"];
    let overlap = "Handlers share 60.0% ordered behavior";
    let expected = [identical[fields[0]].clone(), 0.6.into(), overlap.into()];
    assert_eq!(fields.map(|field| survivor[field].clone()), expected);
    assert!(survivor["comparison"].is_object());
    let baseline = evidence(enabled, plural, "{}")["matcherSimilarity"].clone();
    for (disabled, kept) in [
        ("duplicate-handler", "near-duplicate-step"),
        ("near-duplicate-step", "duplicate-handler"),
    ] {
        let config = format!(r#"{{"rules":{{"{disabled}":"off"}}}}"#);
        let (rows, _) = ruby_pair_run(&ruby_pair_file(enabled, plural), &config);
        assert!(ruby_rule_rows(&rows, disabled).is_empty());
        let evidence = &ruby_rule_rows(&rows, kept)[0]["evidence"];
        assert_eq!(evidence["matcherSimilarity"], baseline, "{kept}");
        assert_eq!(evidence["handlerSimilarity"], 1.0, "{kept}");
        assert!(evidence["comparison"].is_object());
    }
}

/// Matcher-blocking pairs whose wording is not near, and structural pairs whose only rule is
/// disabled, are evaluated without charging the oversized handler or matcher matrix.
#[test]
fn ruby_unneeded_similarity_stages_do_not_spend_pair_work() {
    // 10,001 events per handler: the handler LCS matrix exceeds the 100,000,000-cell ceiling.
    let calls = "shared(); ".repeat(10_000);
    let (left, right) = (format!("{calls}left()"), format!("{calls}right()"));
    let (x, y) = ("x".repeat(64), "y".repeat(64));
    let near = ["the parcel is ready", "the parcel is now ready"].map(String::from);
    for ([given, then], truncated) in [
        ([format!("abc {x}"), format!("abc {y}")], false),
        (near, true),
    ] {
        let pair = ruby_pair_file((given, &left), (then, &right));
        let rows = ruby_pair_census(&pair, "{}", BLOCKING, ruby_single(truncated));
        assert_eq!(rows.len(), 1);
    }
    // 10,002-character matchers cross the production matrix ceiling; the original's 100,000
    // characters exceed the Ruby regex resource limit and drop the definitions. This half pins
    // the disabled-rule gate only: no Ruby structural pair is otherwise near-eligible. Action
    // streams require distinct events, configured-assertion streams bind every literal's source
    // text, and every other stream requires the same handler.
    let prefix = "a".repeat(10_001);
    let left = (format!("{prefix}b"), "page.theme(1)");
    let pair = ruby_pair_file(left, (format!("{prefix}c"), "page.theme(2)"));
    for (config, truncated) in [
        (r#"{"rules":{"parameterization-candidate":"off"}}"#, false),
        ("{}", true),
    ] {
        let rows = ruby_pair_census(&pair, config, "structuralHandler", ruby_single(truncated));
        assert_eq!(rows.len(), 1, "{config}");
    }
}

/// A pair mixing a complete event stream with an exact-policy handler needs the same handler in
/// both orders, never charges the matcher matrix it cannot use, and keeps positive controls.
#[test]
fn ruby_mixed_near_profiles_preserve_outcomes_and_budget_in_both_orders() {
    let check = "Assertions.expect(page).to_be(:ready); open(); fill()";
    // An untrusted `expect` keeps the exact-handler policy: its stream carries no complete marker.
    let exact = format!("{check}; expect(other)");
    let (one, two) = (format!("{check}; notify(1)"), format!("{check}; notify(2)"));
    let prefix = "a".repeat(10_001);
    let long = [format!("{prefix}b"), format!("{prefix}c")];
    let short = ["the parcel is verified", "the parcel is now verified"].map(String::from);
    for (left, right, matchers, finding) in [
        (check, exact.as_str(), &short, false),
        (check, exact.as_str(), &long, false),
        (one.as_str(), two.as_str(), &short, true),
        (exact.as_str(), exact.as_str(), &short, true),
    ] {
        for (first, second) in [(left, right), (right, left)] {
            let [given, then] = matchers;
            let source = format!("Given('{given}') {{ {first} }}\nThen('{then}') {{ {second} }}");
            let (rows, stderr) = ruby_assertion_run(&source);
            let census = ruby_census(&rows, &stderr, BLOCKING);
            assert_eq!(census[..2], [0, 1], "{first} | {second}");
            // Only the two missing-feature-file warnings: no incompleteness diagnostic.
            assert_eq!(stderr.matches("cuke-dedup:").count(), 2, "{stderr}");
            let rules = ["near-duplicate-step", "duplicate-handler"].map(Value::from);
            let reported = rows.iter().any(|row| rules.contains(&row["rule"]));
            assert_eq!(reported, finding, "{first} | {second}");
        }
    }
}

/// Matcher-blocking prefilters admit every pair that can reach the handler-similarity gate and
/// reject trivial, unresolved, conflicting and runtime-incompatible pairs.
#[test]
fn ruby_matcher_blocking_prefilters_are_safe_upper_bounds() {
    let ten: Vec<_> = (0..10).map(|step| format!("step{step}()")).collect();
    let ten_nine = format!("{} | {} | 1", ten.join("; "), ten[..9].join("; "));
    // `left | right | candidates`: overlap at least 1/2 of the longer stream is the gate.
    for case in [
        "open(); fill(); save(); close() | open(); fill() | 1",
        "open(); fill(); save(); close(); log() | open(); fill() | 0",
        "open(); open(); open() | open(); fill(); fill() | 0",
        "open(); fill(); fill() | open(); open(); open() | 0",
        "@x = 1; return | @x = 1; return; return | 0",
        " |  | 0",
        " | open() | 0",
        "|value:| open(value) | |value:| open(value) | 0",
        "verify(:ready) | verify(:rejected) | 0",
        "verify(:ready); log() | verify(:ready); audit() | 1",
        "open(); fill(); save() | save(); fill(); open() | 1",
        ten_nine.as_str(),
    ] {
        let parts = case.rsplitn(2, " | ").collect::<Vec<_>>();
        let (left, right) = parts[1].split_once(" | ").unwrap();
        let pair = ruby_pair_file(
            ("the parcel status is ready", left),
            ("the parcel status is now ready", right),
        );
        let candidates = parts[0].parse::<u64>().unwrap();
        let (rows, stderr) = ruby_pair_run(&pair, "{}");
        let census = ruby_census(&rows, &stderr, BLOCKING);
        assert_eq!(census, [0, candidates, candidates, 0], "{case}");
    }
    // A file-local capture binds each handler to its own file: only the same-file pair is proposed.
    let given = "Given('the parcel status is ready') { open(captured); fill() }";
    let then = "Then('the parcel status is now ready') { open(captured); save() }";
    let file = |name: &str, body| (name.to_owned(), format!("captured = 1\n{body}"));
    let joined = vec![file("steps.rb", format!("{given}\n{then}"))];
    let split = vec![
        file("a.rb", given.to_owned()),
        file("b.rb", then.to_owned()),
    ];
    for (files, candidates) in [(joined, 1), (split, 0)] {
        ruby_pair_census(&files, "{}", BLOCKING, [0, candidates, candidates, 0]);
    }
    // Configured assertion values keep equal handler structures apart in the event stream: the
    // equal-structure shortcut needs identical ordered events, so the conflicting pair still
    // meets the overlap gate, and two shared calls carry the control past it.
    for (tail, candidates) in [("", 0), ("; open(); fill()", 1)] {
        let check = |value| format!("Assertions.expect(page).to_be('{value}'){tail}");
        let (ready, rejected) = (check("ready"), check("rejected"));
        let given = format!("Given('the parcel status is ready') {{ {ready} }}");
        let then = format!("Then('the parcel status is now ready') {{ {rejected} }}");
        let (rows, stderr) = ruby_assertion_run(&format!("{given}\n{then}"));
        let census = ruby_census(&rows, &stderr, BLOCKING);
        assert_eq!(census, [0, candidates, candidates, 0], "{tail}");
    }
}

/// Suppression lookup work is charged per suppression entry for each rule that reports a finding,
/// summed across the pair's rules, and never for a configured rule the pair does not report.
#[test]
fn ruby_suppression_work_is_charged_only_for_reported_rules() {
    // Each entry costs 2 * (1 + 2 * (1 + 8 + 4,000)) = 16,038 for this pair against the
    // 100,000,000 limit: 2 * 3,117 entries fit and 2 * 3,118 do not.
    let pad = "x".repeat(3_978);
    let body = "open(); fill(); save()";
    let left = (format!("the account is enabled{pad}"), body);
    let right = (format!("the accounts are enabled{}", &pad[2..]), body);
    let mut files = ruby_pair_file(left, right);
    // Listed first, its short matcher keeps unmatched-suppression scanning cheap.
    files.push(("a.rb".to_owned(), "Given('a') { other() }".to_owned()));
    for (rules, count, truncated) in [
        ("duplicate-handler near-duplicate-step", 3_117, false),
        ("duplicate-handler near-duplicate-step", 3_118, true),
        (
            "parameterization-candidate near-duplicate-step",
            3_118,
            false,
        ),
    ] {
        let entry = |rule| format!(r#"{{"rule":"{rule}","reason":"migration","path":"**"}}"#);
        let entries: Vec<_> = rules
            .split(' ')
            .map(|rule| vec![entry(rule); count])
            .collect();
        let entries = entries.concat().join(",");
        let config = format!(r#"{{"suppressions":[{entries}]}}"#);
        ruby_pair_census(&files, &config, "identicalHandler", ruby_single(truncated));
    }
}

/// Postings past 256 members use a per-posting lexical fallback that keeps interleaved groups
/// independent, a 256-member posting is still expanded, and a pair repeated across postings
/// is charged once.
#[test]
fn ruby_saturated_matcher_postings_use_independent_linear_fallbacks() {
    let threshold = r#"{"nearDuplicateHandlerSimilarity":0.5}"#;
    let paired = |rows: &[Value], left: &str, right: &str| {
        let mut comparisons = rows.iter().map(|row| &row["evidence"]["comparison"]);
        comparisons.any(|row| row["leftMatcher"] == left && row["rightMatcher"] == right)
    };
    let record = |index| format!("the account record {index:03} is enabled");
    // Digit runs share one shingle, so every shingle's posting holds every definition.
    for (count, evaluated) in [(257, 256), (256, 32_640)] {
        let body = |index| format!("open(); fill(); specific{index}()");
        let definition = |index| format!("Given('{}') {{ {} }}", record(index), body(index));
        let files = ruby_spread("", &(0..count).map(definition).collect::<Vec<_>>(), 32);
        let rows = ruby_pair_census(&files, threshold, BLOCKING, [0, evaluated, evaluated, 0]);
        assert!(paired(&rows, &record(0), &record(1)), "{count}");
    }
    // Shared shingles saturate across both groups; each group's own shingles saturate alone.
    // Cross-group pairs overlap 1/5 and never reach the gate, so only per-group fallbacks insert.
    let definition = |index, group, shingle| {
        let calls = format!("g{group}a(); g{group}b(); g{group}c(); open(); s{group}x{index}()");
        format!("Given('{index:03} {shingle} shared') {{ {calls} }}")
    };
    let groups =
        (0..257).flat_map(|index| [definition(index, 0, "aaa"), definition(index, 1, "bbb")]);
    let files = ruby_spread("", &groups.collect::<Vec<_>>(), 32);
    let rows = ruby_pair_census(&files, threshold, BLOCKING, [0, 512, 512, 0]);
    assert!(paired(&rows, "000 aaa shared", "001 aaa shared"));
    assert!(paired(&rows, "000 bbb shared", "001 bbb shared"));
    // 78 shingles share one 256-member posting: 32,640 unique pairs, 2,545,920 if each repeat
    // were charged against the 2,000,000 proposal limit. Disjoint events insert nothing.
    let prefix: String = (0x4E00..0x4E50).filter_map(char::from_u32).collect();
    let definition = |index: u32| {
        let last = char::from_u32(0x5000 + index).unwrap();
        format!("Given('{prefix}{last}') {{ event{index}() }}")
    };
    let files = ruby_spread("", &(0..256).map(definition).collect::<Vec<_>>(), 32);
    ruby_pair_census(&files, "{}", BLOCKING, [0, 0, 0, 0]);
}

/// Matcher blocking fails closed, skipping once and reporting truncation, at each work budget:
/// the per-definition shingle limit, the event-work limit and the proposal limit, each pinned
/// at exactly the limit and one work unit past it. The shingle rows also show the dropped
/// candidate; the event and proposal rows insert none, so they observe only the truncation.
#[test]
fn ruby_matcher_blocking_fails_closed_at_every_work_budget() {
    // The six runs are independent processes; running them together cuts wall time. Each thread
    // carries its row label, so a panic in a shared helper still names the failing row.
    let rows = ruby_shingle_budget_rows().into_iter();
    let rows = rows
        .chain(ruby_event_budget_rows())
        .chain(ruby_proposal_budget_rows());
    std::thread::scope(|scope| {
        for (label, files, census) in rows {
            let thread = std::thread::Builder::new().name(label.to_owned());
            let run = move || {
                let (records, stderr) = ruby_pair_run(&files, "{}");
                assert_eq!(ruby_census(&records, &stderr, BLOCKING), census, "{label}");
            };
            thread.spawn_scoped(scope, run).unwrap();
        }
    });
}

/// Row label, fixture files and expected matcher-blocking census of one budget run.
type RubyBudgetRow = (&'static str, Vec<(String, String)>, [u64; 4]);

/// Runs pinning the 4,096 per-definition shingle limit: n distinct characters yield n - 2
/// shingles, so 4,098 keeps the neighbouring candidate and 4,099 drops it.
fn ruby_shingle_budget_rows() -> Vec<RubyBudgetRow> {
    let row = |label, characters: u32, truncated| -> RubyBudgetRow {
        let end = 0x4E00 + characters;
        let matcher: String = (0x4E00..end).filter_map(char::from_u32).collect();
        let ready = ("the parcel is ready", "open(); fill()");
        let now = ("the parcel is now ready", "open(); fill(); save()");
        let mut files = ruby_pair_file(ready, now);
        let wide = format!("Given('{matcher}') {{ open() }}");
        files.push(("wide.rb".to_owned(), wide));
        (label, files, ruby_single(truncated))
    };
    vec![
        row("shingles at limit", 4_098, false),
        row("shingles past limit", 4_099, true),
    ]
}

/// Three distinct characters starting at the `index`-th block after `base`: one shingle.
fn ruby_block_tag(base: u32, index: u32) -> String {
    let first = base + 3 * index;
    (first..first + 3)
        .map(|code| char::from_u32(code).unwrap())
        .collect()
}

/// `count` distinct calls named `prefix` plus an index, then a repeat of the first when `repeat`.
fn ruby_calls(prefix: &str, count: u32, repeat: bool) -> String {
    let calls = (0..count).map(|call| format!("{prefix}{call}(); "));
    let repeated = repeat.then(|| format!("{prefix}0();"));
    calls.chain(repeated).collect()
}

/// Runs pinning that matcher blocking stops once event work exceeds 10,000,000: a run charging
/// exactly 10,000,000 completes and one charging 10,000,001 is truncated.
fn ruby_event_budget_rows() -> Vec<RubyBudgetRow> {
    // 512 definitions carry one tag per bit of their index, so each of the 9 bits splits them
    // into two postings of 256 and every pair except bitwise complements shares one: each
    // definition is charged in 510 pairs. A pair costs the sorted plus anchor events of both
    // handlers: 2 per distinct call, 1 per repeated call. 19 calls each, 151 handlers repeating
    // one, cost 510 * 19,607 = 9,999,570. A separate pair of 108 and 107 calls adds 430 and lands
    // on the limit; repeating one of its calls adds the unit past it. Disjoint events insert
    // nothing. The repeat is load-bearing: it is the only odd-weight event shape here. The total
    // also relies on distinct callee names keeping handler structures distinct; same-structure
    // pairs are skipped before any event charge. Adjacent tags also form boundary shingles, so a
    // pair recurs in several postings; `considered_pairs` charges it once, which the total needs.
    let tag = |index| ruby_block_tag(0x4E00, index);
    let row = |repeat: bool| -> RubyBudgetRow {
        let definition = |index: u32| {
            let matcher: String = (0..9)
                .map(|bit| tag(2 * bit + ((index >> bit) & 1)))
                .collect();
            let calls = ruby_calls(&format!("e{index}x"), 19, index < 151);
            format!("Given('{matcher}') {{ {calls} }}")
        };
        let mut definitions: Vec<_> = (0..512).map(definition).collect();
        let (left, right) = (ruby_calls("a", 108, false), ruby_calls("b", 107, repeat));
        definitions.push(format!("Given('{}{}') {{ {left} }}", tag(18), tag(19)));
        definitions.push(format!("Given('{}{}') {{ {right} }}", tag(18), tag(20)));
        let truncated = u64::from(repeat);
        let files = ruby_spread("", &definitions, 4);
        let label = if repeat {
            "event work past limit"
        } else {
            "event work at limit"
        };
        (label, files, [truncated, 0, 0, truncated])
    };
    vec![row(false), row(true)]
}

/// Runs pinning that matcher blocking charges every unique proposal against the 2,000,000
/// limit, exactly at the limit and one proposal past it, before rejecting runtime-incompatible
/// pairs, and charges event work only for pairs that survive that rejection.
fn ruby_proposal_budget_rows() -> Vec<RubyBudgetRow> {
    // 2,048 definitions; each parity class splits them into 8 postings of 256 by three GF(2)
    // functionals of the id. 22 classes propose 1,996,800 unique pairs: 1,950 of the 2,047
    // nonzero id differences fall in some class kernel, 1,024 pairs each. An 80-definition clique
    // on its own shingle adds 3,160 and a hub sharing another shingle with 40 of its members adds
    // 40, landing on the limit; a 41st spoke adds the proposal past it. Their tags start at
    // U+6000, past every class tag, so they share no posting with the 2,048.
    // File-local captures make every cross-file pair runtime-incompatible. Two events per handler
    // would cost at least 6 event work per proposal, pushing the rejected pairs alone past the
    // 10,000,000 event limit if rejection came after the event charge.
    let mut state = 1_u64;
    let mut classes = Vec::new();
    while classes.len() < 22 {
        let functionals = [(); 3].map(|()| {
            state = (state * 1_103_515_245 + 12_345) % (1 << 31);
            u32::try_from((state >> 8) & 0x7FF).unwrap()
        });
        let mut basis = Vec::<u32>::new();
        for mut functional in functionals {
            for row in &basis {
                functional = functional.min(functional ^ row);
            }
            basis.extend((functional != 0).then_some(functional));
        }
        classes.extend((basis.len() == 3).then_some(functionals));
    }
    let tag = |id: u32, (class, functionals): (usize, &[u32; 3])| -> String {
        let parity = |bit: usize| ((id & functionals[bit]).count_ones() & 1) << bit;
        let group = (0..3).map(parity).sum::<u32>();
        ruby_block_tag(0x4E00, u32::try_from(class).unwrap() * 8 + group)
    };
    let handler = |id: u32| format!("{{ store{id}(captured); settle{id}() }}");
    let definition = |id| {
        let matcher: String = classes.iter().enumerate().map(|c| tag(id, c)).collect();
        format!("Given('{matcher}') {}", handler(id))
    };
    let main: Vec<_> = (0..2_048).map(definition).collect();
    let adjustment = |index| ruby_block_tag(0x6000, index);
    let row = |spokes: u32| -> RubyBudgetRow {
        let mut definitions = main.clone();
        definitions.extend((0..80).map(|member: u32| {
            let spoke = if member < spokes {
                adjustment(1)
            } else {
                String::new()
            };
            let matcher = format!("{}{spoke}{}", adjustment(0), adjustment(2 + member));
            format!("Given('{matcher}') {}", handler(2_048 + member))
        }));
        let hub = format!("{}{}", adjustment(1), adjustment(82));
        definitions.push(format!("Given('{hub}') {}", handler(2_128)));
        let truncated = u64::from(spokes > 40);
        let files = ruby_spread("captured = 1", &definitions, 4);
        let label = if spokes > 40 {
            "proposals past limit"
        } else {
            "proposals at limit"
        };
        (label, files, [truncated, 0, 0, truncated])
    };
    vec![row(40), row(41)]
}

/// Pair verification stops at the 1,000,000,000 total similarity-work limit, pinned at the
/// literal length whose evidence work first crosses it on the last pair.
#[test]
fn ruby_pair_verification_fails_closed_at_the_total_similarity_budget() {
    // 32 near matchers over one handler: 496 pairs, each charged evidence work for its
    // duplicate-handler and near-duplicate-step findings. One more literal character pushes the
    // last pair past the limit; the unmodeled array argument keeps the exact-handler policy, and
    // identical handlers charge no handler matrix.
    for (length, truncated) in [(58_490, 0), (58_491, 1)] {
        let literal = "x".repeat(length);
        let definition = |index| {
            let source = format!(
                "Given('the account record {index:02} is enabled') {{ open(['{literal}']) }}\n"
            );
            (format!("s{index:02}.rb"), source)
        };
        let files: Vec<_> = (0..32).map(definition).collect();
        let census = [truncated, 496 - truncated, 465 - truncated, truncated];
        let rows = ruby_pair_census(&files, "{}", BLOCKING, census);
        let identical = &rows.last().unwrap()["analysis"]["candidateSources"]["identicalHandler"];
        assert_eq!(identical["evaluated"], 31);
    }
}

/// Checks brace and do blocks compare only when their binding, effects, and call ownership agree.
#[test]
fn ruby_review_block_forms_preserve_call_ownership_and_effects() {
    for (left, right, duplicate) in [
        ("{ work() }", "do work() end", true),
        (
            "{ |value| store(value) }",
            "do |value| store(value) end",
            true,
        ),
        ("{ later { work() } }", "do later do work() end end", true),
        ("{ work(1) }", "do work(2) end", false),
        ("{ before(); after() }", "do after(); before() end", false),
        (
            "{ |value| store(value) }",
            "do |value| store(other) end",
            false,
        ),
        (
            "{ outer inner { work() } }",
            "{ outer inner do work() end }",
            false,
        ),
        ("{ |value| value }", "do |value| value end", false),
    ] {
        let source = format!("Given('first') {left}\nThen('second') {right}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_eq!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["rule"] == "duplicate-handler"),
            duplicate,
            "{source}"
        );
    }
}

/// Checks custom parameter overlap requires a provable shared literal witness.
#[test]
fn ruby_review_custom_parameter_overlap_requires_a_valid_witness() {
    for (pattern, other, overlap) in [
        ("/red|blue/", "/red|green/", true),
        ("/red|blue/", "/green/", false),
        ("/[a-z]+/", "/[a-z]+/", false),
    ] {
        let source = format!("ParameterType(name: 'tone', regexp: {pattern}, transformer: ->(v) {{ v }})\nParameterType(name: 'shade', regexp: {other}, transformer: ->(v) {{ v }})\nGiven('paint {{tone}}') {{ brush() }}\nGiven('paint {{shade}}') {{ spray() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_eq!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["rule"] == "overlapping-matcher"),
            overlap,
            "{source}"
        );
    }
}

/// Checks handler equivalence respects local bindings, implicit parameters, reflection, and block call ownership.
#[test]
fn ruby_review_handler_forms_preserve_binding_and_call_ownership() {
    let mut failures = Vec::new();
    for (prefix, left, right, duplicate) in [
        ("", "{ log_in }", "{ log_in }", true),
        ("", "{ log_in }", "{ log_out }", false),
        ("", "{ work() }", "do work() end", true),
        ("", "{ work(1) }", "do work(2) end", false),
        (
            "",
            "{ outer inner { work() } }",
            "{ outer inner do work() end }",
            false,
        ),
        ("", "{ |value| value }", "{ |value| value }", false),
        ("value = 1;", "{ value }", "{ value }", false),
        ("", "{ store(caller) }", "{ store(caller) }", false),
        ("", "{ store(caller()) }", "{ store(caller()) }", false),
        (
            "",
            "{ store(caller_locations) }",
            "{ store(caller_locations) }",
            false,
        ),
        (
            "",
            "{ store(method(:work).source_location) }",
            "{ store(method(:work).source_location) }",
            false,
        ),
        (
            "",
            "{ |caller| store(caller) }",
            "{ |caller| store(caller) }",
            true,
        ),
        (
            "caller = 'value';",
            "{ store(caller) }",
            "{ store(caller) }",
            true,
        ),
        (
            "",
            "{ caller = 'value'; store(caller) }",
            "{ caller = 'value'; store(caller) }",
            true,
        ),
        ("", "{ store('caller') }", "{ store('caller') }", true),
        (
            "",
            "{ store(method(:caller).call) }",
            "{ store(method(:caller).call) }",
            false,
        ),
        (
            "",
            "{ store(local_variables) }",
            "{ store(local_variables) }",
            false,
        ),
        ("", "{ _1 }", "{ _1 }", false),
        ("", "{ it }", "{ it }", false),
        ("", "{ store(it) }", "{ store(it) }", false),
        ("", "{ it() }", "{ it() }", true),
        ("", "{ |it| store(it) }", "{ |it| store(it) }", true),
        ("it = 'value';", "{ store(it) }", "{ store(it) }", true),
        (
            "",
            "{ it = 'value'; store(it) }",
            "{ it = 'value'; store(it) }",
            true,
        ),
        ("", "{ store('it') }", "{ store('it') }", true),
        (
            "",
            "{ later { store(caller) } }",
            "{ later { store(caller) } }",
            false,
        ),
    ] {
        let source = format!("{prefix}\nGiven('first') {left}\nThen('second') {right}");
        let (_, rows, _) = analyze(&source, &[]);
        let actual = rows
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["rule"] == "duplicate-handler");
        if actual != duplicate {
            failures.push(format!("expected {duplicate}, got {actual}: {source}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Checks lexical renaming preserves equivalent handlers without hiding ordering, capture, key, or receiver differences.
#[test]
fn ruby_lexical_renaming_preserves_findings_and_conflicts() {
    for (left, right, duplicate) in [
        ("|value| store(value)", "|item| store(item)", true),
        (
            "value = read(); store(value)",
            "item = read(); store(item)",
            true,
        ),
        ("|a, b| store(a, b)", "|x, y| store(y, x)", false),
        (
            "|a| items.each { |a| store(a) }; store(a)",
            "|x| items.each { |y| store(y) }; store(x)",
            true,
        ),
        (
            "|a| items.each { |b| store(a) }",
            "|x| items.each { |y| store(y) }",
            false,
        ),
        (
            "items.each { |a| store(a) }; items.each { |b| store(b) }",
            "items.each { |x| store(x) }; items.each { |y| store(y) }",
            true,
        ),
        ("|a| store(a.value)", "|x| store(x.other)", false),
        (
            "|a| a.first, value = read(); store(value)",
            "|x| x.second, item = read(); store(item)",
            false,
        ),
        (
            "|a| a[key_one], value = read(); store(value)",
            "|x| x[key_two], item = read(); store(item)",
            false,
        ),
        (
            "value = 'first'; store(value)",
            "item = 'second'; store(item)",
            false,
        ),
        ("value += 1", "value += 2", false),
        ("|a| store({a: a})", "|x| store({x: x})", false),
        (
            "store(value); value = read()",
            "value = read(); store(value)",
            false,
        ),
        (
            "|a| later { a = read(); store(a) }; store(a)",
            "|x| later { y = read(); store(y) }; store(x)",
            false,
        ),
        (
            "|a| schedule(->(b) { store(a, b) })",
            "|x| schedule(->(y) { store(x, y) })",
            true,
        ),
        ("|a| store(:a)", "|x| store(:x)", false),
        (
            "|caller| store(caller())",
            "|caller| store(caller())",
            false,
        ),
        (
            "items.each { |caller| store(caller) }; store(caller)",
            "items.each { |caller| store(caller) }; store(caller)",
            false,
        ),
    ] {
        let source = format!("Given('first') {{ {left} }}; Then('second') {{ {right} }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_handler_finding(&rows, duplicate, &source);
    }
}

/// Checks initialized registration providers retain findings while mutation, escape, and wrong receiver origins remove trust.
#[test]
fn ruby_loaded_constant_providers_preserve_registration_and_reject_mutation() {
    for (provider, use_code, interference, positive) in [
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN",
            "",
            true,
        ),
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN",
            "Provider::GIVEN = other",
            false,
        ),
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN",
            "Provider = other",
            false,
        ),
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN; register = other",
            "",
            false,
        ),
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN; expose(register)",
            "",
            false,
        ),
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN",
            "expose(Provider)",
            false,
        ),
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN",
            "Provider::GIVEN.define_singleton_method(:call) {}",
            false,
        ),
        (
            "module Provider; GIVEN = other.method(:Given); end",
            "register = Provider::GIVEN",
            "",
            false,
        ),
        (
            "module Provider; def Given(*args); end; GIVEN = method(:Given); end",
            "register = Provider::GIVEN",
            "",
            false,
        ),
        (
            "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
            "register = Provider::GIVEN",
            "def Given(*args); end",
            false,
        ),
    ] {
        for (provider_file, steps_file) in [("a.rb", "z.rb"), ("z.rb", "a.rb")] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(provider_file), provider).unwrap();
            fs::write(dir.path().join(steps_file), format!("require_relative '{}'\n{use_code}\nregister.call('same') {{ first() }}; register.call('same') {{ second() }}", provider_file.trim_end_matches(".rb"))).unwrap();
            fs::write(dir.path().join("interference.rb"), interference).unwrap();
            let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
            let rows = records(output.stdout);
            assert_eq!(
                rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
                positive,
                "{provider} / {use_code} / {interference}: {rows:?}"
            );
            if positive {
                assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], false);
            } else {
                assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
            }
        }
    }
}

/// Checks registration provider reads require a preceding load path through their barrel.
#[test]
fn ruby_provider_resolution_requires_preceding_load_edges() {
    for (entry, positive) in [
        ("require_relative 'barrel'; register = Barrel::GIVEN; register.call('same') { first() }; register.call('same') { second() }", true),
        ("register = Barrel::GIVEN; require_relative 'barrel'; register.call('same') { first() }; register.call('same') { second() }", false),
        ("register = Barrel::GIVEN; register.call('same') { first() }; register.call('same') { second() }", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("provider.rb"), "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end").unwrap();
        fs::write(dir.path().join("barrel.rb"), "require_relative 'provider'; module Barrel; GIVEN = Provider::GIVEN; end").unwrap();
        fs::write(dir.path().join("entry.rb"), entry).unwrap();
        let rows = records(run_project(dir.path(), "*.rb", &[]).stdout);
        assert_eq!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"), positive, "{entry}: {rows:?}");
    }
}

/// Checks proven isolated reflective instance dispatch preserves registrations while uncertain construction, mutation, and escape invalidate trust.
#[test]
fn ruby_closed_instance_dispatch_preserves_unrelated_registrations() {
    for (class, construct, dispatch, trusted) in [
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "router.send(:Given, 'local') {}.tap { observe() }",
            false,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "consume(router.public_send(:Given, 'local') {})",
            false,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "later { router.__send__(:Given, 'local') {} }",
            false,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "router.send(:Given, 'local') {}",
            true,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "router.public_send('Given', 'local') {}",
            true,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "unknown",
            "router.send(:Given, 'local') {}",
            false,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "router = unknown; router.send(:Given, 'local') {}",
            false,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "expose(router); router.send(:Given, 'local') {}",
            false,
        ),
        (
            "class Router; def Given(text, &block); @value = text; end; end",
            "Router.new",
            "router.send(dynamic, 'local') {}",
            false,
        ),
        (
            "class Router; def self.new; Cucumber; end; def Given(text, &block); end; end",
            "Router.new",
            "router.send(:Given, 'local') {}",
            false,
        ),
        (
            "class Router < Other; def Given(text, &block); end; end",
            "Router.new",
            "router.send(:Given, 'local') {}",
            false,
        ),
    ] {
        let source = format!("{class}\nrouter = {construct}\n{dispatch}\nGiven('first') {{ work() }}; Given('second') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_handler_finding(&rows, trusted, &source);
        assert_eq!(
            rows.as_array().unwrap().last().unwrap()["corpus"]["incomplete"],
            !trusted,
            "{source}"
        );
    }
}

#[test]
/// Covers direct and caller Binding acquisition, source ordering, shadowing, and deferred controls.
fn ruby_direct_binding_access_revokes_only_later_closed_instance_sends() {
    let class = "class Router; def Given(text, &block); @value = text; end; end";
    let binding_accesses = [
        "binding.local_variable_set(:router, self)",
        "binding().local_variable_set(:router, self)",
        "Kernel.binding.local_variable_set(:router, self)",
        "::Kernel.binding.local_variable_set(:router, self)",
        "TOPLEVEL_BINDING.local_variable_set(:router, self)",
        "send(:binding).local_variable_set(:router, self)",
        "::Kernel.public_send(:binding).local_variable_set(:router, self)",
        "binding_of_caller.local_variable_set(:router, self)",
        "binding_of_caller().local_variable_set(:router, self)",
        "self.binding_of_caller.local_variable_set(:router, self)",
        "Kernel.binding_of_caller.local_variable_set(:router, self)",
        "send(:binding_of_caller).local_variable_set(:router, self)",
        "Kernel.public_send(:binding_of_caller).local_variable_set(:router, self)",
        "self.__send__(:binding_of_caller).local_variable_set(:router, self)",
        "binding.of_caller.local_variable_set(:router, self)",
        "1.times { binding.local_variable_set(:router, self) }",
        "def at_exit; yield; end; at_exit { binding.local_variable_set(:router, self) }",
        "def proc; yield; end; proc { binding.local_variable_set(:router, self) }",
        "def Given(*); yield; end; Given('ignored') { binding.local_variable_set(:router, self) }",
        "proc { binding.local_variable_set(:router, self) }",
    ];
    for access in binding_accesses {
        for dispatch in ["send", "public_send", "__send__"] {
            let source = format!(
                "{class}\nrouter = Router.new\n{access}\nrouter.{dispatch}(:Given, 'local') {{}}\nGiven('control') {{ work() }}"
            );
            let (exit, rows, _) = analyze(&source, &["--fail-on-incomplete"]);
            assert_eq!(exit, 2, "{source}");
            assert_discovery(rows.as_array().unwrap(), 0, true, &source);
        }
    }

    for dispatch in ["send", "public_send", "__send__"] {
        for (before, after) in [
            ("", ""),
            (
                "binding = Object.new",
                "binding.local_variable_set(:router, self)",
            ),
            ("binding_of_caller = Object.new", "binding_of_caller"),
            ("other = Object.new", "other.binding_of_caller"),
            ("def binding_of_caller; TOPLEVEL_BINDING; end", ""),
            (
                "deferred = -> { binding_of_caller.local_variable_set(:router, self) }; deferred",
                "",
            ),
            (
                "def deferred; binding.local_variable_set(:router, self); end",
                "",
            ),
            (
                "deferred = -> { binding.local_variable_set(:router, self) }",
                "",
            ),
            ("END { binding.local_variable_set(:router, self) }", ""),
            ("", "binding.local_variable_set(:router, self)"),
            ("", "binding_of_caller.local_variable_set(:router, self)"),
        ] {
            let source = format!(
                "{class}\nrouter = Router.new\n{before}\nrouter.{dispatch}(:Given, 'local') {{}}\n{after}\nGiven('control') {{ work() }}"
            );
            let (exit, rows, _) = analyze(&source, &["--fail-on-incomplete"]);
            assert_eq!(exit, 0, "{source}");
            assert_discovery(rows.as_array().unwrap(), 1, false, &source);
        }
    }
}

/// Checks provider cycles, lexical shadows, and late loads remain incomplete without inventing matcher findings.
#[test]
fn ruby_provider_cycles_and_lexical_constant_shadowing_do_not_gain_trust() {
    for (provider_prefix, barrel, entry) in [
        ("require_relative 'entry'", "", "require_relative 'provider'; register = Provider::GIVEN; register.call('same') { first() }; register.call('same') { second() }"),
        ("", "require_relative 'provider'; module Barrel; Provider = Other; GIVEN = Provider::GIVEN; end", "require_relative 'barrel'; register = Barrel::GIVEN; register.call('same') { first() }; register.call('same') { second() }"),
        ("", "require_relative 'provider'; module Barrel; GIVEN = Provider::GIVEN; end", "label = '長い文字列長い文字列長い文字列'; register = Barrel::GIVEN; require_relative 'barrel'; register.call('same') { first() }; register.call('same') { second() }"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("provider.rb"), format!("{provider_prefix}\nROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end")).unwrap();
        fs::write(dir.path().join("barrel.rb"), barrel).unwrap();
        fs::write(dir.path().join("entry.rb"), entry).unwrap();
        let rows = records(run_project(dir.path(), "entry.rb", &[]).stdout);
        assert!(!rows.iter().any(|r| r["rule"] == "duplicate-matcher"), "{provider_prefix} / {barrel}: {rows:?}");
        assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
    }
}

/// Checks same-file registration providers must initialize before their consumers use them.
#[test]
fn ruby_same_file_provider_values_require_prior_initialization() {
    let provider = "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end";
    let consumer = "register = Provider::GIVEN; register.call('same') { first() }; register.call('same') { second() }";
    for (source, positive) in [
        (format!("{provider}; {consumer}"), true),
        (format!("{consumer}; {provider}"), false),
    ] {
        let (_, rows, _) = analyze(&source, &[]);
        let rows = rows.as_array().unwrap();
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            positive,
            "{source}"
        );
        assert_eq!(
            rows.last().unwrap()["corpus"]["incomplete"],
            !positive,
            "{source}"
        );
    }
}

/// Checks a deeply shared dependency graph terminates within a timeout and retains direct matcher findings.
#[test]
fn ruby_provider_shared_dependency_paths_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    for depth in 0..24 {
        for branch in ["a", "b"] {
            let source = if depth < 23 {
                format!(
                    "require_relative 'a{}'; require_relative 'b{}'",
                    depth + 1,
                    depth + 1
                )
            } else {
                String::new()
            };
            fs::write(dir.path().join(format!("{branch}{depth}.rb")), source).unwrap();
        }
    }
    fs::write(
        dir.path().join("provider.rb"),
        "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
    )
    .unwrap();
    fs::write(dir.path().join("entry.rb"), "require_relative 'a0'; register = Provider::GIVEN; register.call('unknown') { first() }; Given('same') { first() }; Given('same') { second() }").unwrap();
    let output = Command::cargo_bin("cuke-dedup")
        .unwrap()
        .arg(dir.path())
        .args([
            "--definitions",
            "*.rb",
            "--reporters",
            "jsonl",
            "--no-metrics",
            "--fail-on-incomplete",
        ])
        .timeout(std::time::Duration::from_secs(10))
        .output()
        .unwrap();
    let rows = records(output.stdout);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 2);
    assert!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"));
}

/// Selections over the provider-proof budget keep direct findings and stay complete.
#[test]
fn ruby_provider_budget_exhaustion_preserves_direct_findings() {
    for (files, bytes) in [(1025, 0), (9, 7_500_000)] {
        let dir = tempfile::tempdir().unwrap();
        let source = format!("#{}\n", "x".repeat(bytes));
        for index in 0..files {
            fs::write(dir.path().join(format!("a{index}.rb")), &source).unwrap();
        }
        fs::write(
            dir.path().join("steps.rb"),
            "Given('same') { first() }; Given('same') { second() }",
        )
        .unwrap();
        let output = run_project(dir.path(), "*.rb", &["--fail-on-incomplete"]);
        let rows = records(output.stdout);
        assert_eq!(
            rows.last().unwrap()["summary"]["definitionsAnalyzed"],
            2,
            "count={files}, bytes={bytes}"
        );
        assert!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"));
        // Selected files never charge the load graph, so there is no graph error, and the
        // unavailable provider proofs cost nothing because every registration is direct. Under
        // `--fail-on-incomplete` the exit is 1 from the duplicate-matcher error, not 2.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("source graph exceeds"), "{stderr}");
        assert!(!stderr.contains("proof limit"), "{stderr}");
        assert_eq!(output.status.code(), Some(1), "{stderr}");
    }
}

/// Checks discovery and completeness across bounded large provider suites.
#[test]
fn ruby_provider_scaling_preserves_final_outcomes() {
    for shape in [
        "aliases",
        "single-line",
        "exports",
        "constructors",
        "modules",
        "loads",
    ] {
        let count = 6000;
        let dir = tempfile::tempdir().unwrap();
        let mut source = match shape {
            "exports" => "ROOT_GIVEN = method(:Given); module Provider;\n".to_owned(),
            "constructors" => "class Foreign; def helper; end; end\n".to_owned(),
            "loads" => {
                for depth in 0..50 {
                    fs::write(
                        dir.path().join(format!("p{depth}.rb")),
                        format!("require_relative 'p{}'", depth + 1),
                    )
                    .unwrap();
                }
                fs::write(
                    dir.path().join("p50.rb"),
                    "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
                )
                .unwrap();
                "require_relative 'p0'\n".to_owned()
            }
            _ => "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end\n"
                .to_owned(),
        };
        for index in 0..count {
            source.push_str(&match shape {
                "exports" => format!("C{index} = ::ROOT_GIVEN\n"),
                "constructors" => format!("object_{index} = Foreign.new\n"),
                "modules" => format!("module Provider{index}; GIVEN = ::ROOT_GIVEN; end\n"),
                _ => format!("capture_{index} = Provider::GIVEN\n"),
            });
        }
        if shape == "exports" {
            source.push_str("end\n");
        }
        source.push_str("Given('same') { first() }; Given('same') { second() }");
        if shape == "single-line" {
            source = source.replace('\n', "; ");
        }
        fs::write(dir.path().join("steps.rb"), source).unwrap();
        let output = Command::cargo_bin("cuke-dedup")
            .unwrap()
            .arg(dir.path())
            .args([
                "--definitions",
                "*.rb",
                "--reporters",
                "jsonl",
                "--no-metrics",
            ])
            .timeout(std::time::Duration::from_secs(60))
            .output()
            .unwrap();
        assert!(
            !output.stdout.is_empty(),
            "{shape}: status={:?}; stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.code(), Some(1), "{shape}");
        let rows = records(output.stdout);
        assert_discovery(&rows, 2, false, shape);
        assert!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            "{shape}"
        );
    }
}

/// Checks registration alias trust requires initialized, immediately executed, parseable consumers.
#[test]
fn ruby_provider_alias_order_scope_and_parse_errors_do_not_grant_trust() {
    for origin in ["method(:Given)", "Provider::GIVEN"] {
        for (before, after, expected) in [
            ("", "register.call('same') { first() }; register.call('same') { second() }", 4),
            ("register.call('same') { first() };", "register.call('same') { second() }", 0),
            ("", "later { register.call('same') { first() }; register.call('same') { second() } }", 0),
            ("", "def delayed; register.call('same') { first() }; register.call('same') { second() }; end", 0),
            ("", "register.call('same') { first() }; register.call('same') { second() }; value = )", 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("provider.rb"), "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end").unwrap();
            fs::write(dir.path().join("steps.rb"), format!("require_relative 'provider'\nGiven('control') {{ first() }}; Given('control') {{ second() }}\n{before} register = {origin}; {after}")).unwrap();
            let rows = project_records(dir.path());
            assert_discovery(&rows, expected, expected != 4, &format!("{origin}: {before} / {after}"));
            assert_eq!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"), expected > 0);
            if expected == 2 { assert_eq!(rows[0]["evidence"]["comparison"]["leftMatcher"], "control"); }
        }
    }
}

/// Checks malformed consumers cannot establish instance isolation or retain registration findings.
#[test]
fn ruby_instance_proofs_require_parseable_consumers() {
    for (suffix, count) in [("", 2), ("value = )", 0)] {
        let source = format!("class Foreign; def Given; end; end\nforeign = Foreign.new\nforeign.send(:Given)\nGiven('control') {{ first() }}; Given('control') {{ second() }}\n{suffix}");
        let (_, rows, _) = analyze(&source, &[]);
        let rows = rows.as_array().unwrap();
        assert_discovery(rows, count, count == 0, &source);
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            count == 2
        );
    }
}

/// Checks custom singleton constructors revoke isolation while unrelated instance methods preserve it.
#[test]
fn ruby_custom_factories_cannot_establish_instance_isolation() {
    for name in ["new", "allocate"] {
        let method = format!("def {name}; unknown_factory(); end");
        for (factory, trusted) in [
            (String::new(), true),
            (method.clone(), true),
            (format!("def self.{name}; unknown_factory(); end"), false),
            (format!("class << self; {method}; end"), false),
            (
                format!("class << self; if enabled?; {method}; end; end"),
                false,
            ),
        ] {
            let source = format!("class Router; {factory}; def Given(text, &block); @value = text; end; end\nrouter = Router.new\nrouter.send(:Given, 'local') {{}}\nGiven('first') {{ work() }}; Given('second') {{ work() }}");
            let (_, rows, _) = analyze(&source, &[]);
            assert_discovery(
                rows.as_array().unwrap(),
                if trusted { 2 } else { 0 },
                !trusted,
                &source,
            );
            assert_handler_finding(&rows, trusted, &source);
        }
    }
}

/// Checks exported registrar captures require a main-receiver origin initialized before export.
#[test]
fn ruby_provider_captures_require_main_receiver_and_initialized_origin() {
    for (provider, positive) in [
        ("ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end", true),
        ("ROOT_GIVEN = method(:Given); module Provider; GIVEN = ROOT_GIVEN; end", true),
        ("module Provider; GIVEN = method(:Given); end", false),
        ("class Provider; GIVEN = method(:Given); end", false),
        ("ROOT_GIVEN = other.method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end", false),
        ("module Provider; GIVEN = ::ROOT_GIVEN; end; ROOT_GIVEN = method(:Given)", false),
        ("ROOT_GIVEN = method(:Given); ROOT_GIVEN = other; module Provider; GIVEN = ::ROOT_GIVEN; end", false),
        ("later { ROOT_GIVEN = method(:Given) }; module Provider; GIVEN = ::ROOT_GIVEN; end", false),
        ("module Provider; end; Provider::GIVEN = method(:Given)", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("provider.rb"), provider).unwrap();
        fs::write(dir.path().join("steps.rb"), "require_relative 'provider'; register = Provider::GIVEN; register.call('same') { first() }; register.call('same') { second() }").unwrap();
        let rows = project_records(dir.path());
        assert_discovery(&rows, if positive { 2 } else { 0 }, !positive, provider);
        assert_eq!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"), positive, "{provider}");
    }
}

/// Checks qualified and conditional class reopenings invalidate instance identity without tainting unrelated classes.
#[test]
fn ruby_instance_identity_counts_ineligible_and_qualified_reopenings() {
    for (reopening, trusted) in [
        ("", true),
        (
            "class Unrelated; def send(*args); unknown(); end; end",
            true,
        ),
        ("class Router; def send(*args); unknown(); end; end", false),
        (
            "class ::Router; def send(*args); unknown(); end; end",
            false,
        ),
        (
            "class Router < Object; def send(*args); unknown(); end; end",
            false,
        ),
        (
            "if condition; class ::Router; def send(*args); unknown(); end; end; end",
            false,
        ),
        (
            "module Outer; class ::Router; def send(*args); unknown(); end; end; end",
            false,
        ),
    ] {
        let source = format!("class Router; def Given(*args); end; end; {reopening}\nrouter = Router.new; router.send(:Given, 'local') {{}}; Given('first') {{ work() }}; Given('second') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        let rows = rows.as_array().unwrap();
        assert_discovery(rows, if trusted { 2 } else { 0 }, !trusted, &source);
        assert_handler_finding(&serde_json::Value::Array(rows.to_vec()), trusted, &source);
    }
}

/// Checks comparison and discovery together so uncertainty cannot silently look complete.
fn assert_handler_outcome(source: &str, definitions: usize, trusted: bool) {
    let (_, rows, _) = analyze(source, &[]);
    assert_discovery(rows.as_array().unwrap(), definitions, !trusted, source);
    assert_handler_finding(&rows, trusted, source);
}

/// Enclosing scopes are rejected before handler fingerprinting can grant equivalence.
#[test]
fn ruby_nested_registration_scopes_never_reach_handler_comparison() {
    for (before, after, trusted) in [
        ("", "", true),
        ("x = 1; def define;", "end", false),
        ("class Host;", "end", false),
        ("module Host;", "end", false),
        ("%w[a b].each do |x|", "end", false),
        ("[1].each { |x|", "}", false),
        ("factory = ->(x) {", "}", false),
        ("class << self;", "end", false),
    ] {
        let source = format!(
            "{before} Given('first') {{ consume(x) }}; Then('second') {{ consume(x) }}; {after}"
        );
        assert_handler_outcome(&source, if trusted { 2 } else { 0 }, trusted);
    }
}

/// Direct constants retain registrar identity; unsupported forwarding shapes fail closed.
#[test]
fn ruby_constant_call_and_forwarding_outcomes() {
    for (extra, trusted) in [
        ("", true),
        (
            "def self.forward(text, &handler); GIVEN.call(text, &handler); end",
            true,
        ),
        ("def self.forward; GIVEN.call('fixed'); end", false),
        ("def self.forward(text); GIVEN.call(text); end", false),
        (
            "def self.forward(text, &handler); effect(); GIVEN.call(text, &handler); end",
            false,
        ),
        (
            "def self.forward(text, &handler); GIVEN.call('changed', &handler); end",
            false,
        ),
        (
            "def self.forward(text, &handler); GIVEN.call(text, &other); end",
            false,
        ),
        ("def self.forward(text, &handler); GIVEN.call; end", false),
        ("GIVEN.other", false),
        ("later { GIVEN.call('nested') {} }", false),
    ] {
        let source = format!("ROOT = method(:Given); module Provider; GIVEN = ::ROOT; {extra}; end; Provider::GIVEN.call('first') {{ work() }}; Provider::GIVEN.call('second') {{ work() }}");
        assert_handler_outcome(&source, if trusted { 2 } else { 0 }, trusted);
    }
}

/// Binding uncertainty and parameter forms are checked through final handler findings.
#[test]
fn ruby_binding_fallbacks_and_parameter_forms() {
    for (prefix, body, trusted) in [
        ("", "|*args| consume(args)", true),
        ("", "|**args| consume(args)", true),
        ("", "|&handler| consume(handler)", true),
        ("for item in []; end;", "work()", false),
        ("case value; in [x]; end;", "consume(x)", false),
        ("", "case value; in [x]; consume(x); end", false),
        ("", "case value; when 1; work(); end", true),
        ("/(?<name>x)/ =~ input;", "work()", false),
        ("", "/(?<name>x)/ =~ input", false),
        (
            "",
            "begin; work(); rescue => error; consume(error); end",
            false,
        ),
        ("", "value => [x]; consume(x)", false),
        ("", "x = 1; consume(x:)", false),
    ] {
        let source = format!("{prefix} Given('first') {{ {body} }}; Then('second') {{ {body} }}");
        assert_handler_outcome(&source, 2, trusted);
    }
}

/// Non-call constant receivers must not trigger repeated dependency-graph searches.
#[test]
fn ruby_non_registration_constant_calls_scale_with_loaded_sources() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..500 {
        let source = if index == 499 {
            "CONFIG = 1".to_owned()
        } else {
            format!("require_relative 'p{}'", index + 1)
        };
        fs::write(dir.path().join(format!("p{index}.rb")), source).unwrap();
    }
    fs::write(
        dir.path().join("steps.rb"),
        format!(
            "require_relative 'p0'; {}; Given('first') {{ work() }}; Then('second') {{ work() }}",
            "CONFIG.fetch;".repeat(2000)
        ),
    )
    .unwrap();
    // The wall-clock cap guards quadratic search growth: the 500-file chain stays linear even
    // with the per-edge request evidence the mixin composition proof records.
    let output = project_command(dir.path(), "*.rb")
        .timeout(std::time::Duration::from_secs(20))
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "non-call scaling exceeded its budget or failed"
    );
    let rows = records(output.stdout);
    assert_discovery(&rows, 2, false, "non-call scaling");
    assert_handler_finding(&Value::Array(rows), true, "non-call scaling");
}

/// Unicode decoding affects matcher identity, while uncertain literals never gain findings.
#[test]
fn ruby_unicode_escape_matcher_outcomes() {
    for (raw, literal, rule) in [
        (r#""the \uff21 panel""#, "the A panel", "normalized-matcher"),
        (
            r#""the \u{ff21} panel""#,
            "the A panel",
            "normalized-matcher",
        ),
        (
            r#""the \u{1f600 41} panel""#,
            "the 😀A panel",
            "duplicate-matcher",
        ),
        (r#""the \u0041 panel""#, "the A panel", "duplicate-matcher"),
        (r#"'the \u0041 panel'"#, "the A panel", "none"),
        (r#""the \\u0041 panel""#, "the A panel", "none"),
    ] {
        let source = format!("Given({raw}) {{ first() }}; Then('{literal}') {{ second() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), 2, false, &source);
        for candidate in ["normalized-matcher", "duplicate-matcher"] {
            assert_eq!(
                rows.as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["rule"] == candidate),
                rule == candidate,
                "{source}"
            );
        }
    }
    for raw in [
        r#""\uD800""#,
        r#""\u{110000}""#,
        r#""\u123""#,
        r#""\u{41""#,
        r#""\u{zz}""#,
        r#""\u0041#{value}""#,
    ] {
        let (_, rows, _) = analyze(
            &format!("Given({raw}) {{ first() }}; Then('A') {{ second() }}"),
            &[],
        );
        assert_eq!(
            rows.as_array().unwrap().last().unwrap()["corpus"]["incomplete"],
            true
        );
        assert!(!rows
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["rule"] == "normalized-matcher" || r["rule"] == "duplicate-matcher"));
    }
}

/// Checks invalid syntax and Unicode tokens emit precise diagnostics, preserve independent definitions, and withdraw unsafe provider authority.
#[test]
fn ruby_syntax_boundaries_report_invalid_tokens_without_hiding_valid_outcomes() {
    let invalid = [
        (
            "Given('same') { first() }; Then('same') { second() }\nend",
            "steps.rb:2:1: Ruby source contains syntax errors",
            2,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven(\"\\u{110000}\") { work() }",
            "steps.rb:2:8: Ruby source contains syntax errors",
            2,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven('other') { value = \"\\uD800\"; work(value) }",
            "steps.rb:2:27: Ruby source contains syntax errors",
            3,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven('other') { value = /\\u{0000041}/; work(value) }",
            "steps.rb:2:27: Ruby source contains syntax errors",
            3,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven('other') { value = %Q{\\u{zz}}; work(value) }",
            "steps.rb:2:26: Ruby source contains syntax errors",
            2,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven('other') { value = :\"\\u{110000}\"; work(value) }",
            "steps.rb:2:28: Ruby source contains syntax errors",
            3,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nvalue = (",
            "steps.rb:2:10: Ruby source contains syntax errors",
            2,
        ),
        // Ruby 4.0 rejects a regex literal whose class opens with an unescaped `]`, in any position.
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven('other') { value = /[]a]/; work(value) }",
            "steps.rb:2:26: Ruby source contains syntax errors",
            3,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven(/\\Avalue []a]\\z/) { work() }",
            "steps.rb:2:7: Ruby source contains syntax errors",
            3,
        ),
        (
            "Given('same') { first() }; Then('same') { second() }\nGiven('other') { value = %r{[]a]}; work(value) }",
            "steps.rb:2:26: Ruby source contains syntax errors",
            3,
        ),
    ];
    for (source, diagnostic, definitions) in invalid {
        for flag in ["--fail-on-unparseable", "--fail-on-incomplete"] {
            let (exit, rows, stderr) = analyze(source, &[flag]);
            assert_eq!(exit, 2, "{flag}: {source}: {stderr}");
            assert_discovery(rows.as_array().unwrap(), definitions, true, source);
            assert!(stderr.contains(diagnostic), "{source}: {stderr}");
            assert_eq!(
                rows.as_array()
                    .unwrap()
                    .iter()
                    .filter(|row| row["rule"] == "duplicate-matcher")
                    .count(),
                1,
                "{source}"
            );
        }
    }

    for source in [
        r#"Given("\u0041") { work() }"#,
        r#"Given("\u{41 1f600}") { work() }"#,
        r#"Given("\u{ 41 }") { work() }"#,
        r#"Given("\u{10ffff}") { work() }"#,
        r#"Given('literal') { value = '\u{110000}'; work(value) }"#,
        r#"Given('literal') { value = %q{\u{110000}}; work(value) }"#,
        r#"Given('literal') { value = "\\u{110000}"; work(value) }"#,
        r#"Given('receiver end') { (1..2).end }"#,
        r#"Given('literal') { value = /[^]a]/; work(value) }"#,
        r#"Given('literal') { value = /a(?#[]b])c/; work(value) }"#,
        r#"Given('literal') { value = /\c[]a]/; work(value) }"#,
        r#"Given('literal') { value = /a(?#t\)[]b])c/; work(value) }"#,
        r#"Given('literal') { value = Regexp.new('[]a]'); work(value) }"#,
        r#"Given('literal') { value = /#{1}[]a]/; work(value) }"#,
        "Given('literal') { value = /a # []b]\n/x; work(value) }",
    ] {
        for flag in ["--fail-on-unparseable", "--fail-on-incomplete"] {
            let (exit, rows, stderr) = analyze(source, &[flag]);
            assert_eq!(exit, 0, "{flag}: {source}: {stderr}");
            assert_discovery(rows.as_array().unwrap(), 1, false, source);
            assert!(!stderr.contains("Ruby source contains syntax errors"));
        }
    }

    for (invalid, diagnostic) in [
        ("end", "provider.rb:2:1: Ruby source contains syntax errors"),
        (
            r#"value = "\u{110000}""#,
            "provider.rb:2:10: Ruby source contains syntax errors",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("provider.rb"),
            format!("ROOT_GIVEN = method(:Given)\n{invalid}\n"),
        )
        .unwrap();
        fs::write(
            directory.path().join("entry.rb"),
            "require_relative 'provider'\nROOT_GIVEN.call('same') { work() }\nROOT_GIVEN.call('other') { work() }\n",
        )
        .unwrap();
        let output = run_project(directory.path(), "entry.rb", &["--fail-on-unparseable"]);
        let stderr = String::from_utf8(output.stderr).unwrap();
        let rows = records(output.stdout);
        assert_eq!(output.status.code(), Some(2), "{invalid}: {stderr}");
        assert_discovery(&rows, 0, true, invalid);
        assert!(stderr.contains(diagnostic), "{invalid}: {stderr}");
        assert_handler_finding(&Value::Array(rows), false, invalid);
    }

    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("provider.rb"),
        "Given('same') { first() }\nThen('same') { second() }\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("entry.rb"),
        "require_relative 'provider'\nend\n",
    )
    .unwrap();
    let output = run_project(directory.path(), "entry.rb", &["--fail-on-unparseable"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let rows = records(output.stdout);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert_discovery(&rows, 0, true, &stderr);
    assert!(
        stderr.contains("entry.rb:2:1: Ruby source contains syntax errors"),
        "{stderr}"
    );

    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("provider.rb"),
        "ROOT_GIVEN = method(:Given)\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("entry.rb"),
        "require_relative 'provider'\nROOT_GIVEN.call('first') { work() }\nROOT_GIVEN.call('second') { work() }\n",
    )
    .unwrap();
    let output = run_project(directory.path(), "*.rb", &["--fail-on-incomplete"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let rows = records(output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_discovery(&rows, 2, false, &stderr);
    assert_handler_finding(&Value::Array(rows), true, &stderr);

    fs::write(directory.path().join("invalid.rb"), "end\n").unwrap();
    for flag in ["--fail-on-unparseable", "--fail-on-incomplete"] {
        let output = run_project(directory.path(), "*.rb", &[flag]);
        let stderr = String::from_utf8(output.stderr).unwrap();
        let rows = records(output.stdout);
        assert_eq!(output.status.code(), Some(2), "{flag}: {stderr}");
        assert_discovery(&rows, 0, true, &stderr);
        assert!(
            stderr.contains("invalid.rb:1:1: Ruby source contains syntax errors"),
            "{flag}: {stderr}"
        );
        assert_handler_finding(&Value::Array(rows), false, &stderr);
    }
}

/// Case folding must change usage without erasing the matcher flag boundary.
#[test]
fn ruby_ignorecase_literal_usage_and_uncertainty() {
    for (pattern, flags, step, complete, unused) in [
        ("a panel", "i", "A PANEL", true, 1),
        ("a panel", "i", "a panel", true, 0),
        ("a panel", "i", "unrelated", true, 2),
        ("^a panel$", "im", "A PANEL", true, 1),
        ("k", "i", "K", true, 1),
        ("s", "i", "ſ", true, 1),
        ("ss", "i", "ß", false, 1),
        ("fi", "i", "ﬁ", false, 1),
        ("FF", "i", "ﬀ", false, 1),
        ("fl", "i", "ﬂ", false, 1),
        ("st", "i", "ﬅ", false, 1),
        ("[s]s", "i", "ß", false, 1),
        ("s{2}", "i", "ß", false, 1),
        ("é", "i", "É", false, 1),
    ] {
        for literal in [
            format!("/{pattern}/{flags}"),
            format!("%r{{{pattern}}}{flags}"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(
                dir.path().join("steps.rb"),
                format!("Given({literal}) {{ first() }}\nThen(/{pattern}/) {{ second() }}"),
            )
            .unwrap();
            fs::write(
                dir.path().join("test.feature"),
                format!("Feature: Case\n Scenario: Usage\n  Given {step}\n"),
            )
            .unwrap();
            let rows =
                records(run_project(dir.path(), "*.rb", &["--features", "*.feature"]).stdout);
            assert_discovery(&rows, 2, !complete, &literal);
            assert_eq!(
                rows.iter()
                    .any(|r| r["rule"] == "unused-definition" && r["primary"]["line"] == 1),
                complete && unused == 2,
                "{literal}"
            );
            assert_eq!(
                rows.iter()
                    .filter(|r| r["rule"] == "unused-definition")
                    .count(),
                unused,
                "{literal}"
            );
            assert!(
                !rows
                    .iter()
                    .any(|r| r["rule"] == "normalized-matcher" || r["rule"] == "duplicate-matcher"),
                "{literal}"
            );
        }
    }
}

/// Structural evidence abstracts only immediate literal arguments, preserving every other effect.
#[test]
fn ruby_parameterization_final_outcome_matrix() {
    for (left, right, expected) in [
        ("page.theme('dark')", "page.theme('light')", true),
        ("page.theme \"dark\"", "page.theme \"light\"", true),
        ("page.theme(1)", "page.theme(2)", true),
        ("page.theme(1.5)", "page.theme(2.5)", true),
        (
            "page.theme('dark'); page.log(1)",
            "page.theme('light'); page.log(1)",
            true,
        ),
        ("page.theme('dark')", "page.reset('light')", false),
        ("page.theme('dark')", "other.theme('light')", false),
        ("page.theme('dark')", "page&.theme('light')", false),
        ("page.theme('dark')", "page.theme('light', 1)", false),
        ("page.theme('dark')", "page.theme(2)", false),
        ("page.theme(1)", "page.theme(2.0)", false),
        (
            "page.theme('dark'); page.log(1)",
            "page.log(1); page.theme('light')",
            false,
        ),
        ("page.theme(true)", "page.theme(false)", false),
        (
            "|page| page.theme('dark')",
            "|page| page.theme('light')",
            false,
        ),
        (
            "page.theme('dark'); page.log",
            "page.theme('light'); page.log",
            true,
        ),
        (
            "page.theme('dark'); page.log()",
            "page.theme('light'); page.log()",
            true,
        ),
        ("page.theme(:dark)", "page.theme(:light)", false),
        (
            "page.theme('dark') { assert_equal(1, value) }",
            "page.theme('light') { assert_equal(2, value) }",
            false,
        ),
        (
            "page.theme('dark') rescue fallback",
            "page.theme('light') rescue fallback",
            false,
        ),
        ("page.theme(value)", "page.theme(other)", false),
        (
            "page.theme('dark' + value)",
            "page.theme('light' + value)",
            false,
        ),
        (
            "page.theme(\"dark#{value}\")",
            "page.theme(\"light#{value}\")",
            false,
        ),
        (
            "page.theme('dark') if ready",
            "page.theme('light') if ready",
            false,
        ),
        (
            "value = 'dark'; page.theme(value)",
            "value = 'light'; page.theme(value)",
            false,
        ),
        ("page.theme { 'dark' }", "page.theme { 'light' }", false),
        (
            "page.theme(-> { 'dark' })",
            "page.theme(-> { 'light' })",
            false,
        ),
        (
            "page.theme(compute('dark'))",
            "page.theme(compute('light'))",
            false,
        ),
        ("theme('dark')", "theme('light')", true),
        (
            "expect(page.theme).to eq('dark')",
            "expect(page.theme).to eq('light')",
            false,
        ),
        (
            "page.theme('dark'); assert_equal(1, value)",
            "page.theme('light'); assert_equal(2, value)",
            false,
        ),
        (
            "page.theme('dark'); binding",
            "page.theme('light'); binding",
            false,
        ),
    ] {
        for (open, close) in [("{", "}"), ("do", "end")] {
            let source = format!("Given('switches to dark theme') {open} {left}; {close}\nGiven('switches to light theme') {open} {right}; {close}");
            let (_, rows, _) = analyze(&source, &[]);
            let rows = rows.as_array().unwrap();
            assert_eq!(
                rows.last().unwrap()["summary"]["definitionsAnalyzed"],
                2,
                "{source}"
            );
            assert_parameterization_outcome(rows, expected, &source);
        }
    }
}

/// The same matcher contract applies to both adapters, including the previously missed opposite.
#[test]
fn parameterization_matcher_boundaries_are_shared() {
    for (left, right, expected) in [
        ("switches to dark theme", "switches to light theme", true),
        ("the panel is enabled", "the panel is disabled", false),
        ("enable the panel", "disable the panel", false),
        ("enables the panel", "disables the panel", false),
        ("enabling the panel", "disabling the panel", false),
        ("the panel is shown", "the panel is not shown", false),
        (
            "the AI chatbot toggle button should be visible",
            "the AI chatbot window should be open",
            false,
        ),
        ("opens a door", "calculates an invoice", false),
    ] {
        for (extension, source) in [
            ("rb", format!("Given('{left}') {{ page.theme('dark') }}\nGiven('{right}') {{ page.theme('light') }}")),
            ("ts", format!("import {{ Given }} from '@cucumber/cucumber';\nGiven('{left}', () => {{ page.theme('dark'); }});\nGiven('{right}', () => {{ page.theme('light'); }});")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(format!("steps.{extension}")), &source).unwrap();
            let rows = records(run_project(dir.path(), &format!("*.{extension}"), &[]).stdout);
            assert_discovery(&rows, 2, false, &source);
            assert_parameterization_outcome(&rows, expected, &source);
        }
    }
}

/// Checks cross-file parameterization requires compatible captures and an enabled rule.
#[test]
fn ruby_parameterization_respects_capture_context_and_suppression() {
    for (capture, extra, expected) in [
        ("", vec![], true),
        ("page = :captured", vec![], false),
        ("", vec!["--rule", "parameterization-candidate=off"], false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        for (file, value) in [("a.rb", "dark"), ("b.rb", "light")] {
            fs::write(
                dir.path().join(file),
                format!(
                    "{capture}\nGiven('switches to {value} theme') {{ page.theme('{value}') }}"
                ),
            )
            .unwrap();
        }
        let rows = records(run_project(dir.path(), "*.rb", &extra).stdout);
        assert_discovery(&rows, 2, false, capture);
        assert_parameterization_outcome(&rows, expected, &format!("{capture}: {extra:?}"));
    }
}

/// Asserts parameterization presence while excluding exact and near handler findings.
fn assert_parameterization_outcome(rows: &[Value], expected: bool, context: &str) {
    for (rule, required) in [
        ("parameterization-candidate", expected),
        ("duplicate-handler", false),
        ("near-duplicate-step", false),
    ] {
        assert_eq!(
            rows.iter().any(|r| r["rule"] == rule),
            required,
            "{context}: {rule}"
        );
    }
}

/// Native capture semantics and encoding identity must survive matcher normalization.
#[test]
fn ruby_native_regex_normalization_outcomes() {
    for (left, right, finding, incomplete) in [
        (r"/(?<first>\d+)/", r"/(?<second>\d+)/", true, false),
        (r"/(?'first'\d+)/", r"/(?<second>\d+)/", true, false),
        (r"/(?<first>a)(b)/", r"/(a)(?:b)/", true, false),
        (r"/(?<x>a)(b)(c)/", r"/(a)(?:b)(?:c)/", true, false),
        (r"/(a)(?<x>b)(c)/", r"/(?:a)(b)(?:c)/", true, false),
        (r"/é(a)(?<x>b)/", r"/é(?:a)(b)/", true, false),
        (r"/a\ b/", r"/a b/", true, false),
        (r"/(?<first>a)(b)/", r"/(a)(b)/", false, false),
        (r"/(?<first>a)/", r"/(?<second>a)(c)/", false, false),
        (r"/\Aa\z/", r"/a/", false, false),
        (r"/a+/", r"/a/", false, false),
        (r"/a/u", r"/a/n", false, false),
        (r"/a/n", r"/a/", false, false),
        (r"/[(?<a>)]/", r"/[(?<b>)]/", false, false),
        (r"/[a[b](?<x>)]/", r"/[a[b](?<y>)]/", false, false),
        (r"/a\\ b/", r"/a b/", false, false),
        (r"/(?<x>a)\k<x>/", r"/(?<y>a)\k<y>/", false, true),
        (r"/(?<x>a)(?<x>b)/", r"/(?<y>a)(?<z>b)/", false, true),
    ] {
        let source = format!("Given({left}) {{ first() }}; Then({right}) {{ second() }}");
        let (_, rows, _) = analyze(&source, &[]);
        let rows = rows.as_array().unwrap();
        assert_discovery(rows, 2, incomplete, &source);
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "normalized-matcher"),
            finding,
            "{source}"
        );
        assert!(
            !rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            "{source}"
        );
    }
}

/// Checks native regex encoding semantics control unused findings and unsupported combinations remain incomplete.
#[test]
fn ruby_native_regex_usage_and_encoding_outcomes() {
    for (literal, step, complete, used) in [
        (r"/\Avalue \w+\z/u", "value abc", true, true),
        (r"/\Avalue \w+\z/u", "value 日本", true, false),
        (r"/\Avalue\z/n", "value", true, true),
        (r"/\Avalue\z/n", "other", true, false),
        (r"/\A.\z/n", "日", true, true),
        (r"/k/in", "K", true, true),
        (r"/日本/u", "日本", true, true),
        (r"/日本/n", "日本", false, false),
        (r"/value/e", "value", false, false),
        (r"/value/un", "value", false, false),
        (r"/\A(?<name>\d+)\z/", "123", true, true),
        (r"/\A(?'name'\d+)\z/", "１２３", true, false),
        (r"/\Aa\ b\z/", "a b", true, true),
        (r"/\Aa\ b\z/", "ab", true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("steps.rb"),
            format!("Given({literal}) {{ first() }}\nThen({literal}) {{ second() }}"),
        )
        .unwrap();
        fs::write(
            dir.path().join("test.feature"),
            format!("Feature: Native\n Scenario: Usage\n  Given {step}\n"),
        )
        .unwrap();
        let rows = records(run_project(dir.path(), "*.rb", &["--features", "*.feature"]).stdout);
        assert_discovery(&rows, 2, !complete, literal);
        assert!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            "{literal}"
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r["rule"] == "unused-definition")
                .count(),
            if complete && !used { 2 } else { 0 },
            "{literal}"
        );
    }
}

/// Writes each `(path, contents)` pair into a fresh temporary project root.
fn ruby_project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    for (path, contents) in files {
        ruby_write(directory.path(), path, contents);
    }
    directory
}

/// Prepares a temporary Ruby project and matcher window, then returns the JSONL outcome after requiring a final summary; `None` clears an inherited window override.
fn ruby_records_run(
    files: &[(&str, &str)],
    window: Option<usize>,
    extra: &[&str],
) -> (i32, Vec<Value>, String) {
    let directory = ruby_project(files);
    let mut command = ruby_cli(directory.path(), "*.rb");
    match window {
        Some(size) => command.env("CUKE_DEDUP_MATCHER_WINDOW", size.to_string()),
        None => command.env_remove("CUKE_DEDUP_MATCHER_WINDOW"),
    };
    let (code, rows, stderr) = ruby_jsonl(command, extra);
    assert!(
        rows.last().is_some_and(|row| row["type"] == "summary"),
        "exit {:?}: {stderr}",
        Some(code)
    );
    (code, rows, stderr)
}

/// Runs `steps` as `steps.rb` over the `usage.feature` scenario body `feature` with `extra`
/// arguments; returns the records and stderr.
fn ruby_usage_run(steps: &str, feature: &str, extra: &[&str]) -> (Vec<Value>, String) {
    let feature = format!("Feature: Usage\n{feature}");
    let arguments = [&["--features", "usage.feature"], extra].concat();
    let (_, rows, stderr) = ruby_records_run(
        &[("steps.rb", steps), ("usage.feature", &feature)],
        None,
        &arguments,
    );
    (rows, stderr)
}

/// Renders each `rule` finding as `path:line` of its primary followed by its related locations,
/// sorted, so assertions pin which step and definitions a finding names.
fn ruby_rule_locations(rows: &[Value], rule: &str) -> Vec<String> {
    let location = |value: &Value| format!("{}:{}", value["path"].as_str().unwrap(), value["line"]);
    let mut found: Vec<String> = rows
        .iter()
        .filter(|row| row["rule"] == rule)
        .map(|row| {
            let related = row["related"].as_array().unwrap().iter().map(location);
            std::iter::once(location(&row["primary"]))
                .chain(related)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    found.sort();
    found
}

/// Ruby `steps.rb` definitions over a `usage.feature` scenario body: complete analysis, and
/// exactly the expected `ambiguous-step` findings (feature step, then matching definitions) and
/// `unused-definition` findings (definition).
#[test]
fn ruby_usage_and_ambiguity_outcomes_for_concrete_outline_and_expression_steps() {
    const NO_TYPES: &str = "# no parameter types declared";
    let outline = |rows: &str| {
        format!(" Scenario Outline: Rows\n  Given I have <count> items\n  Then the user is here\n  Examples:\n   | count |\n{rows}")
    };
    let fallback = |types: &str| {
        format!("{types}\nGiven('I have {{quantity}} cucumber(s)') {{ count() }}\nThen('they are in my belly/stomach with {{mood}}') {{ verify() }}")
    };
    let declared = "ParameterType(name: 'quantity', regexp: /several|one/, transformer: ->(s) { s }); ParameterType(name: 'mood', regexp: /joy|grief/, transformer: ->(s) { s })";
    let wait = |types: &str| {
        format!("{types}\nGiven('I wait {{duration}}') {{ wait_duration() }}\nGiven('I wait for the page') {{ wait_for_page() }}")
    };
    let duration = |pattern: &str| {
        format!("ParameterType(name: 'duration', regexp: /{pattern}/, transformer: ->(s) {{ s }})")
    };
    let concrete = "Given('a user named {word}') { make_user() }\nGiven(/^a user named .+$/) { make_other_user() }";
    let insensitive =
        "Given('I have {int} items') { count() }\nThen(/^THE USER IS HERE$/i) { verify() }";
    let sensitive =
        "Given('I have {int} items') { count() }\nThen(/^THE USER IS HERE$/) { verify() }";
    let expression = "Given('I have {int} cucumber(s)') { count() }\nThen('they are in my belly/stomach') { verify() }";
    let cases: Vec<(String, String, &[&str], &[&str])> = vec![
        // A concrete step matched by two definitions is one ambiguity and uses both.
        (concrete.into(), " Scenario: S\n  Given a user named Ada\n".into(), &["usage.feature:3 steps.rb:1 steps.rb:2"], &[]),
        (concrete.into(), " Scenario: S\n  Given a stranger named Ada\n".into(), &[], &["steps.rb:1", "steps.rb:2"]),
        // Expanded outline rows and a Ruby `/i` regex mark usage. The original wording `EXISTS`
        // contains `st`, which the documented Ruby `i` subset excludes (Unicode ligature folding).
        (insensitive.into(), outline("   | 2 |\n"), &[], &[]),
        (sensitive.into(), outline("   | 2 |\n"), &[], &["steps.rb:2"]),
        (insensitive.into(), outline("   | two |\n"), &[], &["steps.rb:1"]),
        // Optional `(s)` and alternative `belly/stomach` text in a plain Cucumber Expression.
        (expression.into(), " Scenario: S\n  Given I have 2 cucumbers\n  Then they are in my stomach\n".into(), &[], &[]),
        (expression.into(), " Scenario: S\n  Given I have 1 cucumber\n  Then they are in my belly\n".into(), &[], &[]),
        (expression.into(), " Scenario: S\n  Given I have 2 cucumberz\n  Then they are in my liver\n".into(), &[], &["steps.rb:1", "steps.rb:2"]),
        // Declared `ParameterType`s make the custom-parameter fallback exact while keeping its
        // optional and alternative text, so a step outside that text is unused.
        (fallback(declared), " Scenario: S\n  Given I have several cucumbers\n  Then they are in my stomach with joy\n".into(), &[], &[]),
        (fallback(declared), " Scenario: S\n  Given I have one cucumber\n  Then they are in my belly with grief\n".into(), &[], &[]),
        (fallback(declared), " Scenario: S\n  Given I have several cucumberz\n  Then they are in my liver with joy\n".into(), &[], &["steps.rb:2", "steps.rb:3"]),
        // An undeclared `{duration}` cannot prove ambiguity (its usage half is vacuous: every
        // non-exact matcher counts as used); a declared type that accepts the same steps proves
        // the ambiguity, and one that rejects them is unused.
        (wait(NO_TYPES), " Scenario: S\n  Given I wait for the page\n  Given I wait 3 seconds\n".into(), &[], &[]),
        (wait(&duration(r"for the page|\d+ seconds")), " Scenario: S\n  Given I wait for the page\n  Given I wait 3 seconds\n".into(), &["usage.feature:3 steps.rb:2 steps.rb:3"], &[]),
        (wait(&duration(r"\d+ minutes")), " Scenario: S\n  Given I wait for the page\n  Given I wait 3 seconds\n".into(), &[], &["steps.rb:2"]),
    ];
    for (steps, feature, ambiguous, unused) in cases {
        let (rows, stderr) = ruby_usage_run(&steps, &feature, &[]);
        assert_eq!(stderr, "", "{steps}\n{feature}");
        assert_eq!(
            rows.last().unwrap()["corpus"]["incomplete"],
            false,
            "{steps}"
        );
        assert_eq!(
            ruby_rule_locations(&rows, "ambiguous-step"),
            ambiguous,
            "{steps}\n{feature}"
        );
        assert_eq!(
            ruby_rule_locations(&rows, "unused-definition"),
            unused,
            "{steps}\n{feature}"
        );
    }
}

/// Ruby outline ambiguities are reported once per template step and match set: repeated rows with
/// one match set collapse, disjoint match sets stay separate, and concrete steps stay per line.
#[test]
fn ruby_outline_ambiguities_group_by_template_location_and_match_set() {
    let items =
        "Given('I have {int} items') { first() }\nGiven(/^I have \\d+ items$/) { second() }";
    let values = "Given('value {int}') { first() }\nGiven(/^value \\d+$/) { second() }\nGiven(/^value 1$/) { third() }";
    let outline = |step: &str, rows: &str| {
        format!(" Scenario Outline: Rows\n  Given {step}\n  Examples:\n   | count |\n{rows}")
    };
    let cases: [(&str, String, &[&str], usize); 5] = [
        (
            items,
            outline("I have <count> items", "   | 1 |\n   | 2 |\n   | 3 |\n"),
            &["usage.feature:3 steps.rb:1 steps.rb:2"],
            3,
        ),
        // Control: the same matches from two concrete lines are two findings.
        (
            items,
            " Scenario: S\n  Given I have 1 items\n  Given I have 2 items\n".into(),
            &[
                "usage.feature:3 steps.rb:1 steps.rb:2",
                "usage.feature:4 steps.rb:1 steps.rb:2",
            ],
            2,
        ),
        // Row 1 also matches `/^value 1$/`, so the template carries two match sets.
        (
            values,
            outline("value <count>", "   | 1 |\n   | 2 |\n"),
            &[
                "usage.feature:3 steps.rb:1 steps.rb:2",
                "usage.feature:3 steps.rb:1 steps.rb:2 steps.rb:3",
            ],
            2,
        ),
        (
            values,
            outline("value <count>", "   | 2 |\n   | 3 |\n"),
            &["usage.feature:3 steps.rb:1 steps.rb:2"],
            2,
        ),
        (
            values,
            outline("value <count>", "   | 1 |\n   | 1 |\n"),
            &["usage.feature:3 steps.rb:1 steps.rb:2 steps.rb:3"],
            2,
        ),
    ];
    for (steps, feature, ambiguous, feature_steps) in cases {
        let (rows, stderr) = ruby_usage_run(steps, &feature, &[]);
        assert_eq!(stderr, "", "{feature}");
        let summary = &rows.last().unwrap()["summary"];
        assert_eq!(summary["featureStepsAnalyzed"], feature_steps, "{feature}");
        assert_eq!(
            ruby_rule_locations(&rows, "ambiguous-step"),
            ambiguous,
            "{feature}"
        );
    }
}

/// The Ruby duplication summary counts only duplication rules: error-severity `ambiguous-step` and
/// `unused-definition` findings neither add definitions nor rules, and a suite with zero
/// definitions reports 0% and passes the default 0% threshold.
#[test]
fn ruby_duplication_threshold_excludes_correctness_and_usage_findings() {
    let steps = "Given('I click save') { page.click('save') }\nGiven('I click cancel') { page.click('cancel') }\nGiven('the cart is open') { open_cart() }\nWhen('the cart is open') { show_cart() }\nThen('a user named {word}') { make_user() }\nThen(/^a user named .+$/) { make_other_user() }\nThen('never used') { nothing() }";
    let feature = " Scenario: S\n  Given I click save\n  Given I click cancel\n  Given the cart is open\n  Then a user named Ada\n";
    let errors = [
        "--rule",
        "unused-definition=error",
        "--rule",
        "parameterization-candidate=error",
    ];
    let (rows, _) = ruby_usage_run(steps, feature, &errors);
    let mut contributions: Vec<_> = rows
        .iter()
        .filter(|row| row["type"] == "finding")
        .map(|row| {
            assert_eq!(row["severity"], "error", "{row}");
            let rule = row["rule"].as_str().unwrap();
            (
                rule.to_owned(),
                row["contributesToThreshold"].as_bool().unwrap(),
            )
        })
        .collect();
    contributions.sort();
    contributions.dedup();
    assert_eq!(
        contributions,
        [
            ("ambiguous-step".to_owned(), false),
            ("duplicate-matcher".to_owned(), true),
            ("parameterization-candidate".to_owned(), true),
            ("unused-definition".to_owned(), false),
        ]
    );
    // Lines 1-4 are duplicated; the ambiguity-only lines (5, 6) and the unused definition (7)
    // would raise 4 to 7. Keyword-agnostic matching makes lines 3 and 4 ambiguous too.
    for (rule, expected) in [
        ("duplicate-matcher", &["steps.rb:3 steps.rb:4"][..]),
        ("parameterization-candidate", &["steps.rb:1 steps.rb:2"]),
        (
            "ambiguous-step",
            &[
                "usage.feature:5 steps.rb:3 steps.rb:4",
                "usage.feature:6 steps.rb:5 steps.rb:6",
            ],
        ),
        ("unused-definition", &["steps.rb:7"]),
    ] {
        assert_eq!(ruby_rule_locations(&rows, rule), expected, "{rule}");
    }
    let duplication = &rows.last().unwrap()["summary"]["duplication"];
    ruby_assert_pointers(
        duplication,
        &[
            ("/duplicatedDefinitions", 4.into()),
            ("/totalDefinitions", 7.into()),
            ("/percentage", (4_f64 / 7_f64 * 100.0).into()),
            ("/passed", false.into()),
            (
                "/rules",
                serde_json::json!(["duplicate-matcher", "parameterization-candidate"]),
            ),
        ],
    );
    let (rows, stderr) = ruby_usage_run("# no step definitions\n", feature, &[]);
    assert!(stderr.contains("produced 0 definitions"), "{stderr}");
    assert_eq!(
        rows.last().unwrap()["summary"]["duplication"],
        serde_json::json!({"threshold": 0.0, "duplicatedDefinitions": 0, "totalDefinitions": 0, "percentage": 0.0, "passed": true, "rules": []})
    );
}

/// Checks reordered or repeated equivalent regex flags retain exact matcher identity across literal forms.
#[test]
fn ruby_native_regex_flag_order_is_not_identity() {
    for (left, right) in [
        ("/panel/im", "/panel/mi"),
        ("/panel/iu", "/panel/uii"),
        ("%r{panel}im", "/panel/mi"),
    ] {
        let source = format!("Given({left}) {{ first() }}; Then({right}) {{ second() }}");
        let (_, rows, _) = analyze(&source, &[]);
        let rows = rows.as_array().unwrap();
        assert_discovery(rows, 2, false, &source);
        assert!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            "{source}"
        );
        assert!(
            !rows.iter().any(|r| r["rule"] == "normalized-matcher"),
            "{source}"
        );
    }
}

/// Native Ruby flags remain part of duplicate-matcher outcomes even when a shared handler makes
/// the pair a candidate through the handler path.
#[test]
fn ruby_native_regex_flags_preserve_duplicate_matcher_outcomes() {
    for (left, right, duplicate) in [
        ("/panel/u", "/panel/n", false),
        ("/panel/n", "/panel/", false),
        ("/panel/im", "/panel/mii", true),
        ("/panel/", "/panel/", true),
    ] {
        let source = format!("Given({left}) {{ shared() }}; Then({right}) {{ shared() }}");
        let (_, rows, _) = analyze(&source, &[]);
        let rows = rows.as_array().unwrap();
        assert_discovery(rows, 2, false, &source);
        assert_eq!(
            rows.iter().any(|row| row["rule"] == "duplicate-matcher"),
            duplicate,
            "{source}"
        );
    }
}

/// Checks finalization withdraws cross-file registrations after ownership changes while closed helper controls retain findings.
#[test]
fn frontend_finalization_outcomes_preserve_cross_file_registry_authority() {
    for effect in [
        "def Given(*args); end",
        "eval(code)",
        "module Local; def Given(*args); end; end\nextend Local",
    ] {
        for reversed in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let names = if reversed {
                ("z.rb", "a.rb")
            } else {
                ("a.rb", "z.rb")
            };
            fs::write(
                root.path().join(names.0),
                "Given('same') { verify() }; Then('same') { verify() }",
            )
            .unwrap();
            fs::write(root.path().join(names.1), effect).unwrap();
            let output = run_project(root.path(), "*.rb", &["--fail-on-incomplete"]);
            let rows = records(output.stdout);
            assert_discovery(&rows, 0, true, effect);
            assert_eq!(output.status.code(), Some(2));
            assert!(!rows.iter().any(|row| row["rule"] == "duplicate-matcher"));
        }
    }
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("steps.rb"),
        "Given('same') { verify() }; Then('same') { verify() }",
    )
    .unwrap();
    fs::write(
        root.path().join("helper.rb"),
        "module Local; def Given(*args); end; end",
    )
    .unwrap();
    let rows = project_records(root.path());
    assert_discovery(&rows, 2, false, "closed helper");
    assert!(rows.iter().any(|row| row["rule"] == "duplicate-matcher"));
}

const ASSERTION_PROVIDER: &str = "module Assertions; def self.expect(actual); actual; end; end";

/// Creates a loaded assertion-provider fixture with optional configured assertion-module trust.
fn assertion_project(provider: &str, source: &str, trusted: bool) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("assertions.rb"), provider).unwrap();
    fs::write(
        root.path().join("steps.rb"),
        format!("require_relative 'assertions'\n{source}"),
    )
    .unwrap();
    fs::write(
        root.path().join(".cuke-dedup.json"),
        if trusted {
            r#"{"assertionModules":["./assertions"]}"#
        } else {
            "{}"
        },
    )
    .unwrap();
    root
}

/// Checks configured assertion contradictions and unconfigured ordinary-call controls.
#[test]
fn ruby_configured_assertion_evidence_preserves_value_polarity_and_ordinary_calls() {
    for trusted in [false, true] {
        for (left, right, parameterized) in [
            (
                "Assertions.expect(page).to_be('dark')",
                "Assertions.expect(page).to_be('light')",
                false,
            ),
            (
                "Assertions.expect(page).to_be('dark')",
                "Assertions.expect(other).to_be('dark')",
                false,
            ),
            (
                "Assertions.expect(page).to_be('dark')",
                "Assertions.expect(page).not.to_be('dark')",
                false,
            ),
            (
                "wrap { Assertions.expect(page).to_be('dark') }",
                "wrap { Assertions.expect(page).to_be('light') }",
                false,
            ),
            (
                "wrap { Assertions.expect(page).to_be('dark') }",
                "wrap { Assertions.expect(page).not.to_be('dark') }",
                false,
            ),
            ("store.write('dark')", "store.write('light')", true),
        ] {
            let source = format!(
                "Given('the theme is dark') {{ {left} }}; Then('the theme is light') {{ {right} }}"
            );
            let root = assertion_project(ASSERTION_PROVIDER, &source, trusted);
            let rows = records(run_project(root.path(), "steps.rb", &[]).stdout);
            assert_discovery(&rows, 2, false, &source);
            // Without trust the provider is an ordinary callable: a pair that differs only in a
            // literal, inline or inside a callback, is parameterization material; subjects
            // and polarity still separate the handlers.
            assert_parameterization_outcome(
                &rows,
                parameterized
                    || (!trusted
                        && left.contains("'dark'")
                        && left.replace("'dark'", "'light'") == right),
                &format!("trusted={trusted}: {source}"),
            );
        }
        for body in [
            "wrap { Assertions.expect(page).to_be('ready') }",
            "Assertions.expect(page).to_be_visible",
        ] {
            let source = format!("Given('one') {{ {body} }}; Then('two') {{ {body} }}");
            let root = assertion_project(ASSERTION_PROVIDER, &source, trusted);
            let rows = project_records(root.path());
            assert_discovery(&rows, 2, false, body);
            assert!(rows.iter().any(|row| row["rule"] == "duplicate-handler"));
        }
        for (expected, incomplete) in [("'ready'", false), ("UNKNOWN", trusted)] {
            let source = format!("Given('one') {{ Assertions.expect(page).to_be({expected}) }}; Then('two') {{ Assertions.expect(page).to_be({expected}) }}");
            let root = assertion_project(ASSERTION_PROVIDER, &source, trusted);
            let rows = project_records(root.path());
            assert_discovery(&rows, 2, false, &source);
            assert_eq!(
                rows.iter().any(|row| row["rule"] == "duplicate-handler"),
                !incomplete,
                "trusted={trusted}: {source}"
            );
        }
    }
}

/// Checks provider trust across imports, mutations, and source ownership.
#[test]
fn ruby_assertion_provider_authority_matrix() {
    for (provider, before, after, trusted) in [
        (ASSERTION_PROVIDER, "", "", true),
        (ASSERTION_PROVIDER, "Alias = Assertions", "", true),
        (ASSERTION_PROVIDER, "", "Alias = Assertions", true),
        (ASSERTION_PROVIDER, "module Assertions; end", "", false),
        (ASSERTION_PROVIDER, "mod.define_singleton_method(:expect) { other }", "", false),
        (ASSERTION_PROVIDER, "mod.alias_method(:expect, :other)", "", false),
        (ASSERTION_PROVIDER, "mod.remove_method(:expect)", "", false),
        ("module Assertions; def self.expect(actual); actual; end; alias_method :expect, :other; end", "", "", false),
        ("module Assertions; if active; def self.expect(actual); actual; end; end; end", "", "", false),
        ("module Assertions; class Nested; def self.expect(actual); actual; end; end; end", "", "", false),
        ("module Assertions; def self.expect(actual); def self.expect(value); value; end; actual; end; end", "", "", false),
        ("module Assertions; def self.expect(actual); self.define_singleton_method(:expect) { other }; actual; end; end", "", "", false),
        ("module Assertions; def self.expect(actual); self.send(:alias_method, :expect, :other); actual; end; end", "", "", false),
    ] {
        let source = format!("{before}\nGiven('one') {{ Assertions.expect(page).to_be(UNKNOWN) }}; Then('two') {{ Assertions.expect(page).to_be(UNKNOWN) }}\n{after}");
        let root = assertion_project(provider, &source, true);
        let rows = project_records(root.path());
        assert_discovery(&rows, 2, provider.contains("alias_method"), &format!("{provider}: {source}"));
        assert_eq!(rows.iter().any(|row| row["rule"] == "duplicate-handler"), !trusted, "{provider}: {source}");
    }
    for body in [
        "Assertions.expect.to_be('ready')",
        "Assertions.expect(page, options).to_be('ready')",
        "Assertions.expect(page).to_be()",
        "Assertions.expect(page).to_be('ready', 'extra')",
        "Assertions.expect(page).to_be_visible('extra')",
        "wrap { |value| Assertions.expect(value).to_be('ready') }",
        "Assertions.expect(page).to_be(*values)",
        "Assertions.expect(page).to_be(@expected)",
        "Assertions.expect(page).to_be($expected)",
        "Assertions.expect(page).to_be(@@expected)",
        "Assertions.expect(page).to_be(self)",
        "Assertions.expect(page).to_be(1 + 2)",
        "Assertions.expect(page).to_be([1, @expected])",
    ] {
        let source = format!("Given('one') {{ {body} }}; Then('two') {{ {body} }}");
        let root = assertion_project(ASSERTION_PROVIDER, &source, true);
        let rows = project_records(root.path());
        assert_discovery(&rows, 2, false, body);
        assert!(
            !rows.iter().any(|row| row["rule"] == "duplicate-handler"),
            "{body}"
        );
    }
    let source = "Given('one') { Assertions.expect(page).to_be(UNKNOWN) }; Then('two') { Assertions.expect(page).to_be(UNKNOWN) }\nrequire_relative 'assertions'";
    let root = assertion_project(ASSERTION_PROVIDER, source, true);
    fs::write(root.path().join("steps.rb"), source).unwrap();
    let rows = project_records(root.path());
    assert_discovery(&rows, 2, false, "load after registrations");
    assert!(rows.iter().any(|row| row["rule"] == "duplicate-handler"));
    for name in ["Object", "Kernel", "Module", "Cucumber"] {
        let provider = ASSERTION_PROVIDER.replace("Assertions", name);
        let source = format!("Given('one') {{ {name}.expect(page).to_be(UNKNOWN) }}; Then('two') {{ {name}.expect(page).to_be(UNKNOWN) }}");
        let root = assertion_project(&provider, &source, true);
        let rows = project_records(root.path());
        assert_discovery(&rows, 2, false, name);
        assert!(
            rows.iter().any(|row| row["rule"] == "duplicate-handler"),
            "{name}"
        );
    }
}

/// Checks assertion values across literal syntax and ignored comments.
#[test]
fn ruby_assertion_literal_and_comment_matrix() {
    for matcher in ["to_be", "to_equal", "equal_to", "to_have_class"] {
        for (expected, incomplete) in [
            ("'ready'", false),
            ("1", false),
            ("1.5", false),
            ("true", false),
            ("false", false),
            ("nil", false),
            (":ready", false),
            ("[1, 'ready']", false),
            ("{ready: [1, true]}", false),
            ("@expected", true),
            ("$expected", true),
            ("@@expected", true),
            ("self", true),
            ("[1, UNKNOWN]", true),
            ("1 + 2", true),
        ] {
            let body = format!("Assertions.expect(page).{matcher}({expected})");
            let source = format!("Given('one') {{ {body} }}; Then('two') {{ {body} }}");
            let root = assertion_project(ASSERTION_PROVIDER, &source, true);
            let rows = project_records(root.path());
            assert_discovery(&rows, 2, false, &body);
            assert_eq!(
                rows.iter().any(|r| r["rule"] == "duplicate-handler"),
                !incomplete,
                "{body}"
            );
        }
    }
    let body = "Assertions.expect(
# subject
page).to_be(
# expected
'ready')";
    let source = format!("Given('one') {{ {body} }}; Then('two') {{ {body} }}");
    let root = assertion_project(ASSERTION_PROVIDER, &source, true);
    let rows = project_records(root.path());
    assert_discovery(&rows, 2, false, body);
    assert!(rows.iter().any(|r| r["rule"] == "duplicate-handler"));
}

/// Checks unavailable assertion proofs retain independent matcher and handler findings while reporting graph incompleteness.
#[test]
fn ruby_unavailable_assertion_proof_preserves_independent_handlers() {
    for support in [
        "def broken(",
        "require_relative 'loop'
",
        "",
    ] {
        let root = assertion_project(
            ASSERTION_PROVIDER,
            "Given('same') { work() }; Then('same') { work() }; Then('other') { work() }",
            true,
        );
        fs::write(root.path().join("loop.rb"), support).unwrap();
        let output = run_project(root.path(), "*.rb", &["--fail-on-incomplete"]);
        let rows = records(output.stdout);
        assert_discovery(&rows, 3, !support.is_empty(), support);
        assert!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            "{support}"
        );
        assert!(
            rows.iter().any(|r| r["rule"] == "duplicate-handler"),
            "{support}"
        );
        assert_eq!(
            output.status.code(),
            Some(if support.is_empty() { 1 } else { 2 })
        );
    }
}

/// Checks that only relevant preceding loads grant assertion authority.
#[test]
fn ruby_assertion_proof_relevance_matches_the_load_contract() {
    for (load, configured, cycle, incomplete) in [
        (
            "require_relative 'assertions'",
            "./assertions",
            false,
            false,
        ),
        ("require './assertions'", "./assertions", false, false),
        (
            "require_relative 'assertions'",
            "./ts-fixtures",
            true,
            false,
        ),
        ("require_relative 'assertions'", "./assertions", true, true),
    ] {
        let source = format!("{load}\nGiven('one') {{ Assertions.expect(page).to_be(UNKNOWN) }}; Then('two') {{ Assertions.expect(page).to_be(UNKNOWN) }}");
        let root = assertion_project(ASSERTION_PROVIDER, &source, true);
        fs::write(root.path().join("steps.rb"), &source).unwrap();
        fs::write(
            root.path().join(".cuke-dedup.json"),
            format!(r#"{{"assertionModules":["{configured}"]}}"#),
        )
        .unwrap();
        fs::write(
            root.path().join("loop.rb"),
            if cycle { "require_relative 'loop'" } else { "" },
        )
        .unwrap();
        let output = run_project(root.path(), "*.rb", &["--fail-on-incomplete"]);
        let rows = records(output.stdout);
        assert_discovery(&rows, 2, incomplete, &source);
        let trusted = configured == "./assertions" && !cycle;
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-handler"),
            !trusted,
            "{source}: cycle={cycle}"
        );
        assert_eq!(
            output.status.code(),
            Some(if incomplete {
                2
            } else if trusted {
                0
            } else {
                1
            })
        );
    }
}

/// A configured project-relative assertion provider matches the resolved load target even when
/// the source imports that provider by its shorter load-path request.
#[test]
fn ruby_assertion_module_paths_match_resolved_load_targets() {
    for (load, configured, first, second, duplicate) in [
        (
            "require 'assertions'",
            "lib/assertions",
            "'ready'",
            "'ready'",
            true,
        ),
        (
            "require 'assertions'",
            "lib/assertions",
            "'ready'",
            "'waiting'",
            false,
        ),
        (
            "require 'assertions'",
            "lib/assertions",
            "UNKNOWN",
            "UNKNOWN",
            false,
        ),
        (
            "require 'assertions'",
            "lib/other",
            "UNKNOWN",
            "UNKNOWN",
            true,
        ),
        (
            "require 'assertions'",
            "assertions",
            "'ready'",
            "'ready'",
            true,
        ),
        (
            "require_relative '~local/assertions'",
            "~local/assertions.rb",
            "'ready'",
            "'ready'",
            true,
        ),
        (
            "require_relative '~local/assertions'",
            "~local/assertions.rb",
            "UNKNOWN",
            "UNKNOWN",
            false,
        ),
        (
            "require_relative 'lib/assertions'",
            "lib/assertions",
            "'ready'",
            "'ready'",
            true,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let directory = if load.contains("~local/") {
            "~local"
        } else {
            "lib"
        };
        let library = root.path().join(directory);
        fs::create_dir(&library).unwrap();
        fs::write(library.join("assertions.rb"), ASSERTION_PROVIDER).unwrap();
        fs::write(
            library.join("other.rb"),
            "module Other; def self.expect(actual); actual; end; end",
        )
        .unwrap();
        let source = format!(
            "{load}\nGiven('one') {{ Assertions.expect(page).to_be({first}) }}; Then('two') {{ Assertions.expect(page).to_be({second}) }}"
        );
        fs::write(root.path().join("steps.rb"), &source).unwrap();
        fs::write(
            root.path().join(".cuke-dedup.json"),
            serde_json::json!({
                "rubyLoadPaths": [directory],
                "assertionModules": [configured],
                "rules": { "unused-definition": "off" }
            })
            .to_string(),
        )
        .unwrap();
        let rows = records(run_project(root.path(), "steps.rb", &[]).stdout);
        assert_discovery(&rows, 2, false, &source);
        assert_eq!(
            rows.iter().any(|row| row["rule"] == "duplicate-handler"),
            duplicate,
            "configured={configured}: {source}"
        );
    }
}

/// Checks reflective provider access removes immediate authority and preserves the expected deferred discovery boundaries.
#[test]
fn ruby_reflective_provider_access_removes_assertion_authority() {
    for (effect, deferred_incomplete) in [
        ("Object.const_get(:Assertions)", false),
        ("Object.const_get('Assertions')", false),
        ("Object.const_get(name)", false),
        ("Object.const_set(:Assertions, Other)", false),
        ("Object.send(:remove_const, :Assertions)", true),
        ("Object.public_send(:const_get, 'Assertions')", true),
        ("Object.send(:send, :const_get, :Assertions)", true),
    ] {
        for deferred in [false, true] {
            let mutation = if deferred {
                format!("Given('mutation') {{ {effect} }}")
            } else {
                effect.into()
            };
            let source = format!("Given('one') {{ Assertions.expect(page).to_be(UNKNOWN) }}; Then('two') {{ Assertions.expect(page).to_be(UNKNOWN) }}\n{mutation}");
            let root = assertion_project(ASSERTION_PROVIDER, &source, true);
            let rows = project_records(root.path());
            assert_discovery(
                &rows,
                if deferred { 3 } else { 0 },
                !deferred || deferred_incomplete,
                &source,
            );
            assert_eq!(
                rows.iter().any(|r| r["rule"] == "duplicate-handler"),
                deferred,
                "{source}"
            );
        }
    }
}

/// Checks unsupported assertion chains remain ordinary comparable handler calls.
#[test]
fn ruby_unsupported_assertion_chains_preserve_ordinary_handler_findings() {
    for chain in ["not(1).", "other.", &"not.".repeat(17)] {
        let body = format!("Assertions.expect(page).{chain}to_be(UNKNOWN)");
        let source = format!("Given('one') {{ {body} }}; Then('two') {{ {body} }}");
        let root = assertion_project(ASSERTION_PROVIDER, &source, true);
        let rows = project_records(root.path());
        assert_discovery(&rows, 2, false, &source);
        assert!(
            rows.iter().any(|r| r["rule"] == "duplicate-handler"),
            "{chain}"
        );
    }
}

/// Checks that ordinary effects cannot hide conflicting assertions.
#[test]
fn ruby_complete_assertion_events_retain_effect_conflicts() {
    let assertion = "Assertions.expect(page).to_be('ready')";
    for trusted in [false, true] {
        for (left, right, score) in [
            (assertion.to_owned(), assertion.to_owned(), 1.0),
            (
                format!("store.write('one'); {assertion}"),
                format!("store.write('two'); {assertion}"),
                0.0,
            ),
            (
                format!("@state = 'one'; {assertion}"),
                format!("@state = 'two'; {assertion}"),
                0.0,
            ),
            (
                format!("if ready; {assertion}; end"),
                format!("unless ready; {assertion}; end"),
                0.0,
            ),
            // Under configured evidence `rescue` is a token-bound effect, not a fail-closed
            // construct: differing rescue bodies never reach equivalence in either regime.
            (
                format!("begin; store.save; rescue; recover(); end; {assertion}"),
                format!("begin; store.save; rescue; audit(); end; {assertion}"),
                0.0,
            ),
            (
                format!("wrap {{ {assertion} }}; store.write('one')"),
                format!("wrap {{ {assertion} }}; store.write('two')"),
                0.0,
            ),
            (
                "Assertions.expect(page) { first() }.to_be('ready')".into(),
                "Assertions.expect(page) { second() }.to_be('ready')".into(),
                0.0,
            ),
            (
                assertion.into(),
                "Assertions&.expect(page).to_be('ready')".into(),
                0.0,
            ),
            (
                "Assertions.expect(page).not.to_be('ready')".into(),
                "Assertions.expect(page)&.not.to_be('ready')".into(),
                0.0,
            ),
            (
                assertion.into(),
                "Assertions.expect(page)&.to_be('ready')".into(),
                0.0,
            ),
        ] {
            let source = format!("Given('the badge is ready') {{ {left} }}; Then('the badge is  ready') {{ {right} }}");
            let root = assertion_project(ASSERTION_PROVIDER, &source, trusted);
            let rows = project_records(root.path());
            assert_discovery(&rows, 2, false, &source);
            let finding = rows
                .iter()
                .find(|row| row["rule"] == "normalized-matcher")
                .expect("matcher finding is retained");
            // Trusted handlers carry the complete-syntax stream, untrusted ones the action
            // stream; under either, conflicting operations must stay below full equivalence.
            let measured = finding["evidence"]["handlerSimilarity"].as_f64().unwrap();
            if score == 0.0 {
                assert!(
                    measured < 1.0,
                    "conflicting operations gained equivalence: trusted={trusted}: {source}"
                );
            } else {
                assert_eq!(measured, score, "trusted={trusted}: {source}");
            }
            assert!(
                !rows.iter().any(|row| row["rule"] == "duplicate-handler"
                    || row["rule"] == "near-duplicate-step"
                    || row["rule"] == "parameterization-candidate"),
                "{source}"
            );
        }
        for (body, incomplete) in [
            (assertion, false),
            ("Assertions.expect(page) { work() }.to_be('ready')", false),
            ("Assertions&.expect(page).to_be('ready')", false),
            ("Assertions.expect(page).to_be(UNKNOWN)", trusted),
        ] {
            let source = format!("Given('one') {{ {body} }}; Then('two') {{ {body} }}");
            let root = assertion_project(ASSERTION_PROVIDER, &source, trusted);
            let rows = project_records(root.path());
            assert_discovery(&rows, 2, false, &source);
            assert_handler_finding(
                &Value::Array(rows),
                !incomplete,
                &format!("trusted={trusted}: {source}"),
            );
        }
    }
    let root = assertion_project(ASSERTION_PROVIDER, "Given('the theme is dark') { store.write('dark') }; Then('the theme is light') { store.write('light') }", true);
    let rows = project_records(root.path());
    let finding = rows
        .iter()
        .find(|row| row["rule"] == "parameterization-candidate")
        .expect("whole-handler structural finding is retained");
    assert_eq!(finding["evidence"]["handlerSimilarity"], 0.95);
}

/// Checks closed local namespace calls preserve registry findings while exposed or modified owners invalidate discovery trust.
#[test]
fn ruby_local_namespace_ownership_keeps_registry_and_assertion_trust_separate() {
    for (provider, consumer, interference, positive) in [
        ("module Local; class Factory; def call(x); x; end; end; def self.api; Factory.new; end; end", "Local.api", "", true),
        ("module Local; def self.expect(x); x; end; end", "factory = Local.method(:expect); factory.call(1)", "", true),
        ("module Local; def self.expect(x); x; end; def self.api; method(:expect); end; end", "Local.api.call(1)", "", true),
        ("module Local; class Factory; def call(x); x; end; end; def self.api; Factory.new; end; end", "Local.api", "module Local; class Factory; def self.new; Object; end; end; end", false),
        ("module Local; class Factory; def call(x); x; end; end; def self.api; Factory.new; end; end", "expose(Local)", "", false),
        ("module Local; def self.expect(x); x; end; end", "Local.method(target)", "", false),
        ("module Local; def self.expect(x); x; end; end", "Local.method(:expect)", "Local = Object", false),
        ("module Local; def self.expect(x); x; end; end", "Local.method(:expect)", "module Local; def self.method(x); Object; end; end", false),
        ("module Local; def self.expect(x); Object.define_method(:Given) {}; end; end", "Local.expect(1)", "", false),
        ("module Local; class Factory < unknown; def call(x); x; end; end; def self.api; Factory.new; end; end", "Local.api", "", false),
    ] {
        for (provider_name, steps_name) in [("a.rb", "z.rb"), ("z.rb", "a.rb")] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(provider_name), provider).unwrap();
            fs::write(dir.path().join("interference.rb"), interference).unwrap();
            fs::write(dir.path().join(steps_name), format!("require_relative '{}'\n{consumer}\nGiven('same') {{ work() }}; Then('same') {{ work() }}; Given('different') {{ work() }}", provider_name.trim_end_matches(".rb"))).unwrap();
            let output = run_project(dir.path(), "*.rb", &[]);
            let rows = records(output.stdout);
            assert_discovery(&rows, if positive { 3 } else { 0 }, !positive, &format!("{provider} / {consumer} / {interference}"));
            assert_handler_finding(&Value::Array(rows.clone()), positive, consumer);
            assert_eq!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"), positive);
        }
    }
}

/// Checks main method captures register steps while Ruby alias declarations do not gain registrar trust.
#[test]
fn ruby_registration_aliases_use_valid_main_method_captures() {
    for (declaration, call, count) in [
        ("alias setup Given", "setup", 0),
        ("alias :setup :Given", "setup", 0),
        ("setup = method(:Given)", "setup.call", 3),
        ("SETUP = method(:Given)", "SETUP.call", 3),
    ] {
        let source = format!("{declaration}; {call}('same') {{ work() }}; {call}('same') {{ work() }}; {call}('other') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), count, count == 0, &source);
        assert_handler_finding(&rows, count > 0, &source);
    }
}

/// Checks supported core registrar calls and forwarding preserve findings while replacement and unsupported operands fail closed.
#[test]
fn ruby_core_registrar_preserves_findings_and_fails_closed() {
    for (source, definitions, matcher_finding, handler_finding) in [
        (
            "register_rb_step_definition('same') { work() }; register_rb_step_definition('same') { work() }; register_rb_step_definition('other') { work() }",
            3,
            true,
            true,
        ),
        (
            "register_rb_step_definition('same') { alpha() }; register_rb_step_definition('same') { beta() }",
            2,
            true,
            false,
        ),
        (
            "setup = method(:register_rb_step_definition); setup.call('same') { work() }; setup.call('other') { work() }",
            2,
            false,
            true,
        ),
        (
            "def setup(text, &handler) = register_rb_step_definition(text, &handler); setup('same') { work() }; setup('other') { work() }",
            2,
            false,
            true,
        ),
        (
            "register_rb_step_definition('same') { Object.define_method(:Given) {} }; register_rb_step_definition('other') { Object.define_method(:Given) {} }",
            2,
            false,
            true,
        ),
    ] {
        let (exit, rows, _) = analyze(source, &["--fail-on-incomplete"]);
        assert_eq!(exit, 1, "{source}");
        assert_discovery(rows.as_array().unwrap(), definitions, false, source);
        assert_handler_finding(&rows, handler_finding, source);
        assert_eq!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["rule"] == "duplicate-matcher"),
            matcher_finding,
            "{source}"
        );
    }

    for source in [
        "def register_rb_step_definition(*) = nil; register_rb_step_definition('same') { work() }",
        "Object.define_method(:register_rb_step_definition) {}; register_rb_step_definition('same') { work() }",
        "self.register_rb_step_definition('same') { work() }",
        "foreign.register_rb_step_definition('same') { work() }",
        "Cucumber::Glue::Dsl.register_rb_step_definition('same', proc { work() })",
        "register_rb_step_definition('same', :handler)",
    ] {
        let (exit, rows, _) = analyze(source, &["--fail-on-incomplete"]);
        assert_eq!(exit, 2, "{source}");
        assert_discovery(rows.as_array().unwrap(), 0, true, source);
        assert_handler_finding(&rows, false, source);
    }
}

/// Checks mutable or unresolved captures retain matcher discovery without gaining exact handler trust.
#[test]
fn ruby_unresolved_mutable_capture_never_gains_handler_trust_from_discovery() {
    for (capture, expected) in [
        ("captured = :fixed", true),
        ("captured = 42", true),
        ("captured = factory()", false),
        ("captured = api[runtime_key]", false),
        ("captured = original; captured.helper = replacement", false),
        ("captured = :fixed; captured = factory()", false),
        ("captured = 'fixed'; captured.replace(other)", false),
    ] {
        let source = format!("{capture}\nGiven('same') {{ use(captured) }}; Then('same') {{ use(captured) }}; Given('other') {{ use(captured) }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_eq!(
            rows.as_array().unwrap().last().unwrap()["summary"]["definitionsAnalyzed"],
            3
        );
        assert!(rows
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["rule"] == "duplicate-matcher"));
        assert_handler_finding(&rows, expected, capture);
    }
}

/// Checks stable export aliases and namespace forwarders preserve registrar origin until mutation or exposure.
#[test]
fn ruby_export_alias_chains_and_namespace_forwarders_preserve_origin() {
    for (uses, interference, positive) in [
        ("register = Provider::GIVEN; renamed = register; namespace = Provider; ns_alias = namespace", "", true),
        ("register = Provider::GIVEN; renamed = register; namespace = Provider; ns_alias = namespace", "renamed = other", false),
        ("register = Provider::GIVEN; renamed = register; namespace = Provider; ns_alias = namespace", "expose(namespace)", false),
        ("register = Provider::GIVEN; renamed = register; namespace = Provider; ns_alias = namespace", "module Provider; def self.register(x, &b); end; end", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("provider.rb"), "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; def self.register(text, &handler); GIVEN.call(text, &handler); end; end").unwrap();
        fs::write(dir.path().join("steps.rb"), format!("require_relative 'provider'\n{uses}\n{interference}\nrenamed.call('same') {{ work() }}; ns_alias.register('same') {{ work() }}; Provider.register('other') {{ work() }}")).unwrap();
        let rows = project_records(dir.path());
        assert_discovery(&rows, if positive { 3 } else { 0 }, !positive, uses);
        assert_handler_finding(&Value::Array(rows.clone()), positive, uses);
        assert_eq!(rows.iter().any(|r| r["rule"] == "duplicate-matcher"), positive);
    }
}

/// Checks inherited provider initialization is trusted only when every consumer load context initializes it first.
#[test]
fn ruby_provider_sibling_load_context_requires_every_caller_to_initialize_origin() {
    for (entry, other, positive) in [
        (
            "require_relative 'provider'; require_relative 'consumer'",
            "",
            true,
        ),
        (
            "require_relative 'consumer'; require_relative 'provider'",
            "",
            false,
        ),
        (
            "require_relative 'provider'; require_relative 'consumer'",
            "require_relative 'consumer'",
            false,
        ),
        (
            "require_relative 'provider'; require_relative 'consumer'",
            "require_relative 'provider'; require_relative 'consumer'",
            true,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        write_registration_provider_fixture(dir.path());
        fs::write(dir.path().join("entry.rb"), entry).unwrap();
        fs::write(dir.path().join("entry-other.rb"), other).unwrap();
        let output = run_project(dir.path(), "entry*.rb", &[]);
        let rows = records(output.stdout);
        assert_discovery(
            &rows,
            if positive { 2 } else { 0 },
            !positive,
            &format!("{entry} / {other}"),
        );
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            positive
        );
    }
}

/// Checks named handlers require stable prior callable identity and preserve method scope and conflicting effects.
#[test]
fn ruby_named_handler_discovery_preserves_callable_identity_and_capture_timing() {
    for (declaration, handler, suffix, positive) in [
        ("handler = -> { work() }", "handler", "", true),
        ("handler = proc { work() }", "handler", "", true),
        ("def handler; work(); end", "method(:handler)", "", true),
        ("", "method(:handler)", "def handler; work(); end", false),
        ("handler = proc { work() }", "unknown", "", false),
        ("def handler; work(); end", "method", "", false),
        (
            "def handler; work(); end",
            "method(:handler, :other)",
            "",
            false,
        ),
        (
            "def handler; work(); end",
            "public_method(:handler)",
            "",
            false,
        ),
        (
            "handler = -> { work() }",
            "handler",
            "handler = replacement",
            false,
        ),
        (
            "handler = -> { work() }",
            "handler",
            "expose(handler)",
            false,
        ),
        (
            "def handler; work(); end",
            "method(runtime_name)",
            "",
            false,
        ),
        (
            "def handler; work(); end",
            "method(:handler)",
            "def handler; other(); end",
            false,
        ),
        (
            "def handler; work(); end",
            "method(:handler)",
            "undef handler",
            false,
        ),
        (
            "def handler; work(); end",
            "method(:handler)",
            "alias handler other",
            false,
        ),
        (
            "def handler; work(); end",
            "method(:handler)",
            "define_method('handler') { other() }",
            false,
        ),
        (
            "handler = -> { work() }",
            "handler",
            "class Proc; def to_proc; other(); end; end",
            false,
        ),
        (
            "def handler; work(); end",
            "method(:handler)",
            "class Method; def to_proc; other(); end; end",
            false,
        ),
        (
            "def handler; work(); end",
            "unknown.method(:handler)",
            "",
            false,
        ),
    ] {
        let source = format!("{declaration}\nGiven('same', &{handler}); Then('same', &{handler}); Given('other', &{handler})\n{suffix}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(
            rows.as_array().unwrap(),
            if positive { 3 } else { 0 },
            !positive,
            &source,
        );
        assert_handler_finding(&rows, positive, &source);
        assert_eq!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["rule"] == "duplicate-matcher"),
            positive
        );
    }
    let (_, scope_rows, _) = analyze("captured = factory(); def captured; :value; end; def left; use(captured); end; def right; use(captured); end; Given('first', &method(:left)); Then('second', &method(:right))", &[]);
    assert_discovery(
        scope_rows.as_array().unwrap(),
        2,
        false,
        "method local scope",
    );
    assert_handler_finding(&scope_rows, true, "method local scope");
    let (_, rows, _) = analyze("def left; work(:first); end; def right; work(:second); end; Given('same', &method(:left)); Then('same', &method(:right))", &[]);
    assert_discovery(rows.as_array().unwrap(), 2, false, "conflicting methods");
    assert_handler_finding(&rows, false, "conflicting methods");
}

/// Deep Ruby handler syntax reaches the final analyzer without using the process stack, and a
/// multibyte prefix contributes one source column per Unicode scalar rather than one per byte.
#[test]
fn ruby_deep_handlers_and_unicode_locations_reach_final_analysis() {
    let depth = 2_000;
    let source = format!(
        "Given('deep step') {{ consume({}value{}) }}",
        "[".repeat(depth),
        "]".repeat(depth)
    );
    let (_, rows, stderr) = analyze(&source, &[]);
    assert_discovery(rows.as_array().unwrap(), 1, false, &stderr);

    use cuke_dedup::model::Rule;
    use cuke_dedup::source_adapter::{adapter_for_language, SourceFile};
    let directory = tempfile::tempdir().unwrap();
    let file = SourceFile {
        path: directory.path().join("features/steps/unicode.rb"),
        language: RUBY,
    };
    let source = "prefix = '日本語'; Given('same') { first() }\nThen('same') { second() }";
    let extraction = adapter_for_language(RUBY)
        .unwrap()
        .extract(source, &file)
        .unwrap();
    assert_eq!(extraction.definitions.len(), 2);
    assert_eq!(extraction.definitions[0].location.column, 17);
    let config = cuke_dedup::config::Config::load(directory.path(), Default::default()).unwrap();
    let analyzed =
        cuke_dedup::analysis::analyze_with_diagnostics(extraction.definitions, vec![], &config)
            .unwrap();
    let finding = analyzed
        .result
        .findings
        .iter()
        .find(|finding| finding.rule == Rule::DuplicateMatcher)
        .unwrap();
    assert_eq!((finding.primary.line, finding.primary.column), (1, 17));
}

/// Checks bound-handler discovery while preserving allocation and receiver identity.
#[test]
fn ruby_bound_instance_handlers_are_discovered_without_erasing_receiver_state() {
    for (class, constructor, definitions) in [
        ("class Bound; def initialize(value); @value = value; end; def handle; use(@value); end; end", "Bound.new(:first)", 3),
        ("class Bound; def handle; work(); end; end", "Bound.new", 3),
        ("class Bound; def handle; work(); end; end; class Bound; end", "Bound.new", 0),
        ("class Bound; alias other handle; def handle; work(); end; end", "Bound.new", 0),
        ("class Bound; def unrelated; end; alias other unrelated; def handle; work(); end; end", "Bound.new", 0),
        ("class Bound; def handle; work(); end; end; class Class; alias new allocate; end", "Bound.new", 0),
        ("class Bound; def self.new; unknown; end; def handle; work(); end; end", "Bound.new", 0),
        ("class Bound; def handle; work(); end; end; Bound.define_singleton_method(:new) { Object }", "Bound.new", 0),
        ("class Bound < unknown; def handle; work(); end; end", "Bound.new", 0),
        ("class Bound < Struct.new(:value); def handle; work(); end; end", "Bound.new", 0),
        ("class Bound; def method(name); unknown; end; def handle; work(); end; end", "Bound.new", 0),
    ] {
        let source = format!("{class}\ninstance = {constructor}; Given('same', &instance.method(:handle)); Then('same', &instance.method(:handle)); Given('other', &instance.method(:handle))");
        let (_, rows, _) = analyze(&source, &[]);
        let comparable = definitions == 3 && !class.contains("@value");
        assert_discovery(rows.as_array().unwrap(), definitions, !comparable, &source);
        assert_handler_finding(&rows, comparable, &source);
        assert_eq!(rows.as_array().unwrap().iter().any(|r| r["rule"] == "duplicate-matcher"), definitions > 0);
    }
}

/// Checks closed local execution discovers supported registrations without granting enclosing captures handler comparability.
#[test]
fn ruby_closed_local_execution_discovers_steps_without_comparing_enclosing_captures() {
    for (declaration, invocation, count) in [
        ("factory = ->(value) { Given('same') { use(value) }; Then('same') { use(value) } }", "factory.call(1)", 2),
        ("factory = lambda do |; value|; value = 1; Given('same') { use(value) }; Then('same') { use(value) }; end", "factory.call()", 2),
        ("factory = proc { Given('same') { work() }; Then('same') { work() } }", "factory.call", 2),
        ("factory = ->(value) { Given('same') { use(value) } }", "factory.call()", 0),
        ("factory = ->(value) { Given('same') { use(value) } }", "factory.call(*values)", 0),
        ("factory = -> { Given('same') { work() } }", "", 0),
        ("factory = -> { Given('same') { work() } }", "factory.call; factory.call", 0),
        ("factory = -> { Given('same') { work() } }", "expose(factory); factory.call", 0),
        ("factory = -> { Given('same') { work() } }", "if ready; factory.call; end", 0),
        ("factory = -> { Given('same') { work() } }", "factory = replacement; factory.call", 0),
        ("factory = -> { effect(); Given('same') { work() } }", "factory.call", 0),
    ] {
        let source = format!("{declaration}\n{invocation}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), count, true, &source);
        assert_handler_finding(&rows, false, &source);
        assert_eq!(rows.as_array().unwrap().iter().any(|r| r["rule"] == "duplicate-matcher"), count > 1);
    }
}

/// Checks closed execution accepts supported literals but rejects unsupported parameters and malformed registration operands.
#[test]
fn ruby_coverage_closed_execution_literal_and_parameter_boundaries() {
    for value in ["1.0", ":ready", "true", "false", "nil"] {
        let source = format!("factory = -> {{ value = {value}; Given('same') {{ work() }}; Then('same') {{ work() }} }}; factory.call");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), 2, true, &source);
        assert_handler_finding(&rows, false, &source);
        assert!(rows
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["rule"] == "duplicate-matcher"));
    }
    for declaration in ["->(value=1)", "->(*values)", "->(**values)"] {
        let source = format!("factory = {declaration} {{ Given('same') {{ work() }}; Then('same') {{ work() }} }}; factory.call");
        assert_resolved_handler_source(&source, 0);
    }
    for declaration in ["proc", "lambda"] {
        for first in ["Given('same', &unknown)", "Given('same')"] {
            let source = format!(
                "factory = {declaration} {{ {first}; Then('same') {{ work() }} }}; factory.call"
            );
            assert_resolved_handler_source(&source, 0);
        }
    }
}

/// Checks deferred capture writes and nested declarations remove handler comparability while preserving discovery.
#[test]
fn ruby_coverage_deferred_capture_writes_and_nested_declarations_are_uncertain() {
    for (prefix, body, trusted) in [
        ("value = 1", "read(value)", true),
        ("value = 1", "value += 1; read(value)", false),
        ("", "def helper; end; work()", false),
        ("", "class Other; end; work()", false),
    ] {
        let source = format!("{prefix}; Given('first') {{ {body} }}; Then('second') {{ {body} }}");
        assert_handler_outcome(&source, 2, trusted);
    }
}

/// Checks bound aliases against ambiguous or mutable receiver origins.
#[test]
fn ruby_coverage_instance_handler_aliases_require_closed_unique_receivers() {
    for (prefix, handler, expected) in [
        ("instance = Bound.new", "instance.method(:handle)", 2),
        (
            "instance = Bound.new; instance = Bound.new",
            "instance.method(:handle)",
            0,
        ),
        (
            "instance = Bound.new; expose(instance)",
            "instance.method(:handle)",
            0,
        ),
        ("", "Bound.method(:handle)", 0),
        ("instance = unknown", "instance.method(:handle)", 0),
    ] {
        let source = format!("class Bound; def handle; work(); end; end; {prefix}; Given('same', &{handler}); Then('same', &{handler})");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), expected, expected == 0, &source);
        assert_handler_finding(&rows, false, &source);
        assert_eq!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["rule"] == "duplicate-matcher"),
            expected == 2
        );
    }
}

/// Checks alias chains retain only proven main registrar captures and reject replacement, escape, and arbitrary callables.
#[test]
fn ruby_main_registration_capture_chains_do_not_trust_arbitrary_callables() {
    for (origin, suffix, expected) in [
        ("method(:Given)", "", true),
        ("method(:Given)", "renamed = other", false),
        ("method(:Given)", "expose(original)", false),
        ("other.method(:Given)", "", false),
        ("->(text, &block) { text }", "", false),
    ] {
        let source = format!("original = {origin}; renamed = original; {suffix}; renamed.call('same') {{ work() }}; renamed.call('same') {{ work() }}; renamed.call('other') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_eq!(
            rows.as_array().unwrap().last().unwrap()["summary"]["definitionsAnalyzed"],
            if expected { 3 } else { 0 }
        );
        assert_handler_finding(&rows, expected, &source);
        assert_eq!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["rule"] == "duplicate-matcher"),
            expected
        );
    }
}

/// Checks independently selected consumers cannot inherit provider initialization from a sibling entry source.
#[test]
fn ruby_review_entry_sources_cannot_inherit_sibling_initialization() {
    let dir = tempfile::tempdir().unwrap();
    write_registration_provider_fixture(dir.path());
    fs::write(
        dir.path().join("entry.rb"),
        "require_relative 'provider'; require_relative 'consumer'",
    )
    .unwrap();
    for (pattern, count) in [("entry*.rb", 2), ("*.rb", 0)] {
        let rows = records(run_project(dir.path(), pattern, &[]).stdout);
        assert_discovery(&rows, count, count == 0, pattern);
        assert_eq!(
            rows.iter().any(|r| r["rule"] == "duplicate-matcher"),
            count > 0
        );
    }
}

/// Checks forwarder replacement and namespace exposure revoke registration and handler trust.
#[test]
fn ruby_review_forwarder_identity_rejects_all_replacement_routes() {
    for (replacement, count) in [
        ("", 3),
        ("Provider.define_singleton_method(:register) { |*args| }", 0),
        ("class << Provider; def register(*args); end; end", 0),
        ("expose(Provider)", 0),
        (
            "Provider.singleton_class.alias_method(:register, :other)",
            0,
        ),
    ] {
        let source = format!("ROOT_GIVEN = method(:Given); module Provider; def self.register(text, &handler); ROOT_GIVEN.call(text, &handler); end; end; {replacement}; Provider.register('same') {{ work() }}; Provider.register('same') {{ work() }}; Provider.register('other') {{ work() }}");
        assert_resolved_handler_source(&source, count);
    }
}

/// Checks closed execution rejects unsupported registration operands while accepted blocks retain matcher discovery only.
#[test]
fn ruby_review_closed_execution_rejects_symbol_handlers_and_extra_arguments() {
    for (registration, count) in [
        ("Given('same') { work() }; Then('same') { work() }", 2),
        (
            "Given('same', :helper) { work() }; Then('same', :helper) { work() }",
            0,
        ),
        ("Given('same', {}) { work() }", 0),
        ("Given('same', &unknown)", 0),
    ] {
        let source = format!("factory = -> {{ {registration} }}; factory.call");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), count, true, &source);
        assert_handler_finding(&rows, false, &source);
    }
}

/// Checks top-level block mutations retain discovery uncertainty and prevent captured handler equivalence.
#[test]
fn ruby_review_top_level_blocks_cannot_hide_capture_mutation() {
    for suffix in [
        "tap { captured = factory() }",
        "[1].each { captured = factory() }",
    ] {
        let source = format!("captured = :fixed; {suffix}; Given('first') {{ use(captured) }}; Then('second') {{ use(captured) }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), 2, true, &source);
        assert_handler_finding(&rows, false, &source);
    }
}

/// Checks shallow and deeply branching load graphs preserve complete registration outcomes within a timeout.
#[test]
fn ruby_review_branching_load_context_is_bounded_and_preserves_small_graphs() {
    for depth in [2, 26] {
        let dir = tempfile::tempdir().unwrap();
        write_registration_provider_fixture(dir.path());
        fs::write(
            dir.path().join("entry.rb"),
            "require_relative 'provider'; require_relative 'a0'; require_relative 'b0'",
        )
        .unwrap();
        for level in 0..depth {
            let source = if level + 1 == depth {
                "require_relative 'consumer'".to_owned()
            } else {
                format!(
                    "require_relative 'a{}'; require_relative 'b{}'",
                    level + 1,
                    level + 1
                )
            };
            for prefix in ["a", "b"] {
                fs::write(dir.path().join(format!("{prefix}{level}.rb")), &source).unwrap();
            }
        }
        let output = project_command(dir.path(), "entry.rb")
            .timeout(std::time::Duration::from_secs(30))
            .output()
            .unwrap();
        let rows = records(output.stdout);
        assert_discovery(&rows, 2, false, &format!("depth {depth}"));
        assert_eq!(
            rows.iter()
                .filter(|r| r["rule"] == "duplicate-matcher")
                .count(),
            1
        );
    }
}

/// Checks lambda and proc semantics prevent cross-kind exact, near, and parameterization findings.
#[test]
fn ruby_review_callable_kinds_preserve_arity_and_return_semantics() {
    for (left, right, equivalent) in [
        ("lambda { work() }", "lambda { work() }", true),
        ("lambda { work() }", "proc { work() }", false),
        ("lambda { return work() }", "proc { return work() }", false),
        (
            "lambda { |value| work(value) }",
            "proc { |value| work(value) }",
            false,
        ),
        ("-> { work() }", "proc { work() }", false),
    ] {
        let source = format!(
            "left = {left}; right = {right}; Given('first', &left); Then('second', &right)"
        );
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), 2, false, &source);
        assert_handler_finding(&rows, equivalent, &source);
        if !equivalent {
            assert!(
                !rows.as_array().unwrap().iter().any(|r| matches!(
                    r["rule"].as_str(),
                    Some("near-duplicate-step" | "parameterization-candidate")
                )),
                "{source}"
            );
        }
    }
}

/// Checks unrelated to_proc methods preserve registrations while Proc and Method overrides revoke trust.
#[test]
fn ruby_review_unrelated_conversion_methods_do_not_invalidate_registry() {
    for (class, count) in [
        (
            "class Ordinary; def to_proc; unknown; end; end; Ordinary.new",
            2,
        ),
        ("class Proc; def to_proc; unknown; end; end", 0),
        ("class Method; def to_proc; unknown; end; end", 0),
    ] {
        let source = format!("{class}; handler = proc {{ work() }}; Given('first', &handler); Then('second', &handler)");
        assert_resolved_handler_source(&source, count);
    }
}

/// Checks root handler proofs reject singleton and Object method replacements.
#[test]
fn ruby_review_root_method_identity_includes_singleton_and_object_overrides() {
    for (replacement, count) in [
        ("", 2),
        ("def self.handler; other(); end", 0),
        ("class << self; def handler; other(); end; end", 0),
        ("class Object; def handler; other(); end; end", 0),
    ] {
        let source = format!("def handler; work(); end; {replacement}; Given('first', &method(:handler)); Then('second', &method(:handler))");
        assert_resolved_handler_source(&source, count);
    }
}

/// Checks exposed conversion declarations invalidate only potentially relevant Proc, Method, or unknown owners.
#[test]
fn ruby_review_exposed_conversion_owners_preserve_unrelated_registrations() {
    for (owner, receiver, count) in [
        ("Ordinary", "", 2),
        ("Ordinary", "self.", 2),
        ("Proc", "", 0),
        ("Method", "", 0),
        ("Ordinary", "Proc.", 0),
        ("Ordinary", "unknown.", 0),
    ] {
        let source = format!("class {owner}; self; def {receiver}to_proc; unknown; end; end; handler = proc {{ work() }}; Given('first', &handler); Then('second', &handler)");
        assert_resolved_handler_source(&source, count);
    }
}

/// Checks a thousand loaded-provider consumers retain complete registration discovery.
#[test]
fn ruby_review_large_provider_suites_preserve_registration_recall() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("provider.rb"),
        "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end",
    )
    .unwrap();
    fs::write(dir.path().join(".cuke-dedup.json"), r#"{"rules":{"duplicate-handler":"off","near-duplicate-step":"off","parameterization-candidate":"off","unused-definition":"off"}}"#).unwrap();
    for index in 0..1000 {
        fs::write(dir.path().join(format!("steps{index}.rb")), format!("require_relative 'provider'; register = Provider::GIVEN; register.call('step {index}') {{ work({index}) }}")).unwrap();
    }
    let rows = project_records(dir.path());
    assert_discovery(&rows, 1000, false, "large provider suite");
}

/// Checks matching uncertainty behavior for named and inline assertion handlers.
#[test]
fn ruby_named_handler_assertion_uncertainty_matches_inline_outcomes() {
    for trusted in [false, true] {
        for expected in ["'ready'", "UNKNOWN"] {
            for form in ["inline", "proc", "lambda", "method"] {
                let mut source = String::new();
                for (index, matcher) in ["first", "second"].iter().enumerate() {
                    let body = format!("Assertions.expect(page).to_be({expected})");
                    source.push_str(&match form {
                        "inline" => format!("Then('{matcher}') {{ {body} }}; "),
                        "method" => format!("def handler{index}; {body}; end; Then('{matcher}', &method(:handler{index})); "),
                        _ => format!("handler{index} = {form} {{ {body} }}; Then('{matcher}', &handler{index}); "),
                    });
                }
                let root = assertion_project(ASSERTION_PROVIDER, &source, trusted);
                let rows = project_records(root.path());
                let uncertain = trusted && expected == "UNKNOWN";
                assert_discovery(&rows, 2, false, &format!("{trusted}/{form}/{expected}"));
                assert_handler_finding(&Value::Array(rows), !uncertain, &source);
            }
        }
    }
}

/// Checks a large suite retains complete local-callable and shared-method registration discovery.
#[test]
fn ruby_named_handler_large_suites_charge_local_work_and_cache_method_identity() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.rb"),
        "def shared_handler; work(); end",
    )
    .unwrap();
    fs::write(root.path().join(".cuke-dedup.json"), r#"{"rules":{"duplicate-handler":"off","duplicate-matcher":"off","near-duplicate-step":"off","parameterization-candidate":"off","unused-definition":"off"}}"#).unwrap();
    for index in 0..500 {
        let padding = "0;".repeat(500);
        fs::write(root.path().join(format!("steps{index}.rb")), format!("{padding}require_relative 'provider'; handler = proc {{ work() }}; Given('local {index} first', &handler); Then('local {index} second', &handler); Given('method {index} first', &method(:shared_handler)); Then('method {index} second', &method(:shared_handler))")).unwrap();
    }
    assert_discovery(
        &project_records(root.path()),
        2000,
        false,
        "local callable and shared Method scaling",
    );
}

/// Checks that named-method bindings use the defining source and scope.
#[test]
fn ruby_named_method_assertion_bindings_follow_the_body_source() {
    for expected in ["'ready'", "UNKNOWN"] {
        let root = assertion_project(ASSERTION_PROVIDER, "require_relative 'body'; Given('first', &method(:handler)); Then('second', &method(:handler))", true);
        fs::write(root.path().join("body.rb"), format!("require_relative 'assertions'; def handler; Assertions.expect(page).to_be({expected}); end")).unwrap();
        let rows = records(run_project(root.path(), "steps.rb", &[]).stdout);
        assert_discovery(&rows, 2, false, expected);
        assert_handler_finding(&Value::Array(rows), expected != "UNKNOWN", expected);
    }
}

/// Checks unresolved loaders cannot supply inherited provider proof while direct proof retains eligible registrations.
#[test]
fn ruby_unresolved_loaders_cannot_grant_inherited_provider_initialization() {
    for loader in [
        "require_relative target",
        "def loader; require_relative 'consumer'; end",
        "if condition; require_relative 'consumer'; end",
        "load 'consumer.rb'",
        "autoload(:Consumer, 'consumer.rb')",
    ] {
        for direct in [false, true] {
            let root = tempfile::tempdir().unwrap();
            write_registration_provider_fixture(root.path());
            if direct {
                let path = root.path().join("consumer.rb");
                fs::write(
                    &path,
                    format!(
                        "require_relative 'provider'; {}",
                        fs::read_to_string(&path).unwrap()
                    ),
                )
                .unwrap();
            }
            fs::write(
                root.path().join("entry.rb"),
                format!("{loader}; require_relative 'provider'; require_relative 'consumer'"),
            )
            .unwrap();
            let rows = records(run_project(root.path(), "entry.rb", &[]).stdout);
            // Autoload independently invalidates the DSL; direct proof cannot override that uncertainty.
            assert_discovery(
                &rows,
                if direct && !loader.starts_with("autoload") {
                    2
                } else {
                    0
                },
                true,
                loader,
            );
        }
    }
}

/// Checks that unrelated handlers cannot authorize reflective assertion lookups.
#[test]
fn ruby_assertion_reflection_exemptions_do_not_depend_on_unrelated_handlers() {
    for capture in [
        "",
        "def helper; work(); end; Given('helper', &method(:helper));",
    ] {
        for expected in ["'ready'", "UNKNOWN"] {
            let source = format!("class Local; def safe; end; end; local = Local.new; local.send(:safe); {capture} Given('first') {{ Assertions.expect(page).to_be({expected}) }}; Then('second') {{ Assertions.expect(page).to_be({expected}) }}");
            let root = assertion_project(ASSERTION_PROVIDER, &source, true);
            let rows = project_records(root.path());
            assert_discovery(
                &rows,
                if capture.is_empty() { 2 } else { 3 },
                false,
                &source,
            );
            assert_handler_finding(&Value::Array(rows), expected != "UNKNOWN", &source);
        }
    }
}

/// Checks repeated large named bodies exhaust proof work without publishing partial definitions or handler authority.
#[test]
fn ruby_repeated_large_named_bodies_report_bounded_proof_exhaustion() {
    let root = tempfile::tempdir().unwrap();
    let body = "work();".repeat(2000);
    let registrations = (0..350)
        .map(|i| format!("Given('named {i}', &method(:handler));"))
        .collect::<String>();
    fs::write(root.path().join("steps.rb"), format!("def handler; {body} end; {registrations} Given('control') {{ control() }}; Then('control') {{ control() }}")).unwrap();
    fs::write(root.path().join(".cuke-dedup.json"), r#"{"rules":{"near-duplicate-step":"off","parameterization-candidate":"off","unused-definition":"off"}}"#).unwrap();
    let rows = project_records(root.path());
    assert_eq!(rows.last().unwrap()["corpus"]["incomplete"], true);
    assert_eq!(rows.last().unwrap()["summary"]["definitionsAnalyzed"], 0);
    assert_handler_finding(
        &Value::Array(rows),
        false,
        "exhausted named-body proofs cannot retain optional handler findings",
    );
}

/// Checks ordinary forwarder helpers preserve independent exports while namespace exposure revokes trust.
#[test]
fn ruby_review_forwarder_helpers_preserve_independent_exports() {
    for usage in ["P.helper", "expose(P)"] {
        let source = format!("ROOT_GIVEN = method(:Given); module P; def self.register(text, &handler); ROOT_GIVEN.call(text, &handler); end; def self.helper; end; end; module Other; GIVEN = ::ROOT_GIVEN; end; {usage}; register = Other::GIVEN; register.call('first') {{ work() }}; register.call('second') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        let trusted = usage == "P.helper";
        assert_discovery(
            rows.as_array().unwrap(),
            if trusted { 2 } else { 0 },
            !trusted,
            &source,
        );
        assert_handler_finding(&rows, trusted, &source);
    }
}

/// Checks immutable capture reads preserve handler trust while deferred writes and mutable escapes remove it.
#[test]
fn ruby_review_capture_reads_keep_immutable_values_and_reject_mutation() {
    for (value, usage, trusted) in [
        ("1", "read(value)", true),
        ("1", "class Other; def work; end; end", true),
        ("1", "Before { read(value) }", true),
        ("1", "other = proc { read(value) }", true),
        ("1", "later { value = 2 }", false),
        ("'ready'", "Before { read(value) }", false),
    ] {
        let source = format!("value = {value}; {usage}; Given('first') {{ read(value) }}; Then('second') {{ read(value) }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), 2, !trusted, &source);
        assert_handler_finding(&rows, trusted, &source);
    }
}

/// Checks escaped block arguments remove named-handler authority while independent inline controls retain findings.
#[test]
fn ruby_review_block_argument_escapes_remove_named_handler_proof() {
    for usage in ["", "expose(&handler)", "instance_exec(&handler)"] {
        let source = format!("handler = proc {{ work() }}; {usage}; Given('named first', &handler); Then('named second', &handler); Given('control first') {{ control() }}; Then('control second') {{ control() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(
            rows.as_array().unwrap(),
            if usage.is_empty() { 4 } else { 2 },
            !usage.is_empty(),
            &source,
        );
        assert_handler_finding(&rows, true, &source);
    }
}

/// Checks namespace forwarders require supported ownership and a proven captured registrar origin.
#[test]
fn ruby_coverage_forwarder_ownership_and_origin_boundaries() {
    for (declaration, trusted) in [
        ("module P; def self.register(text, &handler); ROOT.call(text, &handler); end; end", true),
        ("def self.register(text, &handler); ROOT.call(text, &handler); end", false),
        ("module P; def Other.register(text, &handler); ROOT.call(text, &handler); end; end", false),
        ("module Outer; module P; def self.register(text, &handler); ROOT.call(text, &handler); end; end; end", false),
        ("module P; class << self; end; def self.register(text, &handler); ROOT.call(text, &handler); end; end", false),
        ("module P; def Given; end; def self.register(text, &handler); ROOT.call(text, &handler); end; end", false),
        ("module P; def self.register(text, &handler); call(text, &handler); end; end", false),
        ("module P; def self.register(text, &handler); unknown.call(text, &handler); end; end", false),
        ("module P; def self.register(text, &handler); UNKNOWN.call(text, &handler); end; end", false),
        ("module P; def self.register(text, &handler); ROOT.call(text, &handler); end; end; module P; end", false),
    ] {
        let source = format!("ROOT = method(:Given); {declaration}; P.register('first') {{ work() }}; P.register('second') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), if trusted { 2 } else { 0 }, false, &source);
        assert_handler_finding(&rows, trusted, &source);
    }
}

/// Checks uncertain uses, escapes, and replacement aliases remove exported registrar trust.
#[test]
fn ruby_coverage_export_alias_uses_cannot_grant_unproved_registration_trust() {
    for (usage, trusted) in [
        ("", true),
        ("register.other", false),
        ("expose(register)", false),
        ("later { register.call('nested') {} }", false),
        ("renamed = register; renamed = unknown", false),
    ] {
        let source = format!("ROOT = method(:Given); module P; GIVEN = ::ROOT; end; register = P::GIVEN; {usage}; register.call('first') {{ work() }}; register.call('second') {{ work() }}");
        assert_handler_outcome(&source, if trusted { 2 } else { 0 }, trusted);
    }
}

/// Checks owner-resolution limitations retain direct controls only where registration authority remains safe.
#[test]
fn ruby_coverage_owner_rejection_preserves_direct_controls_when_safe() {
    for (prefix, count, incomplete) in [
        (
            "class Local; def safe; end; end; local = Local.new; local.safe",
            2,
            false,
        ),
        (
            "class Local; def safe; end; end; local = ::Local.new; local.safe",
            2,
            false,
        ),
        (
            "class Local < Parent; def safe; end; end; local = Local.new; local.safe",
            0,
            true,
        ),
        (
            "class Local; def send(name); end; end; local = Local.new; local.send(:safe)",
            2,
            true,
        ),
        (
            "class Object; def safe; end; end; local = Object.new; local.safe",
            2,
            false,
        ),
        (
            "class Local; def safe; end; end; Local = unknown; local = Local.new; local.safe",
            2,
            false,
        ),
        (
            "module Local; def self.safe; end; end; Local.method",
            0,
            true,
        ),
        (
            "module Outer::Inner; def self.safe; end; end; Outer::Inner.safe",
            0,
            true,
        ),
    ] {
        let source = format!("{prefix}; Given('first') {{ work() }}; Then('second') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), count, incomplete, &source);
        assert_handler_finding(&rows, count == 2, &source);
    }
}

/// Checks cross-file named handlers retain source-location capture uncertainty while ordinary bodies remain comparable.
#[test]
fn ruby_coverage_cross_file_handlers_preserve_source_capture_uncertainty() {
    for (body, comparable) in [("work()", true), ("use(__FILE__)", false)] {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("provider.rb"),
            format!("def handler; {body}; end"),
        )
        .unwrap();
        fs::write(root.path().join("steps.rb"), "require_relative 'provider'; Given('first', &method(:handler)); Then('second', &method(:handler))").unwrap();
        let rows = project_records(root.path());
        assert_discovery(&rows, 2, !comparable, body);
        assert_handler_finding(&Value::Array(rows), comparable, body);
    }
}

/// Checks deep and qualified namespaces preserve unrelated direct handler findings.
#[test]
fn ruby_coverage_namespace_depth_does_not_remove_unrelated_direct_findings() {
    for prefix in [
        format!(
            "{} VALUE = 1; {}",
            "module Nested; ".repeat(66),
            "end; ".repeat(66)
        ),
        "module Outer; end; module Outer::Inner; VALUE = 1; end".to_owned(),
    ] {
        let source = format!("{prefix}; Given('first') {{ work() }}; Then('second') {{ work() }}");
        let (_, rows, _) = analyze(&source, &[]);
        assert_discovery(rows.as_array().unwrap(), 2, false, &source);
        assert_handler_finding(&rows, true, &source);
    }
}

/// Checks writes in a sibling deferred handler remove captured-value equivalence from otherwise identical handlers.
#[test]
fn ruby_coverage_other_deferred_handlers_invalidate_captured_values() {
    for write in ["value = 2", "value += 1"] {
        let source = format!("value = 1; Given('writer') {{ {write} }}; Given('first') {{ read(value) }}; Then('second') {{ read(value) }}");
        assert_handler_outcome(&source, 3, false);
    }
}

// ===========================================================================================
// Ordinary action streams (K5.3): TypeScript-style call events for handlers without configured
// assertion evidence, the identical-stream near veto, untrusted `expect` policy, loader arity.
// ===========================================================================================

/// Runs a Ruby project with the near threshold the parity fixtures use and reports the handler
/// rules, corpus completeness and exit code.
fn action_rows(source: &str, extra: &[&str]) -> (Vec<String>, bool, i32) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join(".cuke-dedup.json"),
        r#"{"threshold":100,"nearDuplicateHandlerSimilarity":0.5,"rules":{"unused-definition":"off"}}"#,
    )
    .unwrap();
    fs::write(dir.path().join("steps.rb"), source).unwrap();
    let output = run_project(dir.path(), "*.rb", extra);
    let rows = records(output.stdout);
    let summary = rows.last().unwrap();
    let rules = common::active_handler_rules(&rows);
    (
        rules,
        summary["corpus"]["incomplete"].as_bool().unwrap(),
        output.status.code().unwrap(),
    )
}

/// Two near-worded registrations with the given handler bodies.
fn action_pair(first: &str, second: &str) -> String {
    format!("Given('the parcel status is verified') {{ {first} }}\nGiven('the parcel status is now verified') {{ {second} }}\n")
}

/// Asserts the handler rules of one near-worded pair and that the corpus stays complete.
fn check_action_pair(label: &str, first: &str, second: &str, expected: &[&str]) {
    let (rules, incomplete, _) = action_rows(&action_pair(first, second), &[]);
    assert_eq!(rules, expected, "{label}");
    assert!(!incomplete, "{label}");
}

const DUP: &[&str] = &["duplicate-handler", "near-duplicate-step"];
const NEAR: &[&str] = &["near-duplicate-step"];
const PARAM: &[&str] = &["parameterization-candidate"];
const NONE: &[&str] = &[];

/// Receiverless literal calls form structural classes only when the complete call sequence is
/// modeled; dynamic arguments and conflicting effects retain their existing final outcomes.
#[test]
fn receiverless_literal_calls_form_only_closed_structural_classes() {
    for (label, first, second, expected) in [
        ("parenthesized literals", "perform(1)", "perform(2)", PARAM),
        ("command-call syntax", "perform(1)", "perform 2", PARAM),
        (
            "literal sequence",
            "prepare(1); perform('a')",
            "prepare(2); perform('b')",
            PARAM,
        ),
        (
            "explicit receiver control",
            "page.perform(1)",
            "page.perform(2)",
            PARAM,
        ),
        ("different methods", "perform(1)", "other(2)", NONE),
        (
            "implicit and explicit self",
            "perform(1)",
            "self.perform(2)",
            NONE,
        ),
        (
            "different literal kinds",
            "perform('one')",
            "perform(2)",
            NONE,
        ),
        ("different arity", "perform(1)", "perform(2, 3)", NONE),
        (
            "different call order",
            "prepare(1); perform(2)",
            "perform(3); prepare(4)",
            NEAR,
        ),
        ("extra effect", "perform(1)", "perform(2); audit()", NEAR),
        (
            "dynamic arguments",
            "perform(value)",
            "perform(other)",
            NEAR,
        ),
        (
            "nested calls",
            "perform(build(1))",
            "perform(build(2))",
            NONE,
        ),
        (
            "attached blocks",
            "perform(1) { audit() }",
            "perform(2) { audit() }",
            NONE,
        ),
        (
            "untrusted assertion factory",
            "expect(1)",
            "expect(2)",
            NONE,
        ),
    ] {
        check_action_pair(label, first, second, expected);
    }

    let parameterized = "Given('the parcel status is verified') { |value| perform(1) }\nGiven('the parcel status is now verified') { |value| perform(2) }\n";
    let (rules, incomplete, _) = action_rows(parameterized, &[]);
    assert_eq!(rules, NONE, "handler parameters");
    assert!(!incomplete, "handler parameters");
}

/// Brace, `do...end` and named-method handlers preserve the same receiverless-call outcome.
#[test]
fn receiverless_literal_calls_preserve_sibling_handler_forms() {
    let sources = [
        action_pair("perform(1)", "perform(2)"),
        "Given('the parcel status is verified') do perform(1) end\nGiven('the parcel status is now verified') do perform(2) end\n".to_owned(),
        "def first_handler; perform(1); end\ndef second_handler; perform(2); end\nGiven('the parcel status is verified', &method(:first_handler))\nGiven('the parcel status is now verified', &method(:second_handler))\n".to_owned(),
    ];
    for source in sources {
        let (rules, incomplete, _) = action_rows(&source, &[]);
        assert_eq!(rules, PARAM, "{source}");
        assert!(!incomplete, "{source}");
    }
}

/// Action events name the receiver-chain root and method; wording findings need ordered event
/// overlap and at least one differing event.
#[test]
fn action_streams_compare_ordinary_handlers_like_the_typescript_frontend() {
    for (label, first, second, expected) in [
        // A1: a fluent chain collapses to its root, so the direct and fluent click overlap 50%.
        (
            "direct and fluent action",
            "page.click('#save')",
            "page.locator('#save').click()",
            NEAR,
        ),
        (
            "different actions",
            "page.click('#save')",
            "page.fill('#save')",
            NONE,
        ),
        // A2: an extra call keeps the pair near until overlap drops below the threshold.
        (
            "extra wait",
            "page.goto('/login')",
            "page.goto('/login'); page.wait_for_load_state()",
            NEAR,
        ),
        (
            "three extra calls",
            "page.goto('/login')",
            "page.goto('/login'); warm(); sync(); flush()",
            NONE,
        ),
        // A3: identical callback bodies under different wrappers; different bodies under one.
        (
            "callback bodies match",
            "alpha { load(); render(); assert_rows() }",
            "beta { load(); render(); assert_rows() }",
            NEAR,
        ),
        (
            "callback bodies differ",
            "with_transaction { load_cart(); apply_discount(); save() }",
            "with_transaction { load_order(); apply_shipping(); commit() }",
            NONE,
        ),
        // A4: a bare helper read is a call, so differing helpers are one differing event.
        (
            "bare helper arguments",
            "click_button(deep_one)",
            "click_button(deep_two)",
            NEAR,
        ),
        (
            "identical bare helpers",
            "click_button(deep_one)",
            "click_button(deep_one)",
            DUP,
        ),
        // A6: a receiverless root call keeps its name as the base.
        (
            "different root calls",
            "helper('x').run",
            "other('x').run",
            NONE,
        ),
        // The root call records no event of its own, so both spellings are one sequence.
        (
            "receiverless root call with parentheses",
            "helper.run",
            "helper().run; audit()",
            NEAR,
        ),
        (
            "same root call plus flush",
            "helper(x).run",
            "helper(x).run; helper(x).flush",
            NEAR,
        ),
        // A7: ordered overlap below, at and above one half.
        (
            "one of three",
            "warm(); sync(); flush()",
            "warm(); purge(); seal()",
            NONE,
        ),
        ("one of two", "warm(); sync()", "warm(); flush()", NEAR),
        (
            "two of three",
            "warm(); sync(); flush()",
            "warm(); sync(); purge()",
            NEAR,
        ),
        // A8: order and repetition count through the ordered subsequence.
        ("reordered", "warm(); sync()", "sync(); warm()", NEAR),
        ("repeated", "warm(); warm()", "warm()", NEAR),
        // A9: control flow alone has no call anchor and identical streams are not near.
        (
            "control flow only",
            "if @flag\n  @x = 1\nend",
            "if @flag\n  @x = 2\nend",
            NONE,
        ),
        // B1/B2/B4: identical streams behind different syntax are never near.
        (
            "symbol values",
            "write_status(:ready)",
            "write_status(:rejected)",
            NONE,
        ),
        (
            "identical symbol values",
            "write_status(:ready)",
            "write_status(:ready)",
            DUP,
        ),
        (
            "local literal values",
            "value = 'ready'; store(value)",
            "value = 'idle'; store(value)",
            NONE,
        ),
        (
            "next keyword only",
            "next page.click()",
            "page.click()",
            NONE,
        ),
        // B3: straight-line literal differences stay parameterization material.
        (
            "straight-line literals",
            "thing.run('a')",
            "thing.run('b')",
            PARAM,
        ),
        // B5: a conflicting value beside an extra call overlaps 75%, as in TypeScript.
        (
            "conflict beside an extra call",
            "prepare(); write(:ready); save()",
            "prepare(); write(:rejected); save(); audit()",
            NEAR,
        ),
        // Parentheses are transparent for receivers and roots; comments inside them do not count.
        (
            "parenthesized receivers",
            "(page).click('#save')",
            "(page).fill('#save')",
            NONE,
        ),
        (
            "commented parenthesized root",
            "(page).click()",
            "(page # root\n).click()",
            DUP,
        ),
        // A statement list in parentheses is not transparent: its tokens are the chain base.
        (
            "multi-statement parenthesized receiver",
            "(warm; page).click",
            "(warm; page).click; audit()",
            NEAR,
        ),
        (
            "differing multi-statement parenthesized receiver",
            "(warm; page).click",
            "(cool; page).click; audit()",
            NONE,
        ),
        // Modeled control-flow containers and modifier forms.
        (
            "case statement",
            "case mode\nwhen 1 then warm()\nend",
            "case mode\nwhen 1 then warm()\nend\nsync()",
            NEAR,
        ),
        (
            "if modifier",
            "warm() if ready",
            "warm() if ready; sync()",
            NEAR,
        ),
        (
            "while with do",
            "while busy do warm() end",
            "while busy do warm() end; sync()",
            NEAR,
        ),
        // A callable literal is a callback only when handed to a call.
        (
            "unpassed lambda container",
            "[-> { warm(); sync() }]; first()",
            "[-> { warm(); sync() }]; second()",
            NONE,
        ),
        // Different wrappers: NEAR holds only while the shared callback bodies are recorded.
        (
            "callback inside an argument array",
            "run([-> { warm(); sync() }])",
            "other([-> { warm(); sync() }]); flush()",
            NEAR,
        ),
        (
            "callback inside an argument hash",
            "run(cb: proc { warm(); sync() })",
            "other(cb: proc { warm(); sync() }); flush()",
            NEAR,
        ),
        // Order and repetition count: sorted or deduplicated streams would make these near.
        (
            "reversed three",
            "warm(); sync(); flush()",
            "flush(); sync(); warm()",
            NONE,
        ),
        (
            "repetition weighted",
            "warm(); warm(); warm()",
            "warm()",
            NONE,
        ),
        (
            "differing control flow only",
            "if @a\n  @x = 1\nend",
            "while @b\n  @x = 1\nend",
            NONE,
        ),
        // C1/C3: untrusted expect chains keep the exact-handler policy.
        (
            "bare expect polarity",
            "expect.to eq(1)",
            "expect.not_to eq(1)",
            NONE,
        ),
        (
            "parenthesized expect polarity",
            "(expect(x)).to eq(1)",
            "(expect(x)).not_to eq(1)",
            NONE,
        ),
        (
            "untrusted polarity",
            "expect(x).to eq(1)",
            "expect(x).not_to eq(1)",
            NONE,
        ),
        (
            "identical untrusted expectation",
            "expect(x).to eq(1)",
            "expect(x).to eq(1)",
            DUP,
        ),
        (
            "untrusted values",
            "expect(parcel).to eq('ready')",
            "expect(parcel).to eq('idle')",
            NONE,
        ),
        (
            "ordinary helper named expect",
            "expect(x).run()",
            "expect(x).run(); flush()",
            NONE,
        ),
        (
            "block expectation",
            "expect { risky() }.to raise_error",
            "expect { risky() }.not_to raise_error",
            NONE,
        ),
        // U1: unmodeled constructs beside shared actions keep the exact policy.
        (
            "parameterized block",
            "items.each { |i| store(i) }",
            "items.each { |i| store(i) }; audit()",
            NONE,
        ),
        (
            "identical parameterized block",
            "items.each { |i| store(i) }",
            "items.each { |i| store(i) }",
            DUP,
        ),
        // Call-form callables carry their parameters on the block, not on the call.
        (
            "parameterized lambda callback",
            "run(lambda { |i| store(i) })",
            "run(lambda { |i| store(i) }); audit()",
            NONE,
        ),
        (
            "parameterized proc callback",
            "run(proc do |i| store(i) end)",
            "run(proc do |i| store(i) end); audit()",
            NONE,
        ),
        (
            "parameterized stabby callback",
            "run(->(i) { store(i) })",
            "run(->(i) { store(i) }); audit()",
            NONE,
        ),
        (
            "element reference",
            "store(rows[0])",
            "store(rows[0]); audit()",
            NONE,
        ),
        ("operator", "store(a + b)", "store(a + b); audit()", NONE),
        ("super", "super; store()", "super; store(); audit()", NONE),
        (
            "interpolation",
            "store(\"#{x}\")",
            "store(\"#{x}\"); audit()",
            NONE,
        ),
        ("splat", "store(*args)", "store(*args); audit()", NONE),
        (
            "rescue",
            "begin; store(); rescue; recover(); end",
            "begin; store(); rescue; recover(); end; audit()",
            NONE,
        ),
    ] {
        check_action_pair(label, first, second, expected);
    }
}

/// `def` handlers and declared lambdas feed the action stream without naming themselves.
#[test]
fn action_streams_cover_method_handlers_and_declared_callables() {
    let methods = "def first\n  first_page = page\n  first_page.goto('/dashboard')\nend\ndef second\n  second_page = page\n  second_page.goto('/dashboard')\nend\nGiven('the parcel status is verified', &method(:first))\nGiven('the parcel status is now verified', &method(:second))\n";
    assert_eq!(action_rows(methods, &[]).0, DUP);
    // Ruby rejects `yield` in a top-level block, so its pair uses `def` handlers. The control
    // without `yield` stays near.
    for (label, prefix, expected) in [("yield", "  yield\n", NONE), ("no yield", "", NEAR)] {
        let source = format!(
            "def first\n{prefix}  store()\nend\ndef second\n{prefix}  store()\n  audit()\nend\nGiven('the parcel status is verified', &method(:first))\nGiven('the parcel status is now verified', &method(:second))\n"
        );
        let (rules, incomplete, _) = action_rows(&source, &[]);
        assert_eq!(rules, expected, "{label}");
        assert!(!incomplete, "{label}");
    }
    for (label, first, second, expected) in [
        (
            "expanded declaration",
            "act = -> { page.goto('/a') }; act.call",
            "act = -> { page.goto('/a') }; act.call; page.wait()",
            NEAR,
        ),
        (
            "declaration never invoked",
            "act = -> { page.goto('/a') }",
            "act = -> { page.goto('/b') }",
            NONE,
        ),
        (
            "parameterized invocation",
            "act = ->(v) { page.goto(v) }; act.call('/a')",
            "act = ->(v) { page.goto(v) }; act.call('/a'); page.wait()",
            NONE,
        ),
        (
            "immediately invoked lambda",
            "(-> { page.goto('/a') }).call",
            "(-> { page.goto('/a') }).call; page.wait()",
            NEAR,
        ),
        // Executed bodies carry their calls: a different executed call separates the pair, and an
        // unexecuted declaration shared by both contributes nothing.
        (
            "expanded conflicting bodies",
            "act = -> { page.goto('/a') }; act.call",
            "act = -> { page.fill('/a') }; act.call",
            NONE,
        ),
        (
            "shared unexecuted declaration",
            "act = -> { warm(); sync() }; first()",
            "act = -> { warm(); sync() }; second()",
            NONE,
        ),
    ] {
        check_action_pair(label, first, second, expected);
    }
}

/// Constant roots keep the resolved value identity, so equal constants stay one handler.
#[test]
fn action_streams_keep_constant_root_values() {
    let source = "LEFT = 1\nRIGHT = 1\nOTHER = 2\nGiven('the parcel status is verified') { LEFT.touch() }\nGiven('the parcel status is now verified') { RIGHT.touch() }\nGiven('the archive badge is visible') { OTHER.touch() }\n";
    assert_eq!(action_rows(source, &[]).0, DUP);
}

/// An identical-stream pair never takes a candidate slot from a pair that can become near.
#[test]
fn identical_stream_decoys_do_not_consume_the_candidate_budget() {
    let source = "Given('the parcel status is verified') { write_status(:ready) }\nGiven('the parcel status is now verified') { write_status(:rejected) }\nGiven('the archive badge is visible') { page.goto('/login') }\nGiven('the archive badge is now visible') { page.goto('/login'); page.wait_for_load_state() }\n";
    let (rules, incomplete, code) = action_rows(source, &["--max-candidate-comparisons", "1"]);
    assert_eq!(rules, NEAR);
    assert!(!incomplete);
    assert_eq!(code, 0);
    let (rules, _, _) = action_rows(source, &[]);
    assert_eq!(rules, NEAR);
}

/// Loader calls without operands load nothing; any operand keeps the dependency diagnostic.
#[test]
fn loader_calls_without_operands_are_ordinary_calls() {
    for (label, body, incomplete) in [
        ("load without operands", "alpha { load(); render() }", false),
        ("require without operands", "require(); render()", false),
        (
            "require_relative without operands",
            "require_relative()",
            false,
        ),
        ("autoload without operands", "autoload()", false),
        ("comment-only operands", "load(# none\n)", false),
        ("block form", "load() { render() }", false),
        ("block argument only", "load(&blk)", false),
        ("string operand", "load('support/env.rb')", true),
        ("variable operand", "load(path)", true),
        ("splat operand", "load(*paths)", true),
        (
            "qualified receiver with operand",
            "Kernel.load('support/env.rb')",
            true,
        ),
    ] {
        let source = format!("Given('the parcel status is verified') {{ {body} }}\n");
        let (_, observed, _) = action_rows(&source, &[]);
        assert_eq!(observed, incomplete, "{label}");
    }
}

// ---------------------------------------------------------------------------------------------
// Shared-engine workflows (baselines, changed mode, exit policy, reporters) over Ruby sources.
// ---------------------------------------------------------------------------------------------

/// Two definitions with one matcher and different bodies: one `duplicate-matcher` finding.
const RUBY_DUPLICATE_PAIR: &str =
    "Given('same step') { first() }\nGiven('same step') { second() }\n";

/// Git with the hook-exported repository environment removed, so fixture commands stay sandboxed.
fn ruby_fixture_git() -> ProcessCommand {
    let mut command = ProcessCommand::new("git");
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_CEILING_DIRECTORIES",
    ] {
        command.env_remove(variable);
    }
    command
}

/// Runs a fixture Git command in `root` and returns its stdout as UTF-8, failing on a non-zero exit.
fn ruby_git(root: &Path, args: &[&str]) -> String {
    String::from_utf8(ruby_git_bytes(root, args)).unwrap()
}

/// Runs a fixture Git command in `root` and returns its raw stdout, which holds non-UTF-8 paths
/// verbatim, failing on a non-zero exit.
fn ruby_git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = ruby_fixture_git()
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// Initializes a Git repository at `root` with a stable identity and a single initial commit.
fn ruby_init_repository(root: &Path) {
    ruby_init_repository_adding(root, ".");
}

/// Initializes a Git repository at `root` whose initial commit holds only `pathspec`.
fn ruby_init_repository_adding(root: &Path, pathspec: &str) {
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
        &["add", pathspec],
        &["commit", "-qm", "initial"],
    ] {
        ruby_git(root, args);
    }
}

/// Commits the index in `root` as `message` under a one-off committer identity.
fn ruby_commit(root: &Path, message: &str) {
    let identity = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
    ];
    ruby_git(root, &[&identity[..], &["commit", "-qm", message]].concat());
}

/// Writes `contents` at `relative` under `root`, creating parent directories.
fn ruby_write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    path.parent().map(fs::create_dir_all).unwrap().unwrap();
    fs::write(path, contents).unwrap();
}

/// Writes a `bytes`-long file of authored comment lines, valid as Ruby and as Gherkin.
fn ruby_write_sized(root: &Path, relative: &str, bytes: usize) {
    let line = "# filler line of authored text\n";
    let mut contents = line.repeat(bytes / line.len());
    contents.push_str(&"#".repeat(bytes - contents.len()));
    ruby_write(root, relative, &contents);
}

/// The binary run from `root` on `.` with the Ruby opt-in definitions `pattern`.
fn ruby_cli(root: &Path, pattern: &str) -> Command {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command
        .current_dir(root)
        .args([".", "--definitions", pattern]);
    command
}

/// Executes a prepared CLI command with JSONL output and extra arguments, returning its exit code, parsed records and stderr.
fn ruby_jsonl(mut command: Command, extra: &[&str]) -> (i32, Vec<Value>, String) {
    let output = command
        .args(["--reporters", "jsonl", "--no-metrics"])
        .args(extra)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        records(output.stdout),
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// Counts finding records by `active` state: `(active, suppressed)`.
fn ruby_finding_states(rows: &[Value]) -> (usize, usize) {
    let findings = rows.iter().filter(|row| row["type"] == "finding");
    let active = findings.clone().filter(|row| row["active"] == true).count();
    (active, findings.count() - active)
}

/// Reads a JSON report file.
fn ruby_report(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// Sums a baseline's per-fingerprint counts; `None` when any count is not an integer.
fn ruby_baseline_total(baseline: &Value) -> Option<u64> {
    let counts = baseline["fingerprints"].as_object().unwrap().values();
    counts.map(Value::as_u64).sum()
}

/// Counts a JSON report's findings by suppression: `(unsuppressed, suppressed)`.
fn ruby_suppression_states(report: &Value) -> (usize, usize) {
    let findings = report["findings"].as_array().unwrap();
    let suppressed = findings
        .iter()
        .filter(|finding| !finding["suppression"].is_null())
        .count();
    (findings.len() - suppressed, suppressed)
}

/// Asserts that each JSON pointer in `expected` resolves in `value` to the paired value.
fn ruby_assert_pointers(value: &Value, expected: &[(&str, Value)]) {
    for (pointer, want) in expected {
        assert_eq!(value.pointer(pointer), Some(want), "{pointer}");
    }
}

/// `ruby_cli` over `*.rb` in `root`, compared against the baseline at `revision`.
fn ruby_from_ref(root: &Path, revision: &str) -> Command {
    let mut command = ruby_cli(root, "*.rb");
    command.args(["--baseline-from-ref", revision]);
    command
}

/// A semantic baseline written from Ruby findings survives a move and a reversed pair order,
/// and suppresses only as many same-fingerprint findings as it counts.
#[test]
fn ruby_semantic_baseline_is_updated_moved_and_gated_by_new_findings() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "steps.rb", RUBY_DUPLICATE_PAIR);
    ruby_cli(root, "**/*.rb")
        .args([
            "--baseline",
            ".cuke-dedup-baseline.json",
            "--update-baseline",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("updated baseline"))
        .stderr(predicate::str::contains("1 added, 0 removed, 1 total"));
    let baseline = ruby_report(&root.join(".cuke-dedup-baseline.json"));
    assert_eq!(baseline["schemaVersion"], 3);
    assert_eq!(ruby_baseline_total(&baseline), Some(1));

    // Moved, shifted down and in reversed order: the primary and related sides swap, so the
    // comparison fingerprint must not depend on pair order or on location.
    fs::remove_file(root.join("steps.rb")).unwrap();
    ruby_write(
        root,
        "moved/renamed.rb",
        "\n\nGiven('same step') { second() }\nGiven('same step') { first() }\n",
    );
    ruby_cli(root, "**/*.rb")
        .args([
            "--baseline",
            ".cuke-dedup-baseline.json",
            "--reporters",
            "terminal",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 suppressed"))
        .stdout(predicate::str::contains(
            "Duplication: 0 of 2 definitions (0.00%), threshold 0.00% — PASS",
        ));

    // A second copy of the accepted pair yields more findings with the accepted fingerprint than
    // the baseline counts: only one is suppressed. A set-valued baseline would suppress all.
    ruby_write(
        root,
        "moved/copy.rb",
        "Given('same step') { first() }\nGiven('same step') { second() }\n",
    );
    let (code, rows, _) = ruby_jsonl(
        ruby_cli(root, "**/*.rb"),
        &["--baseline", ".cuke-dedup-baseline.json"],
    );
    assert_eq!(code, 1);
    let findings = rows
        .iter()
        .filter(|row| row["type"] == "finding")
        .collect::<Vec<_>>();
    let accepted = baseline["fingerprints"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let accepted_states = findings
        .iter()
        .filter(|row| row["fingerprint"].as_str() == Some(accepted.as_str()))
        .map(|row| row["active"].as_bool().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(accepted_states.len(), 2);
    assert_eq!(accepted_states.iter().filter(|active| **active).count(), 1);
    ruby_cli(root, "**/*.rb")
        .args(["--baseline", ".cuke-dedup-baseline.json", "--fail-on-new"])
        .assert()
        .code(1);
    let baseline = ruby_report(&root.join(".cuke-dedup-baseline.json"));
    assert_eq!(ruby_baseline_total(&baseline), Some(1));
}

/// Baseline updates over Ruby findings migrate old schemas, count removals without counting
/// suppressed findings, and reject future, outdated, malformed or unsafe baseline inputs.
#[test]
fn ruby_baseline_update_migrates_counts_removals_and_rejects_invalid_inputs() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "steps.rb", RUBY_DUPLICATE_PAIR);
    let baseline_path = root.join("baseline.json");
    for version in [1, 2] {
        fs::write(
            &baseline_path,
            format!(r#"{{"schemaVersion":{version},"fingerprints":{{"legacy":1}}}}"#),
        )
        .unwrap();
        ruby_cli(root, "*.rb")
            .args(["--baseline", "baseline.json", "--update-baseline"])
            .assert()
            .success()
            .stderr(predicate::str::contains("updated baseline"));
        assert_eq!(ruby_report(&baseline_path)["schemaVersion"], 3);
    }
    fs::write(&baseline_path, r#"{"schemaVersion":99,"fingerprints":{}}"#).unwrap();
    ruby_cli(root, "*.rb")
        .args(["--baseline", "baseline.json", "--update-baseline"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("newer than supported"));

    ruby_write(
        root,
        "steps.rb",
        "Given('alpha') { one() }\nGiven('alpha') { two() }\nGiven('beta') { three() }\nGiven('beta') { four() }\n",
    );
    ruby_cli(root, "*.rb")
        .args(["--baseline", "nested/baseline.json", "--update-baseline"])
        .assert()
        .success()
        .stderr(predicate::str::contains("2 added, 0 removed, 2 total"));
    // The remaining finding is inline-suppressed, so it neither counts as added nor stays.
    ruby_write(
        root,
        "steps.rb",
        "# cuke-dedup:ignore duplicate-matcher -- already accepted elsewhere\nGiven('alpha') { one() }\nGiven('alpha') { two() }\n",
    );
    ruby_cli(root, "*.rb")
        .args(["--baseline", "nested/baseline.json", "--update-baseline"])
        .assert()
        .success()
        .stderr(predicate::str::contains("0 added, 2 removed, 0 total"));

    let nested = root.join("nested/baseline.json");
    for (contents, messages) in [
        (
            r#"{"schemaVersion":2,"fingerprints":{}}"#,
            vec![
                "unsupported baseline schema version `2` (expected `3`)",
                "regenerate it with --update-baseline",
            ],
        ),
        (
            r#"{"schemaVersion":99,"fingerprints":{}}"#,
            vec!["unsupported baseline schema"],
        ),
        ("not json", vec!["failed to parse baseline"]),
    ] {
        fs::write(&nested, contents).unwrap();
        let mut assertion = ruby_cli(root, "*.rb")
            .args(["--baseline", "nested/baseline.json"])
            .assert()
            .code(2);
        for message in messages {
            assertion = assertion.stderr(predicate::str::contains(message));
        }
    }

    for arguments in [
        vec!["--update-baseline"],
        vec!["--fail-on-new"],
        vec![
            "--baseline",
            "baseline.json",
            "--update-baseline",
            "--changed-since",
            "HEAD",
        ],
    ] {
        ruby_cli(root, "*.rb").args(arguments).assert().code(2);
    }
}

/// A Ruby duplicate-handler cluster keeps its baseline identity when its members move and
/// reorder, and a cluster that gains a member is a different, new finding.
#[test]
fn ruby_baseline_cluster_identity_ignores_location_and_member_order() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let members = ["alpha", "bravo", "charlie", "delta", "echo"];
    let source = |names: &[&str]| -> String {
        names
            .iter()
            .map(|name| format!("Given('{name}') {{ work() }}\n"))
            .collect()
    };
    ruby_write(root, "steps/a.rb", &source(&members));
    let (_, rows, _) = ruby_jsonl(ruby_cli(root, "**/*.rb"), &[]);
    let clusters: Vec<_> = rows.iter().filter(|row| row["type"] == "finding").collect();
    assert_eq!(clusters.len(), 1);
    assert_eq!(
        clusters[0]["message"],
        "5 step definitions form a connected `duplicate-handler` cluster"
    );
    ruby_cli(root, "**/*.rb")
        .args(["--baseline", "baseline.json", "--update-baseline"])
        .assert()
        .success();

    fs::remove_file(root.join("steps/a.rb")).unwrap();
    let mut reordered = members;
    reordered.reverse();
    ruby_write(
        root,
        "moved/renamed.rb",
        &format!("\n{}", source(&reordered)),
    );
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "**/*.rb"), &["--baseline", "baseline.json"]);
    assert_eq!((code, ruby_finding_states(&rows)), (0, (0, 1)));

    ruby_write(root, "moved/extra.rb", &source(&["foxtrot"]));
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "**/*.rb"), &["--baseline", "baseline.json"]);
    assert_eq!((code, ruby_finding_states(&rows)), (1, (1, 0)));
}

/// A repository directory name Git must round-trip exactly: trailing spaces off Linux.
#[cfg(not(target_os = "linux"))]
fn ruby_awkward_repository_name() -> std::path::PathBuf {
    // Trailing spaces are valid on Unix and must not be trimmed from Git's output.
    std::path::PathBuf::from(if cfg!(unix) {
        " repository "
    } else {
        "repository"
    })
}

/// A repository directory name Git must round-trip exactly: trailing spaces and a non-UTF-8 byte.
#[cfg(target_os = "linux")]
fn ruby_awkward_repository_name() -> std::path::PathBuf {
    use std::os::unix::ffi::OsStrExt;
    // Linux also permits non-UTF-8 bytes in repository roots.
    std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b" repository-\xff "))
}

/// Writes a `post-checkout` hook under `root` that fails, executable on Unix.
fn ruby_write_failing_hook(root: &Path) {
    ruby_write(root, "hooks/post-checkout", "#!/bin/sh\nexit 99\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = root.join("hooks/post-checkout");
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// `--baseline-from-ref` over Ruby sources compares against history under the current policy,
/// tolerates current parse failures unless strict, and never mutates the checkout.
#[test]
fn ruby_baseline_from_ref_compares_history_without_mutating_the_checkout() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join(ruby_awkward_repository_name());
    // Raw bytes: on Linux the repository name is not UTF-8 and appears in worktree listings.
    let git = |args: &[&str]| ruby_git_bytes(&root, args);
    fs::create_dir(&root).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.invalid"],
        &["config", "user.name", "Test"],
    ] {
        git(args);
    }
    let scope = root.join("packages/suite");
    ruby_write(&scope, "README.md", "Synthetic suite\n");
    for args in [
        &["add", "."][..],
        &["commit", "-qm", "empty suite"],
        &["tag", "empty-suite"],
    ] {
        git(args);
    }
    ruby_write(
        &scope,
        "steps.rb",
        "Given('shared') { first() }\nGiven('shared') { second() }\n",
    );
    ruby_write(
        &scope,
        "example.feature",
        "Feature: Example\n  Scenario: Example\n    Given shared\n",
    );
    // The old policy disables all rules. The current explicit overrides must govern BOTH scans.
    let rules: serde_json::Map<String, Value> = cuke_dedup::model::Rule::ALL
        .iter()
        .map(|rule| (rule.to_string(), Value::from("off")))
        .collect();
    ruby_write(
        &scope,
        ".cuke-dedup.json",
        &serde_json::json!({ "rules": rules }).to_string(),
    );
    ruby_write(&root, ".gitattributes", "*.rb filter=unsafe\n");
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    // These would break checkout if the snapshot inherited repository config or hooks.
    ruby_write_failing_hook(&root);
    for setting in [
        ["core.hooksPath", "hooks"],
        ["filter.unsafe.required", "true"],
        ["filter.unsafe.smudge", "nonexistent-cuke-filter"],
    ] {
        git(&[&["config"][..], &setting].concat());
    }
    let checkout_state = || {
        [
            git(&["rev-parse", "HEAD"]),
            git(&["ls-files", "--stage"]),
            git(&["worktree", "list", "--porcelain"]),
        ]
    };
    let before = checkout_state();
    fs::rename(scope.join("steps.rb"), scope.join("renamed café.rb")).unwrap();
    let warn_on_matcher = ["--rule", "duplicate-matcher=warning"];
    let run = |allowance: &str, expected: i32| {
        let mut command = ruby_from_ref(&scope, "HEAD");
        command
            .env("GIT_DIR", sandbox.path().join("not-a-repository"))
            .env("GIT_CONFIG_GLOBAL", root.join(".git/config"));
        for (key, value) in [
            ("git_config_count", "2"),
            ("gIt_cOnFiG_kEy_0", "filter.unsafe.required"),
            ("git_config_value_0", "true"),
            ("git_config_key_1", "filter.unsafe.smudge"),
            ("gIt_cOnFiG_vAlUe_1", "nonexistent-cuke-filter"),
        ] {
            command.env(key, value);
        }
        command
            .args(["--fail-on-new", allowance])
            .args(warn_on_matcher)
            .args(["--reporters", "json", "--output"])
            .arg(sandbox.path().join("reports"))
            .assert()
            .code(expected);
    };
    run("0", 0);
    ruby_from_ref(&scope, "empty-suite")
        .arg("--fail-on-new=0")
        .args(warn_on_matcher)
        .arg("--output")
        .arg(sandbox.path().join("empty-report"))
        .assert()
        .code(1);
    ruby_write(&scope, "third.rb", "Given('shared') { third() }\n");
    run("0", 1);
    run("1", 0);
    let report_path = sandbox.path().join("reports/cuke-dedup.json");
    assert_eq!(ruby_suppression_states(&ruby_report(&report_path)), (1, 1));
    // A current-source parse failure is tolerated by default, but `--fail-on-unparseable` keeps it
    // fatal even under a generous new-finding allowance.
    ruby_write(&scope, "broken.rb", "Given('bad') do\n value =");
    for (strict, code) in [(false, 0), (true, 2)] {
        let mut command = ruby_from_ref(&scope, "HEAD");
        command.args(["--fail-on-new", "99"]);
        if strict {
            command.arg("--fail-on-unparseable");
        }
        command
            .args(warn_on_matcher)
            .assert()
            .code(code)
            .stderr(predicate::str::contains(
                "Ruby source contains syntax errors",
            ));
    }
    fs::remove_file(scope.join("broken.rb")).unwrap();
    assert_eq!(checkout_state(), before);
    for (path, exists) in [
        (scope.join("renamed café.rb"), true),
        (scope.join("third.rb"), true),
        (scope.join(".cuke-dedup-baseline.json"), false),
    ] {
        assert_eq!(path.exists(), exists, "{}", path.display());
    }
    let report = ruby_report(&report_path);
    let mut primary_paths = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["primary"]["path"].as_str().unwrap_or(""));
    assert!(primary_paths.all(|path| !path.contains("checkout")));
    fs::create_dir(scope.join("new-directory")).unwrap();
    ruby_from_ref(&scope.join("new-directory"), "HEAD")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "does not contain the analysis directory",
        ));
    for (args, message) in [
        (&["--baseline-from-ref", "missing-ref"][..], "baseline"),
        (&["--baseline-from-ref=--help"], "baseline"),
        (
            &["--baseline-from-ref", "HEAD", "--baseline", "baseline.json"],
            "cannot be used",
        ),
        (
            &["--baseline-from-ref", "HEAD", "--update-baseline"],
            "cannot be used",
        ),
        (&["--fail-on-new"], "required"),
    ] {
        ruby_cli(&scope, "*.rb")
            .args(args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains(message));
    }
}

/// An incomplete Ruby base revision is rejected under `--fail-on-incomplete` even when the
/// current files are valid, and is tolerated with a visible warning by default.
#[test]
fn ruby_baseline_from_ref_rejects_or_reports_incomplete_history() {
    let valid_feature = "Feature: Example\n  Scenario: Example\n    Given shared\n";
    // Control: a complete base under the same flags passes, so each rejection below is caused
    // by its base, named by `cause`.
    let directory = tempfile::tempdir().unwrap();
    ruby_write(directory.path(), "steps.rb", "Given('shared') { work() }\n");
    ruby_write(directory.path(), "example.feature", valid_feature);
    ruby_init_repository(directory.path());
    ruby_from_ref(directory.path(), "HEAD")
        .args(["--fail-on-new=0", "--fail-on-incomplete"])
        .assert()
        .code(0);
    for (bad_source, feature, cause) in [
        (
            "Given('shared') do\n value =",
            Some(valid_feature),
            "syntax errors",
        ),
        (
            "require 'missing/glue'\nGiven('shared') { work() }\n",
            Some(valid_feature),
            "dependency is unresolved",
        ),
        (
            "HELPER = 42\n",
            Some(valid_feature),
            "kept no step definitions",
        ),
        ("Given('shared') { work() }\n", None, "matched no files"),
        (
            "Given('shared') { work() }\n",
            Some("invalid Gherkin"),
            "failed to parse Gherkin feature",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        ruby_write(root, "steps.rb", bad_source);
        if let Some(feature) = feature {
            ruby_write(root, "example.feature", feature);
        }
        ruby_init_repository(root);
        ruby_write(root, "steps.rb", "Given('shared') { work() }\n");
        ruby_write(root, "example.feature", valid_feature);
        // Control: the current corpus alone is complete.
        ruby_cli(root, "*.rb")
            .arg("--fail-on-incomplete")
            .assert()
            .code(0);
        ruby_from_ref(root, "HEAD")
            .args(["--fail-on-new=0", "--fail-on-incomplete"])
            .assert()
            .code(2)
            .stderr(
                predicate::str::contains("baseline")
                    .and(predicate::str::contains("incomplete"))
                    .and(predicate::str::contains(cause)),
            );
    }

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    // The base still extracts the real definition; only the unparseable sibling is lost.
    ruby_write(root, "steps.rb", "Given('shared') { work() }\n");
    ruby_write(root, "broken.rb", "Given('broken') do\n value =");
    ruby_write(root, "example.feature", valid_feature);
    ruby_init_repository(root);
    fs::remove_file(root.join("broken.rb")).unwrap();
    ruby_from_ref(root, "HEAD").assert().success().stderr(
        predicate::str::contains("baseline revision `HEAD` is incomplete")
            .and(predicate::str::contains("--fail-on-incomplete")),
    );
    ruby_from_ref(root, "HEAD")
        .arg("--fail-on-incomplete")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("incomplete"));
}

/// A Ruby base revision truncated by the structural-class limit is incomplete, and submodules
/// are refused whether real or injected or hidden by Git replacement objects.
#[test]
fn ruby_baseline_from_ref_rejects_truncated_base_and_unmaterialized_submodules() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let git = |args: &[&str]| ruby_git(root, args);
    git(&["init", "-q"]);
    // Receiver calls with literal arguments form one structural class of ten definitions.
    let source: String = (0..10)
        .map(|index| format!("Given('operation label {index}') {{ page.perform({index}) }}\n"))
        .collect();
    ruby_write(root, "steps.rb", &source);
    ruby_write(
        root,
        "example.feature",
        "Feature: Example\n  Scenario: Example\n    Given operation label 0\n",
    );
    git(&["add", "."]);
    ruby_commit(root, "base");
    ruby_write(
        root,
        "steps.rb",
        "Given('operation label 0') { page.perform(0) }\n",
    );
    ruby_from_ref(root, "HEAD")
        .args(["--max-structural-class-comparisons", "2"])
        .arg("--fail-on-incomplete")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "baseline revision `HEAD` is incomplete",
        ));
    let rev_parse = |revision: &str| git(&["rev-parse", revision]);
    let oid = rev_parse("HEAD");
    let gitlink_entry = ["--cacheinfo", "160000", oid.trim(), "vendor"];
    git(&[&["update-index", "--add"][..], &gitlink_entry].concat());
    ruby_commit(root, "gitlink");
    ruby_from_ref(root, "HEAD")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unsupported submodules"));
    let gitlink = rev_parse("HEAD");
    let gitlink_tree = rev_parse("HEAD^{tree}");
    let clean_tree = rev_parse(&format!("{}^{{tree}}", oid.trim()));
    for (original, replacement) in [
        (gitlink.trim(), oid.trim()),
        (gitlink_tree.trim(), clean_tree.trim()),
    ] {
        // A replacement must not hide a real submodule from the snapshot pre-check.
        git(&["replace", original, replacement]);
        ruby_from_ref(root, gitlink.trim())
            .assert()
            .code(2)
            .stderr(predicate::str::contains("unsupported submodules"));
        git(&["replace", "-d", original]);
        // Conversely, a replacement must not inject a submodule into a clean base.
        git(&["replace", replacement, original]);
        ruby_from_ref(root, oid.trim()).assert().code(0);
        git(&["replace", "-d", replacement]);
    }
}

/// Changed mode decodes staged Unicode, untracked and leading-space Ruby paths relative to a
/// repository subdirectory, keeps findings that reach a changed file as primary or related
/// location, and drops findings among unchanged files only.
#[test]
fn ruby_changed_since_decodes_paths_and_keeps_findings_that_reach_changed_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "steps/existing.rb",
        "Given('shared step') { existing() }\n",
    );
    ruby_init_repository(root);
    ruby_write(
        root,
        "steps/café changed.rb",
        "Given('shared step') { changed() }\n",
    );
    ruby_git(root, &["add", "steps/café changed.rb"]);
    ruby_cli(root, "**/*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("duplicate-matcher"))
        .stdout(predicate::str::contains("steps/café changed.rb"));
    ruby_cli(root, "**/*.rb")
        .args(["--changed-since", "HEAD", "--threshold", "100"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Duplication: 2 of 2 definitions (100.00%), threshold 100.00% — PASS",
        ));

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "packages/e2e/steps/base.rb",
        "Given('tracked step') { base_tracked() }\nGiven('new step') { base_new() }\nGiven('café step') { base_unicode() }\n",
    );
    ruby_write(
        root,
        "packages/e2e/steps/träcked.rb",
        "Given('before edit') { before() }\n",
    );
    ruby_write(
        root,
        "packages/e2e/steps/old_a.rb",
        "Given('old step') { old_a() }\n",
    );
    ruby_write(
        root,
        "packages/e2e/steps/old_b.rb",
        "Given('old step') { old_b() }\n",
    );
    ruby_init_repository(root);
    ruby_write(
        root,
        "packages/e2e/steps/träcked.rb",
        "Given('tracked step') { after() }\n",
    );
    ruby_write(
        root,
        "packages/e2e/steps/ new step.rb",
        "Given('new step') { added() }\n",
    );
    ruby_write(
        root,
        "packages/e2e/steps/café step.rb",
        "Given('café step') { changed() }\n",
    );
    let subdirectory = root.join("packages/e2e");
    let matcher_findings = |extra: &[&str]| -> Vec<(String, String)> {
        let (code, rows, _) = ruby_jsonl(ruby_cli(&subdirectory, "**/*.rb"), extra);
        assert_eq!(code, 1);
        let mut found: Vec<_> = rows
            .iter()
            .filter(|row| row["rule"] == "duplicate-matcher")
            .map(|row| {
                (
                    row["primary"]["path"].as_str().unwrap().to_owned(),
                    row["related"][0]["path"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        found.sort();
        found
    };
    // Control: a full run also reports the pair among unchanged files.
    assert_eq!(matcher_findings(&[]).len(), 4);
    assert_eq!(
        matcher_findings(&["--changed-since", "HEAD"]),
        [
            ("steps/ new step.rb".to_owned(), "steps/base.rb".to_owned()),
            ("steps/base.rb".to_owned(), "steps/café step.rb".to_owned()),
            // The changed file is only the related location here.
            ("steps/base.rb".to_owned(), "steps/träcked.rb".to_owned()),
        ]
    );
}

/// Asserts changed mode reports the changed pair: terminal names the rule, JSONL has two active.
#[cfg(unix)]
fn ruby_assert_changed_pair_reported(root: &Path) {
    ruby_cli(root, "**/*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("duplicate-matcher"));
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "**/*.rb"), &["--changed-since", "HEAD"]);
    assert_eq!((code, ruby_finding_states(&rows)), (1, (2, 0)));
}

/// Changed mode keeps Ruby files whose names contain a newline, tracked and untracked.
#[cfg(unix)]
#[test]
fn ruby_changed_since_preserves_newlines_in_unix_names() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "steps/existing.rb",
        "Given('shared step') { existing_shared() }\nGiven('tracked step') { existing_tracked() }\n",
    );
    ruby_write(
        root,
        "steps/line\nbreak.rb",
        "Given('before') { before() }\n",
    );
    ruby_init_repository(root);
    // Control: nothing changed yet, so nothing is reported.
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "**/*.rb"), &["--changed-since", "HEAD"]);
    assert_eq!((code, ruby_finding_states(&rows)), (0, (0, 0)));
    ruby_write(
        root,
        "steps/line\nbreak.rb",
        "Given('tracked step') { changed_tracked() }\n",
    );
    ruby_write(
        root,
        "steps/new\nline.rb",
        "Given('shared step') { changed_new() }\n",
    );
    ruby_assert_changed_pair_reported(root);
}

/// Changed mode keeps Ruby files whose names are not UTF-8, tracked and untracked.
#[cfg(target_os = "linux")]
#[test]
fn ruby_changed_since_preserves_non_utf8_linux_names() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "steps/existing.rb",
        "Given('shared step') { existing_shared() }\nGiven('tracked step') { existing_tracked() }\n",
    );
    let tracked = root
        .join("steps")
        .join(OsString::from_vec(b"tracked-\xfe.rb".to_vec()));
    fs::write(&tracked, "Given('before') { before() }\n").unwrap();
    ruby_init_repository(root);
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "**/*.rb"), &["--changed-since", "HEAD"]);
    assert_eq!((code, ruby_finding_states(&rows)), (0, (0, 0)));
    fs::write(&tracked, "Given('tracked step') { changed_tracked() }\n").unwrap();
    fs::write(
        root.join("steps")
            .join(OsString::from_vec(b"non-utf8-\xff.rb".to_vec())),
        "Given('shared step') { changed_new() }\n",
    )
    .unwrap();
    ruby_assert_changed_pair_reported(root);
}

/// Changed mode over Ruby sources rejects unsafe or unresolvable revisions, non-repositories,
/// Git-ignored roots and an inherited Git environment instead of weakening the gate.
#[test]
fn ruby_changed_since_rejects_unsafe_revisions_roots_and_environments() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "steps.rb", RUBY_DUPLICATE_PAIR);
    ruby_init_repository(root);
    for (revision, message) in [
        ("--diff-filter=X", "invalid --changed-since revision"),
        ("", "invalid --changed-since revision"),
        (" ", "invalid --changed-since revision"),
        ("--all", "invalid --changed-since revision"),
        (
            "missing-revision",
            "could not resolve --changed-since revision `missing-revision`",
        ),
    ] {
        ruby_cli(root, "*.rb")
            .arg(format!("--changed-since={revision}"))
            .assert()
            .code(2)
            .stderr(predicate::str::contains(message));
    }

    let ignored = tempfile::tempdir().unwrap();
    ruby_write(ignored.path(), ".gitignore", "ignored/\n");
    ruby_write(
        ignored.path(),
        "ignored/steps.rb",
        "Given('ignored step') { work() }\n",
    );
    ruby_init_repository_adding(ignored.path(), ".gitignore");
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .current_dir(ignored.path())
        .args([
            "ignored",
            "--definitions",
            "*.rb",
            "--changed-since",
            "HEAD",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("ignored by Git"));

    // The analyzed root is not a repository, so only a leaked environment could resolve one.
    let decoy = tempfile::tempdir().unwrap();
    ruby_write(decoy.path(), "sentinel.txt", "sentinel\n");
    ruby_init_repository(decoy.path());
    let outside = tempfile::tempdir().unwrap();
    ruby_write(
        outside.path(),
        "steps.rb",
        "Given('shared step') { work() }\n",
    );
    ruby_cli(outside.path(), "*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "changed-files mode requires a Git repository",
        ));
    ruby_cli(outside.path(), "*.rb")
        .env("GIT_DIR", decoy.path().join(".git"))
        .env("GIT_WORK_TREE", decoy.path())
        .env("GIT_INDEX_FILE", decoy.path().join(".git/index"))
        .args(["--changed-since", "HEAD"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "changed-files mode requires a Git repository",
        ));
    assert_eq!(ruby_git(decoy.path(), &["ls-files"]), "sentinel.txt\n");
}

/// Completeness failures in unchanged Ruby sources and features still surface in changed mode:
/// unresolved registrations warn, syntax errors warn or fail under the flag, and unreadable,
/// oversized or unparseable inputs fail closed.
#[test]
fn ruby_changed_since_keeps_completeness_failures_of_unchanged_inputs() {
    let changed_run = |setup: &dyn Fn(&Path)| {
        let directory = tempfile::tempdir().unwrap();
        setup(directory.path());
        ruby_init_repository(directory.path());
        ruby_write(directory.path(), "changed.txt", "changed\n");
        directory
    };

    let unresolved = changed_run(&|root| {
        ruby_write(
            root,
            "steps.rb",
            "# a dynamic matcher cannot be resolved statically\nGiven(build_pattern) { work() }\n",
        );
    });
    ruby_cli(unresolved.path(), "*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "steps.rb:2:1: Ruby registration requires a static matcher and a statically resolved handler",
        ));

    let malformed = changed_run(&|root| ruby_write(root, "steps.rb", "Given('broken step') do\n"));
    ruby_cli(malformed.path(), "*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Ruby source contains syntax errors",
        ));
    ruby_cli(malformed.path(), "*.rb")
        .args(["--changed-since", "HEAD", "--fail-on-unparseable"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "Ruby source contains syntax errors",
        ));

    let unreadable = changed_run(&|root| fs::write(root.join("steps.rb"), [0xff]).unwrap());
    ruby_cli(unreadable.path(), "*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("not valid UTF-8"));

    let oversized = changed_run(&|root| {
        ruby_write_sized(root, "steps.rb", 8 * 1024 * 1024 + 1);
        ruby_write_sized(root, "features/example.feature", 8 * 1024 * 1024 + 1);
    });
    ruby_cli(oversized.path(), "*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("definition source"))
        .stderr(predicate::str::contains("feature file"));

    let oversized_feature = changed_run(&|root| {
        ruby_write(root, "steps.rb", "Given('small step') { work() }\n");
        ruby_write_sized(root, "features/example.feature", 8 * 1024 * 1024 + 1);
    });
    ruby_cli(oversized_feature.path(), "*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("feature file"))
        .stderr(predicate::str::contains("input limit"))
        .stderr(predicate::str::contains("definition source").not());

    let broken_feature = tempfile::tempdir().unwrap();
    ruby_write(
        broken_feature.path(),
        "steps.rb",
        "Given('a step') { work() }\n",
    );
    ruby_write(
        broken_feature.path(),
        "broken.feature",
        "Scenario: Missing feature\n  Given a step\n",
    );
    ruby_init_repository(broken_feature.path());
    ruby_cli(broken_feature.path(), "*.rb")
        .args(["--changed-since", "HEAD"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "found no tracked or untracked files",
        ))
        .stderr(predicate::str::contains("failed to parse Gherkin feature"));

    let unparsed = tempfile::tempdir().unwrap();
    ruby_write(
        unparsed.path(),
        "vendor/broken.feature",
        "Scenario: Missing feature\n  Given a step\n",
    );
    ruby_init_repository(unparsed.path());
    ruby_write(
        unparsed.path(),
        "steps/new.rb",
        "Given('new step') { work() }\n",
    );
    ruby_cli(unparsed.path(), "**/*.rb")
        .args(["--changed-since", "HEAD"])
        .args(["--rule", "unused-definition=error"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("unused-definition").not())
        .stderr(
            predicate::str::contains("no discovered feature file was parsed successfully")
                .and(predicate::str::contains("failed to parse Gherkin feature")),
        );
}

/// Exit status over Ruby findings follows rule severity, ignores the duplication threshold for
/// non-duplication errors, and honours inline, configured and explicit-config suppression policy.
#[test]
fn ruby_exit_policy_follows_severity_threshold_and_suppressions() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "steps.rb", RUBY_DUPLICATE_PAIR);
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .current_dir(root)
        .args([
            "check",
            ".",
            "--definitions",
            "*.rb",
            "--rule",
            "duplicate-matcher=warning",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("[warning]"));
    ruby_write(
        root,
        "example.feature",
        "Feature: Ambiguous\n  Scenario: One\n    Given same step\n",
    );
    ruby_cli(root, "*.rb")
        .args(["--threshold", "100"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("threshold 100.00% — PASS"))
        .stdout(predicate::str::contains("ambiguous-step"));

    // `--config` replaces the auto-discovered file, including its feature patterns and threshold.
    // The auto file also turns ambiguous-step off, a key team.json leaves unset: merging the two
    // files instead of replacing would hide the ambiguous-step finding asserted below.
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"threshold":0,"features":["missing/**/*.feature"],"rules":{"ambiguous-step":"off"}}"#,
    );
    ruby_write(
        root,
        "team.json",
        r#"{"threshold":100,"features":["features/**/*.feature"]}"#,
    );
    fs::remove_file(root.join("example.feature")).unwrap();
    ruby_write(
        root,
        "features/example.feature",
        "Feature: Config\n  Scenario: Explicit\n    Given same step\n",
    );
    ruby_cli(root, "*.rb")
        .args(["--config", "team.json"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("threshold 100.00% — PASS"))
        .stdout(predicate::str::contains("ambiguous-step"));
    // Control: the auto file's rule override takes effect when that file is used.
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"threshold":100,"features":["features/**/*.feature"],"rules":{"ambiguous-step":"off"}}"#,
    );
    ruby_cli(root, "*.rb")
        .assert()
        .stdout(predicate::str::contains("ambiguous-step").not());

    let inline = tempfile::tempdir().unwrap();
    ruby_write(
        inline.path(),
        "steps.rb",
        "# cuke-dedup:ignore duplicate-matcher -- intentionally separate setup\nGiven('same') { first() }\nGiven('same') { second() }\n",
    );
    ruby_cli(inline.path(), "*.rb")
        .assert()
        .success()
        .stdout(predicate::str::contains("1 suppressed"));
    ruby_write(
        inline.path(),
        "broken.rb",
        "Given('unrelated') { work() }\n# cuke-dedup:ignore duplicate-handler\nGiven('broken') { work() }\n",
    );
    ruby_cli(inline.path(), "*.rb")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "broken.rb:2:1: inline suppression must use `# cuke-dedup:ignore RULE -- REASON`",
        ));

    let ambiguous = tempfile::tempdir().unwrap();
    ruby_write(
        ambiguous.path(),
        "steps.rb",
        "Given('the gauge reads {word}') { parameterized() }\nGiven('the gauge reads high') { literal() }\n",
    );
    ruby_write(
        ambiguous.path(),
        "features/gauge.feature",
        "Feature: Gauge\n  Scenario: One\n    Given the gauge reads high\n",
    );
    // At `warning` the finding is still reported and the run succeeds.
    ruby_write(
        ambiguous.path(),
        ".cuke-dedup.json",
        r#"{"rules": {"ambiguous-step": "warning"}, "reporters": ["json", "terminal"], "output": "reports"}"#,
    );
    ruby_cli(ambiguous.path(), "*.rb")
        .assert()
        .success()
        .stdout(predicate::str::contains("[warning]"))
        .stdout(predicate::str::contains("ambiguous-step"));
    // Control: at the default severity the same corpus fails.
    ruby_write(
        ambiguous.path(),
        ".cuke-dedup.json",
        r#"{"reporters": ["json", "terminal"], "output": "reports"}"#,
    );
    ruby_cli(ambiguous.path(), "*.rb")
        .assert()
        .code(1)
        .stdout(predicate::str::contains("ambiguous-step"));
    // Suppressed: the finding is retained in the report carrying its reason, not dropped.
    ruby_write(
        ambiguous.path(),
        ".cuke-dedup.json",
        r#"{"reporters": ["json", "terminal"], "output": "reports", "suppressions": [{"rule": "ambiguous-step", "matcher": "the gauge reads high", "reason": "the literal wins at runtime"}]}"#,
    );
    ruby_cli(ambiguous.path(), "*.rb")
        .assert()
        .success()
        .stdout(predicate::str::contains("1 suppressed"));
    let report = ruby_report(&ambiguous.path().join("reports/cuke-dedup.json"));
    let ambiguity_reasons: Vec<_> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["rule"] == "ambiguous-step")
        .map(|finding| &finding["suppression"]["reason"])
        .collect();
    assert_eq!(ambiguity_reasons, ["the literal wins at runtime"]);
    assert_eq!(report["summary"]["findings"], 0);

    // `package.json` carries the Ruby definition pattern, reporters, rules and suppressions.
    let package = tempfile::tempdir().unwrap();
    ruby_write(
        package.path(),
        "package.json",
        r#"{
  "cukeDedup": {
    "definitions": ["specs/**/*.rb"],
    "features": ["specs/**/*.feature"],
    "reporters": ["json"],
    "output": "configured-reports",
    "rules": {"ambiguous-step": "off"},
    "suppressions": [{
      "rule": "duplicate-matcher",
      "matcher": "same step",
      "reason": "intentional compatibility alias"
    }]
  }
}"#,
    );
    ruby_write(package.path(), "specs/steps.rb", RUBY_DUPLICATE_PAIR);
    ruby_write(
        package.path(),
        "specs/example.feature",
        "Feature: Config\n  Scenario: One\n    Given same step\n",
    );
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .current_dir(package.path())
        .arg(".")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "configured-reports/cuke-dedup.json",
        ));
    let report = ruby_report(&package.path().join("configured-reports/cuke-dedup.json"));
    assert_eq!(report["summary"]["definitionsAnalyzed"], 2);
    assert_eq!(report["summary"]["suppressed"], 1);
    assert_eq!(
        report["findings"][0]["suppression"]["reason"],
        "intentional compatibility alias"
    );
}

/// Runs the binary on `root` with JSONL output and returns the exit code, records and stderr,
/// failing with both when no summary record was produced.
fn ruby_suppression_run(root: &Path, pattern: &str) -> (i32, Vec<Value>, String) {
    let output = ruby_cli(root, pattern)
        .args(["--reporters", "jsonl", "--no-metrics"])
        .output()
        .unwrap();
    let code = output.status.code().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let rows = records(output.stdout);
    assert!(
        rows.iter().any(|row| row["type"] == "summary"),
        "exit {code}: {stderr}"
    );
    (code, rows, stderr)
}

/// Each finding as `(rule, primary path:line, related path:line list, suppression reason)`,
/// sorted, so a test asserts which definitions each rule flagged together with its suppression
/// state.
fn ruby_suppression_rows(rows: &[Value]) -> Vec<(String, String, String, Option<String>)> {
    let location = |value: &Value| format!("{}:{}", value["path"].as_str().unwrap(), value["line"]);
    let mut findings: Vec<_> = rows
        .iter()
        .filter(|row| row["type"] == "finding")
        .map(|row| {
            (
                row["rule"].as_str().unwrap().to_owned(),
                location(&row["primary"]),
                row["related"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(location)
                    .collect::<Vec<_>>()
                    .join(","),
                row["suppression"]["reason"].as_str().map(str::to_owned),
            )
        })
        .collect();
    findings.sort();
    findings
}

/// Ruby `# cuke-dedup:ignore` directives go through the shared parser: adjacent directives each
/// suppress only their own rule on the registration below them, a pair finding takes the inline
/// reason from either of its definitions, and missing separators, unknown rules, empty reasons and reasons over 512 characters
/// are rejected with located errors while the targeted findings stay active.
#[test]
fn ruby_inline_directives_are_rule_scoped_and_reject_malformed_input() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    // Rejected directives target `unused-definition`, so each rejection leaves an active finding
    // on its registration instead of a suppressed one.
    ruby_write(
        root,
        "steps.rb",
        "# directives start below line 1
# cuke-dedup:ignore duplicate-matcher -- wording fixed by an external contract
# cuke-dedup:ignore unused-definition -- exercised by a remote suite
Given('external wording') { work() }
Given('external wording') { other_work() }
Given('separate wording') { work() }
# cuke-dedup:ignore unused-definition
Then('broken directive') { other() }
# cuke-dedup:ignore unknown-rule -- not a real rule
When('unknown rule') { another() }
# cuke-dedup:ignore unused-definition --
When('empty reason') { final_action() }
",
    );
    // 513 characters exceed the limit; exactly 512 are accepted and retained in full.
    let (oversized, boundary) = ("x".repeat(513), "y".repeat(512));
    ruby_write(
        root,
        "oversized.rb",
        &format!(
            "# boundary directives start below line 1
# cuke-dedup:ignore unused-definition -- {oversized}
Given('oversized reason') {{ left() }}
# cuke-dedup:ignore unused-definition -- {boundary}
Given('boundary reason') {{ right() }}
"
        ),
    );
    // The directive sits on the pair's related definition, not its primary one.
    ruby_write(
        root,
        "related.rb",
        "Given('related left') { shared_related() }
# cuke-dedup:ignore duplicate-handler -- attached to the related definition
Given('related right') { shared_related() }
",
    );
    ruby_write(
        root,
        "usage.feature",
        "Feature: Usage\n  Scenario: None\n    Given nothing matches\n",
    );
    let (code, rows, stderr) = ruby_suppression_run(root, "*.rb");
    assert_eq!(code, 2, "{stderr}");
    let row = |rule: &str, location: &str, related: &str, reason: Option<&str>| {
        (
            rule.to_owned(),
            location.to_owned(),
            related.to_owned(),
            reason.map(str::to_owned),
        )
    };
    let unused = "unused-definition";
    assert_eq!(
        ruby_suppression_rows(&rows),
        [
            row(
                "duplicate-handler",
                "related.rb:1",
                "related.rb:3",
                Some("attached to the related definition")
            ),
            // Line 4's `duplicate-matcher` directive does not reach its handler pair with line 6.
            row("duplicate-handler", "steps.rb:4", "steps.rb:6", None),
            row(
                "duplicate-matcher",
                "steps.rb:4",
                "steps.rb:5",
                Some("wording fixed by an external contract")
            ),
            row(unused, "oversized.rb:3", "", None),
            row(unused, "oversized.rb:5", "", Some(&boundary)),
            row(unused, "related.rb:1", "", None),
            row(unused, "related.rb:3", "", None),
            row(unused, "steps.rb:10", "", None),
            row(unused, "steps.rb:12", "", None),
            row(
                unused,
                "steps.rb:4",
                "",
                Some("exercised by a remote suite")
            ),
            row(unused, "steps.rb:5", "", None),
            row(unused, "steps.rb:6", "", None),
            row(unused, "steps.rb:8", "", None),
        ]
    );
    let diagnostics: Vec<_> = stderr
        .lines()
        .filter(|line| line.starts_with("cuke-dedup:"))
        .collect();
    assert_eq!(
        diagnostics,
        [
            "cuke-dedup: oversized.rb:2:1: inline suppression reason exceeds the 512-character limit",
            "cuke-dedup: steps.rb:7:1: inline suppression must use `# cuke-dedup:ignore RULE -- REASON`",
            "cuke-dedup: steps.rb:9:1: unknown rule `unknown-rule`",
            "cuke-dedup: steps.rb:11:1: inline suppression reason must not be empty",
        ]
    );
}

/// Configured suppressions over Ruby findings: `path` is a root-relative glob that must cover
/// every definition of a pair, `path` and `matcher` must select the same definition, a trailing
/// `/` selects the directory tree, and unmatched detection uses the same selection.
#[test]
fn ruby_configured_suppressions_select_root_relative_paths_and_matchers() {
    let pair = |left: &'static str, right: &'static str| {
        [
            (left, "Given('left matcher') { work() }\n"),
            (right, "Given('right matcher') { work() }\n"),
        ]
    };
    // (files, path, matcher, suppressed, reported as matching no definition)
    let cases = [
        (
            pair("left.rb", "right.rb"),
            "left.rb",
            Some("right matcher"),
            false,
            true,
        ),
        (
            pair("left.rb", "right.rb"),
            "*.rb",
            Some("missing matcher"),
            false,
            true,
        ),
        (
            pair("left.rb", "right.rb"),
            "*.rb",
            Some("right matcher"),
            true,
            false,
        ),
        // `*` crosses `/`, so a root glob covers nested files; a bare file name does not.
        (
            pair("root.rb", "nested/steps.rb"),
            "*.rb",
            None,
            true,
            false,
        ),
        (
            pair("root.rb", "nested/steps.rb"),
            "steps.rb",
            None,
            false,
            true,
        ),
        (
            pair("legacy/left.rb", "current/right.rb"),
            "legacy/**",
            None,
            false,
            false,
        ),
        (
            pair("legacy/left.rb", "legacy/right.rb"),
            "legacy/**",
            None,
            true,
            false,
        ),
        (
            pair("legacy/nested/left.rb", "legacy/nested/right.rb"),
            "legacy/",
            None,
            true,
            false,
        ),
        (
            pair("legacy/nested/left.rb", "legacy/nested/right.rb"),
            "missing/**",
            None,
            false,
            true,
        ),
    ];
    for (index, (files, path, matcher, suppressed, unmatched)) in cases.into_iter().enumerate() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for (relative, source) in files {
            ruby_write(root, relative, source);
        }
        let reason = format!("case {index}");
        let suppression = serde_json::json!({
            "rule": "duplicate-handler", "reason": reason, "path": path, "matcher": matcher,
        });
        ruby_write(
            root,
            ".cuke-dedup.json",
            &serde_json::json!({ "suppressions": [suppression] }).to_string(),
        );
        let (_, rows, stderr) = ruby_suppression_run(root, "**/*.rb");
        let handler_rows: Vec<_> = ruby_suppression_rows(&rows)
            .into_iter()
            .filter(|(rule, ..)| rule == "duplicate-handler")
            .map(|(_, primary, related, reason)| (primary, related, reason))
            .collect();
        // Discovery sorts paths, so the lexically first file is the primary definition.
        let mut locations = files.map(|(relative, _)| format!("{relative}:1"));
        locations.sort();
        let [primary, related] = locations;
        let context = format!("case {index}: {path} {matcher:?}\n{stderr}");
        assert_eq!(
            handler_rows,
            [(primary, related, suppressed.then(|| reason.clone()))],
            "{context}"
        );
        assert_eq!(
            stderr.contains("suppression 1 for duplicate-handler matched no step definitions"),
            unmatched,
            "{context}"
        );
    }
}

/// Configured suppression lookups charge the pair work budget per suppression of the looked-up
/// rule, and unmatched-suppression validation stops at its own limit over 700 Ruby files while a
/// few unmatched suppressions are all reported.
#[test]
fn ruby_suppression_lookups_share_the_pair_work_budget() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    // Long paths and 1,000 path suppressions make each pair lookup expensive; the same handler
    // body puts all 700 definitions in one identical-handler class.
    let nested = "nested/".repeat(30);
    for index in 0..700 {
        ruby_write(
            root,
            &format!("{nested}steps-{index}.rb"),
            &format!("Given('operation label {index:04}') {{ shared_implementation() }}\n"),
        );
    }
    // Controls: the same suppressions under a rule no pair lookup consults charge no pair work,
    // and three unmatched suppressions stay within the validation limit.
    // (rule, suppressions, pair budget exhausted, validation stopped)
    for (rule, count, truncated, stopped) in [
        ("duplicate-handler", 1_000, true, true),
        ("unused-definition", 1_000, false, true),
        ("unused-definition", 3, false, false),
    ] {
        let suppressions: Vec<_> = (0..count)
            .map(|index| {
                serde_json::json!({
                    "rule": rule, "reason": format!("legacy exception {index}"),
                    "path": format!("missing-{index}/**"),
                })
            })
            .collect();
        ruby_write(
            root,
            ".cuke-dedup.json",
            &serde_json::json!({ "suppressions": suppressions }).to_string(),
        );
        let (_, rows, stderr) = ruby_suppression_run(root, "**/*.rb");
        let analysis = &rows.last().unwrap()["analysis"];
        let sources = &analysis["candidateSources"];
        let context = format!("{rule} x{count}: {analysis}");
        assert_eq!(analysis["truncated"], truncated, "{context}");
        let evaluated = |source: &str| sources[source]["evaluated"].as_u64().unwrap();
        if truncated {
            // The budget runs out inside the identical-handler class, before its 699 pairs.
            assert!(evaluated("identicalHandler") < 699, "{context}");
            assert!(
                analysis["candidateComparisonsEvaluated"].as_u64().unwrap() < 1_397,
                "{context}"
            );
        } else {
            assert_eq!(
                analysis["candidateComparisonsEvaluated"], 1_397,
                "{context}"
            );
            assert_eq!(
                (evaluated("identicalHandler"), evaluated("matcherBlocking")),
                (699, 698),
                "{context}"
            );
        }
        assert_eq!(
            stderr.matches("after safety limits").count(),
            usize::from(truncated),
            "{context}\n{stderr}"
        );
        assert_eq!(
            stderr.contains("unmatched suppression validation stopped after its safety limit"),
            stopped,
            "{context}"
        );
        let unmatched = stderr.matches("matched no step definitions").count();
        if stopped {
            assert!(unmatched < count, "{context}: {unmatched}");
        } else {
            assert_eq!(unmatched, count, "{context}");
        }
    }
}

/// A library caller can bypass config decoding with an over-limit suppression reason; the
/// retained Ruby finding records the reason truncated to the 512-character bound.
#[test]
fn ruby_library_suppression_reasons_are_bounded_when_a_finding_is_retained() {
    use cuke_dedup::config::{Config, ConfigOverrides, SuppressionConfig};
    use cuke_dedup::discovery::SourceFile;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let file = SourceFile {
        path: root.join("steps.rb"),
        language: RUBY,
    };
    let extracted = cuke_dedup::source_adapter::AdapterRegistry::builtin()
        .registrations()
        .iter()
        .map(|registration| registration.adapter)
        .find(|adapter| adapter.language() == RUBY)
        .unwrap()
        .extract(RUBY_DUPLICATE_PAIR, &file)
        .unwrap();
    let mut config = Config::load(root, ConfigOverrides::default()).unwrap();
    let reason = "accepted because migration is in progress ".repeat(10_000);
    config.suppressions.push(SuppressionConfig {
        rule: cuke_dedup::model::Rule::DuplicateMatcher,
        reason: reason.clone(),
        path: Some("**".to_owned()),
        matcher: None,
    });
    let outcome =
        cuke_dedup::analysis::analyze_with_diagnostics(extracted.definitions, Vec::new(), &config)
            .unwrap();
    let suppressed: Vec<_> = outcome
        .result
        .findings
        .iter()
        .map(|finding| {
            (
                finding.rule,
                finding.suppression.as_ref().map(|s| s.reason.len()),
            )
        })
        .collect();
    assert_eq!(
        suppressed,
        [(cuke_dedup::model::Rule::DuplicateMatcher, Some(512))]
    );
    assert_eq!(
        outcome.result.findings[0]
            .suppression
            .as_ref()
            .unwrap()
            .reason,
        reason[..512]
    );
}

/// Candidate limits above the hard safety ceilings are rejected from config and CLI, and a Ruby
/// run at the ceilings is accepted.
#[test]
fn ruby_candidate_limits_cannot_exceed_hard_safety_ceilings() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "steps.rb", RUBY_DUPLICATE_PAIR);
    for (config, expected) in [
        (
            r#"{"maxCandidateComparisons":2000001}"#,
            "maxCandidateComparisons must not exceed the hard safety limit of 2000000",
        ),
        (
            r#"{"maxStructuralClassComparisons":250001}"#,
            "maxStructuralClassComparisons must not exceed the hard safety limit of 250000",
        ),
    ] {
        ruby_write(root, ".cuke-dedup.json", config);
        for print in [true, false] {
            let mut command = ruby_cli(root, "*.rb");
            if print {
                command.arg("--print-config");
            }
            command
                .assert()
                .code(2)
                .stderr(predicate::str::contains(expected));
        }
    }
    ruby_write(root, ".cuke-dedup.json", "{}");
    for (flag, value, expected) in [
        (
            "--max-candidate-comparisons",
            "2000001",
            "maxCandidateComparisons must not exceed the hard safety limit of 2000000",
        ),
        (
            "--max-structural-class-comparisons",
            "250001",
            "maxStructuralClassComparisons must not exceed the hard safety limit of 250000",
        ),
    ] {
        ruby_cli(root, "*.rb")
            .args([flag, value])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(expected));
    }
    let ceilings = [
        "--max-candidate-comparisons",
        "2000000",
        "--max-structural-class-comparisons",
        "250000",
    ];
    let printed = ruby_cli(root, "*.rb")
        .arg("--print-config")
        .args(ceilings)
        .assert()
        .success();
    let config: Value = serde_json::from_slice(&printed.get_output().stdout).unwrap();
    ruby_assert_pointers(
        &config,
        &[
            ("/maxCandidateComparisons", 2_000_000.into()),
            ("/maxStructuralClassComparisons", 250_000.into()),
        ],
    );
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "*.rb"), &ceilings);
    assert_eq!(code, 1);
    assert_eq!(rows.last().unwrap()["analysis"]["truncated"], false);
    assert!(rows.iter().any(|row| row["rule"] == "duplicate-matcher"));
}

/// Ruby structural-class truncation warns, still writes findings to every reporter, refuses to
/// update a baseline, and fails only when `--fail-on-incomplete` opts in.
#[test]
fn ruby_candidate_limits_warn_and_still_report_without_failing_the_run() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    // Receiver calls with literal arguments form one structural class of ten definitions.
    let source: String = (0..10)
        .map(|index| format!("Given('operation label {index}') {{ page.perform({index}) }}\n"))
        .collect();
    ruby_write(root, "steps.rb", &source);
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{
          "reporters": ["json", "html", "sarif"],
          "output": "reports",
          "noMetrics": true,
          "maxCandidateComparisons": 100,
          "maxStructuralClassComparisons": 2
        }"#,
    );
    ruby_cli(root, "*.rb")
        .assert()
        .code(0)
        .stderr(predicate::str::contains(
            "warning: analysis is incomplete: evaluated 2 candidate definition comparisons",
        ))
        .stderr(predicate::str::contains(
            "affected structural classes start at steps.rb:1:1",
        ));
    let report = ruby_report(&root.join("reports/cuke-dedup.json"));
    assert!(report.get("metrics").is_none());
    ruby_assert_pointers(
        &report["analysis"],
        &[
            ("/truncated", true.into()),
            ("/candidateComparisonsEvaluated", 2.into()),
            ("/skippedCandidateComparisons", 43.into()),
            ("/truncatedStructuralClasses", 1.into()),
            ("/candidateSources/structuralHandler/evaluated", 2.into()),
        ],
    );
    assert!(!report["findings"].as_array().unwrap().is_empty());
    let html = fs::read_to_string(root.join("reports/cuke-dedup.html")).unwrap();
    assert!(html.contains("Analysis is incomplete: 2 candidate comparisons were evaluated"));
    assert!(html.contains(r#"class="truncation-notice" role="alert""#));
    let sarif = ruby_report(&root.join("reports/cuke-dedup.sarif"));
    assert_eq!(
        sarif["runs"][0]["invocations"][0]["properties"]["analysis"]["truncated"],
        true
    );
    assert_eq!(
        sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        false
    );
    let output = ruby_cli(root, "*.rb")
        .args(["--reporters", "jsonl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let summary = records(output.stdout).pop().unwrap();
    assert_eq!(summary["type"], "summary");
    assert_eq!(summary["analysis"]["truncated"], true);
    assert!(summary.get("metrics").is_none());

    ruby_cli(root, "*.rb")
        .args([
            "--baseline",
            "incomplete-baseline.json",
            "--update-baseline",
            "--reporters",
            "json",
        ])
        .assert()
        .code(0)
        .stderr(predicate::str::contains(
            "was not updated because analysis is incomplete",
        ));
    assert!(!root.join("incomplete-baseline.json").exists());
    ruby_cli(root, "*.rb")
        .args(["--reporters", "json", "--fail-on-incomplete"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "cuke-dedup: analysis is incomplete: evaluated 2 candidate definition comparisons",
        ));
}

/// Runs `source` as `steps.rb` under both candidate limits; returns the JSONL records and stderr.
fn ruby_limited_run(source: &str, candidates: usize, structural: usize) -> (Vec<Value>, String) {
    let (candidates, structural) = (candidates.to_string(), structural.to_string());
    let limits = [
        "--max-candidate-comparisons",
        &candidates,
        "--max-structural-class-comparisons",
        &structural,
    ];
    let (_, rows, stderr) = ruby_records_run(&[("steps.rb", source)], None, &limits);
    (rows, stderr)
}

/// Joins one registration line per index.
fn ruby_steps(count: usize, line: impl Fn(usize) -> String) -> String {
    (0..count).map(|index| line(index) + "\n").collect()
}

/// One census row: context, Ruby source, candidate limit, structural limit, expected pointers.
type RubyCensusRow<'a> = (&'a str, String, usize, usize, &'a [(&'a str, Value)]);

/// Ruby candidate buckets, source attribution and both limit boundaries match the engine census:
/// unrelated pairs are never proposed, same-matcher pairs never spend the structural limit, and
/// trivial or uncomparable handlers spend no budget.
#[test]
fn ruby_candidate_census_pins_buckets_and_limit_boundaries() {
    // `page.perform(<literal>)` handlers share one structural class, so every `same` row also
    // carries structural pairs that the matcher partition must keep out of the structural limit.
    let same = |count| ruby_steps(count, |i| format!("Given('same') {{ page.perform({i}) }}"));
    let distinct = ruby_steps(3, |i| {
        format!("Given('operation {i}') {{ page.perform({i}) }}")
    });
    let unrelated = ruby_steps(100, |i| {
        format!("Given('unique step {i}') {{ page.action_{i}(1) }}")
    });
    // One identical-handler pair inside a four-member structural class: the structural pass must
    // skip the pair the identical-handler source already holds (4 skipped, not 5).
    let overlap = ["first", "second", "third", "fourth"]
        .iter()
        .zip(["same", "same", "third", "fourth"])
        .map(|(matcher, value)| format!("Given('{matcher}') {{ page.act('{value}') }}\n"))
        .collect::<String>();
    let pair = |handler: &str| format!("Given('one') {handler}\nGiven('two') {handler}\n");
    let rows: [RubyCensusRow<'_>; 15] = [
        (
            "unrelated wording and receivers",
            unrelated,
            100,
            100,
            &[
                ("/analysis/candidateComparisonsEvaluated", 0.into()),
                ("/summary/definitionsAnalyzed", 100.into()),
            ],
        ),
        (
            "exact matcher group is a spanning chain",
            same(3),
            100,
            100,
            &[
                (
                    "/analysis/candidateSources/normalizedMatcher/evaluated",
                    2.into(),
                ),
                ("/analysis/candidateComparisonsEvaluated", 2.into()),
                ("/analysis/truncated", false.into()),
            ],
        ),
        (
            "global limit attributes skips to its source",
            same(5),
            2,
            100,
            &[
                (
                    "/analysis/candidateSources/normalizedMatcher/evaluated",
                    2.into(),
                ),
                (
                    "/analysis/candidateSources/normalizedMatcher/skipped",
                    2.into(),
                ),
                ("/analysis/candidateComparisonsEvaluated", 2.into()),
                ("/analysis/truncated", true.into()),
            ],
        ),
        (
            "structural limit is inclusive",
            distinct.clone(),
            4,
            3,
            &[
                (
                    "/analysis/candidateSources/structuralHandler/evaluated",
                    3.into(),
                ),
                ("/analysis/truncatedStructuralClasses", 0.into()),
                ("/analysis/truncated", false.into()),
            ],
        ),
        (
            "structural limit one below the class",
            distinct,
            4,
            2,
            &[
                (
                    "/analysis/candidateSources/structuralHandler/evaluated",
                    2.into(),
                ),
                (
                    "/analysis/candidateSources/structuralHandler/skipped",
                    1.into(),
                ),
                ("/analysis/truncatedStructuralClasses", 1.into()),
            ],
        ),
        // Only the pair stage is pinned: at this exact boundary the overlap pass still reports a
        // skip with nothing to overlap, so end-to-end inclusivity is not claimed here.
        (
            "global limit is inclusive at the pair stage",
            same(3),
            2,
            10,
            &[
                (
                    "/analysis/candidateSources/normalizedMatcher/evaluated",
                    2.into(),
                ),
                (
                    "/analysis/candidateSources/normalizedMatcher/skipped",
                    0.into(),
                ),
            ],
        ),
        (
            "global limit one below skips matcher pairs only",
            same(3),
            1,
            10,
            &[
                (
                    "/analysis/candidateSources/normalizedMatcher/skipped",
                    1.into(),
                ),
                (
                    "/analysis/candidateSources/structuralHandler/skipped",
                    0.into(),
                ),
                (
                    "/analysis/candidateSources/structuralHandler/evaluated",
                    0.into(),
                ),
            ],
        ),
        (
            "same-matcher pairs spare the structural limit",
            same(3),
            3,
            1,
            &[
                (
                    "/analysis/candidateSources/normalizedMatcher/evaluated",
                    2.into(),
                ),
                (
                    "/analysis/candidateSources/structuralHandler/evaluated",
                    0.into(),
                ),
                ("/analysis/truncatedStructuralClasses", 0.into()),
                ("/analysis/truncated", false.into()),
            ],
        ),
        (
            "same-matcher class reports no structural truncation",
            same(4),
            10,
            1,
            &[
                (
                    "/analysis/candidateSources/normalizedMatcher/evaluated",
                    3.into(),
                ),
                ("/analysis/skippedCandidateComparisons", 0.into()),
                ("/analysis/truncated", false.into()),
            ],
        ),
        (
            "structural pass skips pairs held by a handler group",
            overlap.clone(),
            10,
            1,
            &[
                (
                    "/analysis/candidateSources/identicalHandler/evaluated",
                    1.into(),
                ),
                (
                    "/analysis/candidateSources/structuralHandler/skipped",
                    4.into(),
                ),
                ("/analysis/skippedCandidateComparisons", 4.into()),
                ("/analysis/truncated", true.into()),
            ],
        ),
        (
            "overlap shape without the structural limit",
            overlap,
            10,
            100,
            &[
                ("/analysis/candidateComparisonsEvaluated", 6.into()),
                ("/analysis/truncated", false.into()),
            ],
        ),
        (
            "trivial handlers",
            pair("{}"),
            100,
            100,
            &[
                ("/analysis/candidateComparisonsEvaluated", 0.into()),
                ("/summary/definitionsAnalyzed", 2.into()),
            ],
        ),
        (
            "non-trivial control",
            pair("{ page.perform }"),
            100,
            100,
            &[(
                "/analysis/candidateSources/identicalHandler/evaluated",
                1.into(),
            )],
        ),
        // An optional block parameter leaves the handler uncomparable but the definition extracted.
        (
            "uncomparable handlers",
            pair("{ |value = 1| page.perform(value) }"),
            100,
            100,
            &[
                ("/analysis/candidateComparisonsEvaluated", 0.into()),
                ("/summary/definitionsAnalyzed", 2.into()),
                ("/corpus/incomplete", true.into()),
            ],
        ),
        (
            "comparable control",
            pair("{ |value| page.perform(value) }"),
            100,
            100,
            &[(
                "/analysis/candidateSources/identicalHandler/evaluated",
                1.into(),
            )],
        ),
    ];
    for (context, source, candidates, structural, expected) in rows {
        let (rows, _) = ruby_limited_run(&source, candidates, structural);
        let summary = rows.last().unwrap();
        for (pointer, want) in expected {
            assert_eq!(summary.pointer(pointer), Some(want), "{context}: {pointer}");
        }
    }

    // Past the matcher-blocking posting cap a homogeneous handler group stays linear: a spanning
    // identical-handler chain, not the 44,850 pairs of the group.
    let homogeneous = ruby_steps(300, |i| {
        format!("Given('homogeneous handler wording {i}') {{ shared_implementation() }}")
    });
    let (rows, _) = ruby_limited_run(&homogeneous, 2_000_000, 250_000);
    let analysis = &rows.last().unwrap()["analysis"];
    assert_eq!(
        analysis["candidateSources"]["identicalHandler"]["evaluated"],
        299
    );
    assert!(analysis["candidateComparisonsEvaluated"].as_u64().unwrap() <= 600);
}

/// Ruby structural truncation spends the class limit per class, keeps findings from every class,
/// reports one partial-findings diagnostic, and bounds its listed class locations.
#[test]
fn ruby_structural_truncation_keeps_later_classes_and_bounds_locations() {
    let classes = |count: usize, members: usize| {
        ruby_steps(count * members, |i| {
            let class = i / members;
            format!("Given('class {class} operation {i}') {{ receiver{class}.act({i}) }}")
        })
    };
    let (rows, _) = ruby_limited_run(&classes(2, 6), 100, 2);
    ruby_assert_pointers(
        &rows.last().unwrap()["analysis"],
        &[
            ("/truncatedStructuralClasses", 2.into()),
            ("/candidateSources/structuralHandler/evaluated", 4.into()),
        ],
    );
    let lines: Vec<u64> = rows
        .iter()
        .filter(|row| row["rule"] == "parameterization-candidate")
        .map(|row| row["primary"]["line"].as_u64().unwrap())
        .collect();
    assert!(lines.iter().any(|line| *line <= 6), "{lines:?}");
    assert!(lines.iter().any(|line| *line > 6), "{lines:?}");

    let (rows, stderr) = ruby_limited_run(&classes(1, 143), 100, 20);
    let analysis = &rows.last().unwrap()["analysis"];
    ruby_assert_pointers(
        analysis,
        &[
            ("/truncated", true.into()),
            ("/candidateComparisonsEvaluated", 20.into()),
            ("/truncatedStructuralClasses", 1.into()),
        ],
    );
    assert!(analysis["candidateSources"]["structuralHandler"]["skipped"].as_u64() > Some(0));
    assert!(rows
        .iter()
        .any(|row| row["rule"] == "parameterization-candidate"));
    // Two missing-feature warnings plus exactly one incompleteness diagnostic.
    assert_eq!(
        stderr.matches("cuke-dedup: warning:").count(),
        3,
        "{stderr}"
    );
    assert_eq!(stderr.matches("partial findings are available").count(), 1);

    let (rows, stderr) = ruby_limited_run(&classes(5, 3), 100, 1);
    assert_eq!(
        rows.last().unwrap()["analysis"]["truncatedStructuralClasses"],
        5
    );
    assert!(stderr.contains("start at steps.rb:1:1, steps.rb:4:1, steps.rb:7:1, and 2 more;"));
    let (rows, stderr) = ruby_limited_run(&classes(1, 3), 100, 1);
    assert_eq!(
        rows.last().unwrap()["analysis"]["truncatedStructuralClasses"],
        1
    );
    assert!(
        stderr.contains("start at steps.rb:1:1; partial"),
        "{stderr}"
    );
}

/// Ruby pairs whose matcher or handler similarity matrix exceeds the work ceiling are skipped
/// before verification, report truncation, and produce no similarity finding.
#[test]
fn ruby_similarity_work_limits_fail_closed_before_pair_verification() {
    // Matchers just past the 100,000,000-cell matrix ceiling (`l * r + l + r`); 1,010 characters
    // is the evaluated control.
    let matchers = |length: usize| {
        let prefix = "a".repeat(length);
        ruby_steps(2, |i| {
            let suffix = ["b", "c"][i];
            format!("Given('{prefix}{suffix}') {{ shared_implementation() }}")
        })
    };
    // 10,002 action events per handler exceed the same ceiling for the handler matrix; differing
    // final calls keep the handlers out of the identical and structural sources.
    let handlers = |events: usize| {
        let body = "page.shared_event\n".repeat(events);
        ruby_steps(2, |i| {
            let (noun, last) = [("account is", "first"), ("accounts are", "second")][i];
            format!("Given('the {noun} enabled') do\n{body}{last}\nend")
        })
    };
    for (source, kind, refused) in [
        (matchers(10_010), "identicalHandler", true),
        (matchers(1_010), "identicalHandler", false),
        (handlers(10_000), "matcherBlocking", true),
        (handlers(10), "matcherBlocking", false),
    ] {
        let (rows, stderr) = ruby_limited_run(&source, 100, 100);
        let analysis = &rows.last().unwrap()["analysis"];
        let similar = rows.iter().any(|row| {
            matches!(
                row["rule"].as_str(),
                Some("duplicate-handler" | "near-duplicate-step")
            )
        });
        assert_eq!(analysis["truncated"], refused, "{kind}");
        assert_eq!(
            analysis["candidateSources"][kind]["skipped"],
            u64::from(refused),
            "{kind}"
        );
        assert_eq!(
            analysis["candidateSources"][kind]["evaluated"],
            u64::from(!refused),
            "{kind}"
        );
        assert_eq!(similar, !refused, "{kind}");
        assert_eq!(stderr.contains("after safety limits"), refused, "{kind}");
    }
}

/// A Ruby registration with a dynamic matcher leaves the corpus incomplete: the default run
/// passes, strict mode from the CLI or config fails, and no baseline is written.
#[test]
fn ruby_dynamic_matcher_cannot_pass_strict_mode_or_create_a_baseline() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "steps.rb",
        "Given('known') { work() }\nGiven(build_pattern) { work() }\n",
    );
    ruby_write(
        root,
        "suite.feature",
        "Feature: Usage\n Scenario: Known\n  Given known\n",
    );
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"definitions":["steps.rb"],"features":["*.feature"],"reporters":["json"],"output":"reports","noMetrics":true}"#,
    );
    let run = || {
        let mut command = Command::cargo_bin("cuke-dedup").unwrap();
        command.current_dir(root).arg(".");
        command
    };
    run().assert().code(0).stderr(predicate::str::contains(
        "steps.rb:2:1: Ruby registration requires a static matcher",
    ));
    let report = ruby_report(&root.join("reports/cuke-dedup.json"));
    assert_eq!(report["summary"]["definitionsAnalyzed"], 1);
    assert_eq!(report["corpus"]["incomplete"], true);
    run().arg("--fail-on-incomplete").assert().code(2);
    run()
        .args(["--baseline", "baseline.json", "--update-baseline"])
        .assert()
        .code(0)
        .stderr(predicate::str::contains(
            "was not updated because analysis is incomplete",
        ));
    assert!(!root.join("baseline.json").exists());
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"definitions":["steps.rb"],"features":["*.feature"],"reporters":["json"],"failOnIncomplete":true}"#,
    );
    run().assert().code(2);
}

/// Ruby sources without an opting-in definition pattern leave default discovery visibly empty,
/// name the `.rb` opt-in fix, fail under `--require-definitions`, and are analyzed once opted in.
#[test]
fn ruby_default_discovery_is_visibly_empty_and_names_the_opt_in_pattern() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "example.feature",
        "Feature: Empty\n  Scenario: No implementation\n    Given a missing step\n",
    );
    ruby_write(root, "steps.rb", "Given('a ruby step') { work() }\n");
    let guidance = "1 cucumber-ruby source file(s) were not analyzed: opt-in languages need a definition pattern that names their suffix (`.rb`)";
    let default = || {
        let mut command = Command::cargo_bin("cuke-dedup").unwrap();
        command.current_dir(root).arg(".");
        command
    };
    default()
        .assert()
        .success()
        .stdout(predicate::str::contains("Analyzed 0 definitions"))
        .stderr(predicate::str::contains(
            "automatic discovery found no supported step-definition source files",
        ))
        .stderr(predicate::str::contains(guidance));
    default()
        .arg("--require-definitions")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(guidance))
        .stderr(predicate::str::contains(
            "no step definitions were extracted because no definition source files were discovered",
        ));
    ruby_cli(root, "*.rb")
        .assert()
        .success()
        .stdout(predicate::str::contains("Analyzed 1 definition"))
        .stderr(predicate::str::contains("cucumber-ruby source file(s) were not analyzed").not());
}

/// Runs the binary from `root` on `.` with `--explain-discovery`, JSONL output and `args`;
/// returns the exit code, the records and every stderr line without its `cuke-dedup: ` prefix,
/// separators normalized to `/`, except the always-printed feature-pattern header.
fn ruby_explained(root: &Path, args: &[&str]) -> (i32, Vec<Value>, Vec<String>) {
    let output = Command::cargo_bin("cuke-dedup")
        .unwrap()
        .current_dir(root)
        .args([".", "--explain-discovery", "--reporters", "jsonl"])
        .args(["--no-metrics"])
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let lines = stderr
        .lines()
        .map(|line| line.strip_prefix("cuke-dedup: ").expect(&stderr))
        .filter(|line| !line.starts_with("feature patterns: "))
        .map(|line| line.replace('\\', "/"))
        .collect();
    let code = output.status.code().expect(&stderr);
    (code, records(output.stdout), lines)
}

/// `directory/pattern` built at run time: a slash-star sequence inside a string literal opens a
/// comment for the duplication tokenizer.
fn ruby_glob(directory: &str, pattern: &str) -> String {
    format!("{directory}/{pattern}")
}

/// `definition <path>` explain lines for `paths`, in the given order.
fn ruby_definition_lines(paths: &[&str]) -> Vec<String> {
    paths
        .iter()
        .map(|path| format!("definition {path}"))
        .collect()
}

/// Ruby definition selection: `.gitignore` and scoped `.cuke-dedupignore` rules with negation
/// prune Ruby sources and removing them restores every source; `*` crosses `/`; braces select
/// classic and Markdown features with their parser, and the selected Ruby definitions are used by
/// both formats; definition globs, braces included, narrow the Ruby sources; an unmatched
/// definition or feature glob is reported once by name, each of several unmatched definition
/// globs is reported once beside a matched one, and a feature glob whose only match is
/// attributed to an earlier overlapping glob is not reported.
#[test]
fn ruby_discovery_applies_ignore_files_and_glob_semantics_to_ruby_sources() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let sources = [
        "features/steps/example.rb",
        "keep.generated.rb",
        "packages/second/local.rb",
        "ignored/step.rb",
        "skipped/step.rb",
        "drop.generated.rb",
        "packages/first/local.rb",
    ];
    for (index, path) in sources.iter().enumerate() {
        ruby_write(
            root,
            path,
            &format!("Given('step {index}') {{ action_{index}() }}\n"),
        );
    }
    ruby_write(root, ".gitignore", "ignored/\n");
    ruby_write(
        root,
        ".cuke-dedupignore",
        "skipped/\n*.generated.rb\n!keep.generated.rb\n",
    );
    ruby_write(root, "packages/first/.cuke-dedupignore", "local.rb\n");
    ruby_write(
        root,
        "features/a.feature",
        "Feature: A\n  Scenario: S\n    Given step 0\n",
    );
    let markdown = "# Feature: B\n\n## Scenario: S\n\n* Given step 1\n";
    ruby_write(root, "features/nested/b.feature.md", markdown);
    // Uses `step 2`: selecting this non-feature Markdown file would hide the one unused finding.
    ruby_write(root, "features/c.md", &markdown.replace("step 1", "step 2"));

    let brace = ruby_glob("features", "*.{feature,feature.md}");
    let classic = "feature features/a.feature [gherkin] via *.feature";
    let both_formats = [
        classic.to_owned(),
        format!("feature features/nested/b.feature.md [gherkin-markdown] via {brace}"),
    ];
    let selected = [
        "features/steps/example.rb",
        "keep.generated.rb",
        "packages/second/local.rb",
    ];
    let unmatched = ruby_glob("stpes", "*.rb");
    let also_unmatched = ruby_glob("support", "*.rb");
    let packages = ruby_glob("packages", "*.rb");
    let both_directories = ruby_glob("{features,packages}", "*.rb");
    // Definition globs, feature globs, explain lines, unused-definition locations. Explain lines
    // omit the `feature patterns:` header that `ruby_explained` drops.
    type Row<'a> = (Vec<&'a str>, Vec<&'a str>, Vec<String>, Vec<&'a str>);
    let rows: Vec<Row> = vec![
        (
            vec!["*.rb"],
            vec!["*.feature", &brace],
            [&both_formats[..], &ruby_definition_lines(&selected)].concat(),
            vec!["packages/second/local.rb:1"],
        ),
        (
            vec![&both_directories],
            vec!["*.feature", &brace],
            [
                &both_formats[..],
                &ruby_definition_lines(&["features/steps/example.rb", "packages/second/local.rb"]),
            ]
            .concat(),
            vec!["packages/second/local.rb:1"],
        ),
        (
            vec![&packages],
            vec!["*.feature"],
            [classic.to_owned(), "definition packages/second/local.rb".to_owned()].to_vec(),
            vec!["packages/second/local.rb:1"],
        ),
        (
            vec![&unmatched],
            vec!["*.feature"],
            vec![
                classic.to_owned(),
                format!("warning: definition pattern `{unmatched}` matched no files"),
            ],
            vec![],
        ),
        // One matched and two unmatched definition globs: one warning per unmatched glob only.
        (
            vec![&packages, &unmatched, &also_unmatched],
            vec!["*.feature"],
            vec![
                classic.to_owned(),
                "definition packages/second/local.rb".to_owned(),
                format!("warning: definition pattern `{unmatched}` matched no files"),
                format!("warning: definition pattern `{also_unmatched}` matched no files"),
            ],
            vec!["packages/second/local.rb:1"],
        ),
        // Overlap: `*a.feature` matches only `features/a.feature`, which `*.feature` selects first.
        (
            vec!["*.rb"],
            vec!["*.feature", "*a.feature"],
            [&[classic.to_owned()][..], &ruby_definition_lines(&selected)].concat(),
            vec!["keep.generated.rb:1", "packages/second/local.rb:1"],
        ),
        (
            vec!["*.rb"],
            vec!["*.feature", "*missing.feature"],
            [
                &[classic.to_owned()][..],
                &ruby_definition_lines(&selected),
                &["warning: feature pattern `*missing.feature` from .cuke-dedup.json matched no files"
                    .to_owned()],
            ]
            .concat(),
            vec!["keep.generated.rb:1", "packages/second/local.rb:1"],
        ),
    ];
    for (definitions, features, expected, unused) in rows {
        let config = serde_json::json!({ "definitions": definitions, "features": features });
        ruby_write(root, ".cuke-dedup.json", &config.to_string());
        let (code, rows, lines) = ruby_explained(root, &[]);
        assert_eq!((code, &lines), (0, &expected), "{config}");
        assert_eq!(
            ruby_rule_locations(&rows, "unused-definition"),
            unused,
            "{config}"
        );
    }

    for ignore in [
        ".gitignore",
        ".cuke-dedupignore",
        "packages/first/.cuke-dedupignore",
    ] {
        fs::remove_file(root.join(ignore)).unwrap();
    }
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"definitions":["*.rb"],"features":["*.feature"]}"#,
    );
    let mut every = sources.to_vec();
    every.sort_unstable();
    let (code, _, lines) = ruby_explained(root, &[]);
    let expected = [&[classic.to_owned()][..], &ruby_definition_lines(&every)].concat();
    assert_eq!((code, lines), (0, expected));
}

/// Ruby selection under exclude layers, each measured against a baseline config that admits every
/// non-hidden source outside `node_modules`: a `package.json`-only `exclude` and a standalone
/// config's `exclude` each hide their own source, a CLI `--exclude` replaces the config `exclude`
/// while the built-in `node_modules` exclusion stays until `--no-default-excludes`, and the
/// `excludeDefaults` and `includeHidden` config keys each admit exactly their one Ruby source.
#[test]
fn ruby_exclude_layers_and_config_escape_hatches_select_ruby_sources() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let sources = [
        ".hidden/e.rb",
        "cli-only/c.rb",
        "config-only/b.rb",
        "keep.rb",
        "node_modules/pkg/d.rb",
        "package-only/a.rb",
    ];
    for (index, path) in sources.iter().enumerate() {
        ruby_write(
            root,
            path,
            &format!("Given('layer {index}') {{ layer_{index}() }}\n"),
        );
    }
    ruby_write(
        root,
        "other.feature",
        "Feature: Other\n  Scenario: One\n    Given other step\n",
    );
    let baseline = [
        "cli-only/c.rb",
        "config-only/b.rb",
        "keep.rb",
        "package-only/a.rb",
    ];
    let without = |hidden: &str| -> Vec<&str> {
        baseline
            .iter()
            .copied()
            .filter(|path| !path.starts_with(hidden))
            .collect()
    };
    let adding = |added| {
        let mut admitted = [&baseline[..], &[added]].concat();
        admitted.sort_unstable();
        admitted
    };
    let selection = r#""definitions":["*.rb"],"features":["*.feature"]"#;
    let config_exclude = r#","exclude":["config-only"]"#;
    let cli_exclude = ["--exclude", "cli-only"];
    // `package.json#cukeDedup` settings, standalone config settings, CLI arguments, admitted
    // sources. A standalone config replaces the whole `package.json` block, so each layer is
    // measured with the other absent.
    type Row<'a> = (Option<&'a str>, Option<&'a str>, Vec<&'a str>, Vec<&'a str>);
    let rows: Vec<Row> = vec![
        (None, Some(""), vec![], baseline.to_vec()),
        (
            Some(r#","exclude":["package-only"]"#),
            None,
            vec![],
            without("package-only"),
        ),
        (None, Some(config_exclude), vec![], without("config-only")),
        (
            None,
            Some(config_exclude),
            cli_exclude.to_vec(),
            without("cli-only"),
        ),
        (
            None,
            Some(config_exclude),
            [&cli_exclude[..], &["--no-default-excludes"]].concat(),
            [
                "config-only/b.rb",
                "keep.rb",
                "node_modules/pkg/d.rb",
                "package-only/a.rb",
            ]
            .to_vec(),
        ),
        (
            None,
            Some(r#","excludeDefaults":false"#),
            vec![],
            adding("node_modules/pkg/d.rb"),
        ),
        (
            None,
            Some(r#","includeHidden":true"#),
            vec![],
            adding(".hidden/e.rb"),
        ),
        (
            None,
            Some(r#","excludeDefaults":false,"includeHidden":true"#),
            vec![],
            sources.to_vec(),
        ),
    ];
    for (package, standalone, args, admitted) in rows {
        let package =
            package.map(|settings| format!(r#"{{"cukeDedup":{{{selection}{settings}}}}}"#));
        let standalone = standalone.map(|settings| format!("{{{selection}{settings}}}"));
        for (path, content) in [
            ("package.json", &package),
            ("cuke-dedup.config.json", &standalone),
        ] {
            match content {
                Some(content) => ruby_write(root, path, content),
                None if root.join(path).exists() => fs::remove_file(root.join(path)).unwrap(),
                None => {}
            }
        }
        let (code, rows, lines) = ruby_explained(root, &args);
        let context = format!("{package:?} {standalone:?} {args:?}");
        let mut expected = vec!["feature other.feature [gherkin] via *.feature".to_owned()];
        expected.extend(ruby_definition_lines(&admitted));
        assert_eq!((code, lines), (0, expected), "{context}");
        let unused: Vec<String> = admitted.iter().map(|path| format!("{path}:1")).collect();
        assert_eq!(
            ruby_rule_locations(&rows, "unused-definition"),
            unused,
            "{context}"
        );
    }
}

/// Ruby loads cannot leave their root: `require_relative` through `..`, including into a sibling
/// whose name shares the root's textual prefix, and an explicit `./..` require are refused against
/// the analysis root. A load-path require through `..` is refused against its declared load path.
/// Each refusal has a located unresolved-dependency warning and leaves the outside definition
/// unanalyzed, while the same load form inside its root is followed.
#[test]
fn ruby_source_loads_cannot_escape_the_analysis_root() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join("root");
    // Declared outside the analysis root, so only the load-path containment arm admits its files.
    let load_path = sandbox.path().join("lib");
    ruby_write(
        sandbox.path(),
        "outside/world.rb",
        "Given('outside step') { outside() }\n",
    );
    ruby_write(
        sandbox.path(),
        "root-secrets/world.rb",
        "Given('prefix sibling step') { outside() }\n",
    );
    ruby_write(
        &load_path,
        "x/world.rb",
        "Given('load path step') { load_path() }\n",
    );
    ruby_write(
        &root,
        "inside/world.rb",
        "Given('inside step') { inside() }\n",
    );
    ruby_write(
        &root,
        "other.feature",
        "Feature: Other\n  Scenario: One\n    Given other step\n",
    );
    // Outside the root the definition prints absolute, without the Windows verbatim prefix.
    let loaded = load_path.canonicalize().unwrap().join("x").join("world.rb");
    let loaded = loaded.to_string_lossy();
    // A UNC share keeps its `\\server\share` lead, as `normalize_platform_path` rebuilds it.
    let loaded = loaded.replacen(r"\\?\UNC\", r"\\", 1);
    let loaded = loaded
        .strip_prefix(r"\\?\")
        .unwrap_or(&loaded)
        .replace('\\', "/");
    let feature = "feature other.feature [gherkin] via *.feature".to_owned();
    let followed = |path: &str| {
        [
            &[feature.clone()][..],
            &ruby_definition_lines(&[path, "steps.rb"]),
        ]
        .concat()
    };
    let refused = vec![
        feature.clone(),
        "definition steps.rb".to_owned(),
        "warning: steps.rb:2:1: Ruby source dependency is unresolved".to_owned(),
        "warning: Ruby indirect step usage is unresolved; unused-definition findings are disabled"
            .to_owned(),
    ];
    // Load, whether `lib` is a declared load path, expected explain lines.
    let rows = [
        (
            "require_relative 'inside/world'",
            false,
            followed("inside/world.rb"),
        ),
        (
            "require_relative '../outside/world'",
            false,
            refused.clone(),
        ),
        (
            "require_relative '../root-secrets/world'",
            false,
            refused.clone(),
        ),
        (
            "require './inside/world'",
            false,
            followed("inside/world.rb"),
        ),
        ("require './../outside/world'", false, refused.clone()),
        ("require 'x/world'", true, followed(&loaded)),
        ("require 'x/../../outside/world'", true, refused),
    ];
    let config = root.join(".cuke-dedup.json");
    for (load, declared, expected) in rows {
        if declared {
            let paths = serde_json::json!({ "rubyLoadPaths": [&load_path] });
            ruby_write(&root, ".cuke-dedup.json", &paths.to_string());
        } else if config.exists() {
            fs::remove_file(&config).unwrap();
        }
        // The load sits on line 2 so a fallback location cannot match the warning.
        ruby_write(
            &root,
            "steps.rb",
            &format!("# entry\n{load}\nGiven('entry step') {{ entry() }}\n"),
        );
        let mut args = vec!["--definitions", "steps.rb", "--features", "*.feature"];
        if declared {
            args.extend(["--config", ".cuke-dedup.json"]);
        }
        let (code, rows, lines) = ruby_explained(&root, &args);
        assert_eq!(code, 0, "{load}: {lines:?}");
        assert_eq!(lines, expected, "{load}");
        let summary = rows.last().unwrap();
        let definitions = expected
            .iter()
            .filter(|line| line.starts_with("definition "));
        assert_eq!(
            summary["summary"]["definitionsAnalyzed"],
            definitions.count(),
            "{load}"
        );
    }
}

/// An unreadable directory under a Ruby suite is reported as a traversal error that fails the run,
/// while the readable Ruby source is still discovered and analyzed.
#[cfg(unix)]
#[test]
fn ruby_traversal_errors_are_reported_without_dropping_readable_sources() {
    use std::os::unix::fs::PermissionsExt;

    /// Restores the locked directory's permissions on drop so a failed assertion cannot leave the
    /// temporary directory undeletable.
    struct Unlock(std::path::PathBuf);
    impl Drop for Unlock {
        /// Makes the locked directory readable and removable again.
        fn drop(&mut self) {
            if let Err(error) = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700)) {
                eprintln!("cannot unlock {}: {error}", self.0.display());
            }
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "visible.rb", "Given('visible step') { visible() }\n");
    ruby_write(
        root,
        "locked/hidden.rb",
        "Given('locked step') { locked() }\n",
    );
    ruby_write(
        root,
        "other.feature",
        "Feature: Other\n  Scenario: One\n    Given other step\n",
    );
    let locked = Unlock(root.join("locked"));
    fs::set_permissions(&locked.0, fs::Permissions::from_mode(0o000)).unwrap();
    // Permission bits do not bind a privileged user such as root; with the directory still
    // readable there is no traversal error to observe.
    if fs::read_dir(&locked.0).is_ok() {
        return;
    }
    let (code, rows, lines) =
        ruby_explained(root, &["--definitions", "*.rb", "--features", "*.feature"]);

    assert_eq!(code, 2, "{lines:?}");
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(
        lines[..2],
        [
            "feature other.feature [gherkin] via *.feature",
            "definition visible.rb"
        ]
    );
    assert!(
        lines[2].starts_with("failed while walking target directory ")
            && lines[2].contains("/locked: "),
        "{lines:?}"
    );
    assert_eq!(
        ruby_rule_locations(&rows, "unused-definition"),
        ["visible.rb:1"]
    );
}

/// Feature-corpus requirements over Ruby definitions: a missing corpus disables unused findings
/// unless required, malformed features are summarized or fatal, an empty Markdown feature marks
/// the corpus incomplete, and an empty classic feature does not hide unused definitions.
#[test]
fn ruby_feature_corpus_requirements_and_empty_features_are_visible() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "steps.rb", "Given('working step') { work() }\n");
    ruby_cli(root, "*.rb")
        .assert()
        .success()
        .stdout(predicate::str::contains("unused-definition").not())
        .stderr(predicate::str::contains(
            "unused-definition findings are disabled",
        ));
    ruby_cli(root, "*.rb")
        .arg("--require-features")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("no feature files matched"));

    ruby_write(
        root,
        "broken.feature",
        "Scenario: Missing feature\n  Given a step\n",
    );
    ruby_cli(root, "*.rb")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("failed to parse Gherkin feature"));
    ruby_write(
        root,
        "valid.feature",
        "Feature: Valid\n  Scenario: One\n    Given working step\n",
    );
    ruby_cli(root, "*.rb")
        .arg("--require-features")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "1 discovered feature file(s) could not be parsed",
        ));

    let markdown = tempfile::tempdir().unwrap();
    let root = markdown.path();
    ruby_write(root, "steps.rb", "Given('una cuenta activa') { work() }\n");
    ruby_write(
        root,
        "features/account.feature.md",
        "# Característica: Cuenta\n\n## Escenario: Disponible\n\n* Dado una cuenta activa\n",
    );
    let assertion = ruby_cli(root, "*.rb")
        .args(["--reporters", "json,jsonl,html,sarif"])
        .assert()
        .success()
        .stdout(predicate::str::contains("unused-definition").not())
        .stderr(predicate::str::contains(
            "Gherkin Markdown file features/account.feature.md parsed successfully but produced 0 feature steps",
        ));
    let report = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.json"));
    assert_eq!(
        report["summary"]["byRule"]["unused-definition"],
        Value::Null
    );
    ruby_assert_pointers(
        &report,
        &[
            ("/summary/definitionsAnalyzed", 1.into()),
            ("/corpus/featureFiles", 1.into()),
            ("/corpus/featureFilesParsed", 1.into()),
            ("/corpus/featureFilesWithoutSteps", 1.into()),
            ("/corpus/incomplete", true.into()),
        ],
    );
    let summary = records(assertion.get_output().stdout.clone())
        .pop()
        .unwrap();
    ruby_assert_pointers(
        &summary["corpus"],
        &[
            ("/featureFilesWithoutSteps", 1.into()),
            ("/incomplete", true.into()),
        ],
    );
    let html = fs::read_to_string(root.join("reports/cuke-dedup/cuke-dedup.html")).unwrap();
    assert!(html.contains("Corpus is incomplete"));
    assert!(html.contains("\"featureFilesWithoutSteps\":1"));
    let sarif = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.sarif"));
    ruby_assert_pointers(
        &sarif["runs"][0]["invocations"][0],
        &[
            ("/properties/corpus/featureFilesWithoutSteps", 1.into()),
            ("/executionSuccessful", false.into()),
        ],
    );
    ruby_cli(root, "*.rb")
        .args(["--reporters", "json", "--fail-on-incomplete"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "input extraction did not fully represent every discovered definition or feature file",
        ));

    let classic = tempfile::tempdir().unwrap();
    let root = classic.path();
    ruby_write(
        root,
        "steps.rb",
        "Given('used step') { used() }\nGiven('unused step') { unused() }\n",
    );
    ruby_write(
        root,
        "features/placeholder.feature",
        "Feature: Planned work\n",
    );
    ruby_write(
        root,
        "features/active.feature",
        "Feature: Active\n  Scenario: Current\n    Given used step\n",
    );
    ruby_cli(root, "*.rb")
        .args(["--reporters", "json"])
        .assert()
        .success()
        .stderr(predicate::str::contains("produced 0 feature steps").not());
    let report = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.json"));
    assert_eq!(report["summary"]["byRule"]["unused-definition"], 1);
    assert_eq!(report["corpus"]["featureFiles"], 2);
    assert_eq!(report["corpus"]["featureFilesWithoutSteps"], 0);
    assert_eq!(report["corpus"]["incomplete"], false);
}

/// A Ruby feature-parsing row: label, `steps.rb`, feature files found by default discovery, then
/// the expected `featureStepsAnalyzed`, `ambiguous-step` and `unused-definition` locations.
type RubyFeatureRow<'a> = (
    &'a str,
    &'a str,
    &'a [(&'a str, &'a str)],
    u64,
    &'a [&'a str],
    &'a [&'a str],
);

/// Classic and Markdown feature structure drives Ruby usage: Background, Rule, outline rows,
/// Markdown lists, doc strings and final lines decide which Ruby definitions are used, ambiguous
/// at which feature line, or unused, over a complete corpus.
#[test]
fn ruby_feature_structure_decides_definition_usage_and_ambiguity_locations() {
    let checkout = "Feature: Checkout\n  Background:\nGiven a configured shop\n\n  Scenario: Successful purchase\nWhen I pay\nThen the receipt is shown\n\n  Rule: Declined cards are rejected\nBackground:\n  Given card checks are enabled\n\nExample: Declined purchase\n  When I use a declined card\n\nScenario Outline: Several invalid cards\n  Then card <card> is rejected\n  Examples:\n    | card    |\n    | stolen |\n";
    let checkout_steps = "Given('a configured shop') { shop() }\nWhen('I pay') { pay() }\nThen('the receipt is shown') { receipt() }\nGiven('card checks are enabled') { checks() }\nWhen('I use a declined card') { decline() }\nThen('card stolen is rejected') { reject() }\nThen('card <card> is rejected') { template() }";
    let staying_alive = "# Feature: Staying alive\n\nThis is living documentation with [a link](https://example.com).\n\n## Rule: If you don't eat you die\n\n`@important` `@essential`\n### Scenario Outline: eating\n\n* Given there are <start> cucumbers\n* When I eat <eat> cucumbers\n* Then I should have <left> cucumbers\n\n#### Examples:\n\n  | start | eat | left |\n  | ----- | --- | ---- |\n  |    12 |   5 |    7 |\n  |    20 |   5 |   15 |\n";
    let cucumber_steps = "Given('there are {int} cucumbers') { count() }\nGiven(/^there are \\d+ cucumbers$/) { tally() }\nWhen('I eat {int} cucumbers') { eat() }\nThen('I should have {int} cucumbers') { left() }\nThen(/^I should have \\d+ cucumbers$/) { remaining() }\nGiven('a classic step') { classic() }\nGiven('an unused control') { control() }";
    let payload = "Checkout documentation\n\n## Scenario: payload\n\n- Given this payload\n\n  ```json\n  * Given inside the payload\n  ```\n";
    let prose = "# Checkout: overview\n\n## Scenario: behavior\n\n* Given a documented step\n\n### Notes\n\nProse explains the notes.\n\n* first note\n\n```text\n* Given a fenced example\n```\n";
    let lists = "# Feature: Lists\n\n## Scenario: behavior\n\n+ Given a plus step\n+ **Given** a bold plus step\n- And a dash step\n- **And** a bold dash step\n1. When an ordered step runs\n2. **When** a bold ordered step runs\n* Then a star step works\n* **Then** a bold step works\n";
    let classic = (
        "classic.feature",
        "Feature: Classic\n Scenario: S\n  Given a classic step\n",
    );
    let rows: &[RubyFeatureRow] = &[
        // Background and Rule-scoped Background steps are counted; the outline template is not.
        ("full structure", checkout_steps, &[("checkout.feature", checkout)], 6, &[], &["steps.rb:7"]),
        // Every Examples row expands; the unexpanded template text is no step.
        ("outline rows", "Given('I have 2 apples') { apples() }\nGiven('I have 3 pears') { pears() }\nGiven('I have <count> <item>') { template() }",
            &[("inventory.feature", "Feature: Inventory\n  Scenario Outline: Counts\nGiven I have <count> <item>\nExamples:\n  | count | item   |\n  | 2     | apples |\n  | 3     | pears  |\n")],
            2, &[], &["steps.rb:3"]),
        // A header-only Examples block beside a populated one adds no template fallback step.
        ("mixed examples", "Given('value first') { first() }\nGiven('value <value>') { template() }",
            &[("mixed.feature", "Feature: Several examples\n  Scenario Outline: Mixed blocks\nGiven value <value>\nExamples: Populated\n  | value |\n  | first |\nExamples: Header only\n  | value |\n")],
            1, &[], &["steps.rb:2"]),
        // Rule and Example names are not steps; the neighbour keeps unused findings enabled.
        // Unanchored regexes match a heading read as a step by name or by whole line.
        ("structural keywords", "Given('used step') { used() }\nGiven(/Structure only/) { rule() }\nGiven(/No steps/) { example() }\nGiven(/Empty/) { feature() }",
            &[("empty.feature", "Feature: Empty\n  Rule: Structure only\n    Example: No steps\n"), ("active.feature", "Feature: Active\n Scenario: S\n  Given used step\n")],
            1, &[], &["steps.rb:2", "steps.rb:3", "steps.rb:4"]),
        // Markdown Rule outline beside a classic feature: both rows expand (6 + 1 steps) and
        // ambiguities name the original Markdown lines 10 and 12.
        ("markdown structure", cucumber_steps, &[("staying-alive.feature.md", staying_alive), classic], 7,
            &["staying-alive.feature.md:10 steps.rb:1 steps.rb:2", "staying-alive.feature.md:12 steps.rb:4 steps.rb:5"], &["steps.rb:7"]),
        // A doc-string line shaped like an escaped table row stays literal; the fence closes, so
        // the real escaped table after it parses and the ambiguity keeps line 7.
        ("doc string before escaped table", "Given('a literal payload') { payload() }\nThen('a table') { table() }\nThen(/^a table$/) { regex() }\nGiven('an unused control') { control() }",
            &[("literal.feature", "Feature: Doc strings\n  Scenario: Literal rows\n    Given a literal payload\n      ```\n      | literal\\q |\n      ```\n    Then a table\n      | table\\q |\n")],
            2, &["literal.feature:7 steps.rb:2 steps.rb:3"], &["steps.rb:4"]),
        // Implicit feature heading; a list item inside the fenced doc string is no step.
        ("markdown doc string", "Given('this payload') { first() }\nGiven(/^this payload$/) { second() }\nGiven('inside the payload') { inner() }",
            &[("checkout.feature.md", payload)], 1, &["checkout.feature.md:5 steps.rb:1 steps.rb:2"], &["steps.rb:3"]),
        // Prose, a keyword-less list item and a fenced example are not steps; the fence holds
        // a keyword list item so that only fence handling keeps it out.
        ("markdown prose", "Given('a documented step') { documented() }\nGiven('first note') { note() }\nGiven('a fenced example') { fence() }",
            &[("documentation.feature.md", prose)], 1, &[], &["steps.rb:2", "steps.rb:3"]),
        // `+`, `-`, ordered and `*` markers each yield a step with a plain and with a bold keyword;
        // every definition matches one item only, so a dropped item leaves it unused.
        ("markdown markers", "Given('a plus step') { plus() }\nGiven('a bold plus step') { bold_plus() }\nGiven('a dash step') { dash() }\nGiven('a bold dash step') { bold_dash() }\nWhen('an ordered step runs') { ordered() }\nWhen('a bold ordered step runs') { bold_ordered() }\nThen('a star step works') { star() }\nThen('a bold step works') { bold() }",
            &[("lists.feature.md", lists)], 8, &[], &[]),
        // The final step has no trailing newline and keeps its line.
        ("markdown final line", "Given('the final step') { first() }\nGiven(/^the final step$/) { second() }",
            &[("final.feature.md", "# Feature: Final line\n\n## Scenario: behavior\n\n* Given the final step")],
            1, &["final.feature.md:5 steps.rb:1 steps.rb:2"], &[]),
    ];
    for (label, steps, features, feature_steps, ambiguous, unused) in rows {
        let files = [&[("steps.rb", *steps)][..], features].concat();
        let (_, rows, stderr) = ruby_records_run(&files, None, &[]);
        assert_eq!(stderr, "", "{label}");
        let summary = rows.last().unwrap();
        assert_eq!(
            summary["summary"]["featureStepsAnalyzed"], *feature_steps,
            "{label}"
        );
        assert_eq!(
            summary["corpus"]["featureFilesParsed"],
            features.len(),
            "{label}"
        );
        assert_eq!(summary["corpus"]["incomplete"], false, "{label}");
        assert_eq!(
            ruby_rule_locations(&rows, "ambiguous-step"),
            *ambiguous,
            "{label}"
        );
        assert_eq!(
            ruby_rule_locations(&rows, "unused-definition"),
            *unused,
            "{label}"
        );
    }
}

/// A table row: optional `broken.feature`, expected diagnostic, `featureStepsAnalyzed`, then the
/// `ambiguous-step` and `unused-definition` locations.
type RubyTableCase<'a> = (
    Option<String>,
    Option<&'a str>,
    u64,
    Vec<&'a str>,
    Vec<&'a str>,
);

/// Malformed feature tables and exhausted table-escape marker budgets reject only their file beside retained escaped-path findings; well-formed controls contribute their steps.
#[test]
fn ruby_malformed_feature_tables_fail_closed_beside_escaped_table_findings() {
    let steps = "Given('path {word}') { first() }\nThen('path {word}') { second() }\nGiven('table') { third() }\nThen('done') { fourth() }\nGiven('a') { fifth() }\n";
    let valid = "Feature: paths\n Scenario Outline: escaped\n  Given path <value>\n Examples:\n  | value |\n  | C:\\tmp\\q |\n";
    let outline = |row: &str| {
        format!("Feature: invalid\n Scenario Outline: rows\n  Given path <value>\n Examples:\n  | value |\n  {row}\n")
    };
    let background = |table: &str| {
        format!("Feature: rows\n Background:\n  Given table\n   | one |\n   {table}\n Scenario: next\n  Then done\n")
    };
    let rule = |row: &str| {
        format!("Feature: rows\n Rule: scoped\n  Scenario Outline: example\n   Given <v>\n  Examples:\n   | v |\n   {row}\n")
    };
    let path_ambiguity = "valid.feature:3 steps.rb:1 steps.rb:2";
    let alphabet: String = ('\u{e000}'..='\u{f8ff}').collect();
    let cases: Vec<RubyTableCase> = vec![
        (
            None,
            None,
            1,
            vec![path_ambiguity],
            vec!["steps.rb:3", "steps.rb:4", "steps.rb:5"],
        ),
        (
            Some(outline(r"| a\q | b |")),
            Some("broken.feature: inconsistent Gherkin table width at line 6"),
            1,
            vec![path_ambiguity],
            vec![],
        ),
        // Unterminated row: retain rejection and report the row that caused it.
        (
            Some(outline(r"| bad\q")),
            Some("broken.feature: unterminated Gherkin table row at line 6"),
            1,
            vec![path_ambiguity],
            vec![],
        ),
        (
            Some(background("| a | b |")),
            Some("broken.feature: inconsistent Gherkin table width at line 5"),
            1,
            vec![path_ambiguity],
            vec![],
        ),
        (
            Some(background("| a |")),
            None,
            3,
            vec![path_ambiguity],
            vec!["steps.rb:5"],
        ),
        (
            Some(rule("| a | b |")),
            Some("broken.feature: inconsistent Gherkin table width at line 7"),
            1,
            vec![path_ambiguity],
            vec![],
        ),
        (
            Some(rule("| a |")),
            None,
            2,
            vec![path_ambiguity],
            vec!["steps.rb:3", "steps.rb:4"],
        ),
        (
            Some(format!(
                "Feature: {alphabet}\n Scenario: exhausted\n  Given table\n   | a\\q |\n"
            )),
            Some(
                "broken.feature: Gherkin table escape compatibility exhausted its reserved-character budget",
            ),
            1,
            vec![path_ambiguity],
            vec![],
        ),
    ];
    for (broken, diagnostic, feature_steps, ambiguous, unused) in cases {
        let mut files = vec![("steps.rb", steps), ("valid.feature", valid)];
        files.extend(broken.as_deref().map(|text| ("broken.feature", text)));
        let directory = ruby_project(&files);
        let output = ruby_cli(directory.path(), "*.rb")
            .args([
                "--reporters",
                "jsonl",
                "--no-metrics",
                "--fail-on-incomplete",
            ])
            .output()
            .unwrap();
        let (code, rows) = (output.status.code().unwrap(), records(output.stdout));
        let stderr = String::from_utf8(output.stderr).unwrap();
        let label = diagnostic.unwrap_or("well-formed");
        assert_eq!(
            code,
            if diagnostic.is_some() { 2 } else { 1 },
            "{label}: {stderr}"
        );
        // A rejected file emits the unparsed-file warning, its cause and the strict-mode failure.
        assert_eq!(
            stderr.matches("cuke-dedup:").count(),
            if diagnostic.is_some() { 3 } else { 0 },
            "{label}: {stderr}"
        );
        assert!(
            diagnostic.is_none_or(|cause| stderr.contains(cause)),
            "{label}: {stderr}"
        );
        let summary = rows.last().unwrap();
        ruby_assert_pointers(
            summary,
            &[
                ("/summary/definitionsAnalyzed", 5.into()),
                ("/summary/featureStepsAnalyzed", feature_steps.into()),
                (
                    "/corpus/featureFilesParsed",
                    (files.len() - 1 - usize::from(diagnostic.is_some())).into(),
                ),
                ("/corpus/incomplete", diagnostic.is_some().into()),
            ],
        );
        assert_eq!(
            ruby_rule_locations(&rows, "duplicate-matcher"),
            ["steps.rb:1 steps.rb:2"],
            "{label}"
        );
        assert_eq!(
            ruby_rule_locations(&rows, "ambiguous-step"),
            ambiguous,
            "{label}"
        );
        assert_eq!(
            ruby_rule_locations(&rows, "unused-definition"),
            unused,
            "{label}"
        );
        let message = rows
            .iter()
            .find(|row| row["primary"]["path"] == "valid.feature")
            .unwrap();
        assert_eq!(
            message["message"], "Feature step `path C:\\tmp\\q` matches 2 definitions",
            "{label}"
        );
    }
}

/// Feature discovery for a Ruby suite: the built-in feature patterns find a nested Markdown
/// feature that marks a Ruby definition used, and nonstandard-extension files, top-level and
/// nested, are analyzed only when a recursive `--features` pattern selects them.
#[test]
fn ruby_feature_discovery_reads_markdown_by_default_and_custom_extensions_on_request() {
    let directory = ruby_project(&[
        (
            "steps.rb",
            "Given('a documented step') { documented() }\nGiven('a custom feature') { custom() }\nGiven('a nested feature') { nested() }\n",
        ),
        (
            "features/documentation.feature.md",
            "# Feature: Documentation\n\n## Scenario: Markdown\n\n* Given a documented step\n",
        ),
        (
            "example.spec",
            "Feature: Custom\n  Scenario: Extension\n    Given a custom feature\n",
        ),
        (
            "specs/nested/deep.spec",
            "Feature: Nested\n  Scenario: Extension\n    Given a nested feature\n",
        ),
    ]);
    let root = directory.path();
    let explained = ruby_cli(root, "*.rb")
        .arg("--explain-discovery")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Analyzed 3 definitions and 1 feature step",
        ))
        .stderr(predicate::str::contains(".spec").not());
    let stderr = String::from_utf8_lossy(&explained.get_output().stderr).replace('\\', "/");
    assert!(
        stderr.contains("features/documentation.feature.md [gherkin-markdown]"),
        "{stderr}"
    );
    let (_, rows, _) = ruby_jsonl(ruby_cli(root, "*.rb"), &[]);
    assert_eq!(
        ruby_rule_locations(&rows, "unused-definition"),
        ["steps.rb:2", "steps.rb:3"]
    );
    let recursive = format!("**{}*.spec", '/');
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "*.rb"), &["--features", &recursive]);
    assert_eq!(code, 0);
    assert_eq!(rows.last().unwrap()["summary"]["featureStepsAnalyzed"], 2);
    assert_eq!(
        ruby_rule_locations(&rows, "unused-definition"),
        ["steps.rb:1"]
    );
}

/// Definition-side requirements over Ruby sources: zero extracted definitions can be required
/// while reports are still written, unmatched patterns and suppressions are visible, and
/// diagnostics leave the valid definitions analyzed.
#[test]
fn ruby_definition_requirements_and_source_diagnostics_are_visible() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "steps.rb", "HELPER = true\n");
    ruby_write(
        root,
        "example.feature",
        "Feature: Completeness\n  Scenario: Missing\n    Given invisible step\n",
    );
    ruby_cli(root, "*.rb")
        .args([
            "--require-definitions",
            "--reporters",
            "json",
            "--output",
            "reports",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "definition extraction produced 0 definitions from 1 discovered definition source file(s)",
        ));
    assert!(root.join("reports/cuke-dedup.json").is_file());
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"definitions":["*.rb"],"requireDefinitions":true,"reporters":["json"],"output":"configured-report"}"#,
    );
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .current_dir(root)
        .arg(".")
        .assert()
        .code(2);
    assert!(root.join("configured-report/cuke-dedup.json").is_file());

    let unmatched = tempfile::tempdir().unwrap();
    ruby_write(
        unmatched.path(),
        "steps.rb",
        "Given('present step') { work() }\n",
    );
    ruby_write(
        unmatched.path(),
        ".cuke-dedup.json",
        r#"{
  "definitions": ["missing/**/*.rb"],
  "suppressions": [{
    "rule": "duplicate-matcher",
    "matcher": "missing step",
    "reason": "migration exception"
  }]
}"#,
    );
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .current_dir(unmatched.path())
        .arg(".")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "definition pattern `missing/**/*.rb` matched no files",
        ))
        .stderr(predicate::str::contains(
            "suppression 1 for duplicate-matcher matched no step definitions",
        ));

    let diagnostics = tempfile::tempdir().unwrap();
    ruby_write(
        diagnostics.path(),
        "steps.rb",
        "# diagnostics start below line 1\nGiven(/value (?=ahead)/) { advanced() }\nGiven('valid step') { valid() }\nGiven(\"broken \\xZZ\") { broken() }\n",
    );
    ruby_write(
        diagnostics.path(),
        "example.feature",
        "Feature: Partial\n  Scenario: Valid\n    Given valid step\n",
    );
    for (strict, code) in [(false, 0), (true, 2)] {
        let mut command = ruby_cli(diagnostics.path(), "*.rb");
        if strict {
            command.arg("--fail-on-unparseable");
        }
        command
            .assert()
            .code(code)
            .stdout(predicate::str::contains("Analyzed 2 definitions"))
            .stderr(predicate::str::contains(
                "steps.rb:2:1: Ruby regular expression is outside the supported static matching subset",
            ))
            .stderr(predicate::str::contains("Ruby source contains syntax errors"));
    }
}

/// Copies the directory tree at `source` into `destination`.
fn ruby_copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap().map(Result::unwrap) {
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            ruby_copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Mirrors `findingMatches` in `recall-oracle.mjs`; an oracle key it does not model fails closed.
fn ruby_oracle_matches(name: &str, finding: &Value, expected: &Value) -> bool {
    let sorted = |values: Vec<String>| {
        let mut values = values;
        values.sort();
        values
    };
    let texts = |values: &Value| {
        values
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect()
    };
    let related = || {
        let related = finding["related"].as_array().unwrap().iter();
        related.map(|location| {
            format!(
                "{}:{}",
                location["path"].as_str().unwrap(),
                location["line"]
            )
        })
    };
    let cluster = &finding["evidence"]["cluster"];
    let comparison = &finding["evidence"]["comparison"];
    expected
        .as_object()
        .unwrap()
        .iter()
        .all(|(key, wanted)| match key.as_str() {
            "rule" => finding["rule"] == *wanted,
            "primaryPath" => finding["primary"]["path"] == *wanted,
            "primaryLine" => finding["primary"]["line"] == *wanted,
            "relatedLocations" => {
                let wanted = wanted
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|label| label.as_str().unwrap().to_owned());
                sorted(related().collect()) == sorted(wanted.collect())
            }
            "relatedCount" => {
                finding["related"].as_array().unwrap().len() as u64 == wanted.as_u64().unwrap()
            }
            "messageIncludes" => finding["message"]
                .as_str()
                .unwrap()
                .contains(wanted.as_str().unwrap()),
            "cluster" => match wanted {
                Value::Bool(present) => !cluster.is_null() == *present,
                fields => {
                    !cluster.is_null()
                        && fields
                            .as_object()
                            .unwrap()
                            .iter()
                            .all(|(field, value)| cluster[field] == *value)
                }
            },
            "matchers" => {
                let actual = Value::from(vec![
                    comparison["leftMatcher"].clone(),
                    comparison["rightMatcher"].clone(),
                ]);
                !comparison.is_null() && sorted(texts(&actual)) == sorted(texts(wanted))
            }
            "count" => true,
            _ => panic!("{name}: unmodeled oracle key {key}"),
        })
}

/// Every one of the 137 Ruby parity manifest groups reproduces its scalar oracle, an untruncated
/// finding list, each required finding with all declared fields exactly `count` (default one)
/// times, no forbidden finding, exactly one owning requirement per active finding, its duplication
/// summary and its candidate-source counts, as `parityDeficits` in `ruby-parity.mjs` defines them.
#[test]
fn ruby_parity_manifest_groups_match_their_scalar_oracles() {
    let parity = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/ruby-parity");
    let manifest = ruby_report(&parity.join("manifest.json"));
    assert_eq!(manifest["schemaVersion"], 1);
    let mut groups = manifest["groupOracles"].as_object().unwrap().clone();
    let mut declared = groups.len();
    for extension in manifest["groupManifests"].as_array().unwrap() {
        let extension = ruby_report(&parity.join(extension.as_str().unwrap()));
        let oracles = extension["groupOracles"].as_object().unwrap();
        declared += oracles.len();
        groups.extend(oracles.clone());
    }
    assert_eq!(groups.len(), declared, "group names are unique");
    for (name, oracle) in &groups {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().join("case");
        ruby_copy_tree(&parity.join(oracle["path"].as_str().unwrap()), &root);
        for item in oracle["materialize"].as_array().into_iter().flatten() {
            let destination = root.join(item["destination"].as_str().unwrap());
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::copy(root.join(item["source"].as_str().unwrap()), destination).unwrap();
        }
        let pattern = oracle["definitionsPattern"].as_str().unwrap_or("*.rb");
        let arguments: Vec<&str> = oracle["arguments"].as_array().map_or_else(
            || vec!["--definitions", pattern],
            |values| values.iter().map(|value| value.as_str().unwrap()).collect(),
        );
        let mut command = Command::cargo_bin("cuke-dedup").unwrap();
        command.current_dir(&root).arg(".").args(arguments);
        command.args([
            "--reporters",
            "json",
            "--no-metrics",
            "--fail-on-incomplete",
        ]);
        command.arg("--output");
        let output = command.arg(sandbox.path().join("out")).output().unwrap();
        let report = fs::read_to_string(sandbox.path().join("out/cuke-dedup.json"))
            .map(|text| serde_json::from_str::<Value>(&text).unwrap())
            .unwrap_or_else(|_| panic!("{name}: {}", String::from_utf8_lossy(&output.stderr)));
        let (summary, corpus) = (&report["summary"], &report["corpus"]);
        let observed = [
            &summary["definitionsAnalyzed"],
            &summary["featureStepsAnalyzed"],
        ];
        let complete = Value::from(corpus["incomplete"] == false);
        let exit = Value::from(output.status.code().unwrap());
        let wanted = ["definitions", "featureSteps", "complete", "expectedExit"];
        assert_eq!(
            [observed[0], observed[1], &complete, &exit],
            wanted.map(|key| &oracle[key]),
            "{name}"
        );
        assert_eq!(report["findingsTruncated"], 0, "{name}: truncated findings");
        let active = report["findings"].as_array().unwrap().iter();
        let active: Vec<&Value> = active
            .filter(|finding| finding["suppression"].is_null())
            .collect();
        let count = |expected: &Value| {
            let matching = active
                .iter()
                .filter(|finding| ruby_oracle_matches(name, finding, expected));
            matching.count()
        };
        let required = oracle["requiredFindings"].as_array().unwrap();
        for expected in required {
            let wanted = expected["count"].as_u64().unwrap_or(1);
            assert_eq!(
                count(expected) as u64,
                wanted,
                "{name}: required {expected}"
            );
        }
        for absent in oracle["requiredAbsent"].as_array().unwrap() {
            assert_eq!(count(absent), 0, "{name}: forbidden {absent}");
        }
        for finding in &active {
            let owners = required
                .iter()
                .filter(|expected| ruby_oracle_matches(name, finding, expected));
            let location = &finding["primary"];
            assert_eq!(
                owners.count(),
                1,
                "{name}: finding ownership {} at {location}",
                finding["rule"]
            );
        }
        for (key, value) in oracle["duplication"].as_object().into_iter().flatten() {
            assert_eq!(
                &summary["duplication"][key], value,
                "{name}: duplication.{key}"
            );
        }
        let sources = oracle["expectedCandidateSources"]
            .as_object()
            .into_iter()
            .flatten();
        for (source, count) in sources {
            let evaluated = &report["analysis"]["candidateSources"][source]["evaluated"];
            assert_eq!(evaluated, count, "{name}: {source} candidates");
        }
    }
    assert_eq!(groups.len(), 142, "executed parity groups");
}

/// Returns the `cuke-dedup:` stderr lines without the tool prefix, keeping `warning: ` so the
/// routed level stays part of the comparison.
fn ruby_diagnostic_lines(stderr: &[u8]) -> Vec<String> {
    let stderr = String::from_utf8_lossy(stderr);
    let lines = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("cuke-dedup: "));
    lines.map(str::to_owned).collect()
}

/// Unresolved Ruby registrations, alone or beside a resolved file, and a later file that
/// redefines the DSL (withdrawing provisional definitions at finalization) warn at their source
/// location and expose the JSON and JSONL corpus census; strict mode fails exactly when the
/// census is incomplete, and fully static registrations are the complete control.
#[test]
fn ruby_unresolved_registrations_warn_and_expose_the_corpus_census() {
    let dynamic = "# the registration below is unresolved\nThen(build_pattern) { work() }\n";
    let pair = "Given('shared step') { work() }\nThen('shared step') { work() }\n";
    let zero = "warning: definition extraction produced 0 definitions from";
    let static_matcher =
        "Ruby registration requires a static matcher and a statically resolved handler";
    for (files, census, warnings) in [
        (&[("steps.rb", dynamic)][..], [1, 0, 0], vec![format!("warning: steps.rb:2:1: {static_matcher}"), format!("{zero} 1 discovered definition source file(s)")]),
        (&[("resolved.rb", "Given('visible step') { work() }\n"), ("unresolved.rb", dynamic)], [2, 1, 1], vec![format!("warning: unresolved.rb:2:1: {static_matcher}")]),
        // The redefinition is extracted after the registrations, so only finalization removes them.
        (&[("a_registrations.rb", pair), ("b_mutation.rb", "# the DSL is redefined below\ndef Given(text); :replaced; end\n")], [2, 0, 0], vec![
            "warning: b_mutation.rb:2:1: Ruby registration ownership or executable source effects are unresolved".to_owned(),
            "warning: Ruby DSL redefinition or metaprogramming prevents trusted registration extraction across the selected suite; withdrawn by `def Given` at b_mutation.rb:2:1".to_owned(),
            format!("{zero} 2 discovered definition source file(s)"),
        ]),
        (&[("a_registrations.rb", pair), ("b_mutation.rb", "def helper(text); :kept; end\n")], [2, 1, 2], vec![]),
    ] {
        let directory = ruby_project(files);
        let root = directory.path();
        ruby_write(root, "example.feature", "Feature: Census\n  Scenario: Steps\n    Given visible step\n");
        let incomplete = !warnings.is_empty();
        let output = ruby_cli(root, "*.rb").args(["--reporters", "json,jsonl", "--no-metrics"]).output().unwrap();
        assert_eq!(output.status.code(), Some(i32::from(census == [2, 1, 2])), "{files:?}");
        assert_eq!(ruby_diagnostic_lines(&output.stderr), warnings, "{files:?}");
        let summary = records(output.stdout).pop().unwrap();
        let report = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.json"));
        for corpus in [&report["corpus"], &summary["corpus"]] {
            let fields = ["definitionFiles", "definitionFilesWithDefinitions", "definitionsExtracted"];
            assert_eq!(fields.map(|field| corpus[field].as_u64().unwrap()), census, "{files:?}");
            assert_eq!(corpus["incomplete"], incomplete, "{files:?}");
            assert_eq!([&corpus["featureFiles"], &corpus["featureFilesParsed"]], [1, 1], "{files:?}");
        }
        assert_eq!(report["summary"]["definitionsAnalyzed"], census[2], "{files:?}");
        let strict = ruby_cli(root, "*.rb").args(["--fail-on-incomplete", "--no-metrics"]).output().unwrap();
        assert_eq!(strict.status.code(), Some(if incomplete { 2 } else { 1 }), "{files:?}");
    }
}

/// The suite-wide withdrawal names a construct that withdraws trust by itself and its relative
/// location: the earliest in the first file that locates one. Cross-file evidence is never named,
/// a withdrawal no file locates keeps the unlocated warning, and an ordinary helper withdraws nothing.
#[test]
fn ruby_suite_withdrawal_names_a_withdrawing_site() {
    let suite = "warning: Ruby DSL redefinition or metaprogramming prevents trusted registration extraction across the selected suite";
    let pair = "Given('shared step') { work() }\nThen('shared step') { work() }\n";
    let forwarder = "def given_step(text, &handler); Given(text, &handler); end\n";
    let forwarder_then_cause = format!("{forwarder}def Given(text); end\n");
    let forwarders = forwarder.repeat(3);
    for (name, files, expected) in [
        (
            "nested off line 1",
            vec![
                ("a.rb", pair),
                (
                    "b.rb",
                    "# note\nif ENV['X']\n  def Given(text); :replaced; end\nend\n",
                ),
            ],
            Some("`def Given` at b.rb:3:3"),
        ),
        (
            "first of two files",
            vec![
                ("a.rb", "# first\ndef When(text); end\n"),
                ("b.rb", "def Given(text); end\n"),
            ],
            Some("`def When` at a.rb:2:1"),
        ),
        (
            "two causes in one file",
            vec![(
                "a.rb",
                "# both\ndef When(text); end\ndef Given(text); end\n",
            )],
            Some("`def When` at a.rb:2:1"),
        ),
        (
            "wrapper mutation before a later cause",
            vec![(
                "a.rb",
                "def helper(text, &handler); Given(text, &handler); end\nalias other helper\nundef helper\ndef Given(text); end\n",
            )],
            Some("`alias other helper` at a.rb:2:1"),
        ),
        (
            "repeated parameter type declarations",
            vec![(
                "a.rb",
                "ParameterType(name: name, regexp: /x/, transformer: ->(v) { v })\nParameterType(name: name, regexp: /y/, transformer: ->(v) { v })\n",
            )],
            Some("`ParameterType` call at a.rb:1:1"),
        ),
        (
            "dynamic call without a wrapper",
            vec![(
                "a.rb",
                "class Local\n  def helper(name)\n    send(name)\n  end\nend\nParameterType(name: 'int', regexp: /x/, transformer: ->(v) { v })\n",
            )],
            Some("`ParameterType` call at a.rb:6:1"),
        ),
        (
            "nested directory",
            vec![("a.rb", pair), ("support/b.rb", "\ndef Given(text); end\n")],
            Some("`def Given` at support/b.rb:2:1"),
        ),
        (
            "dynamic definition call",
            vec![
                ("a.rb", pair),
                ("b.rb", "\n  define_method(:Given) { |text| text }\n"),
            ],
            Some("`define_method` call at b.rb:2:3"),
        ),
        (
            "singleton definition",
            vec![("a.rb", pair), ("b.rb", "\ndef self.Given(text); end\n")],
            Some("`def self.Given` at b.rb:2:1"),
        ),
        (
            "registrar namespace reopened",
            vec![
                ("a.rb", pair),
                ("b.rb", "# glue\nmodule Cucumber::Glue\n  X = 1\nend\n"),
            ],
            Some("`module Cucumber::Glue` at b.rb:2:1"),
        ),
        (
            "cross-file evidence before a local cause",
            vec![
                ("a.rb", forwarder),
                ("b.rb", forwarder),
                ("c.rb", "\ndef Given(text); end\n"),
            ],
            Some("`def Given` at c.rb:2:1"),
        ),
        (
            "cross-file evidence in the file of a local cause",
            vec![
                ("a.rb", forwarder),
                ("b.rb", forwarder_then_cause.as_str()),
            ],
            Some("`def Given` at b.rb:2:1"),
        ),
        (
            "repeated wrapper definitions in one file",
            vec![(
                "a.rb",
                forwarders.as_str(),
            )],
            Some("`def given_step` at a.rb:2:1"),
        ),
        (
            "cross-file forwarder only",
            vec![("a.rb", forwarder), ("b.rb", forwarder), ("c.rb", pair)],
            None,
        ),
    ] {
        let directory = ruby_project(&files);
        let root = directory.path();
        ruby_write(
            root,
            "example.feature",
            "Feature: Sites\n  Scenario: Steps\n    Given shared step\n",
        );
        let output = ruby_cli(root, "**/*.rb")
            .args(["--no-metrics"])
            .output()
            .unwrap();
        let lines = ruby_diagnostic_lines(&output.stderr);
        let suite_lines: Vec<_> = lines
            .iter()
            .filter(|line| line.starts_with(suite))
            .collect();
        let [line] = suite_lines.as_slice() else {
            panic!("{name}: expected one suite withdrawal, got {lines:?}");
        };
        let clause = line.strip_prefix(suite).unwrap();
        match expected {
            Some(site) => assert_eq!(
                clause,
                format!("; withdrawn by {site}"),
                "{name}: {lines:?}"
            ),
            None => assert_eq!(clause, "", "{name}: {lines:?}"),
        }
    }
    let directory = ruby_project(&[("a.rb", pair), ("b.rb", "def helper(text); :kept; end\n")]);
    ruby_write(
        directory.path(),
        "example.feature",
        "Feature: Sites\n  Scenario: Steps\n    Given shared step\n",
    );
    let output = ruby_cli(directory.path(), "*.rb")
        .args(["--no-metrics"])
        .output()
        .unwrap();
    assert!(!ruby_diagnostic_lines(&output.stderr)
        .iter()
        .any(|line| line.starts_with(suite)));
}

/// An unresolved Ruby load leaves the whole run incomplete in the JSON, HTML and SARIF reports,
/// refuses a baseline update, and fails under the strict flag or its configuration key; the same
/// project without the load is the complete control.
#[test]
fn ruby_unresolved_load_marks_the_whole_run_incomplete() {
    let refusal =
        "input extraction did not fully represent every discovered definition or feature file";
    let config = r#"{"definitions":["steps.rb"],"reporters":["json","html","sarif"],"output":"reports","noMetrics":true"#;
    for (load, incomplete) in [("require dependency_name\n", true), ("", false)] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        ruby_write(root, ".cuke-dedup.json", &format!("{config}}}"));
        let steps = format!(
            "# the load below is unresolved\n{load}Given('kept beside the load') {{ work() }}\n"
        );
        ruby_write(root, "steps.rb", &steps);
        let run = |extra: &[&str]| {
            let output = ruby_cli(root, "steps.rb").args(extra).output().unwrap();
            (
                output.status.code().unwrap(),
                String::from_utf8(output.stderr).unwrap(),
            )
        };
        let (code, stderr) = run(&[]);
        let located = stderr.contains("steps.rb:2:1: Ruby source dependency is unresolved");
        assert_eq!((code, located), (0, incomplete), "{stderr}");
        let report = ruby_report(&root.join("reports/cuke-dedup.json"));
        assert_eq!(report["corpus"]["incomplete"], incomplete);
        assert_eq!(report["summary"]["definitionsAnalyzed"], 1);
        let html = fs::read_to_string(root.join("reports/cuke-dedup.html")).unwrap();
        assert_eq!(html.contains("Corpus is incomplete"), incomplete);
        let sarif = ruby_report(&root.join("reports/cuke-dedup.sarif"));
        assert_eq!(
            sarif["runs"][0]["invocations"][0]["executionSuccessful"],
            !incomplete
        );
        let (code, stderr) = run(&["--baseline", "accepted.json", "--update-baseline"]);
        let refused = stderr.contains("was not updated because analysis is incomplete");
        assert_eq!((code, refused), (0, incomplete), "{stderr}");
        assert_eq!(root.join("accepted.json").exists(), !incomplete);
        for (flag, configured) in [(&["--fail-on-incomplete"][..], false), (&[][..], true)] {
            if configured {
                ruby_write(
                    root,
                    ".cuke-dedup.json",
                    &format!("{config},\"failOnIncomplete\":true}}"),
                );
            }
            let (code, stderr) = run(flag);
            let expected = (if incomplete { 2 } else { 0 }, incomplete);
            assert_eq!((code, stderr.contains(refusal)), expected, "{stderr}");
        }
    }
}

/// A Ruby load target the filesystem refuses to read is an operational failure naming the file,
/// not an unresolved-load warning; the readable target is the passing control. Only Linux offers
/// a read-free open mode (O_PATH) to admit the unreadable spelling: elsewhere the request stays
/// an unresolved dependency, the same outcome Ruby's own probe produces.
#[cfg(unix)]
#[test]
fn ruby_unreadable_load_targets_remain_operational_failures() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, "support/world.rb", "def world_helper; end\n");
    let steps = "# the load below targets an unreadable file\nrequire_relative 'support/world'\nGiven('behind the load') { work() }\n";
    ruby_write(root, "steps.rb", steps);
    let target = root.join("support/world.rb");
    /// Restores a readable mode on drop, so a panic cannot leave an unreadable file behind.
    struct Readable<'a>(&'a Path);
    impl Drop for Readable<'_> {
        /// Restores mode 0644.
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o644));
        }
    }
    for (mode, code) in [(0o000, 2), (0o644, 0)] {
        let _restore = Readable(&target);
        fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();
        // Running as root, mode 000 does not prevent reading: the failing case cannot occur.
        if mode == 0 && fs::read(&target).is_ok() {
            continue;
        }
        let output = ruby_cli(root, "steps.rb")
            .arg("--no-metrics")
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        // Without a read-free open mode the unreadable spelling cannot be admitted, so the
        // dependency stays unresolved instead of reaching extraction's read.
        if mode == 0 && !cfg!(target_os = "linux") {
            assert_eq!(output.status.code(), Some(0), "{stderr}");
            assert!(stderr.contains("dependency is unresolved"), "{stderr}");
            continue;
        }
        assert_eq!(output.status.code(), Some(code), "{stderr}");
        let failed = stderr
            .lines()
            .any(|line| line.contains("failed to read") && line.contains("support/world.rb"));
        assert_eq!(failed, code == 2, "{stderr}");
        assert!(!stderr.contains("dependency is unresolved"), "{stderr}");
    }
}

/// Unsupported Ruby matchers and uncertain wrapper forwarding mark the corpus incomplete at their
/// located registration, fail strict mode and SARIF execution, and keep the neighbouring
/// duplicate-matcher finding; static matchers and non-registration calls are complete controls.
#[test]
fn ruby_unsupported_matchers_mark_partial_extraction_incomplete() {
    let dynamic = "Ruby registration requires a static matcher and a statically resolved handler";
    let regex = "Ruby regular expression is outside the supported static matching subset";
    let unsupported = Some(("3:1", dynamic));
    let flags = "--features *.feature --reporters json,sarif --output reports --no-metrics --fail-on-unparseable";
    let wrapper = "def wrap(value, &block) = Given(value, &block)";
    for (row, definitions, cause) in [
        ("Given(pattern) { work() }", 2, unsupported),
        ("Given(build_pattern()) do work() end", 2, unsupported),
        ("Given(\"value #{runtime}\") { work() }", 2, unsupported),
        ("Given(42) { work() }", 2, unsupported),
        ("Given(:symbol) { work() }", 2, unsupported),
        ("Given() { work() }", 2, unsupported),
        ("Given('static', &handler)", 2, unsupported),
        (
            "Given(/value (?=ahead)/) { work() }",
            3,
            Some(("3:1", regex)),
        ),
        (
            &format!("{wrapper}\nwrap(pattern) {{ work() }}"),
            2,
            Some(("4:1", dynamic)),
        ),
        ("Given('static') { work() }", 3, None),
        ("Given(/static/) { work() }", 3, None),
        (&format!("{wrapper}\nwrap('static') {{ work() }}"), 3, None),
        ("helper(pattern) { work() }", 2, None),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let source = format!("When('known') {{ open() }}\nWhen('known') {{ close() }}\n{row}\n");
        ruby_write(root, "steps.rb", &source);
        ruby_write(
            root,
            "suite.feature",
            "Feature: Usage\n Scenario: Known\n  When known\n",
        );
        for strict in [false, true] {
            let mut command = ruby_cli(root, "*.rb");
            command.args(flags.split(' '));
            if strict {
                command.arg("--fail-on-incomplete");
            }
            let output = command.output().unwrap();
            let mut expected: Vec<String> = cause
                .iter()
                .map(|(at, why)| format!("warning: steps.rb:{at}: {why}"))
                .collect();
            if strict && cause.is_some() {
                expected.push("input extraction did not fully represent every discovered definition or feature file, so the analyzed corpus is incomplete".to_owned());
            }
            assert_eq!(ruby_diagnostic_lines(&output.stderr), expected, "{row}");
            assert_eq!(
                output.status.code(),
                Some(if strict && cause.is_some() { 2 } else { 1 }),
                "{row}"
            );
            let report = ruby_report(&root.join("reports/cuke-dedup.json"));
            assert_eq!(report["corpus"]["incomplete"], cause.is_some(), "{row}");
            assert_eq!(
                report["summary"]["definitionsAnalyzed"], definitions,
                "{row}"
            );
            let findings = report["findings"].as_array().unwrap();
            assert_eq!(
                ruby_rule_locations(findings, "duplicate-matcher"),
                ["steps.rb:1 steps.rb:2"],
                "{row}"
            );
            let sarif = ruby_report(&root.join("reports/cuke-dedup.sarif"));
            assert_eq!(
                sarif["runs"][0]["invocations"][0]["executionSuccessful"],
                cause.is_none(),
                "{row}"
            );
        }
    }

    // Keep malformed literal syntax beside valid definitions: the registration-specific warning
    // stays visible while the valid pair still reaches the final duplicate-matcher outcome. Ruby
    // itself rejecting this escape as a syntax error is tracked as a separate release blocker;
    // this slice pins the precise matcher diagnostic the frontend currently owns.
    let malformed = r#"When('known') { open() }
When('known') { close() }
Given("\u{110000}") { work() }
"#;
    let (_, rows, stderr) = ruby_records_run(&[("steps.rb", malformed)], None, &[]);
    assert!(
        stderr.contains(&format!("steps.rb:3:1: {dynamic}")),
        "{stderr}"
    );
    assert_discovery(&rows, 2, true, malformed);
    assert_eq!(
        ruby_rule_locations(&rows, "duplicate-matcher"),
        ["steps.rb:1 steps.rb:2"]
    );
}

/// A Ruby project whose only registration-shaped calls are sends on a local non-provider receiver
/// passes strict mode with no definitions and no diagnostic beyond the empty-extraction notice;
/// the same send on the main object is the control that leaves the corpus incomplete and fails, as
/// does a direct keyword call on the local, which `binding_of_caller` could have rebound to main.
#[test]
fn ruby_inert_receiver_only_project_passes_strict_mode() {
    // `perform` must exist on the class: an undefined method on the receiver is not provably inert.
    let helpers = "class LocalRouter\n  def Given(_matcher, &_handler)\n    :local\n  end\n\n  def perform\n    :local\n  end\nend\n";
    for (call, inert) in [
        ("router.send(:Given, 'inert') { router.perform() }", true),
        ("helper('ordinary call') { router.perform() }", true),
        ("router.Given('inert') { router.perform() }", false),
        ("send(:Given, 'inert') { router.perform() }", false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        ruby_write(root, "providers/helpers.rb", helpers);
        let entry =
            format!("require_relative 'providers/helpers'\nrouter = LocalRouter.new\n{call}\n");
        ruby_write(root, "entry.rb", &entry);
        ruby_write(
            root,
            "router.feature",
            "Feature: Router\n  Scenario: Local\n    Given inert\n",
        );
        let (code, summary, stderr) = ruby_summary_run(root, "entry.rb", &["--fail-on-incomplete"]);
        assert_eq!(code, if inert { 0 } else { 2 }, "{call}: {stderr}");
        if inert {
            assert_eq!(summary["summary"]["definitionsAnalyzed"], 0, "{call}");
        }
        assert_eq!(summary["corpus"]["incomplete"], !inert, "{call}");
        let notice =
            ruby_diagnostic_count(&stderr) == 1 && stderr.contains("produced 0 definitions");
        assert_eq!(notice, inert, "{call}: {stderr}");
    }
}

/// Ruby extraction diagnostics route by kind, whatever their wording, under the default and
/// `--fail-on-unparseable`: a syntax error escalates to an error though its message lacks the
/// legacy JavaScript prefix, a dynamic matcher and an unresolved load stay incomplete warnings,
/// and a malformed suppression directive is an error that leaves the corpus complete.
#[test]
fn ruby_typed_diagnostics_route_by_kind_not_wording() {
    let usage =
        "warning: Ruby indirect step usage is unresolved; unused-definition findings are disabled";
    // Ruby syntax diagnostics are located at 1:1 whatever the error line (known defect), so only
    // their routing and message are asserted; `unlocated` drops the `steps.rb:L:C: ` segment.
    let syntax = "Ruby source contains syntax errors; extraction is incomplete";
    let unlocated = |line: &str| match line.split_once("steps.rb:") {
        Some((level, rest)) if rest.contains(syntax) => format!("{level}{syntax}"),
        _ => line.to_owned(),
    };
    let warned = format!("warning: {syntax}");
    let dynamic = "warning: steps.rb:3:1: Ruby registration requires a static matcher and a statically resolved handler";
    let load = "warning: steps.rb:3:1: Ruby source dependency is unresolved";
    let directive =
        "steps.rb:3:1: inline suppression must use `# cuke-dedup:ignore RULE -- REASON`";
    let directive_row = "# cuke-dedup:ignore duplicate-matcher\nGiven('second step') { work() }";
    for (row, incomplete, default, escalated) in [
        (
            "value = (",
            true,
            &[warned.as_str(), usage][..],
            Some(&[usage, syntax][..]),
        ),
        ("Given(build_pattern) { work() }", true, &[dynamic], None),
        ("require dependency_name", true, &[load, usage], None),
        (directive_row, false, &[directive], None),
        ("helper(pattern)", false, &[], None),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let steps =
            format!("# diagnostics start on line 3\nGiven('kept step') {{ work() }}\n{row}\n");
        ruby_write(root, "steps.rb", &steps);
        ruby_write(
            root,
            "kept.feature",
            "Feature: Kept\n  Scenario: Kept\n    Given kept step\n",
        );
        for strict in [false, true] {
            let mut command = ruby_cli(root, "*.rb");
            command.args(["--reporters", "json", "--output", "reports", "--no-metrics"]);
            if strict {
                command.arg("--fail-on-unparseable");
            }
            let output = command.output().unwrap();
            let expected = escalated.filter(|_| strict).unwrap_or(default);
            let errors = expected.iter().any(|line| !line.starts_with("warning: "));
            let report = ruby_report(&root.join("reports/cuke-dedup.json"));
            let lines = ruby_diagnostic_lines(&output.stderr)
                .into_iter()
                .map(|line| unlocated(&line));
            let lines = lines.collect::<Vec<_>>().join("\n");
            let observed = (lines, output.status.code(), &report["corpus"]["incomplete"]);
            let wanted = (
                expected.join("\n"),
                Some(if errors { 2 } else { 0 }),
                &Value::from(incomplete),
            );
            assert_eq!(observed, wanted, "{row} strict={strict}");
        }
    }
}

/// Extracts `source` as `name` under `root` in `session`, routing by suffix or by the language the
/// suffix classifies.
fn ruby_session_extract(
    session: &mut cuke_dedup::source_adapter::SourceExtractionSession,
    root: &Path,
    (name, source): (&str, &str),
    by_language: bool,
) -> cuke_dedup::source_adapter::Extraction {
    use cuke_dedup::source_adapter::{adapter_for_language, adapter_for_path, language_for_path};
    let path = root.join(name);
    let adapter = if by_language {
        adapter_for_language(language_for_path(&path).unwrap()).unwrap()
    } else {
        adapter_for_path(&path).unwrap()
    };
    let language = adapter.language();
    let file = cuke_dedup::source_adapter::SourceFile { path, language };
    adapter
        .extract_with_session(source, &file, session)
        .unwrap()
}

/// The public Ruby adapter refuses a source labelled for another frontend and names every piece
/// of routing context needed to diagnose the caller error.
#[test]
fn ruby_adapter_rejects_mislabeled_sources_with_context() {
    use cuke_dedup::source_adapter::{adapter_for_language, SourceFile};
    let file = SourceFile {
        path: "features/steps/example.js".into(),
        language: JAVASCRIPT,
    };
    let error = adapter_for_language(RUBY)
        .unwrap()
        .extract("Given('a step') { work() }", &file)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("cucumber-ruby adapter cannot parse")
            && error.contains("`javascript`")
            && error.contains("features/steps/example.js"),
        "{error}"
    );
}

/// Library routing and sessions with Ruby: `.rb` and `SourceLanguage::new("ruby")` select the registry's
/// one Ruby adapter; language- and suffix-routed extraction share one session state in either
/// order, so a later DSL redefinition through the other route withdraws earlier registrations at
/// finalization while a separate session cannot; and Ruby extracted first, between or last beside
/// ECMAScript sources extracts as in fresh sessions, keeps the shared resolver cache, and keeps one
/// duplicate-matcher finding per comparison domain, which analysis refuses to mix, for a matcher
/// text both register.
#[test]
fn ruby_library_routes_and_sessions_share_state_beside_ecmascript() {
    use cuke_dedup::source_adapter::*;
    let registry = AdapterRegistry::builtin().registrations().iter();
    let registered = registry
        .filter(|entry| entry.suffix == ".rb")
        .map(|entry| entry.adapter);
    let registered: Vec<_> = registered
        .map(|adapter| adapter as *const dyn SourceAdapter)
        .collect();
    let ruby_path = Path::new("steps.rb");
    let ruby = SourceLanguage::new("ruby");
    assert_eq!(ruby, RUBY);
    for adapter in [
        adapter_for_path(ruby_path).unwrap(),
        adapter_for_language(ruby).unwrap(),
    ] {
        assert!(std::ptr::addr_eq(
            adapter as *const dyn SourceAdapter,
            registered[0]
        ));
        assert_eq!(
            (adapter.name(), adapter.language(), registered.len()),
            ("cucumber-ruby", ruby, 1)
        );
    }
    assert_eq!(language_for_path(ruby_path), Some(ruby));
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let ruby = "Given('shared step') { work() }\nThen('shared step') { work() }\n";
    let registrations = ("a.rb", ruby);
    let mutation = ("b.rb", "def Given(text); :replaced; end\n");
    let file = |name: &str| SourceFile {
        path: root.join(name),
        language: RUBY,
    };
    let files = [file("a.rb"), file("b.rb")];
    for (language_first, shared) in [(true, true), (false, true), (true, false)] {
        let mut session = SourceExtractionSession::new(root);
        let mut other = SourceExtractionSession::new(root);
        let mut definitions =
            ruby_session_extract(&mut session, root, registrations, language_first).definitions;
        let late = if shared { &mut session } else { &mut other };
        ruby_session_extract(late, root, mutation, !language_first);
        assert_eq!(definitions.len(), 2);
        let finalization = session.finalize(&files, &mut definitions).unwrap();
        let withdrawn = !finalization.uncertainties.is_empty();
        assert_eq!(
            (withdrawn, definitions.len()),
            (shared, if shared { 0 } else { 2 })
        );
    }
    let imported = "import { Given } from './support'; Given('shared step', () => work());";
    let source = |name: &str| [imported, ruby][usize::from(name.ends_with(".rb"))];
    let template = "export { NAME } from '@cucumber/cucumber';";
    for order in [
        ["steps.ts", "steps.rb", "steps.js"],
        ["steps.rb", "steps.js", "steps.ts"],
        ["steps.js", "steps.ts", "steps.rb"],
    ] {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        ruby_write(root, "package.json", "{}");
        let support = |name: &str| ruby_write(root, "support.ts", &template.replace("NAME", name));
        support("Given");
        let mut session = SourceExtractionSession::new(root);
        let mut definitions = Vec::new();
        for name in order {
            let extracted = ruby_session_extract(&mut session, root, (name, source(name)), false);
            assert!(
                extracted.diagnostics.is_empty() && !extracted.definitions.is_empty(),
                "{name}"
            );
            definitions.extend(extracted.definitions);
            if !name.ends_with(".rb") {
                // A second resolver would observe this edit; the shared session keeps its exports.
                support("When");
            }
        }
        support("Given");
        let fresh = order.into_iter().flat_map(|name| {
            let mut fresh = SourceExtractionSession::default();
            ruby_session_extract(&mut fresh, root, (name, source(name)), false).definitions
        });
        assert_eq!(definitions, fresh.collect::<Vec<_>>(), "{order:?}");
        let config = cuke_dedup::config::Config::load(root, Default::default()).unwrap();
        let analyze = |domain: Vec<cuke_dedup::model::StepDefinition>| {
            cuke_dedup::analysis::analyze_with_diagnostics(domain, vec![], &config)
        };
        // The analysis entry point refuses mixed comparison domains, so it partitions by domain.
        let mixed = analyze(definitions.clone())
            .err()
            .map(|error| error.to_string());
        let refusal = "definitions from comparison domains `ecmascript` and `ruby` require separate analysis runs with explicit definition and feature roots";
        assert_eq!(mixed.as_deref(), Some(refusal), "{order:?}");
        // The Ruby framework label and the attached Ruby policy always agree on extracted
        // definitions, so partitioning on the label yields the policy's domains in every order and
        // never depends on which definition comes first.
        let ruby_framework = serde_json::from_value::<cuke_dedup::model::Framework>(
            serde_json::json!("cucumber-ruby"),
        )
        .expect("declared framework id");
        let domains: [Vec<_>; 2] = [true, false].map(|in_ruby| {
            let domain = definitions
                .iter()
                .filter(|definition| (definition.framework == ruby_framework) == in_ruby);
            domain.cloned().collect()
        });
        assert!(domains.iter().all(|domain| !domain.is_empty()), "{order:?}");
        let findings = domains.into_iter().flat_map(|domain| {
            let outcome = analyze(domain).unwrap_or_else(|error| panic!("{order:?}: {error}"));
            outcome.result.findings
        });
        let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
        let mut pairs: Vec<[String; 2]> = findings
            .filter(|finding| finding.rule == cuke_dedup::model::Rule::DuplicateMatcher)
            .map(|finding| {
                assert_eq!(finding.related.len(), 1, "{order:?}");
                let mut pair = [name(&finding.primary.path), name(&finding.related[0].path)];
                pair.sort();
                pair
            })
            .collect();
        pairs.sort();
        assert_eq!(
            pairs,
            [["steps.js", "steps.ts"], ["steps.rb", "steps.rb"]],
            "{order:?}"
        );
    }
}

/// Definition, file and registry uncertainty scopes applied to Ruby definitions withdraw or
/// downgrade only their own scope and keep independent final findings; a JavaScript registry
/// scope is the control that leaves every Ruby definition and finding in place.
#[test]
fn ruby_finalization_scopes_preserve_independent_final_findings() {
    use cuke_dedup::model::Rule;
    use cuke_dedup::source_adapter::*;
    use UncertaintyCause::{Handler, Registration, Source};
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let mut session = SourceExtractionSession::new(root);
    let control =
        "Given('unrelated control') { check() }\nGiven('unrelated control') { check() }\n";
    let panels = "Given('opens red panel') { work() }\nGiven('opens red panel') { work() }\nGiven('opens blue panel') { work() }\n";
    let mut definitions =
        ruby_session_extract(&mut session, root, ("control.rb", control), false).definitions;
    definitions
        .extend(ruby_session_extract(&mut session, root, ("steps.rb", panels), false).definitions);
    assert_eq!(definitions[4].matcher, "opens blue panel");
    let config = cuke_dedup::config::Config::load(root, Default::default()).unwrap();
    let blue = UncertaintyScope::Definition(definitions[4].location.clone());
    let panel_file = UncertaintyScope::File(root.join("steps.rb"));
    let ruby = UncertaintyScope::Registry(RUBY);
    let javascript = UncertaintyScope::Registry(JAVASCRIPT);
    // Expected: [definitions retained, duplicate-matcher findings, duplicate-handler findings].
    for (cause, scope, expected) in [
        (Registration, blue.clone(), [4, 2, 0]),
        (Handler, blue, [5, 2, 0]),
        (Registration, panel_file.clone(), [2, 1, 0]),
        (Handler, panel_file, [5, 2, 0]),
        (Source, ruby.clone(), [5, 2, 2]),
        (Registration, ruby, [0, 0, 0]),
        (Registration, javascript, [5, 2, 2]),
    ] {
        let uncertainty = SourceUncertainty::new(scope, cause, "scoped");
        let mut finalization = SourceFinalization::default();
        finalization.uncertainties.push(uncertainty);
        let mut kept = definitions.clone();
        finalization.apply(&mut kept);
        let total = kept.len();
        let outcome = cuke_dedup::analysis::analyze_with_diagnostics(kept, vec![], &config);
        let findings = outcome.unwrap().result.findings;
        let count = |rule: Rule| {
            findings
                .iter()
                .filter(|finding| finding.rule == rule)
                .count()
        };
        let observed = [
            total,
            count(Rule::DuplicateMatcher),
            count(Rule::DuplicateHandler),
        ];
        assert_eq!(observed, expected, "{finalization:?}");
    }
}

/// Oversized inputs beside Ruby sources fail closed whatever the reporter, while an oversized
/// Ruby Cucumber Expression only warns and the report is still written.
#[test]
fn ruby_resource_limits_fail_closed_independently_of_reporters() {
    let over_config_limit = 1024 * 1024 + 1;
    let over_source_limit = 8 * 1024 * 1024 + 1;
    let fails_over_limit =
        |kind: &str| predicate::str::contains(kind).and(predicate::str::contains("input limit"));
    for (relative, bytes, arguments, kind) in [
        (
            "package.json",
            over_config_limit,
            &[][..],
            "package configuration",
        ),
        (
            ".cuke-dedup.json",
            over_config_limit,
            &[],
            "CukeDedup configuration",
        ),
        (
            "playwright.config.ts",
            over_config_limit,
            &[],
            "framework configuration",
        ),
        (
            "baseline.json",
            over_source_limit,
            &["--baseline", "baseline.json"],
            "baseline",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        ruby_write(directory.path(), "steps.rb", RUBY_DUPLICATE_PAIR);
        ruby_write_sized(directory.path(), relative, bytes);
        ruby_cli(directory.path(), "*.rb")
            .args(arguments)
            .assert()
            .code(2)
            .stderr(fails_over_limit(kind));
    }

    let directory = tempfile::tempdir().unwrap();
    ruby_write_sized(directory.path(), "steps.rb", over_source_limit);
    for reporter in ["terminal", "json", "jsonl", "html", "sarif"] {
        let output = tempfile::tempdir().unwrap();
        ruby_cli(directory.path(), "*.rb")
            .args(["--reporters", reporter])
            .arg("--output")
            .arg(output.path())
            .assert()
            .code(2)
            .stderr(fails_over_limit("definition source"));
    }

    let directory = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    ruby_write(
        directory.path(),
        "steps.rb",
        &format!("Given('{}') {{ work() }}\n", "a".repeat(1024 * 1024 + 1)),
    );
    ruby_cli(directory.path(), "*.rb")
        .args(["--reporters", "json"])
        .arg("--output")
        .arg(output.path())
        .assert()
        .code(0)
        .stderr(
            predicate::str::contains("warning: step matcher at")
                .and(predicate::str::contains("regex resource limit")),
        );
    assert_eq!(
        ruby_report(&output.path().join("cuke-dedup.json"))["summary"]["definitionsAnalyzed"],
        1
    );
}

/// Runs `ruby_cli` with JSONL output; returns the exit code, the last record (`Null` when the run
/// wrote none) and stderr, so a run that fails before reporting still shows why.
fn ruby_summary_run(root: &Path, pattern: &str, extra: &[&str]) -> (i32, Value, String) {
    let output = ruby_cli(root, pattern)
        .args(["--reporters", "jsonl", "--no-metrics"])
        .args(extra)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let last = records(output.stdout).pop().unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), last, stderr)
}

/// Counts every `cuke-dedup:` diagnostic line in `stderr`, warnings and strict-mode errors alike.
fn ruby_diagnostic_count(stderr: &str) -> usize {
    stderr
        .lines()
        .filter(|line| line.starts_with("cuke-dedup:"))
        .count()
}

/// An oversized dependency-only provider is an explicit incomplete load, not an operational failure. Independently selected registrations and a later admissible provider still contribute final findings; strict mode remains the control that rejects the incomplete corpus.
#[test]
fn oversized_dependency_only_ruby_sources_preserve_independent_outcomes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(root, ".cuke-dedup.json", r#"{"threshold":100}"#);
    ruby_write_sized(root, "oversized.rb", 8 * 1024 * 1024 + 1);
    ruby_write(
        root,
        "provider.rb",
        "Given('provider control') { provider_work() }\n",
    );
    ruby_write(
        root,
        "entry.rb",
        "require_relative 'oversized'\nrequire_relative 'provider'\nGiven('first retained step') { retained_work() }\nGiven('second retained step') { retained_work() }\n",
    );

    let (code, summary, stderr) = ruby_summary_run(root, "entry.rb", &[]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stderr.contains("entry.rb:1:1: Ruby source dependency was not followed:"),
        "{stderr}"
    );
    assert!(stderr.contains("oversized.rb"), "{stderr}");
    assert!(stderr.contains("8388608-byte input limit"), "{stderr}");
    assert!(!stderr.contains("failed to analyze"), "{stderr}");
    ruby_assert_pointers(
        &summary,
        &[
            ("/corpus/definitionFiles", 2.into()),
            ("/corpus/incomplete", true.into()),
            ("/summary/definitionsAnalyzed", 3.into()),
        ],
    );
    assert_eq!(summary["summary"]["byRule"]["duplicate-handler"], 1);

    let (strict, _, strict_stderr) = ruby_summary_run(root, "entry.rb", &["--fail-on-incomplete"]);
    assert_eq!(strict, 2, "{strict_stderr}");
}

/// The Ruby load budget of 1,024 dependency-only files is one budget across every selected
/// definition file: each file's 520 loads fit alone, and together the loads past 1,024 are not
/// followed and mark the run incomplete.
#[test]
fn ruby_load_budget_is_shared_across_selected_definition_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for group in ["a", "b"] {
        let mut entry = String::new();
        for index in 0..520 {
            ruby_write(
                root,
                &format!("support/{group}-{index}.rb"),
                &format!("LOADED_{}_{index} = 1\n", group.to_uppercase()),
            );
            entry.push_str(&format!("require_relative 'support/{group}-{index}'\n"));
        }
        entry.push_str(&format!("Given('step {group}') {{ work('{group}') }}\n"));
        ruby_write(root, &format!("steps-{group}.rb"), &entry);
    }
    ruby_write(
        root,
        "budget.feature",
        "Feature: Budget\n  Scenario: Both\n    Given step a\n    Given step b\n",
    );
    let refused =
        "Ruby source dependency was not followed: the source graph exceeds the 1,024-file limit";
    for alone in ["steps-a.rb", "steps-b.rb"] {
        let (code, summary, stderr) = ruby_summary_run(root, alone, &["--fail-on-incomplete"]);
        assert_eq!(code, 0, "{alone}: {stderr}");
        assert_eq!(ruby_diagnostic_count(&stderr), 0, "{alone}: {stderr}");
        assert_eq!(summary["corpus"]["incomplete"], false, "{alone}");
    }
    let both = "steps-a.rb,steps-b.rb";
    let (code, summary, stderr) = ruby_summary_run(root, both, &[]);
    assert_eq!(code, 0, "{stderr}");
    // 1,024 - 520 = 504 loads of `steps-b.rb` fit; lines 505..=520 are refused, one warning each,
    // plus the indirect-usage warning the incomplete graph causes.
    assert_eq!(stderr.matches(refused).count(), 16, "{stderr}");
    for line in [505, 520] {
        assert!(
            stderr.contains(&format!("steps-b.rb:{line}:1: {refused}")),
            "{stderr}"
        );
    }
    assert_eq!(ruby_diagnostic_count(&stderr), 17, "{stderr}");
    ruby_assert_pointers(
        &summary,
        &[
            ("/corpus/definitionFiles", 1026.into()),
            ("/corpus/incomplete", true.into()),
            ("/summary/definitionsAnalyzed", 2.into()),
        ],
    );
    let (strict, _, _) = ruby_summary_run(root, both, &["--fail-on-incomplete"]);
    assert_eq!(strict, 2);
}

/// Eight near-limit Ruby providers stay within the 64 MiB graph budget; one more provider crosses
/// the aggregate byte boundary without hiding independent local matcher findings.
#[test]
fn ruby_load_bytes_budget_preserves_findings_and_marks_the_cut_incomplete() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let large = format!("#{}\n", " ".repeat(8 * 1024 * 1024 - 4098));
    for index in 0..8 {
        ruby_write(root, &format!("support/large-{index}.rb"), &large);
    }
    ruby_write(
        root,
        "support/extra.rb",
        &format!("#{}\n", " ".repeat(64 * 1024)),
    );
    for (entry, include_extra) in [("within.rb", false), ("over.rb", true)] {
        let mut source = String::new();
        for index in 0..8 {
            source.push_str(&format!("require_relative 'support/large-{index}'\n"));
        }
        if include_extra {
            source.push_str("require_relative 'support/extra'\n");
        }
        source.push_str("Given('local') { first() }\nThen('local') { second() }\n");
        ruby_write(root, entry, &source);
    }
    ruby_write(
        root,
        "budget.feature",
        "Feature: Budget\n  Scenario: Local\n    Given local\n",
    );
    for (entry, code, incomplete, refused) in
        [("within.rb", 1, false, false), ("over.rb", 2, true, true)]
    {
        let (actual, summary, stderr) = ruby_summary_run(root, entry, &["--fail-on-incomplete"]);
        assert_eq!(actual, code, "{entry}: {stderr}");
        assert_eq!(
            summary["corpus"]["incomplete"], incomplete,
            "{entry}: {stderr}"
        );
        assert_eq!(summary["summary"]["byRule"]["duplicate-matcher"], 1);
        assert_eq!(
            stderr.contains("source graph exceeds the 64 MiB limit"),
            refused,
            "{entry}: {stderr}"
        );
    }
}

/// The matcher-overlap candidate limit over Ruby Cucumber Expressions is visible in the report and
/// fails closed under `--fail-on-incomplete`; candidate-limit flags accept only positive integers.
#[test]
fn ruby_matcher_overlap_limit_is_visible_and_candidate_flags_must_be_positive() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "steps.rb",
        "Given('value {first}') { }\nGiven('value {second}') { }\nGiven('value {third}') { }\n",
    );
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"threshold":100,"reporters":["json"],"output":"reports","noMetrics":true,
            "maxCandidateComparisons":1,
            "parameterTypes":{"first":"red|green","second":"red|green","third":"red|green"}}"#,
    );
    let incomplete =
        "static matcher-overlap analysis is incomplete: evaluated 1 definition comparisons";
    // `7` lifts the configured limit of 1 above the 3 pairwise comparisons: the control.
    for (extra, strict_code, evaluated, skipped) in [
        (None, 2, 1, 1),
        (Some("--max-candidate-comparisons=7"), 0, 3, 0),
    ] {
        for strict in [false, true] {
            let mut command = ruby_cli(root, "*.rb");
            command.args(extra);
            if strict {
                command.arg("--fail-on-incomplete");
            }
            let output = command.output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            let code = if strict { strict_code } else { 0 };
            assert_eq!(output.status.code(), Some(code), "{extra:?}: {stderr}");
            assert_eq!(stderr.contains(incomplete), skipped > 0, "{stderr}");
        }
        let report = ruby_report(&root.join("reports/cuke-dedup.json"));
        ruby_assert_pointers(
            &report["analysis"],
            &[
                ("/truncated", (skipped > 0).into()),
                (
                    "/candidateSources/matcherOverlap/evaluated",
                    evaluated.into(),
                ),
                ("/candidateSources/matcherOverlap/skipped", skipped.into()),
            ],
        );
    }
    let printed = ruby_cli(root, "*.rb")
        .args([
            "--print-config",
            "--max-candidate-comparisons=7",
            "--max-structural-class-comparisons=7",
        ])
        .output()
        .unwrap();
    assert_eq!(printed.status.code(), Some(0));
    let config: Value = serde_json::from_slice(&printed.stdout).unwrap();
    ruby_assert_pointers(
        &config,
        &[
            ("/maxCandidateComparisons", 7.into()),
            ("/maxStructuralClassComparisons", 7.into()),
        ],
    );
    for flag in [
        "--max-candidate-comparisons",
        "--max-structural-class-comparisons",
    ] {
        for value in ["0", "-1", "many"] {
            ruby_cli(root, "*.rb")
                .arg(format!("{flag}={value}"))
                .assert()
                .code(2)
                .stderr(predicate::str::contains(format!(
                    "invalid value '{value}' for '{flag} <COUNT>': expected an integer greater than zero"
                )));
        }
    }
}

/// An explicitly excluded oversized Ruby file is outside the corpus, so the run stays complete
/// under `--fail-on-incomplete`; without the exclusion it fails on the input limit. A clean Ruby
/// corpus is complete, one dynamic matcher makes it incomplete, and hidden and default-excluded
/// Ruby sources each need their own discovery flag.
#[test]
fn ruby_exclusions_and_discovery_flags_define_the_analysis_corpus() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write_sized(root, "generated/oversized.rb", 8 * 1024 * 1024 + 1);
    ruby_write(root, "steps.rb", "Given('included step') { work() }\n");
    ruby_write(
        root,
        "included.feature",
        "Feature: Included\n  Scenario: One\n    Given included step\n",
    );
    for (config, code) in [(r#"{"exclude":["generated/**"]}"#, 0), ("{}", 2)] {
        ruby_write(root, ".cuke-dedup.json", config);
        let output = ruby_cli(root, "**/*.rb")
            .args(["--threshold", "100", "--fail-on-incomplete"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{config}: {stderr}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("Analyzed 1 definition and"));
        let excluded = code == 0;
        assert_eq!(stderr.contains("input limit"), !excluded, "{stderr}");
        if excluded {
            assert_eq!(ruby_diagnostic_count(&stderr), 0, "{stderr}");
        }
    }

    // Completeness: the clean corpus and the dynamic-matcher corpus differ only in the
    // registration whose matcher cannot be resolved statically.
    let completeness = tempfile::tempdir().unwrap();
    let root = completeness.path();
    ruby_write(
        root,
        "used.feature",
        "Feature: Used\n  Scenario: One\n    Given static step\n",
    );
    for (source, incomplete) in [
        ("Given('static step') { work() }\n", false),
        (
            "Given('static step') { work() }\nname = 'dynamic step'\nGiven(name) { }\n",
            true,
        ),
    ] {
        ruby_write(root, "steps.rb", source);
        let (strict, summary, stderr) = ruby_summary_run(root, "*.rb", &["--fail-on-incomplete"]);
        assert_eq!(strict, if incomplete { 2 } else { 0 }, "{stderr}");
        assert_eq!(summary["corpus"]["incomplete"], incomplete, "{stderr}");
        assert_eq!(
            stderr.contains("steps.rb:3:1: Ruby registration requires a static matcher"),
            incomplete,
            "{stderr}"
        );
        assert_eq!(
            ruby_diagnostic_count(&stderr),
            if incomplete { 2 } else { 0 },
            "{stderr}"
        );
        let (lenient, _, stderr) = ruby_summary_run(root, "*.rb", &[]);
        assert_eq!(lenient, 0, "{stderr}");
    }

    let discovery = tempfile::tempdir().unwrap();
    let root = discovery.path();
    ruby_write(
        root,
        ".steps/hidden.rb",
        "Given('hidden step') { hidden() }\n",
    );
    ruby_write(
        root,
        "node_modules/workspace/nested.rb",
        "Given('nested step') { nested() }\n",
    );
    // A feature that uses neither definition makes each analyzed one an `unused-definition`
    // finding, which names the file the discovery flag admitted.
    ruby_write(
        root,
        "other.feature",
        "Feature: Other\n  Scenario: One\n    Given other step\n",
    );
    let hidden = ".steps/hidden.rb";
    let nested = "node_modules/workspace/nested.rb";
    for (flags, admitted) in [
        (&[][..], &[][..]),
        (&["--include-hidden"], &[hidden][..]),
        (&["--no-default-excludes"], &[nested]),
        (
            &["--include-hidden", "--no-default-excludes"],
            &[hidden, nested],
        ),
    ] {
        let (code, rows, _) = ruby_jsonl(
            ruby_cli(root, ".steps/**/*.rb,node_modules/workspace/**/*.rb"),
            flags,
        );
        assert_eq!(code, 0, "{flags:?}");
        let mut paths: Vec<&str> = rows
            .iter()
            .filter(|row| row["rule"] == "unused-definition")
            .filter_map(|row| row["primary"]["path"].as_str())
            .collect();
        paths.sort_unstable();
        assert_eq!(paths, admitted, "{flags:?}");
        let summary = rows.last().unwrap();
        assert_eq!(
            summary["summary"]["definitionsAnalyzed"],
            admitted.len(),
            "{flags:?}"
        );
    }
}

/// A valid Ruby regexp that fits the crate default but exceeds the project limit is diagnosed
/// during extraction, keeps its definition in reports, and fails under `--fail-on-incomplete`.
#[test]
fn ruby_regex_resource_limit_is_reported_and_keeps_the_definition() {
    assert!(regex::Regex::new("a{100000}").is_ok());
    // Ruby rejects the original `a{1000000}` (Onigmo caps a repeat at 100,000), so this uses the
    // largest repeat Ruby accepts, which still exceeds the compiled-program limit.
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    // The regexp sits on line 3 so a `1:1` location fallback cannot satisfy `limit`.
    let oversized = "# Oversized repeat.\n\nGiven(/a{100000}/) { work() }\n";
    ruby_write(root, "steps.rb", oversized);
    let limit = "steps.rb:3:1: Ruby regular expression exceeds the regex resource limit";
    for strict in [false, true] {
        let mut extra = vec!["--threshold", "100"];
        if strict {
            extra.push("--fail-on-incomplete");
        }
        let (code, summary, stderr) = ruby_summary_run(root, "*.rb", &extra);
        assert_eq!(code, if strict { 2 } else { 0 }, "{stderr}");
        assert_eq!(
            stderr.matches("regex resource limit").count(),
            1,
            "{stderr}"
        );
        assert!(stderr.contains(limit), "{stderr}");
        assert!(!stderr.contains("step matcher at "), "{stderr}");
        assert!(
            !stderr.contains("outside the supported static matching subset"),
            "{stderr}"
        );
        assert_eq!(summary["summary"]["definitionsAnalyzed"], 1);
    }
    // Control: a small repeat compiles, so the run carries no resource diagnostic.
    ruby_write(root, "steps.rb", "Given(/a{100}/) { work() }\n");
    let (code, _, stderr) = ruby_summary_run(root, "*.rb", &["--fail-on-incomplete"]);
    assert!(!stderr.contains("regex resource limit"), "{stderr}");
    assert_eq!(code, 0, "{stderr}");

    ruby_write(root, "steps.rb", oversized);
    ruby_write(
        root,
        "broken.feature",
        "Scenario: No feature\n  Given a step\n",
    );
    let output = tempfile::tempdir().unwrap();
    ruby_cli(root, "*.rb")
        .args(["--reporters", "json", "--output"])
        .arg(output.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains(limit))
        .stderr(predicate::str::contains("failed to parse Gherkin feature"));
    let report = ruby_report(&output.path().join("cuke-dedup.json"));
    assert_eq!(report["summary"]["definitionsAnalyzed"], 1);
}

/// Machine reports over Ruby findings: the implicit check writes every reporter with corpus and
/// metric fields, `--no-metrics` and `noMetrics` drop metrics, JSON uses the default directory,
/// JSONL streams only records, and `--reporters` before the target announces file output.
#[test]
fn ruby_machine_reports_follow_metrics_and_stream_contracts() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        "features/steps/checkout.rb",
        "Then('the receipt is visible') { receipt.verify_visible }\nThen('the receipt is visible') { other_receipt.verify_visible }\n",
    );
    ruby_write(
        root,
        "features/checkout.feature",
        "Feature: Checkout\n  Scenario: Receipt\n    Then the receipt is visible\n",
    );
    ruby_cli(root, "**/*.rb")
        .args(["--reporters", "terminal,json,html,sarif"])
        .args(["--output", "artifacts"])
        .assert()
        .code(1)
        .stdout(
            predicate::str::contains("duplicate-matcher").and(predicate::str::contains(
                "Analyzed 2 definitions and 1 feature step",
            )),
        );
    let report = ruby_report(&root.join("artifacts/cuke-dedup.json"));
    ruby_assert_pointers(
        &report,
        &[
            ("/schemaVersion", "4".into()),
            ("/summary/errors", 2.into()), // duplicate matcher + ambiguity
            ("/metrics/definitionFiles", 1.into()),
            ("/corpus/definitionFiles", 1.into()),
            ("/corpus/definitionFilesWithDefinitions", 1.into()),
            ("/corpus/definitionsExtracted", 2.into()),
            ("/metrics/featureFiles", 1.into()),
            ("/corpus/featureFiles", 1.into()),
            ("/corpus/featureFilesParsed", 1.into()),
            ("/metrics/filesDiscovered", 2.into()),
        ],
    );
    for phase in ["discoveryMs", "parsingMs", "analysisMs"] {
        let elapsed = report["metrics"].get(phase).and_then(Value::as_f64);
        assert!(
            elapsed.is_some_and(|value| value >= 0.0),
            "missing non-negative {phase}"
        );
    }
    let html = fs::read_to_string(root.join("artifacts/cuke-dedup.html")).unwrap();
    assert!(html.contains("\"definitionFilesWithDefinitions\":1"));
    let sarif = ruby_report(&root.join("artifacts/cuke-dedup.sarif"));
    ruby_assert_pointers(
        &sarif["runs"][0]["invocations"][0],
        &[
            (
                "/properties/corpus/definitionFilesWithDefinitions",
                1.into(),
            ),
            ("/executionSuccessful", true.into()),
        ],
    );
    let invocation = &sarif["runs"][0]["invocations"][0];
    assert_eq!(invocation["properties"]["corpus"], report["corpus"]);
    assert_eq!(report["analysis"]["truncated"], false);
    assert_eq!(invocation["properties"]["analysis"], report["analysis"]);
    let results = sarif["runs"][0]["results"].as_array().unwrap();
    let mut json_rules: Vec<_> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["severity"] != "off" && finding["suppression"].is_null())
        .map(|finding| finding["rule"].as_str().unwrap())
        .collect();
    json_rules.sort_unstable();
    assert_eq!(json_rules, ["ambiguous-step", "duplicate-matcher"]);
    let mut sarif_rules: Vec<_> = results
        .iter()
        .map(|result| result["ruleId"].as_str().unwrap())
        .collect();
    sarif_rules.sort_unstable();
    assert_eq!(sarif_rules, json_rules);

    // JSONL streams finding records then one summary, with nothing else on stdout.
    let streaming = ruby_cli(root, "**/*.rb")
        .args(["--reporters", "jsonl"])
        .assert()
        .code(1);
    let stdout = String::from_utf8(streaming.get_output().stdout.clone()).unwrap();
    let streamed = records(stdout.clone().into_bytes());
    let (summary, findings) = streamed.split_last().unwrap();
    assert!(!findings.is_empty());
    assert!(findings.iter().all(|record| record["type"] == "finding"));
    ruby_assert_pointers(
        summary,
        &[
            ("/type", "summary".into()),
            ("/metrics/filesDiscovered", 2.into()),
            ("/corpus/definitionFilesWithDefinitions", 1.into()),
            ("/corpus/definitionsExtracted", 2.into()),
            ("/corpus/featureFilesParsed", 1.into()),
        ],
    );
    assert!(!stdout.contains("Reports written to:"));

    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"suppressions":[{"rule":"ambiguous-step","matcher":"the receipt is visible","reason":"intentional test control"}]}"#,
    );
    ruby_cli(root, "**/*.rb")
        .args(["--reporters", "json,sarif", "--output", "artifacts"])
        .assert()
        .code(1);
    let suppressed = ruby_report(&root.join("artifacts/cuke-dedup.json"));
    assert!(suppressed["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|finding| {
            finding["rule"] == "ambiguous-step"
                && finding["suppression"]["reason"] == "intentional test control"
        }));
    let suppressed_sarif = ruby_report(&root.join("artifacts/cuke-dedup.sarif"));
    let active = suppressed_sarif["runs"][0]["results"].as_array().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["ruleId"], "duplicate-matcher");

    let single = tempfile::tempdir().unwrap();
    let root = single.path();
    ruby_write(root, "steps.rb", "Given('one step') { work() }\n");
    ruby_cli(root, "*.rb")
        .args(["--reporters", "json", "--no-metrics"])
        .assert()
        .success();
    let report = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.json"));
    assert!(report.get("metrics").is_none());
    ruby_assert_pointers(
        &report["corpus"],
        &[
            ("/definitionFiles", 1.into()),
            ("/definitionFilesWithDefinitions", 1.into()),
            ("/definitionsExtracted", 1.into()),
        ],
    );
    let (code, rows, _) = ruby_jsonl(ruby_cli(root, "*.rb"), &[]);
    assert_eq!(code, 0);
    assert_eq!(rows[0]["type"], "summary");
    assert!(rows[0].get("metrics").is_none());
    assert_eq!(rows[0]["corpus"]["definitionsExtracted"], 1);

    fs::remove_dir_all(root.join("reports")).unwrap();
    let mut announced = Command::cargo_bin("cuke-dedup").unwrap();
    announced
        .current_dir(root)
        .args(["--reporters", "json", ".", "--definitions", "*.rb"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Reports written to:"))
        .stdout(predicate::str::contains("cuke-dedup.json"));
    // The documented default output directory, with metrics present unless disabled.
    let report = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.json"));
    assert!(report.get("metrics").is_some());
    assert_eq!(report["corpus"]["definitionsExtracted"], 1);

    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"definitions":["*.rb"],"reporters":["json"],"noMetrics":true}"#,
    );
    Command::cargo_bin("cuke-dedup")
        .unwrap()
        .current_dir(root)
        .arg(".")
        .assert()
        .success();
    let report = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.json"));
    assert!(report.get("metrics").is_none());
    assert_eq!(report["corpus"]["definitionsExtracted"], 1);
}

/// A JSONL consumer that closes the pipe early ends a Ruby run cleanly.
#[cfg(unix)]
#[test]
fn ruby_closed_jsonl_consumer_is_a_clean_termination() {
    let directory = tempfile::tempdir().unwrap();
    // Distinct duplicate pairs, not one cluster: the stream must exceed the 64 KiB pipe buffer so
    // a write reaches the closed consumer.
    let definitions: String = (0..400)
        .map(|index| {
            format!("Given('step {index}') {{ alpha_{index}() }}\nGiven('step {index}') {{ beta_{index}() }}\n")
        })
        .collect();
    ruby_write(directory.path(), "steps.rb", &definitions);
    let output = ProcessCommand::new("bash")
        .args([
            "-o",
            "pipefail",
            "-c",
            "\"$CUKE_BINARY\" \"$CUKE_ROOT\" --definitions '*.rb' --reporters jsonl --threshold 100 | head -n 1 >/dev/null",
        ])
        .env("CUKE_BINARY", assert_cmd::cargo::cargo_bin!("cuke-dedup"))
        .env("CUKE_ROOT", directory.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Control: the uninterrupted stream is larger than a pipe buffer.
    let stream = Command::cargo_bin("cuke-dedup")
        .unwrap()
        .arg(directory.path())
        .args([
            "--definitions",
            "*.rb",
            "--reporters",
            "jsonl",
            "--threshold",
            "100",
        ])
        .output()
        .unwrap()
        .stdout;
    assert!(stream.len() > 4 * 65_536, "{} bytes", stream.len());
}

/// An unparseable Ruby file is tolerated and reported by default with its valid neighbour's
/// findings retained, fails under `--fail-on-unparseable` or `--fail-on-incomplete`, and a
/// corpus of parseable files reports no syntax incompleteness under either default or flag.
#[test]
fn ruby_unparseable_sources_are_tolerated_reported_and_gated_by_flags() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    ruby_write(
        root,
        ".cuke-dedup.json",
        r#"{"rules":{"duplicate-matcher":"warning"},"threshold":100}"#,
    );
    ruby_write(
        root,
        "valid.rb",
        "Given('an analyzed step') { first() }\nGiven('an analyzed step') { second() }\n",
    );
    // Control: only parseable files, so no syntax warning and the strict flag passes.
    ruby_cli(root, "*.rb")
        .assert()
        .success()
        .stderr(predicate::str::contains("Ruby source contains syntax errors").not());
    ruby_cli(root, "*.rb")
        .arg("--fail-on-unparseable")
        .assert()
        .success();

    ruby_write(root, "broken.rb", "Given('broken') do\n");
    ruby_cli(root, "*.rb")
        .args(["--reporters", "json"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Ruby source contains syntax errors",
        ));
    let report = ruby_report(&root.join("reports/cuke-dedup/cuke-dedup.json"));
    assert_eq!(report["corpus"]["incomplete"], true);
    assert_eq!(report["summary"]["byRule"]["duplicate-matcher"], 1);
    ruby_cli(root, "*.rb")
        .arg("--fail-on-unparseable")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "Ruby source contains syntax errors",
        ));
    ruby_cli(root, "*.rb")
        .arg("--fail-on-incomplete")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("incomplete"));
}

/// A project-relative provider through an authorized symlinked load directory keeps its alias.
#[cfg(unix)]
#[test]
fn provider_aliases_match_through_authorized_load_roots() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    fs::write(external.path().join("provider.rb"), ASSERTION_PROVIDER).unwrap();
    std::os::unix::fs::symlink(external.path(), root.path().join("link")).unwrap();
    fs::write(
        root.path().join("steps.rb"),
        "require 'provider'\nGiven('one') { Assertions.expect(page).to_be(UNKNOWN) }\nThen('two') { Assertions.expect(page).to_be(UNKNOWN) }",
    )
    .unwrap();
    fs::write(
        root.path().join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["link"],"assertionModules":["link/provider"]}"#,
    )
    .unwrap();
    let rows =
        records(run_project(root.path(), "steps.rb", &["--config", ".cuke-dedup.json"]).stdout);
    let summary = rows
        .iter()
        .find(|row| row["type"] == "summary")
        .expect("the run must produce a summary record");
    assert_eq!(
        summary["corpus"]["definitionFiles"], 2,
        "the run must analyze the steps and the resolved provider: {summary}"
    );
    // With the alias trusted, an unknown provider value withholds the duplicate-handler finding;
    // without the alias the calls stay ordinary and their identical shape reports one.
    assert!(
        !rows.iter().any(|row| row["rule"] == "duplicate-handler"),
        "the trusted provider must withhold the unknown-value finding: {rows:?}"
    );
}

/// An explicit load through an explicitly configured external load-root alias resolves.
#[cfg(unix)]
#[test]
fn configured_load_root_aliases_admit_explicit_loads() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    fs::write(
        external.path().join("helper.rb"),
        "module Assertions; def self.expect(actual); actual; end; end\n",
    )
    .unwrap();
    // The configured spelling lives outside the project and outside the canonical directory, so
    // only its retained alias spelling can admit a require written through it.
    let holder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(external.path(), holder.path().join("alias")).unwrap();
    let alias_spelling = holder.path().join("alias");
    fs::write(
        root.path().join("steps.rb"),
        format!(
            "require '{}/alias/helper'\nGiven('one') {{ Assertions.expect(page).to_be('dark') }}",
            holder.path().display()
        ),
    )
    .unwrap();
    fs::write(
        root.path().join(".cuke-dedup.json"),
        serde_json::json!({"rubyLoadPaths": [alias_spelling]}).to_string(),
    )
    .unwrap();
    let rows =
        records(run_project(root.path(), "steps.rb", &["--config", ".cuke-dedup.json"]).stdout);
    let summary = rows
        .iter()
        .find(|row| row["type"] == "summary")
        .expect("a summary record");
    assert_eq!(
        summary["corpus"]["definitionFiles"], 2,
        "the helper behind the configured alias spelling must be admitted: {summary}"
    );
}

/// A provider named through a configured external alias spelling keeps its assertion trust.
#[cfg(unix)]
#[test]
fn provider_aliases_resolve_through_configured_root_aliases() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    fs::write(external.path().join("provider.rb"), ASSERTION_PROVIDER).unwrap();
    let holder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(external.path(), holder.path().join("alias")).unwrap();
    let alias = holder.path().join("alias");
    fs::write(
        root.path().join("steps.rb"),
        "require 'provider'\nGiven('one') { Assertions.expect(page).to_be(UNKNOWN) }\nThen('two') { Assertions.expect(page).to_be(UNKNOWN) }",
    )
    .unwrap();
    fs::write(
        root.path().join(".cuke-dedup.json"),
        serde_json::json!({
            "rubyLoadPaths": [alias],
            "assertionModules": [format!("{}/provider", alias.display())]
        })
        .to_string(),
    )
    .unwrap();
    let rows =
        records(run_project(root.path(), "steps.rb", &["--config", ".cuke-dedup.json"]).stdout);
    let summary = rows
        .iter()
        .find(|row| row["type"] == "summary")
        .expect("the run must produce a summary record");
    assert_eq!(
        summary["corpus"]["definitionFiles"], 2,
        "the run must analyze the steps and the resolved provider: {summary}"
    );
    // With the alias trusted, an unknown provider value withholds the duplicate-handler finding;
    // without it the calls stay ordinary and their identical shape reports one.
    assert!(
        !rows.iter().any(|row| row["rule"] == "duplicate-handler"),
        "the provider named through the configured alias must be trusted: {rows:?}"
    );
}

/// A provider named through the operator-selected project alias keeps its assertion trust.
#[cfg(unix)]
#[test]
fn provider_aliases_resolve_through_the_project_alias() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("provider.rb"), ASSERTION_PROVIDER).unwrap();
    // The operator selects the project through a directory symlink and spells the configured
    // provider through that same alias.
    let holder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(root.path(), holder.path().join("project")).unwrap();
    let alias = holder.path().join("project");
    fs::write(
        root.path().join("steps.rb"),
        "require_relative 'provider'\nGiven('one') { Assertions.expect(page).to_be(UNKNOWN) }\nThen('two') { Assertions.expect(page).to_be(UNKNOWN) }",
    )
    .unwrap();
    fs::write(
        root.path().join(".cuke-dedup.json"),
        serde_json::json!({"assertionModules": [format!("{}/provider", alias.display())]})
            .to_string(),
    )
    .unwrap();
    let rows = records(run_project(&alias, "steps.rb", &[]).stdout);
    let summary = rows
        .iter()
        .find(|row| row["type"] == "summary")
        .expect("the run must produce a summary record");
    assert_eq!(
        summary["corpus"]["definitionFiles"], 2,
        "the run must analyze the steps and the resolved provider: {summary}"
    );
    assert!(
        !rows.iter().any(|row| row["rule"] == "duplicate-handler"),
        "the provider named through the project alias must be trusted: {rows:?}"
    );
}

/// Distinguishes a refused matcher from a complete scan while keeping independent findings.
#[test]
fn ruby_report_completeness_after_matcher_refusal() {
    for (length, strict, refused, exit) in [
        (1_048_577, false, true, 1),
        (16, true, false, 1),
        (1_048_577, true, true, 2),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = format!(
            "Given('ready') {{ first() }}\nThen('ready') {{ second() }}\nGiven('{}') {{ other() }}\n",
            "x".repeat(length)
        );
        ruby_write(root, "steps.rb", &source);
        ruby_write(
            root,
            "suite.feature",
            "Feature: Test\n Scenario: Run\n  Given ready\n",
        );
        let mut command = ruby_cli(root, "*.rb");
        if strict {
            command.arg("--fail-on-incomplete");
        }
        let output = command
            .args(["--reporters", "json,jsonl,html,sarif", "--no-metrics"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(exit), "{stderr}");
        assert_eq!(
            stderr.contains("steps.rb:3:1 exceeds the 1048576-byte regex resource limit"),
            refused,
            "{stderr}"
        );
        let rows = records(output.stdout);
        assert_eq!(
            ruby_rule_locations(&rows, "duplicate-matcher"),
            ruby_locations("1 2")
        );
        let reports = root.join("reports/cuke-dedup");
        let json = ruby_report(&reports.join("cuke-dedup.json"));
        let sarif = ruby_report(&reports.join("cuke-dedup.sarif"));
        let invocation = &sarif["runs"][0]["invocations"][0];
        assert_eq!(invocation["executionSuccessful"], !refused);
        for report in [&json, rows.last().unwrap(), &invocation["properties"]] {
            assert_eq!(report["corpus"]["incomplete"], false);
            assert_eq!(report["analysis"]["truncated"], false);
            assert_eq!(report["analysis"]["incomplete"], refused);
        }
        let html = fs::read_to_string(reports.join("cuke-dedup.html")).unwrap();
        assert_eq!(html.contains("Analysis is incomplete:"), refused);
    }
}

/// Compares reported handler members without treating unknown indirect usage as authority.
fn handler_members(rows: &[Value]) -> std::collections::BTreeSet<(String, Vec<String>)> {
    rows.iter()
        .filter_map(|row| {
            let rule = row["rule"].as_str()?;
            rule.contains("handler")
                .then(|| (rule.to_owned(), ruby_rule_locations(rows, rule)))
        })
        .collect()
}

/// Dynamic root helpers retain equivalent handlers without granting extra comparison trust.
#[test]
fn ruby_deferred_dispatch_preserves_handler_comparison_boundaries() {
    for (left, right, duplicate) in [
        ("work(1)", "work(1)", true),
        ("first()", "second()", false),
        (
            "expect(value).to eq('red')",
            "expect(value).to eq('blue')",
            false,
        ),
    ] {
        let outcomes = [false, true].map(|dynamic| {
            let body = if dynamic { "logger.send(level)" } else { "nil" };
            let source = format!("def dormant(level); {body}; end\nGiven('first') {{ {left} }}\nThen('second') {{ {right} }}\n");
            let (exit, rows, stderr) = ruby_records_run(
                &[("steps.rb", &source), ("usage.feature", "Feature: Usage\n Scenario: One\n  Given first\n")],
                None,
                &["--fail-on-incomplete"],
            );
            assert_discovery(&rows, 2, dynamic, &source);
            assert_eq!(exit == 2, dynamic, "{source}: {stderr}");
            let identical = rows.iter().any(|row| row["rule"] == "duplicate-handler" && row["active"] == true);
            (handler_members(&rows), identical)
        });
        assert!(
            outcomes[1].0.is_subset(&outcomes[0].0),
            "{left}: {right}: {outcomes:?}"
        );
        assert_eq!(outcomes[1].1, duplicate, "{left}: {right}: {outcomes:?}");
    }
}

/// Checks exact registrations and matcher locations without clearing dynamic usage uncertainty.
fn assert_deferred_dispatch(prelude: &str, trusted: bool) {
    let first = prelude.bytes().filter(|byte| *byte == b'\n').count() + 2;
    let source = format!("{prelude}\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
    let (exit, rows, stderr) = closed_helper_records(&source);
    let rows = rows.as_slice();
    assert_eq!(exit, 2, "{source}: {stderr}");
    assert_discovery(rows, if trusted { 2 } else { 0 }, true, &source);
    assert_matcher_pair(rows, first, trusted, &format!("{source}: {stderr}"));
    if trusted {
        assert!(
            stderr.contains("indirect step usage is unresolved"),
            "{source}: {stderr}"
        );
    }
    assert_eq!(
        stderr.contains("withdrawn by") || stderr.contains("can run during load"),
        !trusted,
        "{source}: {stderr}"
    );
}

/// Ordinary root helpers defer dispatch, including their default arguments and nested blocks.
#[test]
fn ruby_deferred_dispatch_preserves_root_and_class_helpers() {
    for operation in ["send", "public_send", "__send__"] {
        for body in [
            format!("def dormant(level); logger.{operation}(level); end"),
            format!("def dormant(level); self.{operation}(level); end"),
            format!("def dormant(level); [level].each {{ |name| logger.{operation}(name) }}; end"),
            format!("def dormant(level = logger.{operation}(name)); end"),
            format!("def dormant(level) = logger.{operation}(level)"),
        ] {
            assert_deferred_dispatch(&body, true);
            assert_deferred_dispatch(&format!("class Helper\n{body}\nend"), true);
        }
    }
}

/// Existing local composition and constant proofs consume the same root-helper closure.
#[test]
fn ruby_deferred_dispatch_preserves_composed_helpers() {
    for prelude in [
        "module Formatting; def format; :ok; end; end\nclass Receiver; include Formatting; end",
        "VALUE = 1\nVALUE",
        "class Shape < Struct.new(:name); def ordinary; :ok; end; end",
    ] {
        assert_deferred_dispatch(
            &format!("{prelude}\ndef dormant(level); logger.send(level); end"),
            true,
        );
    }
}

/// Root helpers cannot replace preloaded methods, callbacks or implicit conversion hooks.
#[test]
fn ruby_deferred_dispatch_refuses_root_protocols_and_protected_names() {
    for name in [
        "Given",
        "Before",
        "require",
        "method_missing",
        "to_proc",
        "initialize",
        "to_s",
        "respond_to?",
        "is_a?",
        "puts",
        "load",
        "method_added",
        "const_missing",
        "inherited",
        "included",
        "to_ary",
        "to_custom",
        "deconstruct",
        "deconstruct_keys",
        "coerce",
        "marshal_dump",
        "marshal_load",
        "_dump",
        "_load",
        "encode_with",
        "init_with",
    ] {
        assert_deferred_dispatch(
            &format!("def {name}(*args); logger.send(level); end"),
            false,
        );
    }
    // Ruby loop modes preload these Kernel methods even when normal mode does not.
    for name in ["chomp", "chop", "gsub", "sub"] {
        assert_deferred_dispatch(&format!("def {name}; logger.send(level); end"), false);
    }
    // Protocol names on an unexposed fresh class keep the existing containment behavior.
    assert_deferred_dispatch("class Helper; def to_s; logger.send(level); end; end", true);
}

/// Eager re-entry, changed scopes and open load statements must keep suite-wide withdrawal.
#[test]
fn ruby_deferred_dispatch_requires_closed_loading_and_direct_root_scope() {
    for source in [
        "def dormant(level); logger.send(level); end\ndormant(:info)",
        "def dormant(level); logger.send(level); end\nself.dormant(:info)",
        "def dormant(level); logger.send(level); end\n-> { dormant(:info) }.call",
        "def dormant(level); logger.send(level); end\nBeforeAll { dormant(:info) }",
        "def dormant(level); logger.send(level); end\nrequire 'unavailable_example_gem'",
        "def dormant(level); logger.send(level); end\nVALUE = unknown()",
        "if condition; def dormant(level); logger.send(level); end; end",
        "def self.dormant(level); logger.send(level); end",
        "def outer; def dormant(level); logger.send(level); end; end",
        "module Local; end\nLocal.class_exec { def dormant(level); logger.send(level); end }",
        "def dormant; def Given(*args); end; logger.send(level); end",
    ] {
        assert_deferred_dispatch(source, false);
    }
    assert_deferred_dispatch("def dormant(level); logger.send(level); end", true);
}

/// Checks reached helper source and exact report members for one load composition.
fn assert_loaded_dispatch(load: &str, extra: &str, trusted: bool) {
    let helper = "# helper context\n\ndef dormant(level)\n    logger.send(level)\nend\n";
    let source = format!("{load}\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
    let (exit, rows, stderr) = ruby_records_run(
        &[
            ("steps.rb", &source),
            ("lib/helper.rb", helper),
            ("a_extra.rb", extra),
            ("z_extra.rb", extra),
            (
                "usage.feature",
                "Feature: Usage\n Scenario: One\n  Given same\n",
            ),
        ],
        None,
        &["--fail-on-incomplete"],
    );
    assert_eq!(exit, 2, "{source}: {extra}: {stderr}");
    assert_discovery(
        &rows,
        if trusted { 2 } else { 0 },
        true,
        &format!("{source}: {extra}: {stderr}"),
    );
    let first = load.lines().count() + 1;
    assert_matcher_pair(
        &rows,
        first,
        trusted,
        &format!("{source}: {extra}: {stderr}"),
    );
    if trusted {
        assert!(
            stderr.contains("indirect step usage is unresolved"),
            "{source}: {stderr}"
        );
    }
    if !trusted {
        assert!(stderr.contains("helper.rb:4:5"), "{source}: {stderr}");
    }
}

/// Every selected or reached source participates in closure, regardless of selection order.
#[test]
fn ruby_deferred_dispatch_checks_all_loaded_and_selected_files() {
    for (load, extra, trusted) in [
        ("require_relative 'lib/helper'", "# closed", true),
        // Repeated declarations cannot establish the existing unique constant proof.
        ("require_relative 'lib/helper'", "VALUE = 1", false),
        ("require_relative 'lib/helper'", "unknown()", false),
        (
            "require_relative 'lib/helper'\ndormant(:info)",
            "# closed",
            false,
        ),
    ] {
        assert_loaded_dispatch(load, extra, trusted);
    }
}

/// A prepared closed proof cannot survive a helper source changing before finalization.
#[test]
fn ruby_deferred_dispatch_rechecks_prepared_sources() {
    for (changed_at, prefix) in [None, Some("prepare"), Some("extract")]
        .into_iter()
        .flat_map(|phase| {
            ["", "MINIMUM = ::Gem::Version.new('1.2')\n"].map(|prefix| (phase, prefix))
        })
    {
        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("helper.rb");
        std::fs::write(
            &helper,
            format!("{prefix}def dormant(level); logger.send(level); end\n"),
        )
        .unwrap();
        std::fs::write(directory.path().join("steps.rb"), "require_relative 'helper'\nVALUE = 1\nGiven('same') { first() }\nThen('same') { second() }\n").unwrap();
        let (config, selected) = discover_mixin_project(directory.path(), "steps.rb");
        let change = || std::fs::write(&helper, "execute_early()\n").unwrap();
        assert_discovered_mixin(
            &config,
            &selected,
            || {
                if changed_at == Some("prepare") {
                    change();
                }
            },
            || {
                if changed_at == Some("extract") {
                    change();
                }
            },
            changed_at.is_none(),
            changed_at.unwrap_or("unchanged"),
        );
    }
}

/// Exercises version initialization through the same closed-suite composition and finding checks.
fn assert_core_version_outcome(prelude: &str, trusted: bool) {
    assert_closed_helper_outcome(
        &format!("module Formatting; end\nclass Receiver; include Formatting; end\n{prelude}"),
        trusted,
    );
}

/// Numeric version constants retain findings without conferring namespace or indirect-usage trust.
#[test]
fn ruby_core_versions_preserve_literal_values() {
    for prelude in [
        "MINIMUM = Gem::Version.new('1.2.3')",
        "MINIMUM = ::Gem::Version.new('0')\nMINIMUM",
        "MINIMUM = ::Gem::Version.new('001.002')\nCOPY = MINIMUM\nCOPY",
        "MINIMUM = ::Gem::Version.new \"1.2\"",
        r#"MINIMUM = ::Gem::Version.new("\x31.\u0032")"#,
        "module Local; MINIMUM = ::Gem::Version.new('1.2'); MINIMUM; end\nLocal::MINIMUM",
        "module Local; module Gem; class Version; end; end; MINIMUM = ::Gem::Version.new('1.2'); end",
    ] {
        assert_core_version_outcome(prelude, true);
    }
    assert_closed_helper_outcome("# frozen_string_literal: true\nmodule Formatting; end\nclass Receiver; include Formatting; end\nMINIMUM = ::Gem::Version.new('1.2')", true);
    assert_deferred_dispatch(
        "MINIMUM = ::Gem::Version.new('1.2')\ndef dormant(level); logger.send(level); end",
        true,
    );
}

/// Unsupported arguments, identities and uses cannot acquire the finite constructor proof.
#[test]
fn ruby_core_versions_refuse_uncertain_operations() {
    for prelude in [
        "MINIMUM = ::Gem::Version.new('1..2')",
        "MINIMUM = ::Gem::Version.new('')",
        "MINIMUM = ::Gem::Version.new('1.2.pre')",
        "MINIMUM = ::Gem::Version.new(' 1.2 ')",
        "MINIMUM = ::Gem::Version.new(1)",
        "MINIMUM = ::Gem::Version.new",
        "MINIMUM = ::Gem::Version.new('1', '2')",
        "MINIMUM = ::Gem::Version.new(version: '1.2')",
        "MINIMUM = ::Gem::Version.new(*['1.2'])",
        "MINIMUM = ::Gem::Version.new(%q{1.2})",
        "MINIMUM = ::Gem::Version.new(\"#{value}\")",
        "MINIMUM = ::Gem::Version.new('1.2') { execute_early() }",
        "MINIMUM = ::Gem::Version::new('1.2')",
        "MINIMUM = ::Gem::Version&.new('1.2')",
        "MINIMUM = ::Gem::Version.send(:new, '1.2')",
        "MINIMUM = UnknownGem::Version.new('1.2')",
        "module Local; MINIMUM = Gem::Version.new('1.2'); end",
        "module Local; module Gem; class Version; end; end; MINIMUM = Gem::Version.new('1.2'); end",
        "module Gem; end\nMINIMUM = ::Gem::Version.new('1.2')",
        "Gem = Object\nMINIMUM = ::Gem::Version.new('1.2')",
        "class Gem::Version; end\nMINIMUM = ::Gem::Version.new('1.2')",
        "MINIMUM = ::Gem::Version.new('1.2')\nmodule Gem; end",
        "TYPE = ::Gem::Version\nMINIMUM = TYPE.new('1.2')",
        "MINIMUM = ::Gem::Version.new('1.2')\nMINIMUM = 1",
        "MINIMUM = ::Gem::Version.new('1.2')\nMINIMUM::VALUE",
        "MINIMUM = ::Gem::Version.new('1.2')\nmodule MINIMUM; end",
        "MINIMUM = ::Gem::Version.new('1.2')\nclass Child < MINIMUM; end",
        "MINIMUM = ::Gem::Version.new('1.2')\nclass Child; include MINIMUM; end",
        "MINIMUM = ::Gem::Version.new('1.2')\nrequire 'unknown_example_gem'",
        "MINIMUM = ::Gem::Version.new('1.2')\nexecute_early()",
        "::Gem::Version.new('1.2')",
    ] {
        assert_core_version_outcome(prelude, false);
    }
}

/// Both source and decoded-value limits have accepted and refused final-output controls.
#[test]
fn ruby_core_versions_bound_literal_work() {
    for (count, trusted) in [(64, true), (65, false)] {
        assert_core_version_outcome(
            &format!("MINIMUM = ::Gem::Version.new('{}')", "1".repeat(count)),
            trusted,
        );
    }
    for (count, trusted) in [(6, true), (7, false)] {
        let literal = format!("\"{}{}\"", r"\x31".repeat(30), "1".repeat(count));
        assert_eq!(literal.len(), 122 + count);
        assert_core_version_outcome(&format!("MINIMUM = ::Gem::Version.new({literal})"), trusted);
    }
}

/// Constructor admission preserves positive, conflicting and uncertain handler comparisons.
#[test]
fn ruby_core_versions_preserve_comparison_boundaries() {
    for (left, right, duplicate) in [
        ("work()", "work()", true),
        ("first()", "second()", false),
        (
            "expect(value).to eq('red')",
            "expect(value).to eq('blue')",
            false,
        ),
    ] {
        let outcomes = ["1", "::Gem::Version.new('1.2')"].map(|value| {
            let source = format!("MINIMUM = {value}\nmodule Formatting; end\nclass Receiver; include Formatting; end\nGiven('first') {{ {left} }}\nThen('second') {{ {right} }}\n");
            let (exit, rows, stderr) = ruby_records_run(&[("steps.rb", &source), ("usage.feature", "Feature: Usage\n Scenario: One\n  Given first\n")], None, &["--fail-on-incomplete"]);
            assert_ne!(exit, 2, "{source}: {stderr}");
            assert_discovery(&rows, 2, false, &source);
            assert_eq!(rows.iter().any(|row| row["rule"] == "duplicate-handler" && row["active"] == true), duplicate, "{source}: {stderr}");
            handler_members(&rows)
        });
        assert_eq!(outcomes[0], outcomes[1], "{left}: {right}");
    }
}

/// Prefix, body, diagnostic cause and column, and comparison eligibility for each control.
const RUBY_COMPARISON_DIAGNOSTICS: &[(&str, &str, &str, usize, bool)] = &[
    ("", "class Hidden; end", "unsupported syntax", 3, false),
    (
        "",
        "->(value = 1) { work(value) }.call",
        "unsupported syntax",
        6,
        false,
    ),
    ("", "caller_locations", "unsupported syntax", 3, false),
    (
        "",
        "worker.public_send(:run)",
        "unsupported syntax",
        10,
        false,
    ),
    ("", "work(_1)", "unsupported syntax", 8, false),
    ("", "work(it)", "unsupported syntax", 8, false),
    ("", "eval('work')", "unsupported syntax", 3, false),
    (
        "value = factory()",
        "work(value)",
        "unresolved capture identity",
        8,
        false,
    ),
    (
        "caller_locations = :fixed",
        "work(caller_locations)",
        "",
        0,
        true,
    ),
    ("value = :fixed", "work(value)", "", 0, true),
    ("", "work(:fixed)", "", 0, true),
];

/// Comparison refusal names its cause at the causal source while preserving findings and strict-mode routing.
#[test]
fn ruby_comparison_diagnostics_identify_causes_without_changing_findings() {
    for &(prefix, body, cause, column, comparable) in RUBY_COMPARISON_DIAGNOSTICS {
        let source = format!("# comparison causes\n\n{prefix}\nGiven('first') do\n  {body}\nend\nThen('second') do\n  {body}\nend\n");
        for strict in [false, true] {
            assert_ruby_comparison_outcome(&source, cause, column, comparable, strict);
        }
    }
    let (_, rows, _) = analyze(
        "Given('first') { work(:first) }; Then('second') { other(:second) }",
        &[],
    );
    assert_discovery(rows.as_array().unwrap(), 2, false, "conflicting handlers");
    assert_handler_finding(&rows, false, "conflicting handlers");
}

/// Named comparison failures retain their provider-owned locations, including Unicode columns and each receiver form.
#[test]
fn ruby_named_comparison_diagnostics_use_body_locations() {
    for (body, cause, line, column) in [
        ("@state", "unresolved receiver identity", 4, 3),
        ("@@state", "unresolved receiver identity", 4, 3),
        ("$state", "unresolved receiver identity", 4, 3),
        ("self.work", "unresolved receiver identity", 4, 3),
        ("class Hidden; end", "unsupported syntax", 4, 3),
        ("'é'; @state", "unresolved receiver identity", 4, 8),
        ("use(__FILE__)", "unresolved capture identity", 3, 1),
    ] {
        let root = tempfile::tempdir().unwrap();
        ruby_write(
            root.path(),
            "provider.rb",
            &format!("# body location\n\ndef handler\n  {body}\nend\n"),
        );
        ruby_write(root.path(), "steps.rb", "require_relative 'provider'\nGiven('first', &method(:handler))\nThen('second', &method(:handler))\n");
        let output = run_project(root.path(), "steps.rb", &["--fail-on-incomplete"]);
        let rows = Value::Array(records(output.stdout));
        assert_discovery(rows.as_array().unwrap(), 2, true, body);
        assert_handler_finding(&rows, false, body);
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8(output.stderr).unwrap();
        let notices: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains("Ruby handler comparison"))
            .collect();
        assert_eq!(notices.len(), 2, "{body}: {stderr}");
        for notice in notices {
            assert!(
                notice.contains(&format!(
                    "provider.rb:{line}:{column}: Ruby handler comparison has {cause}"
                )),
                "{body}: {notice}"
            );
        }
    }
}

/// Checks final findings, corpus completeness, exit status and diagnostic routing for one comparison row.
fn assert_ruby_comparison_outcome(
    source: &str,
    cause: &str,
    column: usize,
    comparable: bool,
    strict: bool,
) {
    let extra = if strict {
        &["--fail-on-incomplete"][..]
    } else {
        &[]
    };
    let root = tempfile::tempdir().unwrap();
    ruby_write(root.path(), "steps.rb", source);
    ruby_write(
        root.path(),
        "suite.feature",
        "Feature: Comparison\n  Scenario: First\n    Given first\n",
    );
    let output = run_project(root.path(), "*.rb", extra);
    let exit = output.status.code().unwrap();
    let rows = Value::Array(records(output.stdout));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_discovery(rows.as_array().unwrap(), 2, !comparable, source);
    assert_handler_finding(&rows, comparable, source);
    assert_eq!(
        exit,
        if strict && !comparable {
            2
        } else {
            i32::from(comparable)
        },
        "{stderr}"
    );
    assert_ruby_comparison_notices(&stderr, cause, column, comparable);
}

/// Pins exact refusal causes and both handler locations; comparable controls must remain silent.
fn assert_ruby_comparison_notices(stderr: &str, cause: &str, column: usize, comparable: bool) {
    let notices: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("Ruby handler comparison"))
        .collect();
    assert_eq!(notices.len(), if comparable { 0 } else { 2 }, "{stderr}");
    if !comparable {
        assert!(
            notices[0].contains(&format!(
                "steps.rb:5:{column}: Ruby handler comparison has {cause}"
            )),
            "{stderr}"
        );
        assert!(
            notices[1].contains(&format!(
                "steps.rb:8:{column}: Ruby handler comparison has {cause}"
            )),
            "{stderr}"
        );
    }
}

/// Factory refusals retain their established cause even when their captures are stable.
#[test]
fn ruby_factory_comparison_diagnostics_name_execution_context() {
    for (prefix, local, body, cause) in [
        ("", "", "work()", "unresolved execution context"),
        (
            "value = :fixed;",
            "",
            "work(value)",
            "unresolved execution context",
        ),
        (
            "",
            "value = :fixed;",
            "work(value)",
            "unresolved execution context",
        ),
        (
            "value = factory();",
            "",
            "work(value)",
            "unresolved capture identity",
        ),
    ] {
        let source = format!("{prefix} factory = -> {{ {local} Given('first') {{ {body} }}; Then('second') {{ {body} }} }}; factory.call");
        let (_, rows, stderr) = analyze(&source, &["--fail-on-incomplete"]);
        assert_discovery(rows.as_array().unwrap(), 2, true, &source);
        assert_handler_finding(&rows, false, &source);
        let notices: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains("Ruby handler comparison"))
            .collect();
        assert_eq!(notices.len(), 2, "{source}: {stderr}");
        assert!(
            notices
                .iter()
                .all(|line| line.contains(&format!("Ruby handler comparison has {cause}"))),
            "{source}: {stderr}"
        );
    }
}
