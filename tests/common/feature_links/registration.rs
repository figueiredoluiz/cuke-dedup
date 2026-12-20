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
