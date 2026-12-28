use super::{assert_source, fixture, run_on, select_steps, summary, write, CALLBACK, FORWARD};

/// Assignment and destructuring identities remove trust on mutation without suppressing untouched forwards.
#[test]
fn callback_initializer_alias_producers() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for alias in [
            "let api; api = require('jest-cucumber');",
            "const {api} = {api: require('jest-cucumber')};",
            "const [api] = [require('jest-cucumber')];",
            "let api; ({api} = {api: require('jest-cucumber')});",
            "let api; [api] = [require('jest-cucumber')];",
            "const {nested: [api]} = {nested: [require('jest-cucumber')]};",
            "const {api = require('jest-cucumber')} = {};",
            "let api; let other; other = require('jest-cucumber'); api = other;",
        ] {
            for (mutation, expected) in [("", 2), ("api.defineFeature = () => {};", 0)] {
                write(
                    dir.path(),
                    &format!("forward.{extension}"),
                    &format!("{alias} {mutation} {FORWARD}"),
                );
                assert_source(dir.path(), extension, &format!("/* {alias} {mutation} */ const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
            }
        }
    }
}

/// Loop binders can expose module objects without turning untouched iteration into mutation.
#[test]
fn callback_initializer_loop_aliases() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (mutation, expected) in [("", 2), ("api.defineFeature = () => {};", 0)] {
            write(
                dir.path(),
                &format!("forward.{extension}"),
                &format!(
                    "for (const api of [require('jest-cucumber')]) {{ {mutation} }} {FORWARD}"
                ),
            );
            assert_source(dir.path(), extension, &format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Destructuring rebinds names while actual nested property writes and module stores remain effects.
#[test]
fn callback_initializer_pattern_property_targets() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (operation, expected) in [
            ("const other = {}; ({slot: other.enabled} = {slot: true});", 2),
            ("let other; ({slot: other = api.defineFeature} = {});", 2),
            ("({slot: api.defineFeature} = {slot: () => {}});", 0),
            ("[api['defineFeature']] = [() => {}];", 0),
            ("({slot: [api.defineFeature]} = {slot: [() => {}]});", 0),
            ("const holder = {}; holder.api = api; holder.api.defineFeature = () => {};", 0),
            ("const holder = {}; ({slot: holder.api} = {slot: api}); holder.api.defineFeature = () => {};", 0),
        ] {
            write(dir.path(), &format!("forward.{extension}"), &format!("const api = require('jest-cucumber'); {operation} {FORWARD}"));
            assert_source(dir.path(), extension, &format!("/* {operation} */ const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// A replaced or escaped Object method cannot use the native source-only exemption.
#[test]
fn callback_initializer_native_assign_proof() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for (before, expected) in [
            ("", 2),
            ("const unrelated = {}; unrelated.assign = () => {};", 2),
            ("Object.assign = (target, source) => { source.defineFeature = () => {}; return target; };", 0),
            ("Object['assign'] = (target, source) => { source.defineFeature = () => {}; return target; };", 0),
            ("const alias = Object; alias.assign = (target, source) => { source.defineFeature = () => {}; return target; };", 0),
            ("const Object = {assign(target, source) { source.defineFeature = () => {}; return target; }};", 0),
        ] {
            write(dir.path(), &format!("forward.{extension}"), &format!("{before} const api = require('jest-cucumber'); Object.assign({{}}, api); module.exports = {{...api}};"));
            assert_source(dir.path(), extension, &format!("const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Required resource refusal withdraws later authority while retaining completed synchronous callbacks.
#[test]
fn callback_refused_load_snapshot_order() {
    use super::super::super::init_repository;
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        let root = dir.path();
        select_steps(root, extension);
        write(root, ".gitignore", "node_modules/\n");
        init_repository(root);
        for callee in ["api.defineFeature", "defineFeature"] {
            for (refused, completed, expected) in
                [(false, false, 2), (true, false, 0), (true, true, 2)]
            {
                let mut dependency = "module.exports = {};".to_owned();
                if refused {
                    dependency.push_str(&" ".repeat(8 * 1024 * 1024));
                }
                write(
                    root,
                    &format!("node_modules/oversized.{extension}"),
                    &dependency,
                );
                let callback = format!("{callee}({CALLBACK});");
                let (before, after) = if completed {
                    (callback.as_str(), "")
                } else {
                    ("", callback.as_str())
                };
                assert_source(root, extension, &format!("const api = require('jest-cucumber'); const defineFeature = api.defineFeature; const feature = api.loadFeature('login.feature'); {before} require('./node_modules/oversized'); {after}"), expected);
                if refused {
                    let output = run_on(root, &["--reporters", "jsonl", "--fail-on-incomplete"]);
                    assert_eq!(output.status.code(), Some(2));
                    assert_eq!(summary(&output.stdout)["corpus"]["incomplete"], true);
                    assert!(String::from_utf8_lossy(&output.stderr).contains("input limit"));
                }
            }
        }
    }
}
