use super::{assert_source, fixture, select_steps, summary, write, CALLBACK, FORWARD};

/// Common required-load forms and the unreferenced control, reused with and without callback evidence.
const IMPORT_LOAD_CASES: [(&str, bool); 4] = [
    ("", false),
    ("import './skipped';", true),
    ("import {} from './skipped';", true),
    ("import './middle';", true),
];

/// Required dependency loads retain link diagnostics without transferring export authority.
#[test]
fn callback_required_dependency_link_completeness() {
    for extension in ["js", "ts"] {
        let dir = dependency_fixture(extension);
        let root = dir.path();
        let mut loads = vec![
            ("", false),
            ("require('./skipped');", true),
            ("import './skipped';", true),
            ("require('./middle');", true),
            (
                "{ const require = () => ({}); require('./skipped'); }",
                false,
            ),
        ];
        if extension == "ts" {
            loads.extend([
                ("import type {} from './skipped';", false),
                ("import side = require('./skipped');", true),
            ]);
        }
        for (load, required) in loads {
            assert_dependency_source(root, extension, load, required, false, true);
        }
    }
}

/// Bare consumer imports retain required-load diagnostics and cannot suppress independent inline findings.
#[test]
fn callback_consumer_bare_link_completeness() {
    for extension in ["js", "ts"] {
        let dir = dependency_fixture(extension);
        let mut loads = IMPORT_LOAD_CASES.to_vec();
        loads.push(("import './skipped'; require('./skipped').ordinary();", true));
        if extension == "ts" {
            loads.push(("import type {} from './skipped';", false));
        }
        for (load, required) in loads {
            assert_dependency_source(dir.path(), extension, load, required, true, true);
        }
    }
}

/// Required imports keep completeness diagnostics even when the loading file contains no callback evidence.
#[test]
fn required_imports_without_callback_evidence() {
    for extension in ["js", "ts"] {
        let dir = dependency_fixture(extension);
        let mut loads = IMPORT_LOAD_CASES.to_vec();
        loads.extend([
            ("require('./skipped');", false),
            ("require('./middle');", false),
            ("require('./skipped').ordinary();", false),
            (
                "const key = 'ordinary'; require('./skipped')[key]();",
                false,
            ),
            ("import './skipped'; require('./skipped').ordinary();", true),
            ("(require('./skipped'));", false),
            ("function require() {} require('./skipped');", false),
        ]);
        if extension == "ts" {
            loads.extend([
                ("import type {} from './skipped';", false),
                ("import {type Absent} from './skipped';", false),
                ("import unused = require('./skipped');", true),
                (
                    "function require() {} import unused = require('./skipped');",
                    false,
                ),
                (
                    "declare namespace Hidden { import unused = require('./skipped'); }",
                    false,
                ),
                (
                    "declare namespace Hidden { import unused = require('./skipped'); } import './skipped';",
                    true,
                ),
                (
                    "import './skipped'; declare namespace Hidden { import unused = require('./skipped'); }",
                    true,
                ),
                (
                    "namespace Visible { const unused = require('./skipped'); }",
                    true,
                ),
                ("require('./skipped') as unknown;", false),
            ]);
        }
        for (load, required) in loads {
            assert_dependency_source(dir.path(), extension, load, required, true, false);
        }
    }
}

/// Callback-free imports preserve resource refusal and operational read errors beside independent findings.
#[test]
fn required_imports_without_callbacks_preserve_refusal() {
    use super::super::super::{checked_stderr, run_strict_changed};
    for extension in ["js", "ts"] {
        let dir = dependency_fixture(extension);
        let root = dir.path();
        write(root, ".gitignore", "node_modules/\n");
        for load in [
            "import './node_modules/refused';",
            "import {} from './node_modules/refused';",
        ] {
            for refused in [false, true] {
                let mut dependency = "module.exports = {};".to_owned();
                if refused {
                    dependency.push_str(&" ".repeat(8 * 1024 * 1024));
                }
                write(
                    root,
                    &format!("node_modules/refused.{extension}"),
                    &dependency,
                );
                write_dependency_consumer(root, extension, load, false);
                let output = run_strict_changed(root);
                let stderr = checked_stderr(&output, if refused { 2 } else { 1 });
                let report = summary(&output.stdout);
                assert_eq!(report["corpus"]["incomplete"], refused, "{load}: {stderr}");
                assert_eq!(report["summary"]["definitionsAnalyzed"], 2);
                assert_eq!(report["summary"]["byRule"]["duplicate-handler"], 1);
                assert_eq!(stderr.contains("input limit"), refused, "{load}: {stderr}");
            }
            #[cfg(unix)]
            assert_unreadable_callback_free_load(root, extension);
        }
    }
}

/// Required unreadable sources remain fatal and restore their permissions after the check.
#[cfg(unix)]
fn assert_unreadable_callback_free_load(root: &std::path::Path, extension: &str) {
    use std::os::unix::fs::PermissionsExt;
    write(
        root,
        &format!("node_modules/refused.{extension}"),
        "module.exports = {};",
    );
    let path = root.join(format!("node_modules/refused.{extension}"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let output = super::run_on(root, &["--reporters", "jsonl"]);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("failed to read"), "{stderr}");
    assert!(stderr.contains(&format!("refused.{extension}")), "{stderr}");
}

/// Builds indexed placeholder metadata without selecting its source for extraction.
fn dependency_fixture(extension: &str) -> tempfile::TempDir {
    use super::super::super::{fixture_git_stdout, init_repository, stage_link};
    let dir = fixture(extension);
    let root = dir.path();
    select_steps(root, extension);
    write(
        root,
        &format!("target.{extension}"),
        "module.exports = {ordinary() {}};",
    );
    write(
        root,
        &format!("skipped.{extension}"),
        &format!("target.{extension}"),
    );
    write(
        root,
        &format!("middle.{extension}"),
        "require('./skipped'); module.exports = {};",
    );
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, &format!("skipped.{extension}"));
    dir
}

/// Checks strict completeness and retained handler findings for both source states.
fn assert_dependency_source(
    root: &std::path::Path,
    extension: &str,
    load: &str,
    required: bool,
    consumer: bool,
    callbacks: bool,
) {
    use super::super::super::{checked_stderr, run_strict_changed};
    write(
        root,
        &format!("forward.{extension}"),
        &format!("\n\n{} {FORWARD}", if consumer { "" } else { load }),
    );
    for materialized in [false, true] {
        write(
            root,
            &format!("skipped.{extension}"),
            if materialized {
                "module.exports = {ordinary() {}};"
            } else if extension == "js" {
                "target.js"
            } else {
                "target.ts"
            },
        );
        let incomplete = required && !materialized;
        write_dependency_consumer(root, extension, if consumer { load } else { "" }, callbacks);
        let output = run_strict_changed(root);
        let stderr = checked_stderr(&output, if incomplete { 2 } else { 1 });
        let report = summary(&output.stdout);
        assert_eq!(
            report["corpus"]["incomplete"], incomplete,
            "{load}: {stderr}"
        );
        assert_eq!(
            report["summary"]["definitionsAnalyzed"], 2,
            "{load}: {stderr}"
        );
        assert_eq!(
            report["summary"]["byRule"]["duplicate-handler"], 1,
            "{load}"
        );
        assert_eq!(
            stderr.contains("Git link placeholder"),
            incomplete,
            "{load}: {stderr}"
        );
    }
}

/// Keeps independent classic findings separate from the callback-free loading source.
fn write_dependency_consumer(root: &std::path::Path, extension: &str, load: &str, callbacks: bool) {
    let source = if callbacks {
        format!("{load} const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});")
    } else {
        write(
            root,
            ".cuke-dedup.json",
            &format!(r#"{{"definitions":["steps.{extension}","independent.{extension}"]}}"#),
        );
        write(root, &format!("independent.{extension}"), "const {Given} = require('@cucumber/cucumber'); Given('ready', () => work()); Given('other', () => work());");
        load.to_owned()
    };
    write(
        root,
        &format!("steps.{extension}"),
        &format!("\n\n{source}"),
    );
}

/// Only an available CommonJS loader may contribute import-equals initializer effects.
#[test]
fn callback_import_equals_loader_provenance() {
    let dir = fixture("ts");
    select_steps(dir.path(), "ts");
    for (side, shadow, load, expected) in [
        (
            "module.exports = {};",
            "",
            "import side = require('./side');",
            2,
        ),
        (
            "require('jest-cucumber').defineFeature = () => {};",
            "",
            "import side = require('./side');",
            0,
        ),
        (
            "require('jest-cucumber').defineFeature = () => {};",
            "function require() { return {}; }",
            "import side = require('./side');",
            2,
        ),
        (
            "require('jest-cucumber').defineFeature = () => {};",
            "function unrelated(require) {}",
            "import side = require('./side');",
            0,
        ),
        (
            "require('jest-cucumber').defineFeature = () => {};",
            "function require() { return {}; }",
            "import './side';",
            0,
        ),
    ] {
        write(dir.path(), "side.ts", side);
        assert_source(dir.path(), "ts", &format!("import * as api from './forward'; {load} {shadow} const feature = api.loadFeature('login.feature'); api.defineFeature({CALLBACK});"), expected);
    }
    assert_source(dir.path(), "ts", &format!("import {{loadFeature}} from './forward'; import api = require('jest-cucumber'); function require() {{ return {{}}; }} const feature = loadFeature('login.feature'); api.defineFeature({CALLBACK});"), 0);
}
