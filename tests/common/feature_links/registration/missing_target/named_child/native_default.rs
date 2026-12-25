use super::*;

const NATIVE_DEFAULT_CASES: &[(&str, &str, bool)] = &[
    ("arrow", "export default () => {};", false),
    ("anonymous function", "export default function() {}", false),
    (
        "named function",
        "export default function helper() {}",
        false,
    ),
    ("generator", "export default function* helper() {}", false),
    ("anonymous class", "export default class {}", false),
    ("named class", "export default class Helper {}", false),
    (
        "abstract class",
        "export default abstract class Helper {}",
        false,
    ),
    (
        "local value",
        "const helper = () => {}; export default helper;",
        false,
    ),
    ("literal", "export default 42;", false),
    ("interface", "export default interface Helper {}", true),
    (
        "type identifier",
        "interface Helper {} export default Helper;",
        true,
    ),
    (
        "ambient identifier",
        "declare const helper: unknown; export default helper;",
        true,
    ),
];

/// Native default values shadow missing stars without granting erased declarations runtime trust.
#[test]
fn native_default_exports_shadow_unrelated_missing_stars() {
    for esm in [false, true] {
        for &(label, helper, missing) in NATIVE_DEFAULT_CASES {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            write_named_child_case(root, esm, "export { default as missingSuite } from './middle{emitted}';\nexport * from './absent{emitted}';", helper, None, true);
            let expected = (
                Some(if missing { 2 } else { 0 }),
                Some(1),
                Some(missing),
                None,
            );
            let observed = assert_named_outcome(root, label, expected);
            assert_eq!(
                (
                    missing_diagnostic_matches(&observed.stderr, esm),
                    observed
                        .stderr
                        .contains(&format!("`./absent{}`", emitted_form(esm).1)),
                ),
                (missing, missing),
                "{label} esm={esm}: {}",
                observed.stderr
            );
        }
    }
}

/// Transparent wrappers preserve local-value proof without trusting an erased or unknown identifier.
#[test]
fn wrapped_default_exports_preserve_local_value_proof() {
    for esm in [false, true] {
        for value in [
            "(helper)",
            "((helper))",
            "helper as unknown",
            "helper satisfies unknown",
            "helper!",
            "<unknown>helper",
            "helper<unknown>",
            "((helper as unknown)!)",
        ] {
            for (declaration, missing) in [
                ("const helper = () => {};", false),
                ("interface helper {}", true),
                ("declare const helper: unknown;", true),
                ("", true),
            ] {
                let directory = tempfile::tempdir().unwrap();
                let root = directory.path();
                let helper = format!("{declaration} export default {value};");
                write_named_child_case(root, esm, "export { default as missingSuite } from './middle{emitted}';\nexport * from './absent{emitted}';", &helper, None, true);
                let expected = (
                    Some(if missing { 2 } else { 0 }),
                    Some(1),
                    Some(missing),
                    None,
                );
                let observed = assert_named_outcome(root, &helper, expected);
                assert_eq!(
                    (
                        missing_diagnostic_matches(&observed.stderr, esm),
                        observed
                            .stderr
                            .contains(&format!("`./absent{}`", emitted_form(esm).1)),
                    ),
                    (missing, missing),
                    "{helper} esm={esm}: {}",
                    observed.stderr
                );
            }
        }
    }
}
