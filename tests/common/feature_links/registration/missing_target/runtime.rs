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

/// Builds a declaration and its optional remote export route.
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

/// Builds a runtime export beside a potentially missing star route.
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

/// Records a labeled runtime-export outcome mismatch.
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

/// Partial stars preserve a shared explicit binding but withhold a conflicting or unknown one.
#[test]
fn competing_partial_stars_compare_explicit_bindings() {
    let direct = "export { defineFeature as missingSuite } from 'jest-cucumber';";
    let local =
        "import { defineFeature } from 'jest-cucumber'; export { defineFeature as missingSuite };";
    for_each_emitted_case(|root, _esm, extension, emitted| {
        write(
            root,
            &format!("present.{extension}"),
            "export const helper = () => {};",
        );
        for (label, first, second, same) in [
            ("same direct binding", direct, direct, true),
            ("same local binding", local, local, true),
            ("mixed binding routes", direct, local, true),
            (
                "different binding",
                direct,
                "export const missingSuite = () => {};",
                false,
            ),
            ("unknown binding", direct, "", false),
        ] {
            write_partial_star_children(root, extension, emitted, first, second);
            for (reversed, complete_sibling) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let children = if reversed { [1, 0] } else { [0, 1] };
                let unrelated = if complete_sibling {
                    format!("export * from './present{emitted}';\n")
                } else {
                    String::new()
                };
                write(root, &format!("forward.{extension}"), &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{unrelated}export * from './child{}{emitted}';\nexport * from './child{}{emitted}';", children[0], children[1]));
                let observed = observe(root);
                assert_partial_binding_outcome(
                    &observed,
                    &format!("{label} complete={complete_sibling}"),
                    reversed,
                    same,
                );
            }
        }
    });
}

/// A complete star forwards a proven binding through another module before a partial star collides.
#[test]
fn complete_star_routes_preserve_proven_registration_bindings() {
    for_each_emitted_case(|root, _esm, extension, emitted| {
        for (label, leaf, same) in [
            (
                "same direct binding",
                "export { defineFeature as missingSuite } from 'jest-cucumber';",
                true,
            ),
            (
                "same local binding",
                "import { defineFeature } from 'jest-cucumber'; export { defineFeature as missingSuite };",
                true,
            ),
            ("unproved local value", "export const missingSuite = () => {};", false),
        ] {
            for reversed in [false, true] {
                write_complete_star_route(root, extension, emitted, leaf, reversed);
                let observed = observe(root);
                assert_partial_binding_outcome(&observed, label, reversed, same);
            }
        }
    });
}

/// Builds the complete and partial star routes for one registration-binding control.
fn write_complete_star_route(
    root: &std::path::Path,
    extension: &str,
    emitted: &str,
    leaf: &str,
    reversed: bool,
) {
    write(root, &format!("leaf.{extension}"), leaf);
    write(
        root,
        &format!("complete.{extension}"),
        &format!("export * from './leaf{emitted}';"),
    );
    write(
        root,
        &format!("partial.{extension}"),
        &format!("export {{ defineFeature as missingSuite }} from 'jest-cucumber';\nexport * from './first{emitted}';"),
    );
    let stars = if reversed {
        format!("export * from './partial{emitted}';\nexport * from './complete{emitted}';")
    } else {
        format!("export * from './complete{emitted}';\nexport * from './partial{emitted}';")
    };
    write(
        root,
        &format!("forward.{extension}"),
        &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{stars}"),
    );
}

/// Writes two children whose explicit exports compete beside unresolved star routes.
fn write_partial_star_children(
    root: &std::path::Path,
    extension: &str,
    emitted: &str,
    first: &str,
    second: &str,
) {
    write(
        root,
        &format!("child0.{extension}"),
        &format!("{first}\nexport * from './first{emitted}';"),
    );
    write(
        root,
        &format!("child1.{extension}"),
        &format!("{second}\nexport * from './second{emitted}';"),
    );
}

/// Checks the retained binding and source-local uncertainty of competing star routes.
pub(super) fn assert_partial_binding_outcome(
    observed: &ObservedOutcome,
    label: &str,
    reversed: bool,
    same: bool,
) {
    let expected = if same {
        (Some(1), Some(2), Some(false), Some(1))
    } else {
        (Some(2), Some(1), Some(true), None)
    };
    assert_eq!(
        (
            observed.status,
            observed.definitions,
            observed.incomplete,
            observed.duplicate_handlers
        ),
        expected,
        "{label} reversed={reversed}: {}",
        observed.stderr
    );
    assert_eq!(
        observed
            .stderr
            .contains("unresolved step-registration calls"),
        !same,
        "{}",
        observed.stderr
    );
    if !same {
        assert!(
            observed.stderr.contains("./first") || observed.stderr.contains("./second"),
            "{}",
            observed.stderr
        );
    }
}

/// Type-only export clauses cannot prove an emitted local value.
#[test]
fn erased_export_clauses_do_not_hide_missing_star_target() {
    let mut failures = Vec::new();
    for_each_emitted_case(|root, esm, extension, emitted| {
        for (clause, runtime) in [
            ("export type { Missing as missingSuite };", false),
            ("export { type Missing as missingSuite };", false),
            ("export { Missing as missingSuite };", true),
        ] {
            write(root, &format!("forward.{extension}"), &format!("class Missing {{}}\n{clause}\nexport {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './absent{emitted}';"));
            let observed = observe(root);
            collect_runtime_case(&mut failures, clause, esm, runtime, &observed);
            if observed.duplicate_handlers.is_some() {
                failures.push(format!(
                    "{clause}: unexpected duplicate finding; {}",
                    observed.stderr
                ));
            }
        }
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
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

/// Checks emitted runtime exports with complete and incomplete controls.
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
