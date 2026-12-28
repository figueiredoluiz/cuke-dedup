use super::{check, fixture, run_on, summary, write, CALLBACK, FORWARD};

#[path = "snapshots/load_boundaries.rs"]
mod load_boundaries;

#[path = "snapshots/refusal_boundaries.rs"]
mod refusal_boundaries;

#[path = "snapshots/initializer_boundaries.rs"]
mod initializer_boundaries;

/// Passive transitive loads contribute effects without granting callback exports.
#[test]
fn callback_transitive_initializer_effects() {
    for extension in ["js", "ts", "cts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for loader in ["require('./side');", "import './side';"] {
            let mut sources = vec![
                ("module.exports = {};", true),
                ("require('jest-cucumber').defineFeature = () => {};", false),
            ];
            if extension != "js" {
                sources.extend([
                    ("import api = require('jest-cucumber');", true),
                    (
                        "import api = require('jest-cucumber'); api.defineFeature = () => {};",
                        false,
                    ),
                ]);
            }
            for (source, trusted) in sources {
                write(dir.path(), &format!("side.{extension}"), source);
                write(
                    dir.path(),
                    &format!("forward.{extension}"),
                    &format!("{loader} {FORWARD}"),
                );
                check(dir.path(), extension, "", ".defineFeature", trusted);
            }
        }
    }
}

/// Erased and shadowed side-effect loads cannot execute their source's mutation.
#[test]
fn callback_erased_and_shadowed_loads_stay_neutral() {
    let dir = fixture("ts");
    select_steps(dir.path(), "ts");
    write(
        dir.path(),
        "side.ts",
        "require('jest-cucumber').defineFeature = () => {};",
    );
    for loader in [
        "import type {} from './side';",
        "{ const require = () => ({}); require('./side'); }",
    ] {
        write(dir.path(), "forward.ts", &format!("{loader} {FORWARD}"));
        check(dir.path(), "ts", "", ".defineFeature", true);
    }
}

/// A copied member captures its function before a later mutation of its original slot.
#[test]
fn callback_member_value_snapshot_order() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        for declaration in [
            "const {defineFeature: copied} = require('./forward');",
            "const copied = require('./forward').defineFeature;",
        ] {
            for before in [false, true] {
                let mutation = "require('./forward').defineFeature = () => {};";
                let operations = if before {
                    format!("{mutation} {declaration}")
                } else {
                    format!("{declaration} {mutation}")
                };
                assert_source(dir.path(), extension, &format!("const feature = require('./forward').loadFeature('login.feature'); {operations} copied({CALLBACK});"), if before {0} else {2});
            }
        }
    }
}

/// Escaping a named helper value does not expose a separate sibling callback binding.
#[test]
fn callback_named_esm_value_escape_preserves_siblings() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        write(
            dir.path(),
            &format!("forward.{extension}"),
            "export {defineFeature, loadFeature} from 'jest-cucumber';",
        );
        for (import, escape, call, expected) in [
            (
                "import {defineFeature, loadFeature} from './forward';",
                "unknown(loadFeature);",
                "defineFeature",
                2,
            ),
            (
                "import * as api from './forward';",
                "",
                "api.defineFeature",
                2,
            ),
            (
                "import * as api from './forward';",
                "unknown(api);",
                "api.defineFeature",
                0,
            ),
        ] {
            let load = if call.starts_with("api.") {
                "api.loadFeature"
            } else {
                "loadFeature"
            };
            assert_source(dir.path(), extension, &format!("{import} {escape} const feature = {load}('login.feature'); {call}({CALLBACK});"), expected);
        }
    }
}

/// Mixed TypeScript exports cannot turn a mutable CommonJS object into an immutable namespace.
#[test]
fn callback_mixed_exports_remain_mutable() {
    let dir = fixture("ts");
    select_steps(dir.path(), "ts");
    write(dir.path(), "forward.ts", "export const marker = 1; module.exports.suite = require('jest-cucumber').defineFeature; module.exports.loadFeature = require('jest-cucumber').loadFeature; module.exports.mutate = function () { this.suite = () => {}; };");
    check(dir.path(), "ts", "", ".suite", true);
    check(
        dir.path(),
        "ts",
        "require('./forward').mutate();",
        ".suite",
        false,
    );
}

/// Later copied own properties replace earlier callbacks just as literal own writes do.
#[test]
fn callback_later_copy_overrides_earlier_exports() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        for forward in ["module.exports = {...require('jest-cucumber'), ...require('./other')};", "module.exports = {...require('jest-cucumber')}; Object.assign(module.exports, require('./other'));"] {
            write(dir.path(), &format!("forward.{extension}"), forward);
            for (other, trusted) in [("module.exports = {};", true), ("module.exports.defineFeature = () => {};", false)] {
                write(dir.path(), &format!("other.{extension}"), other);
                check(dir.path(), extension, "", ".defineFeature", trusted);
            }
        }
    }
}

/// TypeScript import-equals executes in place rather than hoisting later effects over a completed call.
#[test]
fn callback_import_equals_load_effect_order() {
    let dir = fixture("ts");
    select_steps(dir.path(), "ts");
    write(
        dir.path(),
        "side.ts",
        "require('jest-cucumber').defineFeature = () => {}; module.exports = {}; ",
    );
    for before in [false, true] {
        let load = "import side = require('./side');";
        let call = format!("require('./forward').defineFeature({CALLBACK});");
        let operations = if before {
            format!("{load} {call}")
        } else {
            format!("{call} {load}")
        };
        assert_source(
            dir.path(),
            "ts",
            &format!(
                "const feature = require('./forward').loadFeature('login.feature'); {operations}"
            ),
            if before { 0 } else { 2 },
        );
    }
}

/// An uncertain later copy cannot leave stale callback authority from an earlier source.
#[test]
fn callback_uncertain_copy_sources_remove_prior_trust() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        write(
            dir.path(),
            &format!("forward.{extension}"),
            "module.exports = {...require('jest-cucumber'), ...require('./other')};",
        );
        for source in [
            "module.exports = unknownFactory();",
            "exports[key] = () => {};",
            "if (flag) module.exports = {};",
        ] {
            write(dir.path(), &format!("other.{extension}"), source);
            check(dir.path(), extension, "", ".defineFeature", false);
        }
        write(
            dir.path(),
            &format!("other.{extension}"),
            "module.exports = {};",
        );
        check(dir.path(), extension, "", ".defineFeature", true);
    }
}

/// Named values validate their initialization snapshot without exposing mutable sibling identities.
#[test]
fn callback_named_imports_validate_initial_values() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        write(
            dir.path(),
            &format!("forward.{extension}"),
            "export {defineFeature, loadFeature} from 'jest-cucumber';",
        );
        for (side, mutation, expected) in [
            ("module.exports = {};", "", 2),
            ("require('jest-cucumber').defineFeature = () => {};", "", 0),
            (
                "module.exports = {};",
                "require('jest-cucumber').defineFeature = () => {};",
                2,
            ),
        ] {
            write(dir.path(), &format!("side.{extension}"), side);
            assert_source(dir.path(), extension, &format!("import './side'; import {{defineFeature, loadFeature}} from './forward'; {mutation} const feature = loadFeature('login.feature'); defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Storing a module object in an unknown property exposes that object to later calls.
#[test]
fn callback_stored_module_values_escape() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        for (store, expected) in [
            ("", 2),
            ("require('./forward').stored = require('./other'); unknown(require('./forward').stored);", 0),
        ] {
            assert_source(dir.path(), extension, &format!("const feature = require('./other').loadFeature('login.feature'); {store} require('./other').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// A bare ESM load establishes a copy before later CommonJS reads of that same module.
#[test]
fn callback_bare_import_records_first_load() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        write(
            dir.path(),
            &format!("forward.{extension}"),
            "module.exports = {...require('jest-cucumber')};",
        );
        for (import, expected) in [("", 0), ("import './forward';", 2)] {
            assert_source(dir.path(), extension, &format!("{import} require('jest-cucumber').defineFeature = () => {{}}; const feature = require('./forward').loadFeature('login.feature'); require('./forward').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Explicitly returned module values remain escapes through ordinary and deferred callable forms.
#[test]
fn callback_returned_module_values_escape() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        for (escape, expected) in [
            ("function value() { return {}; } unknown(value());", 2),
            ("function value() { return api; } unknown(value());", 0),
            ("const value = () => api; unknown(value());", 0),
            ("function* value() { yield api; } unknown(value().next().value);", 0),
            ("function value() { throw api; } try { value(); } catch (error) { unknown(error); }", 0),
        ] {
            assert_source(dir.path(), extension, &format!("const api = require('./other'); const feature = require('./other').loadFeature('login.feature'); {escape} require('./other').defineFeature({CALLBACK});"), expected);
        }
    }
}

/// Default values can expose module objects without gaining registration provenance.
#[test]
fn callback_default_values_are_exclusion_only() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        write(
            dir.path(),
            &format!("bridge.{extension}"),
            "import api from 'jest-cucumber'; export default api;",
        );
        for module in ["jest-cucumber", "./bridge"] {
            for (before, after, callee, expected) in [
                ("", "", "require('./forward').defineFeature", 2),
                (
                    "api.defineFeature = () => {};",
                    "",
                    "require('./forward').defineFeature",
                    0,
                ),
                (
                    "",
                    "api.defineFeature = () => {};",
                    "require('./forward').defineFeature",
                    2,
                ),
                ("unknown(api);", "", "require('./forward').defineFeature", 0),
                ("", "", "api.defineFeature", 0),
            ] {
                assert_source(dir.path(), extension, &format!("import api from '{module}'; const feature = require('./forward').loadFeature('login.feature'); {before} {callee}({CALLBACK}); {after}"), expected);
            }
        }
    }
}

/// A callback-free namespace still shares the object later augmented by another module.
#[test]
fn callback_namespace_identity_without_exports() {
    for extension in ["js", "ts"] {
        let dir = fixture(extension);
        select_steps(dir.path(), extension);
        write(
            dir.path(),
            &format!("base.{extension}"),
            "module.exports = {};",
        );
        write(dir.path(), &format!("forward.{extension}"), "module.exports = require('./base'); Object.assign(module.exports, require('jest-cucumber'));");
        for (before, after, expected) in [
            ("", "", 2),
            ("base.defineFeature = () => {};", "", 0),
            ("", "base.defineFeature = () => {};", 2),
        ] {
            assert_source(dir.path(), extension, &format!("import * as base from './base'; const feature = require('./forward').loadFeature('login.feature'); {before} require('./forward').defineFeature({CALLBACK}); {after}"), expected);
        }
    }
}

/// Limits the fixture to its consumer so initializer diagnostics cannot mask the outcome.
fn select_steps(root: &std::path::Path, extension: &str) {
    write(
        root,
        ".cuke-dedup.json",
        &format!("{{\"definitions\":[\"steps.{extension}\"]}}"),
    );
}

/// Pins final definitions and a real handler finding for each copied-value control.
fn assert_source(root: &std::path::Path, extension: &str, source: &str, expected: usize) {
    write(root, &format!("steps.{extension}"), source);
    let output = run_on(root, &["--reporters", "jsonl"]);
    let report = summary(&output.stdout);
    assert_eq!(
        report["summary"]["definitionsAnalyzed"],
        expected,
        "{source}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        report["summary"]["byRule"]["duplicate-handler"] == 1,
        expected == 2,
        "{source}"
    );
}
