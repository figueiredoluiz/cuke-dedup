use super::{run_on, summary, write, READY_FEATURE};

type Case = (
    &'static str,
    bool,
    Option<&'static str>,
    bool,
    i32,
    u64,
    bool,
);

const CASES: &[Case] = &[
    (
        "TypeScript missing reached target",
        false,
        None,
        true,
        2,
        1,
        true,
    ),
    (
        "ESM TypeScript missing reached target",
        true,
        None,
        true,
        2,
        1,
        true,
    ),
    (
        "TypeScript missing inert target",
        false,
        None,
        false,
        0,
        1,
        false,
    ),
    (
        "ESM TypeScript missing inert target",
        true,
        None,
        false,
        0,
        1,
        false,
    ),
    (
        "TypeScript materialized registration",
        false,
        Some("export { defineFeature as missingSuite } from 'jest-cucumber';"),
        true,
        1,
        2,
        false,
    ),
    (
        "ESM TypeScript materialized registration",
        true,
        Some("export { defineFeature as missingSuite } from 'jest-cucumber';"),
        true,
        1,
        2,
        false,
    ),
    (
        "TypeScript present inert runtime name",
        false,
        Some("export const missingSuite = () => {};"),
        true,
        0,
        1,
        false,
    ),
    (
        "ESM TypeScript present inert runtime name",
        true,
        Some("export const missingSuite = () => {};"),
        true,
        0,
        1,
        false,
    ),
    (
        "TypeScript present inert target",
        false,
        Some("export const helper = () => {};"),
        false,
        0,
        1,
        false,
    ),
];

/// A reached registration-like call keeps an absent forward target incomplete without disturbing known definitions.
#[test]
fn missing_forward_targets_report_only_reached_registration_calls() {
    let mut failures = Vec::new();
    for &(label, esm, target, reached, status, definitions, incomplete) in CASES {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write_case(root, esm, target, reached);
        let observed = observe(root);
        let actual = (observed.status, observed.definitions, observed.incomplete);
        let expected = (Some(status), Some(definitions), Some(incomplete));
        let reached_missing = target.is_none() && reached;
        if actual != expected
            || (reached_missing && !missing_diagnostic_matches(&observed.stderr, esm))
        {
            failures.push(format!(
                "{label}: expected {expected:?}, got {actual:?}; {}",
                observed.stderr
            ));
        }
        if status == 1 && observed.duplicate_handlers != Some(1) {
            failures.push(format!(
                "{label}: missing duplicate-handler finding; {}",
                observed.stderr
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A reached missing star must not mask an independent failure at the import.
#[test]
fn missing_star_preserves_the_module_failure() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for reached in [false, true] {
        write_case(root, false, None, reached);
        write(root, "forward.ts", "export { defineFeature as liveSuite } from 'jest-cucumber';\nexport * from './absent';\nexports.unknown = build();");
        let stderr = assert_incomplete(root);
        assert_eq!(stderr.matches("CommonJS form").count(), 1, "{stderr}");
        assert!(
            stderr
                .lines()
                .any(|line| line.contains("steps.ts:2:1") && line.contains("CommonJS form")),
            "{stderr}"
        );
        assert_eq!(
            stderr.matches("static star target").count(),
            usize::from(reached),
            "{stderr}"
        );
        assert_eq!(
            stderr.matches("unresolved step-registration calls").count(),
            1 + usize::from(reached),
            "{stderr}"
        );
        if reached {
            assert!(missing_diagnostic_matches(&stderr, false), "{stderr}");
        }
    }
}

/// Multiple missing stars are reported once each and disappear as their files resolve.
#[test]
fn missing_star_diagnostic_tracks_each_distinct_target() {
    for_each_emitted_case(|root, _esm, extension, emitted| {
        write(
            root,
            &format!("forward.{extension}"),
            &format!(
                "export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './absentB{emitted}';\nexport * from './absentA{emitted}';\nexport * from './absentA{emitted}';"
            ),
        );
        let stderr = assert_incomplete(root);
        let both = format!(
            "static star target `./absentA{emitted}`, `./absentB{emitted}` could not be resolved"
        );
        assert!(stderr.contains(&both), "{stderr}");

        write(
            root,
            &format!("absentA.{extension}"),
            "export const unrelated = 1;",
        );
        let stderr = assert_incomplete(root);
        let remaining = format!("static star target `./absentB{emitted}` could not be resolved");
        assert!(stderr.contains(&remaining), "{stderr}");
        assert!(!stderr.contains("./absentA"), "{stderr}");

        write(
            root,
            &format!("absentB.{extension}"),
            "export { defineFeature as missingSuite } from 'jest-cucumber';",
        );
        let observed = observe(root);
        assert_eq!(observed.status, Some(1), "{}", observed.stderr);
        assert_eq!(observed.definitions, Some(2), "{}", observed.stderr);
        assert_eq!(observed.incomplete, Some(false), "{}", observed.stderr);
        assert_eq!(observed.duplicate_handlers, Some(1), "{}", observed.stderr);
        assert!(
            !observed.stderr.contains("static star target"),
            "{}",
            observed.stderr
        );
    });
}

/// Requires one source-local cause and the exact absent emitted target.
fn missing_diagnostic_matches(stderr: &str, esm: bool) -> bool {
    let target = if esm { "./absent.mjs" } else { "./absent" };
    let source = if esm { "steps.mts" } else { "steps.ts" };
    let location = format!("{source}:5:3");
    for part in [
        "unresolved step-registration calls",
        "module `./forward",
        target,
        &location,
    ] {
        if !stderr.contains(part) {
            return false;
        }
    }
    true
}

/// Known runtime overrides and unrelated local bindings cannot inherit a missing star edge.
#[test]
fn missing_star_targets_do_not_promote_unrelated_calls() {
    let cases = [
        (
            "explicit inert override",
            "export const missingSuite = () => {};",
            "liveSuite, missingSuite",
            "  missingSuite(feature, test => test('two', steps => steps.given('ready', () => work())));",
        ),
        (
            "shadowed local binding",
            "",
            "liveSuite, missingSuite",
            "function shadow(missingSuite) { missingSuite(feature, test => test('two', steps => steps.given('ready', () => work()))); }",
        ),
        (
            "ordinary helper call",
            "",
            "liveSuite, helper",
            "  helper();",
        ),
    ];
    let mut failures = Vec::new();
    for (label, override_export, imports, extra_call) in cases {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write_case(root, false, None, false);
        write(
            root,
            "forward.ts",
            &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{override_export}\nexport * from './absent';"),
        );
        write(
            root,
            "steps.ts",
            &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ {imports} }} from './forward';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\n{extra_call}"),
        );
        let observed = observe(root);
        if observed.status != Some(0)
            || observed.definitions != Some(1)
            || observed.incomplete != Some(false)
            || observed
                .stderr
                .contains("unresolved step-registration calls")
        {
            failures.push(format!("{label}: unexpected outcome; {}", observed.stderr));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A missing target behind two static stars still keeps the known sibling and its source-local cause.
#[test]
fn nested_missing_star_targets_remain_incomplete() {
    for_each_emitted_case(|root, esm, extension, emitted| {
        write(
            root,
            &format!("forward.{extension}"),
            &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './middle{emitted}';"),
        );
        write(
            root,
            &format!("middle.{extension}"),
            &format!("export * from './absent{emitted}';"),
        );
        assert_reached_missing(root, esm);
    });
}

/// An erased declaration cannot override the unresolved runtime edge of a star.
#[test]
fn erased_type_export_does_not_hide_missing_runtime_target() {
    for_each_emitted_case(|root, esm, extension, emitted| {
        write(
            root,
            &format!("forward.{extension}"),
            &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport type missingSuite = () => void;\nexport * from './absent{emitted}';"),
        );
        assert_reached_missing(root, esm);
    });
}

/// A local alias retains the uncertain import's module; shadowing the alias does not.
#[test]
fn missing_star_named_import_follows_local_alias_without_leaking_scope() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write_case(root, false, None, false);
    write(
        root,
        "steps.ts",
        "import { loadFeature } from 'jest-cucumber';\nimport { liveSuite, missingSuite } from './forward';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nconst alias = missingSuite;\n  alias(feature, test => test('two', steps => steps.given('ready', () => work())));\nfunction shadow(alias) { alias(feature, test => test('three', steps => steps.given('ready', () => work()))); }",
    );
    let stderr = assert_incomplete(root);
    assert!(stderr.contains("steps.ts:6:3"), "{stderr}");
    assert!(stderr.contains("./absent"), "{stderr}");
    assert!(
        stderr.contains(
            "1 call(s) import a known registration through unresolved module `./forward`"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("steps.ts:7:"), "{stderr}");
}

/// A later write makes an alias's uncertain import origin unprovable across the source.
#[test]
fn reassigned_local_alias_does_not_inherit_missing_star() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write_case(root, false, None, false);
    write(
        root,
        "steps.ts",
        "import { loadFeature } from 'jest-cucumber';\nimport { liveSuite, missingSuite } from './forward';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nlet alias = missingSuite;\nalias = () => {};\n  alias(feature, test => test('two', steps => steps.given('ready', () => work())));",
    );
    assert_complete(root);
}

/// Callback shape alone does not turn an unrelated partial module into registration evidence.
#[test]
fn missing_star_without_framework_evidence_keeps_helper_complete() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write(root, "login.feature", READY_FEATURE);
    write(
        root,
        "forward.ts",
        "export const inert = () => {};\nexport * from './absent';",
    );
    write(
        root,
        "steps.ts",
        "import { loadFeature, defineFeature } from 'jest-cucumber';\nimport { helper } from './forward';\nconst feature = loadFeature('login.feature');\ndefineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));\n  helper(feature, test => test('two', steps => steps.given('ready', () => work())));",
    );
    assert_complete(root);
}

/// A present star cannot disambiguate a name that another missing star may also export.
#[test]
fn competing_stars_withhold_names_but_explicit_reexports_win() {
    let cases = [
        ("registration before missing", false, false, true),
        ("registration after missing", true, false, true),
        ("inert before missing", false, false, false),
        ("inert after missing", true, false, false),
        ("explicit named reexport", false, true, true),
    ];
    let mut failures = Vec::new();
    for esm in [false, true] {
        for (label, reversed, explicit, registration) in cases {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            write_competing_star_case(root, esm, reversed, explicit, registration);
            let observed = observe(root);
            let expected = if explicit {
                (Some(1), Some(2), Some(false), Some(1))
            } else {
                (Some(2), Some(1), Some(true), None)
            };
            collect_four_field_failure(&mut failures, label, esm, expected, !explicit, &observed);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Builds competing star routes and an optional explicit runtime override.
fn write_competing_star_case(
    root: &std::path::Path,
    esm: bool,
    reversed: bool,
    explicit: bool,
    registration: bool,
) {
    let (extension, emitted) = if esm { ("mts", ".mjs") } else { ("ts", "") };
    write_case(root, esm, None, true);
    let present = if registration {
        "export { defineFeature as missingSuite } from 'jest-cucumber';"
    } else {
        "export const missingSuite = () => {};"
    };
    write(root, &format!("present.{extension}"), present);
    let present_edge = if explicit {
        format!("export {{ missingSuite }} from './present{emitted}';")
    } else {
        format!("export * from './present{emitted}';")
    };
    let missing_edge = format!("export * from './absent{emitted}';");
    let edges = if reversed {
        format!("{missing_edge}\n{present_edge}")
    } else {
        format!("{present_edge}\n{missing_edge}")
    };
    write(
        root,
        &format!("forward.{extension}"),
        &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{edges}"),
    );
}

/// A child explicit name remains safe through one outer star despite the child's own missing star.
#[test]
fn one_outer_star_retains_child_explicit_registration() {
    for_each_emitted_case(|root, esm, extension, emitted| {
        write(
            root,
            &format!("forward.{extension}"),
            &format!("export * from './middle{emitted}';"),
        );
        write(
            root,
            &format!("middle.{extension}"),
            &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './absent{emitted}';"),
        );
        assert_reached_missing(root, esm);
    });
}

#[path = "missing_target/runtime.rs"]
mod runtime;

#[path = "missing_target/ambiguity.rs"]
mod ambiguity;

#[path = "missing_target/named_child.rs"]
mod named_child;

/// Records a labeled matrix mismatch without stopping the remaining cases.
fn collect_case_failure<T: std::fmt::Debug + PartialEq>(
    failures: &mut Vec<String>,
    label: &str,
    esm: bool,
    expected: T,
    actual: T,
    require_missing: bool,
    stderr: &str,
) {
    if actual != expected || (require_missing && !missing_diagnostic_matches(stderr, esm)) {
        failures.push(format!(
            "{label} esm={esm}: expected {expected:?}, got {actual:?}; {stderr}"
        ));
    }
}

/// Checks status, definition count, completeness and duplicate findings together.
fn collect_four_field_failure(
    failures: &mut Vec<String>,
    label: &str,
    esm: bool,
    expected: (Option<i32>, Option<u64>, Option<bool>, Option<u64>),
    require_missing: bool,
    observed: &ObservedOutcome,
) {
    let actual = (
        observed.status,
        observed.definitions,
        observed.incomplete,
        observed.duplicate_handlers,
    );
    collect_case_failure(
        failures,
        label,
        esm,
        expected,
        actual,
        require_missing,
        &observed.stderr,
    );
}

/// The same final CLI fields are asserted by positive, contrary and uncertain controls.
struct ObservedOutcome {
    status: Option<i32>,
    definitions: Option<u64>,
    incomplete: Option<bool>,
    duplicate_handlers: Option<u64>,
    stderr: String,
}

/// Runs strict CLI analysis and reads its final outcome fields.
fn observe(root: &std::path::Path) -> ObservedOutcome {
    let output = run_on(root, &["--reporters", "jsonl", "--fail-on-incomplete"]);
    let report = summary(&output.stdout);
    ObservedOutcome {
        status: output.status.code(),
        definitions: report["summary"]["definitionsAnalyzed"].as_u64(),
        incomplete: report["corpus"]["incomplete"].as_bool(),
        duplicate_handlers: report["summary"]["byRule"]["duplicate-handler"].as_u64(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Requires a missing-target diagnostic for a reached registration-shaped call.
fn assert_reached_missing(root: &std::path::Path, esm: bool) {
    let stderr = assert_incomplete(root);
    assert!(missing_diagnostic_matches(&stderr, esm), "{stderr}");
}

/// Requires strict incompleteness while retaining the known sibling definition.
fn assert_incomplete(root: &std::path::Path) -> String {
    let observed = observe(root);
    assert_eq!(observed.status, Some(2), "{}", observed.stderr);
    assert_eq!(observed.definitions, Some(1), "{}", observed.stderr);
    assert_eq!(observed.incomplete, Some(true), "{}", observed.stderr);
    observed.stderr
}

/// Requires a complete strict run with its known sibling definition.
fn assert_complete(root: &std::path::Path) {
    let observed = observe(root);
    assert_eq!(observed.status, Some(0), "{}", observed.stderr);
    assert_eq!(observed.definitions, Some(1), "{}", observed.stderr);
    assert_eq!(observed.incomplete, Some(false), "{}", observed.stderr);
    assert!(
        !observed
            .stderr
            .contains("unresolved step-registration calls"),
        "{}",
        observed.stderr
    );
}

/// Runs each case with TypeScript and emitted MTS import spellings.
fn for_each_emitted_case(mut check: impl FnMut(&std::path::Path, bool, &str, &str)) {
    for esm in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let (extension, emitted) = if esm { ("mts", ".mjs") } else { ("ts", "") };
        write_case(root, esm, None, true);
        check(root, esm, extension, emitted);
    }
}

/// Builds a valid emitted-specifier chain with one known registration.
fn write_case(root: &std::path::Path, esm: bool, target: Option<&str>, reached: bool) {
    let (extension, emitted) = if esm { ("mts", ".mjs") } else { ("ts", "") };
    let target_path = format!("./absent{emitted}");
    let forward_path = format!("./forward{emitted}");
    write(root, "login.feature", READY_FEATURE);
    write(
        root,
        &format!("forward.{extension}"),
        &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from '{target_path}';"),
    );
    if let Some(target) = target {
        write(root, &format!("absent.{extension}"), target);
    }
    let extra = if reached {
        "\n  missingSuite(feature, test => test('two', steps => steps.given('ready', () => work())));"
    } else {
        ""
    };
    write(
        root,
        &format!("steps.{extension}"),
        &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ liveSuite, missingSuite }} from '{forward_path}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));{extra}"),
    );
}
