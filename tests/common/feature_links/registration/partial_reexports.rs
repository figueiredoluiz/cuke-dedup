use super::{partial_inline_stderr, write};

/// Explicit named omissions retain attribution; star-derived names and local overrides remain uncertain.
pub(super) fn assert_partial_reexport_boundaries(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
    source: &str,
) {
    let forward = format!("forward.{extension}");
    let middle_path = format!("middle.{extension}");
    let previous = std::fs::read_to_string(root.join(&forward)).unwrap();
    for case in [
        (
            true,
            "",
            "export { defineFeature as missingSuite } from './barrel';",
            false,
        ),
        (
            true,
            " export const missingSuite = () => {};",
            "export { defineFeature as missingSuite } from './barrel';",
            false,
        ),
        (
            false,
            "",
            "export * from './barrel'; export const defineFeature = () => {};",
            false,
        ),
        (false, "", "export * from './barrel';", false),
        (false, "", "export { defineFeature } from './barrel';", true),
    ] {
        assert_reexport_case(root, steps, source, &forward, &middle_path, case);
    }
    write(root, &forward, &previous);
}

/// CommonJS named assignments can be overwritten, so they cannot prove an omitted export.
pub(super) fn assert_commonjs_named_omission_uncertain(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
    source: &str,
) {
    let forward = format!("forward.{extension}");
    let previous = std::fs::read_to_string(root.join(&forward)).unwrap();
    for override_source in ["exports.missingSuite = () => {};", ""] {
        write(
            root,
            &forward,
            &format!("exports.liveSuite = require('jest-cucumber').defineFeature; exports.missingSuite = require('./barrel').defineFeature; {override_source}"),
        );
        let stderr = partial_inline_stderr(
            root,
            steps,
            &format!("{source}\nrequire('./forward').missingSuite(feature, () => {{}});"),
        );
        assert!(
            !stderr.contains("call(s) import"),
            "{override_source}: {stderr}"
        );
        assert!(
            stderr.contains("look like step registrations"),
            "{override_source}: {stderr}"
        );
    }
    write(root, &forward, &previous);
}

/// A CommonJS export of a local alias cannot prove that a missing name survives later writes.
pub(super) fn assert_commonjs_local_aliases_uncertain(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
) {
    let forward = format!("forward.{extension}");
    let source = "const feature = require('jest-cucumber').loadFeature('login.feature');\nrequire('jest-cucumber').defineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));\nrequire('./forward').missingSuite(feature, () => {});";
    for (assignment, override_source) in [
        ("exports.missingSuite = missing;", ""),
        (
            "exports.missingSuite = missing;",
            "exports.missingSuite = () => {};",
        ),
        ("module.exports = { missingSuite: missing };", ""),
        (
            "module.exports = { missingSuite: missing };",
            "exports.missingSuite = () => {};",
        ),
    ] {
        write(
            root,
            &forward,
            &format!(
                "import {{ defineFeature as missing }} from './barrel'; {assignment} {override_source}"
            ),
        );
        let stderr = partial_inline_stderr(root, steps, source);
        assert!(!stderr.contains("call(s) import"), "{assignment}: {stderr}");
        assert!(
            !stderr.contains("look like step registrations"),
            "{assignment}: {stderr}"
        );
    }
    write(
        root,
        &forward,
        "import { defineFeature as missing } from './barrel'; export { missing as missingSuite };",
    );
    let stderr = partial_inline_stderr(root, steps, source);
    assert!(stderr.contains("1 call(s) import"), "{stderr}");
    assert!(!stderr.contains("look like step registrations"), "{stderr}");
}

/// Checks one re-export route against the final CLI warning classes.
fn assert_reexport_case(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
    middle_path: &str,
    case: (bool, &str, &str, bool),
) {
    let (star, local_override, middle, attributed) = case;
    let route = if star {
        "export * from './middle';"
    } else {
        "export { defineFeature as missingSuite } from './middle';"
    };
    write(root, middle_path, middle);
    write(
        root,
        forward,
        &format!(
            "export {{ defineFeature as liveSuite }} from 'jest-cucumber'; {route}{local_override}"
        ),
    );
    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\nrequire('./forward').missingSuite(feature, () => {{}});"),
    );
    assert_eq!(
        stderr.contains("1 call(s) import"),
        attributed,
        "{middle}: {stderr}"
    );
    assert_eq!(
        stderr.contains("look like step registrations"),
        !attributed,
        "{middle}: {stderr}"
    );
    if star {
        assert!(
            stderr.contains("module `./forward` could not be resolved statically"),
            "{middle}: {stderr}"
        );
    }
}
