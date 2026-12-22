use super::{
    checked_stderr, fixture_git_stdout, init_repository, run_strict_changed, stage_link, summary,
    write, READY_FEATURE,
};

/// Builds a callback-free source boundary with a named export omitted by a Git link.
fn fixture(extension: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let barrel = format!("barrel.{extension}");
    write(root, "login.feature", READY_FEATURE);
    write(
        root,
        &barrel,
        "export { defineFeature } from 'jest-cucumber';",
    );
    write(
        root,
        &format!("forward.{extension}"),
        "export { defineFeature as missingSuite } from './barrel';",
    );
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, &barrel);
    write(root, &format!("control.{extension}"), "require('jest-cucumber').defineFeature(require('jest-cucumber').loadFeature('login.feature'), test => test('control', steps => steps.given('ready', () => work())));");
    dir
}

/// Writes the source under test without adding framework evidence to that source.
fn write_target(root: &std::path::Path, extension: &str, call: &str) {
    write(
        root,
        &format!("steps.{extension}"),
        &format!("const feature = JSON.parse('{{}}');\nconst callback = () => {{}};\n{call}"),
    );
}

/// Keeps the supported control and strict completeness outcome in every callback-free case.
fn checked_control(output: &std::process::Output, incomplete: bool) -> String {
    let stderr = checked_stderr(output, if incomplete { 2 } else { 0 });
    let report = summary(&output.stdout);
    assert_eq!(report["summary"]["definitionsAnalyzed"], 1, "{stderr}");
    assert_eq!(report["corpus"]["incomplete"], incomplete, "{stderr}");
    stderr
}

/// Runs one source while retaining the supported definition and strict completeness control.
fn checked_target(
    root: &std::path::Path,
    extension: &str,
    calls: &str,
    incomplete: bool,
) -> String {
    write_target(root, extension, calls);
    let output = run_strict_changed(root);
    checked_control(&output, incomplete)
}

/// A paired run proves that this fixture still attributes a stable named omission.
fn assert_named_omission_still_detected(root: &std::path::Path, extension: &str) {
    let stderr = checked_target(
        root,
        extension,
        "require('./forward').missingSuite(feature);",
        true,
    );
    assert!(stderr.contains("1 call(s) import"), "{stderr}");
}

/// Produces distinct ordinary calls that consume the shared resolver budget.
fn many_helper_calls(root: &std::path::Path, extension: &str) -> String {
    write(root, ".gitignore", "node_modules/\n");
    let mut calls = String::new();
    for index in 0..1_024 {
        write(
            root,
            &format!("node_modules/helper{index}.{extension}"),
            "exports.enabled = () => true;",
        );
        calls.push_str(&format!(
            "require('./node_modules/helper{index}').enabled();\n"
        ));
    }
    calls
}

/// A callback-free source must still attribute a proved omitted named inline call.
#[test]
fn missing_named_inline_call_without_framework_evidence() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        for call in [
            "require('./forward').missingSuite(feature, callback);",
            "require('./forward').missingSuite(feature);",
            "require('./forward').missingSuite(feature, test => test('missing', steps => steps.given('late', () => work())));",
            "require('./forward')['missingSuite'](feature, test => test('missing', steps => steps.given('late', () => work())));",
        ] {
            write_target(root, extension, call);
            let output = run_strict_changed(root);
            let stderr = checked_control(&output, true);
            assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
            assert!(stderr.contains("1 call(s) import"), "{call}: {stderr}");
            assert!(!stderr.contains("look like step registrations"), "{call}: {stderr}");
        }
    }
}

/// Repeated proved calls keep one module summary and count both unresolved calls.
#[test]
fn repeated_callback_free_omissions_share_one_cause() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        write_target(root, extension, "require('./forward').missingSuite(feature, callback);\nrequire('./forward').missingSuite(feature);");
        let output = run_strict_changed(root);
        let stderr = checked_control(&output, true);
        assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
        assert!(stderr.contains("2 call(s) import"), "{stderr}");
        assert!(!stderr.contains("look like step registrations"), "{stderr}");
    }
}

/// Unknown and dynamically computed members cannot inherit a named omission.
#[test]
fn callback_free_unknown_members_keep_uncertainty() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        for (call, incomplete) in [
            ("require('./forward').otherSuite(feature, () => {});", true),
            (
                "const key = 'missingSuite'; require('./forward')[key](feature, () => {});",
                false,
            ),
        ] {
            write_target(root, extension, call);
            let output = run_strict_changed(root);
            let stderr = checked_control(&output, incomplete);
            assert!(!stderr.contains("call(s) import"), "{call}: {stderr}");
        }
        assert_named_omission_still_detected(root, extension);
    }
}

/// Loader shadowing, writes and ordinary calls cannot become omitted named calls.
#[test]
fn callback_free_untrusted_loaders_stay_unattributed() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        for (call, incomplete) in [
            (
                "function local(require) { require('./forward').missingSuite(feature, () => {}); }",
                false,
            ),
            (
                "require = alternative; require('./forward').missingSuite(feature, () => {});",
                false,
            ),
            ("require('./forward').enabled();", false),
            ("const loaded = require('./forward');", true),
        ] {
            write_target(root, extension, call);
            let output = run_strict_changed(root);
            let stderr = checked_control(&output, incomplete);
            assert!(!stderr.contains("call(s) import"), "{call}: {stderr}");
            assert_eq!(
                stderr.contains("module `./forward`"),
                incomplete,
                "{call}: {stderr}"
            );
        }
        assert_named_omission_still_detected(root, extension);
    }
}

/// Materializing the missing module removes the omission cause without disturbing the control.
#[test]
fn materialized_callback_free_module_is_complete() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        write(
            root,
            &format!("barrel.{extension}"),
            "export { defineFeature } from \"jest-cucumber\";",
        );
        write_target(
            root,
            extension,
            "require('./forward').missingSuite(feature, () => {});",
        );
        let output = run_strict_changed(root);
        let stderr = checked_control(&output, false);
        assert!(!stderr.contains("module `./forward`"), "{stderr}");
        assert!(!stderr.contains("call(s) import"), "{stderr}");
        super::assert_materialized_inline_module(
            root,
            &format!("steps.{extension}"),
            extension,
            "const feature = require('jest-cucumber').loadFeature('login.feature');",
        );
    }
}

/// Unrelated ordinary modules cannot consume a missing name's diagnostic or add module causes.
#[test]
fn callback_free_unrelated_modules_do_not_change_the_cause() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        let mut calls = String::new();
        for index in 0..12 {
            write(
                root,
                &format!("helper{index}.{extension}"),
                "exports.enabled = () => true;",
            );
            calls.push_str(&format!("require('./helper{index}').enabled();\n"));
        }
        calls.push_str("require('./forward').missingSuite(feature);");
        let stderr = checked_target(root, extension, &calls, true);
        assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
        assert!(stderr.contains("1 call(s) import"), "{stderr}");
        assert!(!stderr.contains("module `./helper"), "{stderr}");
    }
}

/// Exhausting resolution on unrelated calls cannot leave the later call falsely complete.
#[test]
fn callback_free_resolution_limit_is_incomplete() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        let mut calls = many_helper_calls(root, extension);
        calls.push_str("require('./forward').missingSuite(feature);");
        write_target(root, extension, &calls);
        let output = run_strict_changed(root);
        let stderr = checked_control(&output, true);
        assert_eq!(stderr.matches("resolution limit").count(), 1, "{stderr}");
        assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
        assert!(!stderr.contains("call(s) import"), "{stderr}");
    }
}

/// A later budget refusal must not revoke an inline call proved before ordinary probes.
#[test]
fn proved_inline_call_survives_later_resolution_limit() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        let mut calls = many_helper_calls(root, extension);
        calls.push_str("require('./forward').missingSuite(feature, () => {});\n");
        calls.push_str("require('./forward').missingSuite(feature);");
        let stderr = checked_target(root, extension, &calls, true);
        assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
        assert_eq!(stderr.matches("resolution limit").count(), 1, "{stderr}");
        assert_eq!(stderr.matches("2 call(s) import").count(), 1, "{stderr}");
    }
}

/// A single oversized ordinary module keeps its cause without suppressing a later named proof.
#[test]
fn callback_free_single_input_refusal_keeps_later_named_proof() {
    let dir = fixture("js");
    let root = dir.path();
    write(root, ".gitignore", "node_modules/\n");
    let mut oversized = "exports.enabled = () => true;\n".to_owned();
    oversized.push_str(&" ".repeat(8 * 1024 * 1024));
    write(root, "node_modules/oversized.js", &oversized);
    write_target(root, "js", "require('./node_modules/oversized').enabled();\nrequire('./forward').missingSuite(feature);");

    let output = run_strict_changed(root);
    let stderr = checked_control(&output, true);
    assert_eq!(
        stderr.matches("module `./node_modules/oversized`").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("input limit"), "{stderr}");
    assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
    assert_eq!(stderr.matches("1 call(s) import").count(), 1, "{stderr}");
}

/// A file that exceeds remaining bytes cannot suppress a later smaller proved omission.
#[test]
fn callback_free_byte_refusal_keeps_later_named_proof() {
    let dir = fixture("js");
    let root = dir.path();
    write(root, ".gitignore", "node_modules/\n");
    let full_size = 8 * 1024 * 1024;
    let mut helper = "exports.enabled = () => true;\n".to_owned();
    helper.push_str(&" ".repeat(full_size - helper.len()));
    let mut calls = String::new();
    for index in 0..7 {
        write(root, &format!("node_modules/helper{index}.js"), &helper);
        calls.push_str(&format!(
            "require('./node_modules/helper{index}').enabled();\n"
        ));
    }
    helper.truncate(full_size - 1_024);
    write(root, "node_modules/helper7.js", &helper);
    calls.push_str("require('./node_modules/helper7').enabled();\n");
    let mut refused = "exports.enabled = () => true;\n".to_owned();
    refused.push_str(&" ".repeat(2_048 - refused.len()));
    write(root, "node_modules/refused.js", &refused);
    calls.push_str("require('./node_modules/refused').enabled();\n");
    calls.push_str("require('./forward').missingSuite(feature);");
    write_target(root, "js", &calls);

    let output = run_strict_changed(root);
    let stderr = checked_control(&output, true);
    assert_eq!(
        stderr.matches("module `./node_modules/refused`").count(),
        1,
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("aggregate resolution limit").count(),
        1,
        "{stderr}"
    );
    assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
    assert_eq!(stderr.matches("1 call(s) import").count(), 1, "{stderr}");
}

/// Parsed star and replaceable CommonJS routes carry no proved missing name.
#[test]
fn callback_free_unproved_routes_stay_unattributed() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        let barrel = format!("barrel.{extension}");
        let placeholder = std::fs::read_to_string(root.join(&barrel)).unwrap();
        for (forward, live_forward, materialized_barrel) in [
            (
                "export * from './barrel'; export const missingSuite = () => {};",
                "export * from './barrel';",
                "export { defineFeature as missingSuite } from \"jest-cucumber\";",
            ),
            (
                "exports.missingSuite = require('./barrel').defineFeature; exports.missingSuite = () => {};",
                "exports.missingSuite = require('./barrel').defineFeature;",
                "export { defineFeature } from \"jest-cucumber\";",
            ),
        ] {
            write(root, &barrel, &placeholder);
            write(root, &format!("forward.{extension}"), forward);
            write_target(root, extension, "require('./forward').missingSuite(feature);");
            let output = run_strict_changed(root);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let report = summary(&output.stdout);
            assert_eq!(report["summary"]["definitionsAnalyzed"], 1, "{forward}: {stderr}");
            assert!(!stderr.contains("call(s) import"), "{forward}: {stderr}");
            write(root, &barrel, materialized_barrel);
            write(root, &format!("forward.{extension}"), live_forward);
            write_target(root, extension, "require('./forward').missingSuite(require('jest-cucumber').loadFeature('login.feature'), test => test('live', steps => steps.given('also ready', () => work())));");
            let output = run_strict_changed(root);
            let stderr = checked_stderr(&output, 1);
            let report = summary(&output.stdout);
            assert_eq!(report["summary"]["definitionsAnalyzed"], 2, "{forward}: {stderr}");
            assert_eq!(report["summary"]["byRule"]["duplicate-handler"], 1, "{forward}: {stderr}");
            assert_eq!(report["corpus"]["incomplete"], false, "{forward}: {stderr}");
        }
    }
}
