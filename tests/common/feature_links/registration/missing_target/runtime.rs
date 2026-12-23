use super::*;

/// Unmarked export clauses defeat a missing star only when their local value exists at runtime.
#[test]
fn export_aliases_require_runtime_value_provenance() {
    let cases = [
        ("type alias", "type Missing = () => void;", false, false),
        ("interface", "interface Missing {}", false, false),
        ("const value", "const Missing = () => {};", false, true),
        ("class value", "class Missing {}", false, true),
        (
            "type-only import",
            "import type { Missing } from './types{emitted}';",
            true,
            false,
        ),
        (
            "imported erased type",
            "import { Missing } from './types{emitted}';",
            true,
            false,
        ),
    ];
    let mut failures = Vec::new();
    for esm in [false, true] {
        for (label, declaration, remote, runtime) in cases {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            write_export_alias_case(root, esm, declaration, remote);
            let observed = observe(root);
            collect_runtime_case(&mut failures, label, esm, runtime, &observed);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn write_export_alias_case(root: &std::path::Path, esm: bool, declaration: &str, remote: bool) {
    let (extension, emitted) = if esm { ("mts", ".mjs") } else { ("ts", "") };
    write_case(root, esm, None, true);
    if remote {
        let type_path = format!("types.{extension}");
        write(root, &type_path, "export type Missing = () => void;");
    }
    write(
        root,
        &format!("forward.{extension}"),
        &format!("{}\nexport {{ Missing as missingSuite }};\nexport {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './absent{emitted}';", declaration.replace("{emitted}", emitted)),
    );
}

/// An erased alias cannot protect a present star name from another unresolved star.
#[test]
fn star_collision_requires_proven_explicit_runtime_alias() {
    let mut failures = Vec::new();
    for esm in [false, true] {
        for (label, declaration, runtime) in [
            ("type alias", "type Missing = () => void;", false),
            ("const alias", "const Missing = () => {};", true),
            (
                "namespace value",
                "namespace Missing { export const ready = true; }",
                true,
            ),
            (
                "namespace type",
                "namespace Missing { export type T = string; }",
                false,
            ),
            (
                "module value",
                "module Missing { export const ready = true; }",
                true,
            ),
        ] {
            for reversed in [false, true] {
                let directory = tempfile::tempdir().unwrap();
                let root = directory.path();
                write_collision_case(root, esm, declaration, reversed);
                let observed = observe(root);
                let expected = if runtime {
                    (Some(0), Some(1), Some(false), None)
                } else {
                    (Some(2), Some(1), Some(true), None)
                };
                collect_four_field_failure(
                    &mut failures,
                    label,
                    esm,
                    expected,
                    !runtime,
                    &observed,
                );
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn write_collision_case(root: &std::path::Path, esm: bool, declaration: &str, reversed: bool) {
    let (extension, emitted) = if esm { ("mts", ".mjs") } else { ("ts", "") };
    write_case(root, esm, None, true);
    write(
        root,
        &format!("present.{extension}"),
        "export { defineFeature as missingSuite } from 'jest-cucumber';",
    );
    let stars = if reversed {
        format!("export * from './absent{emitted}';\nexport * from './present{emitted}';")
    } else {
        format!("export * from './present{emitted}';\nexport * from './absent{emitted}';")
    };
    write(
        root,
        &format!("forward.{extension}"),
        &format!("{declaration}\nexport {{ Missing as missingSuite }};\nexport {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{stars}"),
    );
}

/// Ordinary enums emit values; const enums are erased by the pinned TypeScript compiler.
#[test]
fn enum_runtime_exports_defeat_missing_star_only_when_emitted() {
    check_runtime_export_cases(&[
        ("enum", "export enum missingSuite { A }", true),
        ("const enum", "export const enum missingSuite { A }", false),
    ]);
}

fn collect_runtime_case(
    failures: &mut Vec<String>,
    label: &str,
    esm: bool,
    runtime: bool,
    observed: &ObservedOutcome,
) {
    let expected = if runtime {
        (Some(0), Some(1), Some(false))
    } else {
        (Some(2), Some(1), Some(true))
    };
    let actual = (observed.status, observed.definitions, observed.incomplete);
    collect_case_failure(
        failures,
        label,
        esm,
        expected,
        actual,
        !runtime,
        &observed.stderr,
    );
}

/// Two incomplete stars cannot turn a colliding name into a proved registration.
#[test]
fn competing_partial_stars_withhold_colliding_registration() {
    for_each_emitted_case(|root, esm, extension, emitted| {
        for (index, target) in ["first", "second"].into_iter().enumerate() {
            write(
                root,
                &format!("child{index}.{extension}"),
                &format!("export {{ defineFeature as missingSuite }} from 'jest-cucumber';\nexport * from './{target}{emitted}';"),
            );
        }
        write(
            root,
            &format!("forward.{extension}"),
            &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './child0{emitted}';\nexport * from './child1{emitted}';"),
        );
        let observed = observe(root);
        assert_eq!(observed.status, Some(2), "{}", observed.stderr);
        assert_eq!(observed.definitions, Some(1), "{}", observed.stderr);
        assert_eq!(observed.incomplete, Some(true), "{}", observed.stderr);
        assert_eq!(observed.duplicate_handlers, None, "{}", observed.stderr);
        let source = if esm { "steps.mts" } else { "steps.ts" };
        assert!(observed.stderr.contains(source), "{}", observed.stderr);
        assert!(
            observed.stderr.contains("./first") || observed.stderr.contains("./second"),
            "{}",
            observed.stderr
        );
    });
}

/// Type-only and unused namespace imports do not make a partial forwarder incomplete.
#[test]
fn partial_star_inert_import_forms_remain_complete() {
    for_each_emitted_case(|root, _esm, extension, emitted| {
        for import in [
            format!("import type {{ missingSuite }} from './forward{emitted}';"),
            format!("import * as namespace from './forward{emitted}';"),
        ] {
            write(
                root,
                &format!("steps.{extension}"),
                &format!("import {{ loadFeature, defineFeature }} from 'jest-cucumber';\n{import}\nconst feature = loadFeature('login.feature');\ndefineFeature(feature, test => test('one', steps => steps.given('ready', () => work())));"),
            );
            assert_complete(root);
        }
    });
}

const NAMESPACE_CASES: &[(&str, &str, bool)] = &[
    (
        "namespace value",
        "export namespace missingSuite { export const ready = true; }",
        true,
    ),
    (
        "namespace local value",
        "export namespace missingSuite { const ready = true; }",
        true,
    ),
    (
        "nested namespace only",
        "export namespace missingSuite { namespace Inner { export const ready = true; } }",
        false,
    ),
    (
        "exported nested namespace only",
        "export namespace missingSuite { export namespace Inner { export const ready = true; } }",
        false,
    ),
    (
        "namespace type",
        "export namespace missingSuite { export type T = string; }",
        false,
    ),
    ("namespace empty", "export namespace missingSuite {}", false),
    (
        "ambient namespace",
        "export declare namespace missingSuite { const ready: boolean; }",
        false,
    ),
    (
        "module value",
        "export module missingSuite { export const ready = true; }",
        true,
    ),
    (
        "module type",
        "export module missingSuite { export type T = string; }",
        false,
    ),
    (
        "local namespace alias",
        "namespace Missing { export const ready = true; } export { Missing as missingSuite };",
        true,
    ),
    (
        "local type namespace alias",
        "namespace Missing { export type T = string; } export { Missing as missingSuite };",
        false,
    ),
];

/// Only namespaces with a proved emitted body defeat a missing star.
#[test]
fn namespace_runtime_exports_require_emitted_body() {
    check_runtime_export_cases(NAMESPACE_CASES);
}

/// The explicit-export and runtime-proof collectors agree on emitted declaration kinds.
#[test]
fn direct_declarations_require_emitted_values() {
    check_runtime_export_cases(&[
        ("const", "export const missingSuite = () => {};", true),
        ("let", "export let missingSuite = () => {};", true),
        ("var", "export var missingSuite = () => {};", true),
        ("function", "export function missingSuite() {}", true),
        ("generator", "export function* missingSuite() {}", true),
        ("class", "export class missingSuite {}", true),
        (
            "abstract class",
            "export abstract class missingSuite {}",
            true,
        ),
        (
            "ambient class",
            "export declare class missingSuite {}",
            false,
        ),
        ("interface", "export interface missingSuite {}", false),
        (
            "type alias",
            "export type missingSuite = () => void;",
            false,
        ),
    ]);
}

fn check_runtime_export_cases(cases: &[(&str, &str, bool)]) {
    let mut failures = Vec::new();
    for_each_emitted_case(|root, esm, extension, emitted| {
        for &(label, declaration, runtime) in cases {
            write(
                root,
                &format!("forward.{extension}"),
                &format!("{declaration}\nexport {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './absent{emitted}';"),
            );
            let observed = observe(root);
            collect_runtime_case(&mut failures, label, esm, runtime, &observed);
        }
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
