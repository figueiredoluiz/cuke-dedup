use super::READY_FEATURE;
use super::{fixture_git_stdout, init_repository, run_strict_changed, stage_link, summary, write};

type Case = (
    &'static str,
    &'static str,
    &'static str,
    i32,
    u64,
    bool,
    usize,
);

const STEPS: &str = "const { loadFeature } = require('jest-cucumber');\nconst feature = loadFeature('login.feature');\nrequire('./forward.cjs').liveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nrequire('./forward.cjs').missingSuite(feature, test => test('two', steps => steps.given('other', () => work())));";
const BARREL_WITHOUT_NAME: &str =
    "export { defineFeature as liveSuite, loadFeature } from 'jest-cucumber';";
const BARREL_WITH_NAME: &str = "export { defineFeature, loadFeature } from 'jest-cucumber';";

const CASES: &[Case] = &[
    (
        "direct external registration",
        "export { defineFeature as missingSuite } from 'jest-cucumber';",
        BARREL_WITHOUT_NAME,
        1,
        2,
        false,
        0,
    ),
    (
        "named omission",
        "export { defineFeature as missingSuite } from './barrel.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "single star omission",
        "export * from './middle.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "chained star omission",
        "export * from './chain.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "ambient star is not a runtime export",
        "declare module 'virtual' { export * from './middle.cjs'; }",
        BARREL_WITHOUT_NAME,
        2,
        1,
        false,
        2,
    ),
    (
        "erased type alias",
        "export * from './middle.cjs'; type Missing = () => void; export type { Missing as missingSuite };",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased CommonJS type name",
        "export * from './middle.cjs'; type exports = unknown; export type { exports as missingSuite };",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased interface property",
        "export * from './middle.cjs'; interface exports { module: string }",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased imported type",
        "export * from './middle.cjs'; import type { exports } from './type-source.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased ambient declaration",
        "export * from './middle.cjs'; declare const exports: unknown;",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased type annotation",
        "export * from './middle.cjs'; type exports = unknown; const local: exports = undefined;",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased type parameter",
        "export * from './middle.cjs'; function identity<exports>(value: exports): exports { return value; }",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased type argument",
        "export * from './middle.cjs'; type exports = unknown; function identity<T>(value: T): T { return value; } identity<exports>(undefined);",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased as assertion",
        "export * from './middle.cjs'; type exports = unknown; const probe = null as exports;",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased satisfies assertion",
        "export * from './middle.cjs'; type exports = unknown; const probe = null satisfies exports;",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased angle assertion",
        "export * from './middle.cjs'; type exports = unknown; const probe = <exports>null;",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased object assertion",
        "export * from './middle.cjs'; const probe = null as { exports: unknown };",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased implements name",
        "export * from './middle.cjs'; interface exports {} class Probe implements exports {}",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "runtime eval inside assertion",
        "export * from './middle.cjs'; eval('void 0') as unknown;",
        BARREL_WITHOUT_NAME,
        2,
        1,
        false,
        1,
    ),
    (
        "erased import specifier",
        "export * from './middle.cjs'; import { type exports } from './type-source.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "erased export specifier",
        "export * from './middle.cjs'; export { type exports as missingSuite } from './type-source.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        true,
        0,
    ),
    (
        "CommonJS write before star",
        "exports.missingSuite = () => {}; export * from './middle.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        false,
        1,
    ),
    (
        "CommonJS replacement after star",
        "export * from './middle.cjs'; module.exports = { liveSuite: require('jest-cucumber').defineFeature, missingSuite: () => {} };",
        BARREL_WITHOUT_NAME,
        2,
        1,
        false,
        1,
    ),
    (
        "multiple star sources",
        "export * from './middle.cjs'; export * from './other.cjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        false,
        1,
    ),
    (
        "mixed-grammar source",
        "export * from './middle.mjs';",
        BARREL_WITHOUT_NAME,
        2,
        1,
        false,
        1,
    ),
    (
        "named materialized registration",
        "export { defineFeature as missingSuite } from './barrel.cjs';",
        BARREL_WITH_NAME,
        1,
        2,
        false,
        0,
    ),
    (
        "materialized registration",
        "export * from './middle.cjs';",
        BARREL_WITH_NAME,
        1,
        2,
        false,
        0,
    ),
];

/// A CommonJS-emitted TypeScript entrypoint keeps known definitions and attributes proven omissions.
#[test]
fn cts_registration_entrypoints_preserve_final_outcomes() {
    let mut failures = Vec::new();
    for &(label, forward, barrel, status, definitions, attributed, generic_calls) in CASES {
        let incomplete = attributed || generic_calls > 0;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_cts_fixture(root, label, forward, barrel);
        let output = run_strict_changed(root);
        let stderr = std::str::from_utf8(&output.stderr).unwrap();
        let report = summary(&output.stdout);
        let has_duplicate_handler = report["summary"]["byRule"]["duplicate-handler"] == 1;
        let actual = (
            output.status.code(),
            report["summary"]["definitionsAnalyzed"].as_u64(),
            stderr.contains("1 call(s) import"),
            report["corpus"]["incomplete"].as_bool(),
            generic_call_count_matches(stderr, generic_calls),
            has_duplicate_handler,
        );
        let expected = (
            Some(status),
            Some(definitions),
            attributed,
            Some(incomplete),
            true,
            status == 1,
        );
        if actual != expected {
            failures.push(format!(
                "{label}: expected {expected:?}, got {actual:?}; {stderr}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Checks the exact generic call count, including its complete absence when none are expected.
fn generic_call_count_matches(stderr: &str, expected: usize) -> bool {
    if expected == 0 {
        return !stderr.contains("look like step registrations");
    }
    stderr.contains(&format!(
        "unresolved step-registration calls: {expected} call(s) look like step registrations"
    ))
}

/// Supplies one placeholder or materialized CommonJS-emitted export graph.
fn write_cts_fixture(root: &std::path::Path, label: &str, forward: &str, barrel: &str) {
    write(root, "login.feature", READY_FEATURE);
    write(root, "barrel.cts", BARREL_WITHOUT_NAME);
    write(
        root,
        "middle.cts",
        "export { defineFeature as missingSuite } from './barrel.cjs';",
    );
    write(root, "chain.cts", "export * from './middle.cjs';");
    write(root, "other.cts", "export const helper = () => {};");
    write(root, "type-source.cts", "export type exports = unknown;");
    if label == "mixed-grammar source" {
        write(
            root,
            "middle.mjs",
            "export { defineFeature as missingSuite } from './barrel.cjs';",
        );
    }
    write(
        root,
        "forward.cts",
        &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber'; {forward}"),
    );
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "barrel.cts");
    write(root, "barrel.cts", barrel);
    write(root, "steps.cts", STEPS);
}
