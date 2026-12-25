use super::runtime::assert_partial_binding_outcome;
use super::*;

/// A CommonJS copy keeps missing-target uncertainty without turning an unused name into a warning.
#[test]
fn commonjs_copies_preserve_reached_missing_star_cause() {
    for_each_emitted_case(|root, esm, extension, emitted| {
        for (label, body) in [
            (
                "require",
                format!("module.exports = require('./forward.{extension}');"),
            ),
            (
                "spread",
                format!("module.exports = {{ ...require('./forward.{extension}') }};"),
            ),
            (
                "assign",
                format!("Object.assign(module.exports, require('./forward.{extension}'));"),
            ),
        ] {
            write(root, "barrel.cjs", &body);
            assert_forwarded_target_outcomes(
                root,
                extension,
                emitted,
                "./barrel.cjs",
                &format!("{label} esm={esm}"),
            );
        }
    });
}

/// A named child cannot attach its missing target to a different absent export.
#[test]
fn named_child_target_does_not_leak_to_unrelated_import() {
    for_each_emitted_case(|root, esm, extension, emitted| {
        write(
            root,
            &format!("middle.{extension}"),
            &format!("export * from './absent{emitted}';"),
        );
        write(root, &format!("forward.{extension}"), &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport {{ unknown as missingSuite }} from './middle{emitted}';"));
        write(root, &format!("steps.{extension}"), &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ liveSuite, other }} from './forward{emitted}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\nother(feature, test => test('two', steps => steps.given('ready', () => work())));"));
        let observed = observe(root);
        assert_eq!(
            (observed.status, observed.definitions, observed.incomplete),
            (Some(0), Some(1), Some(false)),
            "esm={esm}: {}",
            observed.stderr
        );
        assert!(
            !observed.stderr.contains("./absent"),
            "esm={esm}: {}",
            observed.stderr
        );
    });
}

/// Checks missing, unused and materialized outcomes through one static forwarding route.
fn assert_forwarded_target_outcomes(
    root: &std::path::Path,
    extension: &str,
    emitted: &str,
    module: &str,
    context: &str,
) {
    assert_missing_forwarded_call(root, extension, emitted, module, context);

    write_reached_forwarded_call(root, extension, module, false);
    let unused = observe(root);
    assert_eq!(
        (unused.status, unused.definitions, unused.incomplete),
        (Some(0), Some(1), Some(false)),
        "{context}: {}",
        unused.stderr
    );

    write(
        root,
        &format!("absent.{extension}"),
        "export { defineFeature as missingSuite } from 'jest-cucumber';",
    );
    write_reached_forwarded_call(root, extension, module, true);
    let present = observe(root);
    assert_eq!(
        (
            present.status,
            present.definitions,
            present.incomplete,
            present.duplicate_handlers
        ),
        (Some(1), Some(2), Some(false), Some(1)),
        "{context}: {}",
        present.stderr
    );
    std::fs::remove_file(root.join(format!("absent.{extension}"))).unwrap();
}

/// Checks the source location, importing module and missing edge for a reached call.
fn assert_missing_forwarded_call(
    root: &std::path::Path,
    extension: &str,
    emitted: &str,
    module: &str,
    context: &str,
) {
    write_reached_forwarded_call(root, extension, module, true);
    let reached = observe(root);
    assert_eq!(
        (reached.status, reached.definitions, reached.incomplete),
        (Some(2), Some(1), Some(true)),
        "{context}: {}",
        reached.stderr
    );
    for cause in [
        format!("steps.{extension}:5:3"),
        format!("module `{module}`"),
        format!("./absent{emitted}"),
    ] {
        assert!(
            reached.stderr.contains(&cause),
            "{context}: {}",
            reached.stderr
        );
    }
}

/// Writes one known callback and an optional reached alias through the selected forwarder.
fn write_reached_forwarded_call(
    root: &std::path::Path,
    extension: &str,
    module: &str,
    reached: bool,
) {
    let extra = if reached {
        "\n  missingSuite(feature, test => test('two', steps => steps.given('ready', () => work())));"
    } else {
        ""
    };
    write(root, &format!("steps.{extension}"), &format!("import {{ loadFeature }} from 'jest-cucumber';\nimport {{ liveSuite, missingSuite }} from '{module}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));{extra}"));
}

/// Conflicting complete stars cannot turn the last supplier into a proven registration.
#[test]
fn complete_star_binding_collisions_withhold_unproven_registrations() {
    let mut failures = Vec::new();
    for_each_emitted_case(|root, esm, extension, emitted| {
        for (label, first, second, proved) in [
            ("same", "When", "When", true),
            ("different", "Given", "When", false),
            ("local value", "local", "When", false),
        ] {
            for reverse_inner in [false, true] {
                for outer_partial in [false, true] {
                    for reverse_outer in [false, true] {
                        write_cucumber_complete_route(
                            root,
                            extension,
                            emitted,
                            CompleteStarRoute {
                                first,
                                second,
                                reverse_inner,
                                outer_partial,
                                reverse_outer,
                            },
                        );
                        let observed = observe(root);
                        let expected = if proved {
                            (Some(0), Some(2), Some(false), None)
                        } else {
                            (Some(0), Some(1), Some(false), None)
                        };
                        collect_four_field_failure(
                            &mut failures,
                            label,
                            esm,
                            expected,
                            false,
                            &observed,
                        );
                    }
                }
            }
        }
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// One permutation of complete and partial ESM star routes.
struct CompleteStarRoute {
    first: &'static str,
    second: &'static str,
    reverse_inner: bool,
    outer_partial: bool,
    reverse_outer: bool,
}

/// Builds a complete star route with an optional sibling partial route.
fn write_cucumber_complete_route(
    root: &std::path::Path,
    extension: &str,
    emitted: &str,
    route: CompleteStarRoute,
) {
    let inner = if route.reverse_inner {
        [route.second, route.first]
    } else {
        [route.first, route.second]
    };
    for (index, source) in inner.into_iter().enumerate() {
        let body = if source == "local" {
            "export const suite = () => {};".to_owned()
        } else {
            format!("export {{ {source} as suite }} from '@cucumber/cucumber';")
        };
        write(root, &format!("supplier{index}.{extension}"), &body);
    }
    write(
        root,
        &format!("complete.{extension}"),
        &format!("export * from './supplier0{emitted}';\nexport * from './supplier1{emitted}';"),
    );
    write(root, &format!("partial.{extension}"), &format!("export {{ When as suite }} from '@cucumber/cucumber';\nexport * from './absent{emitted}';"));
    let complete = format!("export * from './complete{emitted}';");
    let partial = format!("export * from './partial{emitted}';");
    let forward = if route.outer_partial {
        if route.reverse_outer {
            format!("{partial}\n{complete}")
        } else {
            format!("{complete}\n{partial}")
        }
    } else {
        complete
    };
    write(root, &format!("forward.{extension}"), &forward);
    write(root, &format!("steps.{extension}"), &format!("import {{ When }} from '@cucumber/cucumber';\nimport {{ suite }} from './forward{emitted}';\nWhen('ready', () => alpha());\nsuite('later', () => beta());"));
}

/// An ambiguous star stays uncertain through a second star or a named re-export.
#[test]
fn ambiguous_complete_star_routes_do_not_prove_partial_registrations() {
    for_each_emitted_case(|root, _esm, extension, emitted| {
        for (label, second, same) in [
            (
                "same",
                "export { defineFeature as missingSuite } from 'jest-cucumber';",
                true,
            ),
            ("different", "export const missingSuite = () => {};", false),
        ] {
            for named in [false, true] {
                for reversed in [false, true] {
                    write_ambiguous_complete_route(
                        root, extension, emitted, second, named, reversed, false,
                    );
                    let observed = observe(root);
                    assert_partial_binding_outcome(
                        &observed,
                        &format!("{label} named={named}"),
                        reversed,
                        same,
                    );
                }
            }
        }
        for named in [false, true] {
            write_ambiguous_complete_route(
                root,
                extension,
                emitted,
                "export const missingSuite = () => {};",
                named,
                false,
                true,
            );
            let observed = observe(root);
            assert_partial_binding_outcome(&observed, "explicit parent override", false, true);
        }
    });
}

/// Writes two complete suppliers, an optional named hop, and a missing-target sibling.
fn write_ambiguous_complete_route(
    root: &std::path::Path,
    extension: &str,
    emitted: &str,
    second: &str,
    named: bool,
    reversed: bool,
    explicit_parent: bool,
) {
    write(
        root,
        &format!("supplier0.{extension}"),
        "export { defineFeature as missingSuite } from 'jest-cucumber';",
    );
    write(root, &format!("supplier1.{extension}"), second);
    write(
        root,
        &format!("complete.{extension}"),
        &format!("export * from './supplier0{emitted}';\nexport * from './supplier1{emitted}';"),
    );
    write(
        root,
        &format!("named.{extension}"),
        &format!("export {{ missingSuite }} from './complete{emitted}';"),
    );
    write(root, &format!("partial.{extension}"), &format!("export {{ defineFeature as missingSuite }} from 'jest-cucumber';\nexport * from './first{emitted}';"));
    let complete = if named {
        format!("export * from './named{emitted}';")
    } else {
        format!("export * from './complete{emitted}';")
    };
    let partial = format!("export * from './partial{emitted}';");
    let stars = if reversed {
        format!("{partial}\n{complete}")
    } else {
        format!("{complete}\n{partial}")
    };
    let explicit = if explicit_parent {
        "export { defineFeature as missingSuite } from 'jest-cucumber';\n"
    } else {
        ""
    };
    write(
        root,
        &format!("forward.{extension}"),
        &format!(
            "export {{ defineFeature as liveSuite }} from 'jest-cucumber';\n{explicit}{stars}"
        ),
    );
}

/// CommonJS copies keep the last modeled registration when two sources export one name.
#[test]
fn commonjs_copy_routes_keep_last_registration() {
    for_each_emitted_case(|root, esm, extension, _emitted| {
        write(
            root,
            "first.cjs",
            "const { Given } = require('@cucumber/cucumber'); exports.suite = Given;",
        );
        write(
            root,
            "second.cjs",
            "const { When } = require('@cucumber/cucumber'); exports.suite = When;",
        );
        for (label, barrel) in [
            ("require", "module.exports = require('./first.cjs'); module.exports = require('./second.cjs');"),
            ("spread", "module.exports = { ...require('./first.cjs'), ...require('./second.cjs') };"),
            ("assign", "Object.assign(module.exports, require('./first.cjs'), require('./second.cjs'));"),
        ] {
            write(root, "barrel.cjs", barrel);
            assert_cucumber_forward(root, extension, "./barrel.cjs", 2, &format!("{label} esm={esm}"));
        }
    });
}

/// A name omitted by an ambiguous ESM namespace cannot overwrite a CommonJS copy.
#[test]
fn commonjs_copy_ignores_ambiguous_esm_names() {
    for_each_emitted_case(|root, esm, extension, _emitted| {
        write(root, "inert.mjs", "export const suite = () => {};");
        write(
            root,
            "when.mjs",
            "export { Given as suite } from '@cucumber/cucumber';",
        );
        write(
            root,
            "known.cjs",
            "const { When } = require('@cucumber/cucumber'); exports.suite = When;",
        );
        assert_unambiguous_mjs_copy(root, extension, esm);
        for (inner_first, inner_second) in [("inert", "when"), ("when", "inert")] {
            write(
                root,
                "ambiguous.mjs",
                &format!(
                    "export * from './{inner_first}.mjs';\nexport * from './{inner_second}.mjs';"
                ),
            );
            for (label, first, second) in [
                ("ambiguous first", "./ambiguous.mjs", "./known.cjs"),
                ("ambiguous last", "./known.cjs", "./ambiguous.mjs"),
            ] {
                write(
                    root,
                    "barrel.cjs",
                    &format!(
                        "Object.assign(module.exports, require('{first}'), require('{second}'));"
                    ),
                );
                assert_cucumber_forward(
                    root,
                    extension,
                    "./barrel.cjs",
                    2,
                    &format!("{label} {inner_first} esm={esm}"),
                );
            }
        }
    });
}

/// A namespace copy must retain a registration supplied only by an unambiguous ESM module.
fn assert_unambiguous_mjs_copy(root: &std::path::Path, extension: &str, esm: bool) {
    write(
        root,
        "barrel.cjs",
        "Object.assign(module.exports, require('./when.mjs'));",
    );
    assert_cucumber_forward(
        root,
        extension,
        "./barrel.cjs",
        2,
        &format!("unambiguous mjs esm={esm}"),
    );
}

/// Equal metadata from different modules does not make an ESM star diamond unambiguous.
#[test]
fn esm_star_diamonds_compare_original_local_bindings() {
    for_each_emitted_case(|root, esm, extension, _emitted| {
        for (label, same_source, explicit_parent, expected) in [
            ("same source", true, false, 2),
            ("different source", false, false, 1),
            ("explicit parent", false, true, 2),
        ] {
            for reversed in [false, true] {
                write_local_cucumber_diamond(root, same_source, explicit_parent, reversed);
                assert_cucumber_forward(
                    root,
                    extension,
                    "./barrel.mjs",
                    expected,
                    &format!("{label} esm={esm} reversed={reversed}"),
                );
            }
        }
    });
}

/// Builds a two-route ESM diamond over one or two local CommonJS registrations.
fn write_local_cucumber_diamond(
    root: &std::path::Path,
    same_source: bool,
    explicit_parent: bool,
    reversed: bool,
) {
    let source = "const { When } = require('@cucumber/cucumber'); exports.suite = When;";
    write(root, "source.cjs", source);
    write(root, "other.cjs", source);
    write(root, "left.mjs", "export * from './source.cjs';");
    let right = if same_source {
        "./source.cjs"
    } else {
        "./other.cjs"
    };
    write(root, "right.mjs", &format!("export * from '{right}';"));
    let stars = if reversed {
        "export * from './right.mjs';\nexport * from './left.mjs';"
    } else {
        "export * from './left.mjs';\nexport * from './right.mjs';"
    };
    let explicit = if explicit_parent {
        "export { When as suite } from '@cucumber/cucumber';\n"
    } else {
        ""
    };
    write(root, "barrel.mjs", &format!("{explicit}{stars}"));
}

/// Checks the final CLI outcome for a known Cucumber step and one forwarded alias.
fn assert_cucumber_forward(
    root: &std::path::Path,
    extension: &str,
    module: &str,
    expected: u64,
    context: &str,
) {
    write(root, &format!("steps.{extension}"), &format!("import {{ When }} from '@cucumber/cucumber';\nimport {{ suite }} from '{module}';\nWhen('ready', () => alpha());\nsuite('later', () => beta());"));
    let observed = observe(root);
    assert_eq!(
        (
            observed.status,
            observed.definitions,
            observed.incomplete,
            observed.duplicate_handlers
        ),
        (Some(0), Some(expected), Some(false), None),
        "{context}: {}",
        observed.stderr
    );
}

/// A local binding with equal registration metadata cannot prove an unresolved package star.
#[test]
fn local_diamond_does_not_prove_missing_partial_star_binding() {
    for_each_emitted_case(|root, esm, extension, emitted| {
        write(root, "source.cjs", "const { defineFeature } = require('jest-cucumber'); exports.missingSuite = defineFeature;");
        for (label, right) in [("same", "./source.cjs"), ("different", "./other.cjs")] {
            write(root, "other.cjs", "const { defineFeature } = require('jest-cucumber'); exports.missingSuite = defineFeature;");
            write(root, "left.mjs", "export * from './source.cjs';");
            write(root, "right.mjs", &format!("export * from '{right}';"));
            write(
                root,
                "diamond.mjs",
                "export * from './left.mjs';\nexport * from './right.mjs';",
            );
            write(root, &format!("partial.{extension}"), &format!("export {{ defineFeature as missingSuite }} from 'jest-cucumber';\nexport * from './absent{emitted}';"));
            write(root, &format!("forward.{extension}"), &format!("export {{ defineFeature as liveSuite }} from 'jest-cucumber';\nexport * from './diamond.mjs';\nexport * from './partial{emitted}';"));
            let observed = observe(root);
            assert_eq!(
                (
                    observed.status,
                    observed.definitions,
                    observed.incomplete,
                    observed.duplicate_handlers
                ),
                (Some(2), Some(1), Some(true), None),
                "{label} esm={esm}: {}",
                observed.stderr
            );
            assert!(
                missing_diagnostic_matches(&observed.stderr, esm),
                "{label} esm={esm}: {}",
                observed.stderr
            );
        }
    });
}
