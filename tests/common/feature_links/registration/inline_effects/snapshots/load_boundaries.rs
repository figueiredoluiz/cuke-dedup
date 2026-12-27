use super::{assert_source, fixture, select_steps, summary, write, CALLBACK, FORWARD};

/// Required dependency loads retain link diagnostics without transferring export authority.
#[test]
fn callback_required_dependency_link_completeness() {
    use super::super::super::{fixture_git_stdout, init_repository, stage_link};
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        select_steps(root, extension);
        write(root, &format!("target.{extension}"), "module.exports = {};");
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
            assert_dependency_source(root, extension, load, required);
        }
    }
}

/// Checks strict completeness and retained handler findings for both source states.
fn assert_dependency_source(root: &std::path::Path, extension: &str, load: &str, required: bool) {
    use super::super::super::{checked_stderr, run_strict_changed};
    write(
        root,
        &format!("forward.{extension}"),
        &format!("{load} {FORWARD}"),
    );
    for materialized in [false, true] {
        write(
            root,
            &format!("skipped.{extension}"),
            if materialized {
                "module.exports = {};"
            } else if extension == "js" {
                "target.js"
            } else {
                "target.ts"
            },
        );
        let incomplete = required && !materialized;
        write(root, &format!("steps.{extension}"), &format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"));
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
