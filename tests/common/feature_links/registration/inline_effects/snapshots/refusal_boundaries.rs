use super::{assert_source, fixture, run_on, select_steps, summary, write, CALLBACK, FORWARD};

/// A package member needs callback metadata; its local spelling cannot grant a different model.
#[test]
fn callback_package_copies_require_matching_metadata() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (module, member, expected) in [
            ("@cucumber/cucumber", "Given", 0),
            ("jest-cucumber", "defineFeature", 2),
        ] {
            assert_source(dir.path(), extension, &format!("const feature = require('./forward').loadFeature('login.feature'); const defineFeature = require('{module}').{member}; defineFeature({CALLBACK});"), expected);
        }
    }
}

/// An argument-free builtin constructor is neutral; a constructor receiving the module can mutate it.
#[test]
fn callback_constructor_argument_escapes() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (operation, expected) in [("new Object;", 2), ("new Change(require('./forward'));", 0)]
        {
            assert_source(dir.path(), extension, &format!("class Change {{ constructor(api) {{ api.defineFeature = () => {{}}; }} }} {operation} const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Unexecuted local cycles terminate without inventing a module identity or poisoning a stable callback.
#[test]
fn callback_deferred_identifier_cycles_stay_neutral() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (escape, expected) in [("", 2), ("unknown(require('./forward'));", 0)] {
            assert_source(dir.path(), extension, &format!("function later() {{ const a = b; const b = a; unknown(a); }} {escape} const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Identity tracing must refuse excessive work without granting a captured callable partial authority.
#[test]
fn callback_identity_work_refusal() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (width, expected) in [(16, 2), (700, 0)] {
            let mut aliases = "import * as stable from 'jest-cucumber'; const defineFeature = require('./forward').defineFeature; const a0 = stable;".to_owned();
            for index in 1..width {
                aliases.push_str(&format!("const a{index} = a{};", index - 1));
            }
            for _ in 0..width {
                aliases.push_str(&format!("a{}.loadFeature('login.feature');", width - 1));
            }
            assert_source(dir.path(), extension, &format!("{aliases} const feature = require('./forward').loadFeature('login.feature'); defineFeature({CALLBACK});"), expected);
            assert_eq!(
                summary(
                    &run_on(
                        dir.path(),
                        &["--reporters", "jsonl", "--fail-on-incomplete"]
                    )
                    .stdout
                )["corpus"]["incomplete"],
                expected == 0
            );
        }
    }
}

/// Initializer alias closure stays useful below its bound and withholds authority on exhaustion.
#[test]
fn callback_initializer_alias_refusal() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (depth, expected) in [(4, 2), (40, 0)] {
            let mut aliases = String::new();
            for index in (1..depth).rev() {
                aliases.push_str(&format!("var a{index} = a{};", index - 1));
            }
            write(
                dir.path(),
                &format!("forward.{extension}"),
                &format!("{aliases} var a0 = require('jest-cucumber'); {FORWARD}"),
            );
            assert_source(dir.path(), extension, &format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Deleting a supplier callback is destructive while deleting an unrelated property's value is neutral.
#[test]
fn callback_initializer_deletion_effects() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        write(
            dir.path(),
            &format!("forward.{extension}"),
            &format!("require('./side'); {FORWARD}"),
        );
        for (operation, expected) in [
            ("const other = {}; delete other.defineFeature;", 2),
            ("delete require('jest-cucumber').defineFeature;", 0),
            ("delete require('jest-cucumber')['defineFeature'];", 0),
        ] {
            write(dir.path(), &format!("side.{extension}"), operation);
            assert_source(dir.path(), extension, &format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// A shadowed initializer loader cannot execute its dependency's package mutation.
#[test]
fn callback_shadowed_initializer_import_equals() {
    let dir = fixture("ts");
    select_steps(dir.path(), "ts");
    write(
        dir.path(),
        "mutator.ts",
        "require('jest-cucumber').defineFeature = () => {}; module.exports = {};",
    );
    write(
        dir.path(),
        "forward.ts",
        &format!("require('./side'); {FORWARD}"),
    );
    for (shadow, expected) in [
        ("function require() { return {}; }", 2),
        ("", 0),
        ("function unrelated(require) {}", 0),
    ] {
        write(
            dir.path(),
            "side.ts",
            &format!(
                "import blocked = require('./mutator'); blocked; {shadow} module.exports = {{}};"
            ),
        );
        assert_source(dir.path(), "ts", &format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
    }
}

/// Escape closure exhaustion cannot keep an independent callback trusted through partial propagation.
#[test]
fn callback_escape_closure_refusal() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        write(
            dir.path(),
            &format!("forward.{extension}"),
            "module.exports = {...require('jest-cucumber')};",
        );
        for (depth, expected) in [(4, 2), (40, 0)] {
            let mut links = String::new();
            for index in 0..=depth {
                write(
                    dir.path(),
                    &format!("m{index}.{extension}"),
                    "module.exports = {...require('jest-cucumber')};",
                );
            }
            for index in (0..depth).rev() {
                links.push_str(&format!("function link{index}() {{ require('./m{index}').defineFeature(feature, () => {{}}, require('./m{}')); }}", index + 1));
            }
            assert_source(dir.path(), extension, &format!("const feature = require('./forward').loadFeature('login.feature'); unknown(require('./m0')); {links} require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}
