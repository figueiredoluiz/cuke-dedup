#[path = "registration/inline_effects.rs"]
mod inline_effects;

#[path = "registration/commonjs_order.rs"]
mod commonjs_order;

#[path = "registration/callback_free.rs"]
mod callback_free;

#[path = "registration/cts_entrypoints.rs"]
mod cts_entrypoints;

#[path = "registration/direct_missing_import.rs"]
mod direct_missing_import;

#[path = "registration/export_object_calls.rs"]
mod export_object_calls;

#[path = "registration/missing_target.rs"]
mod missing_target;

#[path = "registration/partial_reexports.rs"]
mod partial_reexports;

#[path = "registration/mts_entrypoints.rs"]
mod mts_entrypoints;

#[path = "registration/tsx_star_omissions.rs"]
mod tsx_star_omissions;

use super::{
    changed_report, checked_stderr, fixture_git_stdout, init_repository, run_on, stage_link,
    summary, write, READY_FEATURE,
};

/// An import or re-export cannot restore authority from a skipped link placeholder.
#[test]
fn feature_symlinks_verify_registration_imports() {
    let indirect = "export { Given } from './barrel';\n";
    let sibling = "export { When } from '@cucumber/cucumber';\n";
    for (import, forward, name) in [
        ("./barrel", String::new(), "Given"),
        ("./forward", indirect.to_owned(), "Given"),
        ("./forward", format!("{indirect}{sibling}"), "When"),
        ("./forward", format!("{sibling}{indirect}"), "When"),
        (
            "./forward",
            format!("{indirect}export {{ defineFeature }} from 'jest-cucumber';\n"),
            "defineFeature",
        ),
    ] {
        assert_registration_import_case(import, &forward, name);
    }
}

/// Exercises one import shape against a placeholder and a materialized module.
fn assert_registration_import_case(import: &str, forward: &str, name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "login.feature", READY_FEATURE);
    let module = "export { Given } from '@cucumber/cucumber';\n";
    write(root, "barrel.ts", module);
    write(root, "forward.ts", forward);
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "barrel.ts");
    let inline = name == "defineFeature";
    if inline {
        write(root, "steps.ts", "import { defineFeature } from 'jest-cucumber';\nfunction local(require) { require('./forward'); }\n");
        let (_, stderr) = changed_report(root);
        assert!(!stderr.contains("Git link placeholder"), "{stderr}");
        write(root, "steps.ts", "import { loadFeature } from 'jest-cucumber';\nimport { Given } from './forward';\nrequire('./forward');\n");
        let (report, stderr) = changed_report(root);
        assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
        assert_eq!(
            stderr.matches("Git link placeholder").count(),
            1,
            "{stderr}"
        );
    }
    let source = if inline {
        "import { loadFeature } from 'jest-cucumber';\nrequire('./forward').defineFeature(feature, test => test('one', ({ given }) => { given('ready', () => work()); }));\n".to_owned()
    } else {
        format!("import {{ {name} }} from '{import}';\n{name}('ready', () => alpha());\n{name}('ready', () => beta());\n")
    };
    write(root, "steps.ts", &source);
    for replacement in [false, true] {
        assert_registration_replacement(root, module, import, name, inline, replacement);
    }
}

/// Materialization may restore only the registrations proven by the imported module.
fn assert_registration_replacement(
    root: &std::path::Path,
    module: &str,
    import: &str,
    name: &str,
    inline: bool,
    replacement: bool,
) {
    if replacement {
        write(root, "barrel.ts", &module.replace("'", "\""));
    }
    let output = run_strict_changed(root);
    let code = if replacement { i32::from(!inline) } else { 2 };
    let stderr = checked_stderr(&output, code);
    let report = summary(&output.stdout);
    if inline {
        assert_eq!(report["summary"]["definitionsAnalyzed"], 1, "{stderr}");
        assert_eq!(
            stderr.matches("Git link placeholder").count(),
            usize::from(!replacement),
            "{stderr}"
        );
    }
    assert_eq!(
        report["corpus"]["incomplete"], !replacement,
        "{import}: {stderr}"
    );
    if inline {
        return;
    }
    let resolved = replacement || name == "When";
    assert_eq!(
        report["summary"]["definitionsAnalyzed"],
        if resolved { 2 } else { 0 },
        "{import}: {stderr}"
    );
    assert_eq!(
        report["summary"]["byRule"]["duplicate-matcher"] == 1,
        resolved,
        "{import}: {stderr}"
    );
}

/// Inline calls report partial registration modules without disturbing independent definitions.
#[test]
fn inline_registration_calls_report_partial_modules() {
    for extension in ["js", "ts"] {
        assert_inline_registration_extension(extension);
    }
}

/// Runs the same local and imported registration cases for both JavaScript grammars.
fn assert_inline_registration_extension(extension: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let barrel = format!("barrel.{extension}");
    let steps = format!("steps.{extension}");
    let exports = "export { defineFeature as suite, loadFeature } from 'jest-cucumber'; export { Given as plugin } from 'vitest-cucumber-plugin';";
    write(root, "login.feature", READY_FEATURE);
    write(root, &barrel, exports);
    write(
        root,
        &format!("forward.{extension}"),
        "export * from './barrel';",
    );
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, &barrel);
    let call = "require('./forward').suite(require('./forward').loadFeature('login.feature'), test => test('one', steps => steps.given('candidate', () => work())));";
    let step = "let step = Given; step('ready', () => work());";
    let source = assert_inline_placeholder_cases(root, &steps, step, call);
    assert_inline_partial_attribution(root, &steps, extension);
    write(root, &barrel, &exports.replace("'", "\""));
    check_inline_registration(
        root,
        &steps,
        "import { plugin } from './forward'; plugin('ready', () => work());",
        None,
    );
    check_inline_registration(
        root,
        &steps,
        &format!("{step} require('./forward').loadFeature('login.feature');"),
        None,
    );
    assert_inline_commonjs_cases(root, &barrel, &steps, step, &source);
}

/// Run a partial-module case and verify its surviving definition and module warning.
fn partial_inline_stderr(root: &std::path::Path, steps: &str, source: &str) -> String {
    write(root, steps, source);
    let output = run_strict_changed(root);
    let stderr = checked_stderr(&output, 2);
    let report = summary(&output.stdout);
    assert_eq!(report["summary"]["definitionsAnalyzed"], 1, "{stderr}");
    assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
    assert_eq!(stderr.matches("module `./forward`").count(), 1, "{stderr}");
    stderr
}

/// Check module-attributed calls, independent generic calls, and repeated missing calls.
fn assert_partial_inline_counts(root: &std::path::Path, steps: &str, source: &str) {
    for (missing, extra, generic_count, module_calls) in [
        (false, "", 0, 0),
        (true, "", 0, 1),
        (true, "unknown.Given('other', () => work());", 1, 1),
        (
            true,
            "require('./forward').missingSuite(feature, () => {});",
            0,
            2,
        ),
    ] {
        let missing_call = if missing {
            "require('./forward').missingSuite(feature, () => {});"
        } else {
            ""
        };
        let stderr =
            partial_inline_stderr(root, steps, &format!("{source}\n{missing_call}\n{extra}"));
        if module_calls != 0 {
            assert!(
                stderr.contains(&format!("{module_calls} call(s) import")),
                "{stderr}"
            );
        }
        if generic_count == 0 {
            assert!(!stderr.contains("look like step registrations"), "{stderr}");
        } else {
            assert!(
                stderr.contains(&format!(
                    "{generic_count} call(s) look like step registrations"
                )),
                "{stderr}"
            );
        }
    }
}

/// Ordinary, shadowed, computed, and passed-registration calls retain their own diagnostics.
fn assert_partial_inline_other_calls(root: &std::path::Path, steps: &str, source: &str) {
    for other in [
        "require('./forward').enabled();",
        "function local(require) { require('./forward').missingSuite(feature, () => {}); }",
    ] {
        let stderr = partial_inline_stderr(root, steps, &format!("{source}\n{other}"));
        assert!(!stderr.contains("look like step registrations"), "{stderr}");
        assert!(!stderr.contains("call(s) import"), "{stderr}");
    }
    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!(
            "{source}\nconst key = 'missingSuite'; require('./forward')[key](feature, () => {{}});"
        ),
    );
    assert!(stderr.contains("look like step registrations"), "{stderr}");

    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\n(require('./forward')).missingSuite(feature, () => {{}});"),
    );
    assert!(stderr.contains("1 call(s) import"), "{stderr}");
    assert!(!stderr.contains("look like step registrations"), "{stderr}");

    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\nconst {{ Given }} = require('vitest-cucumber-plugin'); require('./forward').missingSuite(feature, Given);"),
    );
    assert!(stderr.contains("pass a step registration"), "{stderr}");
    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\nrequire('./forward').enabled(feature);"),
    );
    assert!(stderr.contains("look like step registrations"), "{stderr}");
}

/// Named omission, surviving export, and an unrelated member have distinct causes.
fn assert_partial_inline_named_causes(root: &std::path::Path, steps: &str, source: &str) {
    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("import {{ liveSuite }} from './forward';\n{source}\nrequire('./forward').missingSuite(feature, () => {{}});"),
    );
    assert!(stderr.contains("1 call(s) import"), "{stderr}");
    assert!(!stderr.contains("look like step registrations"), "{stderr}");

    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\nrequire('./forward').liveSuite(feature, async test => test('bad', steps => steps.given('late', () => work())));"),
    );
    assert!(!stderr.contains("call(s) import"), "{stderr}");
    assert!(stderr.contains("look like step registrations"), "{stderr}");

    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\nrequire('./forward').otherSuite(feature, () => {{}});"),
    );
    assert!(!stderr.contains("call(s) import"), "{stderr}");
    assert!(stderr.contains("look like step registrations"), "{stderr}");
}

/// Explicitly omitted names outrank callback shape; surviving names keep callback uncertainty.
fn assert_partial_inline_callback_forms(root: &std::path::Path, steps: &str, source: &str) {
    for call in [
        "const callback = providedCallback; require('./forward').missingSuite(feature, callback);",
        "require('./forward').missingSuite(feature);",
        "require('./forward').missingSuite();",
    ] {
        let stderr = partial_inline_stderr(root, steps, &format!("{source}\n{call}"));
        assert!(stderr.contains("1 call(s) import"), "{stderr}");
        assert!(!stderr.contains("look like step registrations"), "{stderr}");
    }
    for call in [
        "const callback = providedCallback; require('./forward').liveSuite(feature, callback);",
        "require('./forward').liveSuite(feature);",
        "const callback = providedCallback; require('./forward').otherSuite(feature, callback);",
        "require('./forward').otherSuite(feature);",
    ] {
        let stderr = partial_inline_stderr(root, steps, &format!("{source}\n{call}"));
        assert!(!stderr.contains("call(s) import"), "{stderr}");
        assert!(stderr.contains("look like step registrations"), "{stderr}");
    }
}

/// A separate live callback does not make the missing-only forwarder a usable namespace.
fn assert_missing_only_forward_with_live_callback(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
) {
    let forward = format!("forward.{extension}");
    let previous = std::fs::read_to_string(root.join(&forward)).unwrap();
    write(
        root,
        &forward,
        "export { defineFeature as missingSuite } from './barrel';",
    );
    let source = "const feature = require('jest-cucumber').loadFeature('login.feature');\nrequire('jest-cucumber').defineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));\nrequire('./forward').missingSuite(feature);";
    let stderr = partial_inline_stderr(root, steps, source);
    assert!(stderr.contains("1 call(s) import"), "{stderr}");
    assert!(!stderr.contains("look like step registrations"), "{stderr}");
    write(root, &forward, &previous);
}

/// Materializing the missing export restores the second definition and its finding.
fn assert_materialized_inline_module(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
    source: &str,
) {
    write(
        root,
        &format!("barrel.{extension}"),
        "export { defineFeature } from \"jest-cucumber\";",
    );
    write(
        root,
        steps,
        &format!("{source}\nrequire('./forward').missingSuite(feature, test => test('two', steps => steps.given('other', () => work())));"),
    );
    let stderr = assert_complete_handler_pair(root);
    assert!(!stderr.contains("module `./forward`"), "{stderr}");
    assert!(!stderr.contains("look like step registrations"), "{stderr}");
}

/// Verifies materialization restores two definitions, their handler finding and completeness.
fn assert_complete_handler_pair(root: &std::path::Path) -> String {
    let output = run_strict_changed(root);
    let stderr = checked_stderr(&output, 1);
    let report = summary(&output.stdout);
    assert_eq!(report["summary"]["definitionsAnalyzed"], 2, "{stderr}");
    assert_eq!(
        report["summary"]["byRule"]["duplicate-handler"], 1,
        "{stderr}"
    );
    assert_eq!(report["corpus"]["incomplete"], false, "{stderr}");
    stderr
}

/// A surviving callback export and a missing member from the same barrel retain distinct causes.
fn assert_inline_partial_attribution(root: &std::path::Path, steps: &str, extension: &str) {
    let forward = format!("forward.{extension}");
    let previous = std::fs::read_to_string(root.join(&forward)).unwrap();
    let partial_forward = "export { defineFeature as liveSuite } from 'jest-cucumber'; export { defineFeature as missingSuite } from './barrel';";
    write(root, &forward, partial_forward);
    let source = "const feature = require('jest-cucumber').loadFeature('login.feature');\nrequire('./forward').liveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));";
    assert_partial_inline_named_causes(root, steps, source);
    assert_partial_inline_callback_forms(root, steps, source);
    partial_reexports::assert_partial_reexport_boundaries(root, steps, extension, source);
    partial_reexports::assert_commonjs_named_omission_order(root, steps, extension, source);
    assert_missing_only_forward_with_live_callback(root, steps, extension);
    assert_partial_inline_counts(root, steps, source);
    assert_partial_inline_other_calls(root, steps, source);
    partial_reexports::assert_commonjs_local_aliases_uncertain(root, steps, extension);
    write(root, &forward, partial_forward);
    assert_materialized_inline_module(root, steps, extension, source);
    write(root, &forward, &previous);
}

/// A placeholder affects executed imports but not local or unrelated calls.
fn assert_inline_placeholder_cases(
    root: &std::path::Path,
    steps: &str,
    step: &str,
    call: &str,
) -> String {
    for other in [
        format!("function local(require) {{ {call} }}"),
        format!("require = fake; {call}"),
        "require('./forward');".to_owned(),
        "if (require('./forward').enabled) log();".to_owned(),
        "require('./forward').enabled();".to_owned(),
    ] {
        check_inline_registration(root, steps, &format!("{step} {other}"), None);
    }
    let source = format!("{step} {call}");
    check_inline_registration(root, steps, "require('jest-cucumber').defineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));", None);
    check_inline_registration(root, steps, &source, Some("Git link placeholder"));
    check_inline_registration(
        root,
        steps,
        &format!("{step} require('./forward')['defineFeature']();"),
        Some("Git link placeholder"),
    );
    source
}

/// Dynamic CommonJS and malformed module forms keep their independent diagnostics.
fn assert_inline_commonjs_cases(
    root: &std::path::Path,
    barrel: &str,
    steps: &str,
    step: &str,
    source: &str,
) {
    write(root, barrel, "module.exports = buildSteps();");
    for other in [
        "enabled()",
        "enabled('ready')",
        "loadFeature('login.feature')",
    ] {
        check_inline_registration(
            root,
            steps,
            &format!("{step} require('./forward').{other};"),
            None,
        );
    }
    check_inline_registration(
        root,
        steps,
        &format!("{step} require('./forward').defineFeature(feature, setup);"),
        Some("CommonJS form"),
    );
    check_inline_registration(root, steps, source, Some("CommonJS form"));
    check_inline_registration(
        root,
        steps,
        &format!("const options = {{}}; {source}"),
        Some("CommonJS form"),
    );
    write(root, barrel, "export const invalid = ;");
    check_inline_registration(root, steps, source, Some("syntax errors"));
}

/// Checks a final CLI report and the specific cause of any partial module.
fn check_inline_registration(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    reason: Option<&str>,
) {
    write(root, steps, source);
    let output = run_strict_changed(root);
    let stderr = checked_stderr(&output, if reason.is_some() { 2 } else { 0 });
    let report = summary(&output.stdout);
    assert_eq!(
        report["corpus"]["incomplete"],
        reason.is_some(),
        "{source}: {stderr}"
    );
    assert_eq!(
        report["summary"]["definitionsAnalyzed"], 1,
        "{source}: {stderr}"
    );
    assert_eq!(
        stderr.matches("module `./forward`").count(),
        usize::from(reason.is_some()),
        "{stderr}"
    );
    if let Some(reason) = reason {
        assert!(stderr.contains(reason), "{stderr}");
    }
}

/// Uses the same strict changed-file command for both registration controls.
fn run_strict_changed(root: &std::path::Path) -> std::process::Output {
    run_on(
        root,
        &[
            "--changed-since",
            "HEAD",
            "--reporters",
            "jsonl",
            "--fail-on-incomplete",
        ],
    )
}
