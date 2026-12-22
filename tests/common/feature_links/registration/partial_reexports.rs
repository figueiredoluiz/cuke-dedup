use super::{partial_inline_stderr, write};

type ReexportCase = (bool, &'static str, &'static str, bool);

/// Runtime precedence, uncertainty and stable omission outcomes shared by JavaScript and TypeScript.
const REEXPORT_CASES: &[ReexportCase] = &[
    (
        true,
        " export const /* runtime name */ missingSuite = () => {};",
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
    (
        true,
        " export function missingSuite() {}",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " export class missingSuite {}",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " const local = () => {}; export { local as missingSuite };",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " exports.missingSuite = () => {};",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " exports.missingSuite ??= require('jest-cucumber').defineFeature;",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " if (flag) exports.missingSuite ||= require('jest-cucumber').defineFeature;",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " exports[key] &&= require('jest-cucumber').defineFeature;",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " function later() { exports.missingSuite ??= require('jest-cucumber').defineFeature; }",
        "export { defineFeature as missingSuite } from './barrel';",
        true,
    ),
    (
        true,
        " export * from './other';",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " const x = 1; export { x as \"missingSuite\" };",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        "",
        "export { defineFeature as missingSuite } from './barrel'; exports.missingSuite = () => {};",
        false,
    ),
    (
        true,
        " const x = 1; export { x as \"missing\\u0053uite\" };",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        " const x = 1; export { x as missing\\u0053uite };",
        "export { defineFeature as missingSuite } from './barrel';",
        false,
    ),
    (
        true,
        "",
        "export { defineFeature as \"missingSuite\" } from './barrel';",
        true,
    ),
    (
        true,
        "",
        "export * from './chain'; export const missingSuite = () => {};",
        false,
    ),
    (
        true,
        "",
        "export * from './barrel'; export const { missingSuite } = source;",
        false,
    ),
    (
        true,
        "",
        "export { defineFeature as missingSuite } from './barrel';",
        true,
    ),
    (
        true,
        " export const otherSuite = () => {};",
        "export { defineFeature as missingSuite } from './barrel';",
        true,
    ),
    (
        true,
        " export default function missingSuite() {}",
        "export { defineFeature as missingSuite } from './barrel';",
        true,
    ),
    (true, "", "export * from './chain';", true),
];

/// Stable named omissions remain available in both grammars; single-star proof is JavaScript-only.
pub(super) fn assert_partial_reexport_boundaries(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
    source: &str,
) {
    let forward = format!("forward.{extension}");
    let middle_path = format!("middle.{extension}");
    let previous = std::fs::read_to_string(root.join(&forward)).unwrap();
    write(
        root,
        &format!("other.{extension}"),
        "export const missingSuite = () => {};",
    );
    write(
        root,
        &format!("chain.{extension}"),
        "export { defineFeature as missingSuite } from './barrel';",
    );
    for &(star, local_override, middle, attributed) in REEXPORT_CASES {
        let attributed = attributed && (extension == "js" || !star);
        assert_reexport_case(
            root,
            steps,
            source,
            &forward,
            &middle_path,
            (star, local_override, middle, attributed),
        );
    }
    if extension == "ts" {
        assert_ts_reexport_cases(root, steps, source, &forward, &middle_path);
    }
    assert_materialized_star(root, steps, extension, source, &forward, &middle_path);
    if extension == "js" {
        assert_cross_language_star_is_uncertain(root, steps, source, &forward);
    }
    write(root, &forward, &previous);
}

/// A JavaScript star cannot use a TypeScript child's omission without type provenance.
fn assert_cross_language_star_is_uncertain(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
) {
    write(
        root,
        "typed.ts",
        "export { defineFeature as missingSuite } from './barrel';",
    );
    write(
        root,
        forward,
        "export { defineFeature as liveSuite } from 'jest-cucumber'; export * from './typed';",
    );
    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\nrequire('./forward').missingSuite(feature, () => {{}});"),
    );
    assert!(!stderr.contains("1 call(s) import"), "{stderr}");
    assert!(stderr.contains("look like step registrations"), "{stderr}");
    std::fs::remove_file(root.join("typed.ts")).unwrap();
}

/// TypeScript star omissions remain generic until local type-only aliases have provenance.
fn assert_ts_reexport_cases(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
    middle: &str,
) {
    for declaration in [
        " export interface missingSuite { value: string }",
        " export enum missingSuite { A }",
        " export namespace missingSuite { export const value = 1; }",
        " interface Missing {} export { Missing as missingSuite };",
        " export abstract class missingSuite {}",
        " export = Missing;",
    ] {
        assert_reexport_case(
            root,
            steps,
            source,
            forward,
            middle,
            (
                true,
                declaration,
                "export { defineFeature as missingSuite } from './barrel';",
                false,
            ),
        );
    }
    assert_reexport_case(
        root,
        steps,
        source,
        forward,
        middle,
        (
            true,
            " type Missing = () => void; export type { Missing as missingSuite };",
            "export { defineFeature as missingSuite } from './barrel';",
            false,
        ),
    );
}

/// A materialized child supplies a registration through both star edges without an omission warning.
fn assert_materialized_star(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
    source: &str,
    forward: &str,
    middle: &str,
) {
    let barrel = format!("barrel.{extension}");
    let previous = std::fs::read_to_string(root.join(&barrel)).unwrap();
    write(root, middle, "export * from './chain';");
    write(
        root,
        forward,
        "export { defineFeature as liveSuite } from 'jest-cucumber'; export * from './middle';",
    );
    super::assert_materialized_inline_module(root, steps, extension, source);
    write(root, &barrel, &previous);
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
        "{local_override}: {middle}: {stderr}"
    );
    assert_eq!(
        stderr.contains("look like step registrations"),
        !attributed,
        "{local_override}: {middle}: {stderr}"
    );
    if star && !attributed {
        assert!(
            stderr.contains("module `./forward` could not be resolved statically"),
            "{local_override}: {middle}: {stderr}"
        );
    }
}
