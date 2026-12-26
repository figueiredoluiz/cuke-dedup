use super::super::write;
use super::{assert_reexport_case, StarCase};

const NAMED_FORWARD: &str = "export { defineFeature as missingSuite } from './barrel';";

const LOCAL_DECLARATIONS: &[(&str, bool)] = &[
    (" export interface missingSuite { value: string }", true),
    (" export type missingSuite = { value: string };", true),
    (" export enum missingSuite { A }", false),
    (
        " export namespace missingSuite { export const value = 1; }",
        false,
    ),
    (
        " interface Missing {} export { Missing as missingSuite };",
        false,
    ),
    (" export abstract class missingSuite {}", false),
    (" export = Missing;", false),
    (
        " type Missing = () => void; export type { Missing as missingSuite };",
        true,
    ),
    (
        " import type { Missing } from './types'; export type { Missing as missingSuite };",
        true,
    ),
];

const STAR_OUTCOMES: &[StarCase] = &[
    ("single star", "", NAMED_FORWARD, true),
    ("chained star", "", "export * from './chain';", true),
    (
        "unrelated value",
        " export const other = 1;",
        NAMED_FORWARD,
        true,
    ),
    (
        "explicit type alias",
        " type Missing = () => void; export type { Missing as missingSuite };",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased CommonJS type name",
        " type exports = unknown; export type { exports as missingSuite };",
        NAMED_FORWARD,
        true,
    ),
    (
        "runtime value",
        " export const missingSuite = () => {};",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime alias",
        " const local = () => {}; export { local as missingSuite };",
        NAMED_FORWARD,
        false,
    ),
    (
        "merged value",
        " export interface missingSuite {} export class missingSuite {}",
        NAMED_FORWARD,
        false,
    ),
    (
        "unmarked type alias",
        " interface Missing {} export { Missing as missingSuite };",
        NAMED_FORWARD,
        false,
    ),
    (
        "multiple stars",
        " export * from './other';",
        NAMED_FORWARD,
        false,
    ),
];

/// Checks TypeScript star omissions, runtime overrides, and conservative fallback in final CLI output.
pub(super) fn assert_cases(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
    middle: &str,
) {
    assert_local_declarations(root, steps, source, forward, middle);
    super::assert_star_outcomes(root, steps, source, forward, middle, STAR_OUTCOMES);
    super::assert_cross_language_star_is_uncertain(
        root,
        steps,
        source,
        forward,
        "typed-child.js",
        "typed-child",
    );
}

/// Checks erased declarations and proven runtime names beside a star route.
fn assert_local_declarations(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
    middle: &str,
) {
    write(
        root,
        "types.ts",
        "export interface Missing { value: string }",
    );
    for &(declaration, attributed) in LOCAL_DECLARATIONS {
        assert_reexport_case(
            root,
            steps,
            source,
            forward,
            middle,
            (true, declaration, NAMED_FORWARD, attributed),
        );
    }
    std::fs::remove_file(root.join("types.ts")).unwrap();
}
