use super::partial_reexports::{assert_star_outcomes, StarCase};
use super::{fixture_git_stdout, init_repository, stage_link, write, READY_FEATURE};

const NAMED_FORWARD: &str = "export { defineFeature as missingSuite } from './barrel';";

const STAR_OUTCOMES: &[StarCase] = &[
    ("single star", "", NAMED_FORWARD, true),
    ("chained star", "", "export * from './chain';", true),
    (
        "unrelated JSX",
        " export const view = <div />;",
        NAMED_FORWARD,
        true,
    ),
    (
        "runtime component tag",
        " const Exports = () => null; export const view = <Exports />;",
        NAMED_FORWARD,
        true,
    ),
    (
        "intrinsic JSX exports tag",
        " export const view = <exports />;",
        NAMED_FORWARD,
        true,
    ),
    (
        "intrinsic JSX module tag",
        " export const view = <module />;",
        NAMED_FORWARD,
        true,
    ),
    (
        "intrinsic JSX opening and closing tags",
        " export const view = <exports></exports>;",
        NAMED_FORWARD,
        true,
    ),
    (
        "static JSX attribute name",
        " export const view = <div exports={value} />;",
        NAMED_FORWARD,
        true,
    ),
    (
        "static JSX namespace tag",
        " export const view = <exports:widget />;",
        NAMED_FORWARD,
        true,
    ),
    (
        "static JSX namespace attribute",
        " export const view = <div exports:widget={value} />;",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased interface named require",
        " export interface require { value: string }",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased type query",
        " type T = typeof exports;",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased assertion type",
        " type exports = number; export const view = 1 as exports;",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased assertion type query",
        " export const view = 1 as typeof exports;",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased assertion object type",
        " export const view = {} as { exports: number };",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased satisfies object type",
        " export const view = {} satisfies { exports: number };",
        NAMED_FORWARD,
        true,
    ),
    (
        "erased interface",
        " export interface missingSuite { value: string }",
        NAMED_FORWARD,
        true,
    ),
    (
        "explicit type export",
        " type Missing = () => void; export type { Missing as missingSuite };",
        NAMED_FORWARD,
        true,
    ),
    (
        "runtime JSX override",
        " export const missingSuite = <div />;",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime function override",
        " export function missingSuite() {}",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime JSX export write",
        " export const view = <div>{exports.missingSuite = () => {}}</div>;",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime JSX spread of exports",
        " export const view = <div {...exports} />;",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime JSX attribute value",
        " export const view = <div exports={exports} />;",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime JSX namespace attribute value",
        " export const view = <div exports:widget={exports} />;",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime JSX member tag",
        " export const view = <exports.widget />;",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime exports alias",
        " const alias = exports; alias.missingSuite = () => {};",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime assertion operand",
        " const alias = exports as object; alias.missingSuite = () => {};",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime satisfies operand",
        " const alias = exports satisfies { value: number }; alias.missingSuite = () => {};",
        NAMED_FORWARD,
        false,
    ),
    (
        "runtime class heritage",
        " class Derived extends exports.Base {}",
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

/// Checks final CLI attribution and contrary outcomes through the TSX adapter and grammar.
#[test]
fn tsx_star_omissions_preserve_runtime_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "login.feature", READY_FEATURE);
    write(
        root,
        "barrel.tsx",
        "export { defineFeature as liveSuite, loadFeature } from 'jest-cucumber';",
    );
    write(root, "forward.tsx", "export * from './barrel';");
    write(root, "chain.tsx", NAMED_FORWARD);
    write(root, "other.tsx", "export const missingSuite = () => {};");
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "barrel.tsx");
    let steps = "steps.tsx";
    let source = "const feature = require('jest-cucumber').loadFeature('login.feature');\nrequire('jest-cucumber').defineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));";
    assert_star_outcomes(
        root,
        steps,
        source,
        "forward.tsx",
        "middle.tsx",
        STAR_OUTCOMES,
    );
    write(root, "forward.tsx", "export * from './middle';");
    write(root, "middle.tsx", "export * from './chain';");
    super::assert_materialized_inline_module(root, steps, "tsx", source);
    assert_cross_grammar_routes();
}

/// Mixed grammars withhold omission proof but retain materialized registrations.
fn assert_cross_grammar_routes() {
    for (parent, child) in [("tsx", "ts"), ("ts", "tsx"), ("tsx", "js"), ("js", "tsx")] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let barrel = format!("barrel.{parent}");
        let forward = format!("forward.{parent}");
        let child_name = format!("child.{child}");
        let steps = format!("steps.{parent}");
        write(root, "login.feature", READY_FEATURE);
        write(
            root,
            &barrel,
            "export { defineFeature } from 'jest-cucumber';",
        );
        write(
            root,
            &forward,
            &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber'; export * from './{child_name}';"),
        );
        write(
            root,
            &child_name,
            &format!("export {{ defineFeature as missingSuite }} from './{barrel}';"),
        );
        init_repository(root);
        fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
        stage_link(root, &barrel);
        let source = "const feature = require('jest-cucumber').loadFeature('login.feature');\nrequire('jest-cucumber').defineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));\nrequire('./forward').missingSuite(feature, () => {});";
        let stderr = super::partial_inline_stderr(root, &steps, source);
        assert!(
            !stderr.contains("1 call(s) import"),
            "{parent}/{child}: {stderr}"
        );
        assert!(
            stderr.contains("look like step registrations"),
            "{parent}/{child}: {stderr}"
        );
        super::assert_materialized_inline_module(root, &steps, parent, source);
    }
}

/// The TSX-specific walk preserves current JavaScript and TypeScript outcomes.
#[test]
fn non_tsx_star_routes_preserve_current_outcomes() {
    for (extension, local, attributed) in [
        ("js", " export const view = <exports />;", false),
        ("jsx", " export const view = <exports />;", false),
        ("ts", " type T = typeof exports;", true),
        ("ts", " interface require { value: string }", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let barrel = format!("barrel.{extension}");
        write(root, "login.feature", READY_FEATURE);
        write(
            root,
            &barrel,
            "export { defineFeature as liveSuite, loadFeature } from 'jest-cucumber';",
        );
        init_repository(root);
        fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
        stage_link(root, &barrel);
        let source = "const feature = require('jest-cucumber').loadFeature('login.feature');\nrequire('jest-cucumber').defineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));";
        assert_star_outcomes(
            root,
            &format!("steps.{extension}"),
            source,
            &format!("forward.{extension}"),
            &format!("middle.{extension}"),
            &[
                ("ordinary star retains attribution", "", NAMED_FORWARD, true),
                (
                    "current dialect outcome is preserved",
                    local,
                    NAMED_FORWARD,
                    attributed,
                ),
            ],
        );
    }
}
