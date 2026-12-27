use super::{
    assert_complete_handler_pair, checked_stderr, fixture_git_stdout, init_repository,
    run_strict_changed, stage_link, summary, write, READY_FEATURE,
};

/// Only a surviving ordered named edge attributes an exact omitted registration.
#[test]
fn commonjs_ordered_named_omissions() {
    for extension in ["js", "ts", "cts"] {
        for (source, exact) in [
            ("module.exports.suite = require('./barrel').defineFeature;", true),
            ("exports.suite = require('./barrel').defineFeature;", true),
            ("module.exports = {}; module.exports.suite = require('./barrel').defineFeature;", true),
            ("module.exports.suite = () => {}; module.exports.suite = require('./barrel').defineFeature;", true),
            ("module.exports.suite = require('./barrel').defineFeature; module.exports.suite = () => {};", false),
            ("module.exports.suite = require('./barrel').defineFeature; module.exports = {};", false),
            ("module.exports = {}; exports.suite = require('./barrel').defineFeature;", false),
            ("if (flag) module.exports.suite = require('./barrel').defineFeature;", false),
            ("module.exports[key] = require('./barrel').defineFeature;", false),
        ] {
            assert_named_case(extension, source, exact);
        }
    }
}

/// A materialized named route must still produce the same real handler finding.
fn assert_named_case(extension: &str, source: &str, exact: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let barrel = format!("barrel.{extension}");
    write(root, "login.feature", READY_FEATURE);
    write(root, &barrel, "module.exports = require('jest-cucumber');");
    write(root, &format!("forward.{extension}"), source);
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, &barrel);
    write(root, &format!("steps.{extension}"), "const feature = require('jest-cucumber').loadFeature('login.feature'); require('./forward').suite(feature, test => test('one', steps => { steps.given('ready', () => work()); steps.given('other', () => work()); }));");
    let output = run_strict_changed(root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.contains("1 call(s) import"),
        exact,
        "{source}: {stderr}"
    );
    assert_eq!(
        summary(&output.stdout)["summary"]["definitionsAnalyzed"],
        0,
        "{stderr}"
    );
    if exact {
        checked_stderr(&output, 2);
        write(
            root,
            &barrel,
            "module.exports = require('jest-cucumber');
",
        );
        assert_complete_handler_pair(root);
    }
}
