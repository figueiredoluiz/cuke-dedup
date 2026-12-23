use super::READY_FEATURE;
use super::{fixture_git_stdout, init_repository, run_strict_changed, stage_link, summary, write};

type Case = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    i32,
    bool,
    u64,
    bool,
);

const BARREL_WITHOUT_NAME: &str =
    "export { defineFeature as liveSuite, loadFeature } from 'jest-cucumber';";
const BARREL_WITH_NAME: &str = "export { defineFeature, loadFeature } from 'jest-cucumber';";
const STEPS: &str = "import { loadFeature } from 'jest-cucumber';\nimport { liveSuite, missingSuite } from './forward.mjs';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nmissingSuite(feature, test => test('two', steps => steps.given('other', () => work())));";
const ALIASED_STEPS: &str = "import { loadFeature } from 'jest-cucumber';\nimport { liveSuite, missingSuite as invokeMissing } from './forward.mjs';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\ninvokeMissing(feature, test => test('two', steps => steps.given('other', () => work())));";
const TYPE_ONLY_STEPS: &str = "import { loadFeature } from 'jest-cucumber';\nimport { liveSuite, type missingSuite } from './forward.mjs';\nconst feature = loadFeature('login.feature');\nconst missingSuite = () => {};\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nmissingSuite(feature);";
const SHADOWED_STEPS: &str = "import { loadFeature } from 'jest-cucumber';\nimport { liveSuite, missingSuite } from './forward.mjs';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nfunction callLocal(missingSuite) { missingSuite(feature, () => {}); }";
const TS_STEPS: &str = "import { loadFeature } from 'jest-cucumber';\nimport { liveSuite, missingSuite } from './forward';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nmissingSuite(feature, test => test('two', steps => steps.given('other', () => work())));";

const CASES: &[Case] = &[
    (
        "named omission",
        "export { defineFeature as missingSuite } from './barrel.mjs';",
        BARREL_WITHOUT_NAME,
        STEPS,
        2,
        true,
        1,
        true,
    ),
    (
        "star omission",
        "export * from './middle.mjs';",
        BARREL_WITHOUT_NAME,
        STEPS,
        2,
        true,
        1,
        true,
    ),
    (
        "materialized registration",
        "export * from './middle.mjs';",
        BARREL_WITH_NAME,
        STEPS,
        1,
        false,
        2,
        false,
    ),
    (
        "cross-language forwarded source",
        "export * from './middle.js';",
        BARREL_WITHOUT_NAME,
        STEPS,
        2,
        false,
        1,
        true,
    ),
    (
        "aliased named omission",
        "export { defineFeature as missingSuite } from './barrel.mjs';",
        BARREL_WITHOUT_NAME,
        ALIASED_STEPS,
        2,
        true,
        1,
        true,
    ),
    (
        "erased type-only import",
        "export { defineFeature as missingSuite } from './barrel.mjs';",
        BARREL_WITHOUT_NAME,
        TYPE_ONLY_STEPS,
        2,
        false,
        1,
        true,
    ),
    (
        "shadowed imported name",
        "export { defineFeature as missingSuite } from './barrel.mjs';",
        BARREL_WITHOUT_NAME,
        SHADOWED_STEPS,
        2,
        false,
        1,
        true,
    ),
];

#[test]
fn mts_named_omission_is_attributed() {
    assert_case(CASES[0]);
}

#[test]
fn mts_star_omission_is_attributed() {
    assert_case(CASES[1]);
}

#[test]
fn mts_materialized_registration_is_counted() {
    assert_case(CASES[2]);
}

#[test]
fn mts_cross_language_forwarder_stays_generic() {
    assert_case(CASES[3]);
}

#[test]
fn mts_aliased_omission_is_attributed() {
    assert_case(CASES[4]);
}

#[test]
fn mts_type_only_import_does_not_gain_registration_trust() {
    assert_case(CASES[5]);
}

#[test]
fn mts_shadowed_import_does_not_gain_registration_trust() {
    assert_case(CASES[6]);
}

#[test]
fn ts_partial_named_import_is_attributed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "login.feature", READY_FEATURE);
    write(root, "barrel.ts", BARREL_WITHOUT_NAME);
    write(root, "forward.ts", "export { defineFeature as liveSuite } from 'jest-cucumber'; export { defineFeature as missingSuite } from './barrel';");
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "barrel.ts");
    assert_output(
        root,
        ("steps.ts", TS_STEPS),
        "TypeScript partial import",
        2,
        true,
        1,
        true,
    );
}

/// A valid emitted `.mjs` specifier retains known and omitted registrations from `.mts` sources.
fn assert_case((label, forward, barrel, steps, status, attributed, definitions, incomplete): Case) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "login.feature", READY_FEATURE);
    write(root, "barrel.mts", BARREL_WITHOUT_NAME);
    write(
        root,
        "middle.mts",
        "export { defineFeature as missingSuite } from './barrel.mjs';",
    );
    write(
        root,
        "middle.js",
        "export { defineFeature as missingSuite } from './barrel.mjs';",
    );
    write(
        root,
        "forward.mts",
        &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber'; {forward}"),
    );
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "barrel.mts");
    write(root, "barrel.mts", barrel);
    assert_output(
        root,
        ("steps.mts", steps),
        label,
        status,
        attributed,
        definitions,
        incomplete,
    );
}

/// Check the final CLI status, surviving definitions, completeness and diagnostic class.
fn assert_output(
    root: &std::path::Path,
    (steps_path, steps): (&str, &str),
    label: &str,
    status: i32,
    attributed: bool,
    definitions: u64,
    incomplete: bool,
) {
    write(root, steps_path, steps);
    let output = run_strict_changed(root);
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    let report = summary(&output.stdout);
    assert_eq!(output.status.code(), Some(status), "{label}: {stderr}");
    assert_eq!(
        report["summary"]["definitionsAnalyzed"], definitions,
        "{label}: {stderr}"
    );
    assert_eq!(
        report["corpus"]["incomplete"], incomplete,
        "{label}: {stderr}"
    );
    assert_eq!(
        stderr.contains("1 call(s) import"),
        attributed,
        "{label}: {stderr}"
    );
    if status == 1 {
        assert_eq!(
            report["summary"]["byRule"]["duplicate-handler"], 1,
            "{label}: {stderr}"
        );
    }
}
