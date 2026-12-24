use super::runtime::assert_partial_binding_outcome;
use super::*;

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
