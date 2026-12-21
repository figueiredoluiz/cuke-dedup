use super::{partial_inline_stderr, write};

/// Explicit named omissions retain attribution; star-derived names and local overrides remain uncertain.
pub(super) fn assert_partial_reexport_boundaries(
    root: &std::path::Path,
    steps: &str,
    extension: &str,
    source: &str,
) {
    let forward = format!("forward.{extension}");
    let middle_path = format!("middle.{extension}");
    let previous = std::fs::read_to_string(root.join(&forward)).unwrap();
    for case in [
        (
            true,
            "",
            "export { defineFeature as missingSuite } from './barrel';",
            false,
        ),
        (
            true,
            " export const missingSuite = () => {};",
            "export { defineFeature as missingSuite } from './barrel';",
            false,
        ),
        (
            false,
            "",
            "export * from './barrel'; export const defineFeature = () => {};",
            false,
        ),
        (false, "", "export * from './barrel';", false),
        (false, "", "export { defineFeature } from './barrel';", true),
    ] {
        assert_reexport_case(root, steps, source, &forward, &middle_path, case);
    }
    write(root, &forward, &previous);
}

/// Checks one re-export route against the final CLI warning classes.
fn assert_reexport_case(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
    middle_path: &str,
    case: (bool, &str, &str, bool),
) {
    let (star, local_override, middle, attributed) = case;
    let route = if star {
        "export * from './middle';"
    } else {
        "export { defineFeature as missingSuite } from './middle';"
    };
    write(root, middle_path, middle);
    write(
        root,
        forward,
        &format!(
            "export {{ defineFeature as liveSuite }} from 'jest-cucumber'; {route}{local_override}"
        ),
    );
    let stderr = partial_inline_stderr(
        root,
        steps,
        &format!("{source}\nrequire('./forward').missingSuite(feature, () => {{}});"),
    );
    assert_eq!(
        stderr.contains("1 call(s) import"),
        attributed,
        "{middle}: {stderr}"
    );
    assert_eq!(
        stderr.contains("look like step registrations"),
        !attributed,
        "{middle}: {stderr}"
    );
    if star {
        assert!(
            stderr.contains("module `./forward` could not be resolved statically"),
            "{middle}: {stderr}"
        );
    }
}
