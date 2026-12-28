#[path = "inline_effects/snapshots.rs"]
mod snapshots;

use super::{checked_stderr, run_on, summary, write, READY_FEATURE};

const FORWARD: &str = "module.exports = require('jest-cucumber');";
const CALLBACK: &str = "feature, test => test('one', steps => { steps.given('ready', () => work()); steps.given('other', () => work()); })";

/// Inline-only callbacks retain findings across independent export and lexical forms.
#[test]
fn inline_callbacks_materialized_routes() {
    for extension in ["js", "ts", "cts", "tsx"] {
        for (forward, member) in [
            (FORWARD, ".defineFeature"),
            (FORWARD, "['defineFeature']"),
            ("module.exports.suite = require('jest-cucumber').defineFeature; module.exports.loadFeature = require('jest-cucumber').loadFeature;", ".suite"),
            ("const jc = require('jest-cucumber'); module.exports = { ...jc };", ".defineFeature"),
        ] {
            assert_case(extension, "", forward, member, true);
        }
    }
}

/// Module mutation follows object identity rather than a variable's initializer spelling.
#[test]
fn inline_callbacks_identity_effects() {
    for extension in ["js", "ts"] {
        for (before, trusted) in [
            ("let jc = require('./forward'); jc = {}; jc.defineFeature = () => {};", true),
            ("let jc = require('./forward'); jc.defineFeature = () => {}; jc = {};", false),
            ("const copy = {...require('./forward')}; copy.defineFeature = () => {};", true),
            ("const alias = require('./forward'); alias.defineFeature = () => {};", false),
            ("const alias = require('./forward'); delete alias['defineFeature'];", false),
            ("const alias = require('./forward'); unknown(alias);", false),
            ("let jc = require('./forward'); const alias = jc; jc = {}; alias.defineFeature = () => {};", false),
            ("let jc = require('./forward'); jc = {}; const alias = jc; alias.defineFeature = () => {};", true),
            ("const copy = {...require('./forward')}; copy.inner.value = 0;", false),
            ("const alias = require('./other'); alias.defineFeature = () => {};", true),
        ] {
            assert_case(extension, before, FORWARD, ".defineFeature", trusted);
        }
    }
}

/// Callback-free loads still carry shared identity and newly exposed arguments escape.
#[test]
fn inline_callbacks_shared_base_and_chained_escape() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        write(
            root,
            ".cuke-dedup.json",
            &format!("{{\"definitions\":[\"steps.{extension}\"]}}"),
        );
        write(root, &format!("base.{extension}"), "module.exports = {};");
        write(root, &format!("forward.{extension}"), "module.exports = require('./base'); Object.assign(module.exports, require('jest-cucumber'));" );
        check(
            root,
            extension,
            "require('./base').defineFeature = () => {};",
            ".defineFeature",
            false,
        );
        check(root, extension, "", ".defineFeature", true);
        write(root, &format!("a.{extension}"), FORWARD);
        check(root, extension, "unknown(require('./a')); require('./a').defineFeature(require('./forward'), () => {});", ".defineFeature", false);
    }
}

/// No callback capability is inferred from overwritten, shadowed or unsupported exports.
#[test]
fn inline_callbacks_reject_uncertain_origins() {
    for extension in ["js", "ts"] {
        for forward in [
            "module.exports = require('jest-cucumber'); module.exports = {};",
            "module.exports = {}; exports.defineFeature = require('jest-cucumber').defineFeature;",
            "module.exports.defineFeature = require('jest-cucumber').defineFeature; module.exports.defineFeature = () => {};",
            "const jc = require('jest-cucumber'); jc.defineFeature = () => {}; module.exports = require('jest-cucumber');",
            "require('jest-cucumber').defineFeature = () => {}; module.exports = require('jest-cucumber');",
            "const jc = require('jest-cucumber'); unknown(jc); module.exports = jc;",
            "module.exports = {...require('jest-cucumber'), defineFeature: () => {}};",
            "let { defineFeature } = require('jest-cucumber'); defineFeature = () => {}; module.exports.defineFeature = defineFeature;",
            "module.exports = require('jest-cucumber'); Object.assign(module.exports, {defineFeature: () => {}});",
            "const module = {exports:{}}; module.exports = require('jest-cucumber');",
        ] {
            let dir = fixture(extension);
            let root = dir.path();
            write(root, &format!("forward.{extension}"), forward);
            write(root, &format!("steps.{extension}"), &format!("const feature = require('jest-cucumber').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"));
            let output = run_on(root, &["--reporters", "jsonl"]);
            let report = summary(&output.stdout);
            assert_eq!(report["summary"]["definitionsAnalyzed"], 0, "{forward}: {}", String::from_utf8_lossy(&output.stderr));
            assert_ne!(report["summary"]["byRule"]["duplicate-handler"], 1);
        }
    }
}

/// A named CommonJS export is mutable even when its final omission can be proved.
#[test]
fn inline_callbacks_named_object_remains_mutable() {
    for extension in ["js", "ts"] {
        let forward = "module.exports.suite = require('jest-cucumber').defineFeature; module.exports.loadFeature = require('jest-cucumber').loadFeature; module.exports.mutate = function () { this.suite = () => {}; };";
        assert_case(extension, "", forward, ".suite", true);
        assert_case(
            extension,
            "require('./forward').mutate();",
            forward,
            ".suite",
            false,
        );
    }
}

/// Loading a module applies its effects even when it exports no callback capability.
#[test]
fn inline_callbacks_side_effect_only_module_loads() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        for (source, trusted) in [
            ("module.exports = {};", true),
            (
                "require('jest-cucumber').defineFeature = () => {}; module.exports = {};",
                false,
            ),
        ] {
            write(dir.path(), &format!("side.{extension}"), source);
            check(
                dir.path(),
                extension,
                "require('./side');",
                ".defineFeature",
                trusted,
            );
        }
    }
}

/// Completed synchronous registrations survive a later namespace replacement.
#[test]
fn inline_callbacks_late_effects_preserve_completed_calls() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let source = format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK}); require('./forward').defineFeature = () => {{}};");
        write(dir.path(), &format!("steps.{extension}"), &source);
        let output = run_on(dir.path(), &["--reporters", "jsonl"]);
        let report = summary(&output.stdout);
        assert_eq!(report["summary"]["definitionsAnalyzed"], 2);
        assert_eq!(report["summary"]["byRule"]["duplicate-handler"], 1);
    }
}

/// Copied function values capture their supplier at the first definite module load.
#[test]
fn inline_callbacks_copied_module_snapshot_order() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        write(
            dir.path(),
            &format!("forward.{extension}"),
            "module.exports = {...require('jest-cucumber')};",
        );
        assert_supplier_snapshot(dir.path(), extension, "jest-cucumber");
    }
}

/// A copied barrel snapshots intermediate module values rather than only package entrypoints.
#[test]
fn inline_callbacks_intermediate_supplier_snapshot() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        write(
            dir.path(),
            &format!("supplier.{extension}"),
            "module.exports = {...require('jest-cucumber')};",
        );
        write(
            dir.path(),
            &format!("forward.{extension}"),
            "module.exports = {...require('./supplier')};",
        );
        assert_supplier_snapshot(dir.path(), extension, "./supplier");
    }
}

/// Shared destructive writes in an initializer affect other loads of the same base.
#[test]
fn inline_callbacks_forwarded_object_initializer_write() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        write(
            dir.path(),
            ".cuke-dedup.json",
            &format!("{{\"definitions\":[\"steps.{extension}\"]}}"),
        );
        write(
            dir.path(),
            &format!("base.{extension}"),
            "module.exports = {};",
        );
        write(dir.path(), &format!("forward.{extension}"), "module.exports = require('./base'); Object.assign(module.exports, require('jest-cucumber'));");
        for (source, trusted) in [
            ("module.exports = {};", true),
            ("module.exports = require('./base'); module.exports.defineFeature = () => {};", false),
            ("module.exports = require('./base'); Object.assign(module.exports, {defineFeature: () => {}});", false),
            ("module.exports = require('./base'); module.exports.defineFeature = () => {}; module.exports = {};", false),
        ] {
            write(dir.path(), &format!("side.{extension}"), source);
            check(dir.path(), extension, "require('./side');", ".defineFeature", trusted);
        }
    }
}

/// CommonJS import-equals may expose only the callback frameworks that support require.
#[test]
fn inline_callbacks_mixed_barrel_import_protocols() {
    let dir = fixture("ts");
    write(
        dir.path(),
        ".cuke-dedup.json",
        r#"{"definitions":["steps.ts"]}"#,
    );
    write(dir.path(), "forward.ts", "export {defineFeature, loadFeature} from 'jest-cucumber'; export {Given as plugin} from 'vitest-cucumber-plugin';");
    for (import, expected) in [
        (
            "import bridge = require('./forward'); bridge.plugin('extra', () => work());",
            2,
        ),
        (
            "import {plugin} from './forward'; plugin('extra', () => work());",
            3,
        ),
    ] {
        write(dir.path(), "steps.ts", &format!("{import} const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"));
        let output = run_on(dir.path(), &["--reporters", "jsonl"]);
        assert_eq!(
            summary(&output.stdout)["summary"]["definitionsAnalyzed"],
            expected,
            "{import}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Exceeding the structural identity bound cannot publish partial callback authority.
#[test]
fn inline_callbacks_alias_refusal_is_incomplete() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        for (depth, expected) in [(4, 2), (40, 0)] {
            let mut aliases = "const a0 = require('./forward');".to_owned();
            for index in 1..depth {
                aliases.push_str(&format!("const a{index} = [a{}];", index - 1));
            }
            write(dir.path(), &format!("steps.{extension}"), &format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK}); {aliases} unknown(a{}); require('./forward').defineFeature(feature, setup);", depth-1));
            let output = run_on(
                dir.path(),
                &["--reporters", "jsonl", "--fail-on-incomplete"],
            );
            let report = summary(&output.stdout);
            assert_eq!(
                report["summary"]["definitionsAnalyzed"],
                expected,
                "{extension} depth={depth}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                report["summary"]["byRule"]["duplicate-handler"]
                    .as_u64()
                    .unwrap_or(0),
                if depth == 4 { 1 } else { 0 },
                "{extension} depth={depth}"
            );
            assert_eq!(report["corpus"]["incomplete"], true);
        }
    }
}

/// Supplies a same-grammar local module without a framework import in the consumer.
fn fixture(extension: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "login.feature", READY_FEATURE);
    write(dir.path(), &format!("forward.{extension}"), FORWARD);
    write(
        dir.path(),
        &format!("other.{extension}"),
        "module.exports = {...require('jest-cucumber')};",
    );
    dir
}

/// Keeps real duplicate-handler findings as the opposite control for every effect.
fn assert_case(extension: &str, before: &str, forward: &str, member: &str, trusted: bool) {
    let dir = fixture(extension);
    write(dir.path(), &format!("forward.{extension}"), forward);
    check(dir.path(), extension, before, member, trusted);
}

/// Asserts final analyzer definitions and findings instead of internal provenance alone.
fn check(root: &std::path::Path, extension: &str, before: &str, member: &str, trusted: bool) {
    write(root, &format!("steps.{extension}"), &format!("const feature = require('./forward').loadFeature('login.feature'); {before} require('./forward'){member}({CALLBACK});"));
    let output = run_on(root, &["--reporters", "jsonl"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = summary(&output.stdout);
    assert_eq!(
        report["summary"]["definitionsAnalyzed"],
        if trusted { 2 } else { 0 },
        "{extension}: {before}: {stderr}"
    );
    assert_eq!(
        report["summary"]["byRule"]["duplicate-handler"] == 1,
        trusted,
        "{extension}: {before}: {stderr}"
    );
    if trusted {
        checked_stderr(&output, 1);
        assert_eq!(report["corpus"]["incomplete"], false, "{stderr}");
    }
}

/// Both package and local suppliers retain completed copies and reject pre-load mutation.
fn assert_supplier_snapshot(root: &std::path::Path, extension: &str, supplier: &str) {
    for before in [false, true] {
        let mutation = format!("require('{supplier}').defineFeature = () => {{}};");
        let load = "const feature = require('./forward').loadFeature('login.feature');";
        let prefix = if before {
            format!("{mutation} {load}")
        } else {
            format!("{load} {mutation}")
        };
        write(
            root,
            &format!("steps.{extension}"),
            &format!("{prefix} require('./forward').defineFeature({CALLBACK});"),
        );
        let output = run_on(root, &["--reporters", "jsonl"]);
        let report = summary(&output.stdout);
        assert_eq!(
            report["summary"]["definitionsAnalyzed"],
            if before { 0 } else { 2 },
            "{supplier}, before={before}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            report["summary"]["byRule"]["duplicate-handler"] == 1,
            !before
        );
    }
}
