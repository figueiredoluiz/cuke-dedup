use super::*;

/// A named re-export retains a missing child-star cause only for its reached export name.
#[test]
fn named_child_missing_stars_report_reached_calls() {
    let cases = [
        (
            "same name",
            "export { missingSuite } from './middle{emitted}';",
            "export * from './absent{emitted}';",
            None,
        ),
        (
            "aliased name",
            "export { unknown as missingSuite } from './middle{emitted}';",
            "export * from './absent{emitted}';",
            None,
        ),
        (
            "nested star",
            "export { unknown as missingSuite } from './middle{emitted}';",
            "export * from './inner{emitted}';",
            Some("export * from './absent{emitted}';"),
        ),
        (
            "nested named",
            "export { unknown as missingSuite } from './middle{emitted}';",
            "export { absent as unknown } from './inner{emitted}';",
            Some("export * from './absent{emitted}';"),
        ),
    ];
    for esm in [false, true] {
        for (label, edge, child, inner) in cases {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            write_named_child_case(root, esm, edge, child, inner, true);
            assert_named_child_missing(&observe(root), label, esm);
        }
    }
}

/// An ESM star excludes default, while an explicitly named default can retain its own cause.
#[test]
fn named_default_routes_distinguish_star_and_explicit_sources() {
    assert_default_routes(false);
}

/// A direct default import receives only a missing cause explicitly named default.
#[test]
fn direct_default_import_excludes_star_only_target() {
    assert_default_routes(true);
}

#[path = "named_child/native_default.rs"]
mod native_default;

type DefaultRouteCase = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    OutcomeSummary,
);

/// Check direct and forwarded default imports against the same export-form matrix.
fn assert_default_routes(direct: bool) {
    let cases: [DefaultRouteCase; 4] = [
        (
            "star-only default",
            "export * from './absent{emitted}';",
            None,
            None,
            (Some(0), Some(1), Some(false), None),
        ),
        (
            "star drops named default",
            "export * from './inner{emitted}';",
            Some("export { unknown as default } from './absent{emitted}';"),
            Some("export * from './lost{emitted}';"),
            (Some(0), Some(1), Some(false), None),
        ),
        (
            "named default",
            "export { unknown as default } from './inner{emitted}';",
            Some("export * from './absent{emitted}';"),
            None,
            (Some(2), Some(1), Some(true), None),
        ),
        (
            "runtime default",
            "export { defineFeature as default } from 'jest-cucumber';\nexport * from './absent{emitted}';",
            None,
            None,
            (Some(1), Some(2), Some(false), Some(1)),
        ),
    ];
    for esm in [false, true] {
        for &case in &cases {
            assert_default_route_case(direct, esm, case);
        }
    }
}

/// Run one default-route fixture and check both its finding and missing-target cause.
fn assert_default_route_case(direct: bool, esm: bool, case: DefaultRouteCase) {
    let (label, child, inner, source, expected) = case;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    if direct {
        write_direct_default_case(root, esm, child, inner);
    } else {
        write_named_child_case(
            root,
            esm,
            "export { default as missingSuite } from './middle{emitted}';",
            child,
            inner,
            true,
        );
    }
    if let Some(source) = source {
        let (extension, emitted) = emitted_form(esm);
        write(
            root,
            &format!("absent.{extension}"),
            &source.replace("{emitted}", emitted),
        );
    }
    let observed = assert_named_outcome(root, label, expected);
    let (_, emitted) = emitted_form(esm);
    assert_eq!(
        observed.stderr.contains(&format!("./absent{emitted}")),
        expected.2 == Some(true),
        "{label}: {}",
        observed.stderr
    );
    assert!(
        !observed.stderr.contains("./lost"),
        "{label}: {}",
        observed.stderr
    );
}

/// Write a direct default import alongside a known registration control.
fn write_direct_default_case(
    root: &std::path::Path,
    esm: bool,
    forward: &str,
    inner: Option<&str>,
) {
    let (extension, emitted) = emitted_form(esm);
    write_case(root, esm, None, true);
    write(
        root,
        &format!("forward.{extension}"),
        &format!(
            "export {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{}",
            forward.replace("{emitted}", emitted)
        ),
    );
    if let Some(inner) = inner {
        write(
            root,
            &format!("inner.{extension}"),
            &inner.replace("{emitted}", emitted),
        );
    }
    write(root, &format!("steps.{extension}"), &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ liveSuite, default as missingSuite }} from './forward{emitted}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nmissingSuite(feature, test => test('two', steps => steps.given('ready', () => work())));"));
}

/// Require a source-local missing-target warning without losing the known sibling definition.
fn assert_named_child_missing(observed: &ObservedOutcome, label: &str, esm: bool) {
    let source = if esm { "steps.mts" } else { "steps.ts" };
    let emitted = if esm { ".mjs" } else { "" };
    assert_eq!(observed.status, Some(2), "{label}: {}", observed.stderr);
    assert_eq!(
        observed.definitions,
        Some(1),
        "{label}: {}",
        observed.stderr
    );
    assert_eq!(
        observed.incomplete,
        Some(true),
        "{label}: {}",
        observed.stderr
    );
    assert!(
        observed.stderr.contains(source),
        "{label}: {}",
        observed.stderr
    );
    assert!(
        observed.stderr.contains("./forward"),
        "{label}: {}",
        observed.stderr
    );
    assert!(
        observed.stderr.contains(&format!("./absent{emitted}")),
        "{label}: {}",
        observed.stderr
    );
}

type OutcomeSummary = (Option<i32>, Option<u64>, Option<bool>, Option<u64>);

/// Compare the final CLI outcome tuple for one fixture.
fn assert_named_outcome(
    root: &std::path::Path,
    label: &str,
    expected: OutcomeSummary,
) -> ObservedOutcome {
    let observed = observe(root);
    let actual = (
        observed.status,
        observed.definitions,
        observed.incomplete,
        observed.duplicate_handlers,
    );
    assert_eq!(actual, expected, "{label}: {}", observed.stderr);
    observed
}

/// An unused named import and an unrelated parent name do not inherit a child's missing edge.
#[test]
fn named_child_missing_stars_leave_unrelated_inputs_complete() {
    for esm in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let edge = "export { unknown as missingSuite } from './middle{emitted}';";
        let child = "export * from './absent{emitted}';";
        write_named_child_case(root, esm, edge, child, None, false);
        assert_complete(root);

        let (extension, emitted) = emitted_form(esm);
        write(
            root,
            &format!("steps.{extension}"),
            &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ liveSuite, other }} from './forward{emitted}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nother(feature, test => test('two', steps => steps.given('ready', () => work())));"),
        );
        assert_complete(root);
    }
}

/// A missing named target remains inert until the matching runtime binding is called as a registration.
#[test]
fn named_child_missing_stars_do_not_promote_inert_calls() {
    let cases = [
        ("ordinary helper", "import { missingSuite } from './forward{emitted}';\nmissingSuite();"),
        ("type-only import", "import type { missingSuite } from './forward{emitted}';"),
        ("shadowed binding", "import { missingSuite } from './forward{emitted}';\nfunction call(missingSuite) { missingSuite(feature, test => test('other', steps => steps.given('ready', () => work()))); }"),
    ];
    for esm in [false, true] {
        for (label, statement) in cases {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            write_named_child_case(
                root,
                esm,
                "export { unknown as missingSuite } from './middle{emitted}';",
                "export * from './absent{emitted}';",
                None,
                true,
            );
            let (extension, emitted) = emitted_form(esm);
            write(
                root,
                &format!("steps.{extension}"),
                &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ liveSuite }} from './forward{emitted}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\n{}", statement.replace("{emitted}", emitted)),
            );
            let observed = observe(root);
            assert_eq!(observed.status, Some(0), "{label}: {}", observed.stderr);
            assert_eq!(
                observed.definitions,
                Some(1),
                "{label}: {}",
                observed.stderr
            );
            assert_eq!(
                observed.incomplete,
                Some(false),
                "{label}: {}",
                observed.stderr
            );
        }
    }
}

/// A child runtime value defeats its own missing cause; a colliding star remains uncertain.
#[test]
fn named_child_runtime_and_collision_controls() {
    let cases = [
        (
            "inert value",
            "export const unknown = () => {};\nexport * from './absent{emitted}';",
            None,
            (Some(0), Some(1), Some(false), None),
        ),
        (
            "registration value",
            "export { defineFeature as unknown } from 'jest-cucumber';\nexport * from './absent{emitted}';",
            None,
            (Some(1), Some(2), Some(false), Some(1)),
        ),
        (
            "competing stars",
            "export * from './present{emitted}';\nexport * from './absent{emitted}';",
            Some("export { defineFeature as unknown } from 'jest-cucumber';"),
            (Some(2), Some(1), Some(true), None),
        ),
    ];
    for esm in [false, true] {
        for (label, child, present, expected) in cases {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let edge = "export { unknown as missingSuite } from './middle{emitted}';";
            write_named_child_case(root, esm, edge, child, None, true);
            if let Some(present) = present {
                let (extension, _) = emitted_form(esm);
                write(root, &format!("present.{extension}"), present);
            }
            assert_named_outcome(root, label, expected);
        }
    }
}

/// A named cause remains keyed when a later ESM star forwards it or collides with it.
#[test]
fn named_child_missing_cause_survives_outer_star() {
    let cases = [
        ("single star", "export * from './inner{emitted}';", None, (Some(2), Some(1), Some(true), None)),
        ("colliding star", "export * from './inner{emitted}';\nexport * from './present{emitted}';", Some("export { defineFeature as unknown } from 'jest-cucumber';"), (Some(2), Some(1), Some(true), None)),
        ("explicit override", "export { defineFeature as unknown } from 'jest-cucumber';\nexport * from './inner{emitted}';", None, (Some(1), Some(2), Some(false), Some(1))),
    ];
    for esm in [false, true] {
        for (label, middle, present, expected) in cases {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            write_named_child_case(
                root,
                esm,
                "export { unknown as missingSuite } from './middle{emitted}';",
                middle,
                Some("export { absent as unknown } from './leaf{emitted}';"),
                true,
            );
            let (extension, emitted) = emitted_form(esm);
            write(
                root,
                &format!("leaf.{extension}"),
                &format!("export * from './absent{emitted}';"),
            );
            if let Some(present) = present {
                write(root, &format!("present.{extension}"), present);
            }
            let observed = assert_named_outcome(root, label, expected);
            if expected.2 == Some(true) {
                assert!(
                    observed.stderr.contains(&format!("./absent{emitted}")),
                    "{label}: {}",
                    observed.stderr
                );
            }
        }
    }
}

/// Distinct named routes must not leak the unused route's missing target into a warning.
#[test]
fn named_child_diagnostic_names_only_reached_target() {
    for esm in [false, true] {
        for (selected, expected, excluded) in [
            ("firstSuite", "absentA", "absentB"),
            ("secondSuite", "absentB", "absentA"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            write_case(root, esm, None, true);
            let (extension, emitted) = emitted_form(esm);
            write(root, &format!("forward.{extension}"), &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport {{ unknown as firstSuite }} from './first{emitted}';\nexport {{ unknown as secondSuite }} from './second{emitted}';"));
            write(
                root,
                &format!("first.{extension}"),
                &format!("export * from './absentA{emitted}';"),
            );
            write(
                root,
                &format!("second.{extension}"),
                &format!("export * from './absentB{emitted}';"),
            );
            write(root, &format!("steps.{extension}"), &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ liveSuite, {selected} }} from './forward{emitted}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\n{selected}(feature, test => test('other', steps => steps.given('ready', () => work())));"));
            let observed =
                assert_named_outcome(root, selected, (Some(2), Some(1), Some(true), None));
            assert!(
                observed.stderr.contains(&format!("./{expected}{emitted}")),
                "{}",
                observed.stderr
            );
            assert!(
                !observed.stderr.contains(&format!("./{excluded}{emitted}")),
                "{}",
                observed.stderr
            );
        }
    }
}

/// Write a named child route with an optional inner module and reached call.
fn write_named_child_case(
    root: &std::path::Path,
    esm: bool,
    edge: &str,
    child: &str,
    inner: Option<&str>,
    reached: bool,
) {
    let (extension, emitted) = emitted_form(esm);
    write_case(root, esm, None, reached);
    write(
        root,
        &format!("forward.{extension}"),
        &format!(
            "export {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{}",
            edge.replace("{emitted}", emitted)
        ),
    );
    write(
        root,
        &format!("middle.{extension}"),
        &child.replace("{emitted}", emitted),
    );
    if let Some(inner) = inner {
        write(
            root,
            &format!("inner.{extension}"),
            &inner.replace("{emitted}", emitted),
        );
    }
}

/// Return the source suffix and emitted import suffix for one TypeScript module form.
fn emitted_form(esm: bool) -> (&'static str, &'static str) {
    if esm {
        ("mts", ".mjs")
    } else {
        ("ts", "")
    }
}
