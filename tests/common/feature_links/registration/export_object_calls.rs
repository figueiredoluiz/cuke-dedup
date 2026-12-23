use super::{
    checked_stderr, partial_reexports::reexport_case_stderr, run_strict_changed, summary, write,
};

/// Calls receiving the CommonJS export object make a child's star omissions uncertain.
const EXPORT_OBJECT_CALLS: &[(&str, bool)] = &[
    (
        "Object.defineProperty(module.exports, 'missingSuite', { value: () => {} });",
        false,
    ),
    (
        "Object.defineProperty(exports, 'missingSuite', { value: () => {} });",
        false,
    ),
    ("Object.assign(exports, { missingSuite: () => {} });", false),
    ("mutate(exports);", false),
    ("mutate(module);", false),
    ("const target = exports; mutate(target);", false),
    ("const target = globalThis['exports']; mutate(target);", false),
    ("new Mutator(exports);", false),
    ("new Mutator(other);", true),
    (
        "if (flag) Object.defineProperty(exports, 'missingSuite', { value: () => {} });",
        false,
    ),
    (
        "Object.defineProperty((module.exports), 'missingSuite', { value: () => {} });",
        false,
    ),
    (
        "function later() { Object.defineProperty(exports, 'missingSuite', { value: () => {} }); }",
        false,
    ),
    (
        "Object.defineProperty(other, 'missingSuite', { value: () => {} });",
        true,
    ),
    (
        "(() => Object.defineProperty(exports, 'missingSuite', { value: () => {} }))();",
        false,
    ),
    (
        "(function () { Object.defineProperty(module.exports, 'missingSuite', { value: () => {} }); })();",
        false,
    ),
    ("new (function () { mutate(exports); })();", false),
    ("const x = (() => mutate(exports))();", false),
    ("(function () { exports.missingSuite = () => {}; })();", false),
    ("(function () { mutate(exports); }).call(null);", false),
    ("(function () { mutate(exports); }).apply(null, []);", false),
    ("function later() { mutate(exports); } later();", false),
    ("['a'].forEach(function () { mutate(exports); });", false),
    ("const later = () => mutate(exports);", false),
    ("const later = function () { mutate(exports); };", false),
    ("function* later() { mutate(exports); } later();", false),
    ("function* later() { mutate(other); } later();", true),
    ("const text = 'exports';", true),
    ("// exports\nconst text = 'unrelated';", true),
];

/// Exercise mutable export-object calls through the same final CLI outcome as stable star controls.
pub(super) fn assert_cases(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
    middle_path: &str,
) {
    assert_initializer(root, steps, source, forward, middle_path);
    let mut failures = Vec::new();
    for &(call, attributed) in EXPORT_OBJECT_CALLS {
        let middle = format!("export {{ defineFeature as missingSuite }} from './barrel'; {call}");
        let stderr = reexport_case_stderr(
            root,
            steps,
            source,
            forward,
            middle_path,
            (true, "", &middle, attributed),
        );
        if stderr.contains("1 call(s) import") != attributed
            || stderr.contains("look like step registrations") == attributed
            || (!attributed
                && !stderr.contains("module `./forward` could not be resolved statically"))
        {
            failures.push(format!("{call}: {stderr}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Module-load exposure changes completeness only when control flow can skip the call.
const INITIALIZER_CALLS: &[(&str, bool)] = &[
    ("const x = mutate(exports);", false),
    ("mutate(module);", false),
    ("new Mutator(exports);", false),
    ("new Mutator(module);", false),
    ("new Mutator(other);", false),
    ("if (mutate(exports)) {}", false),
    ("const x = mutate(exports) && flag;", false),
    ("const x = mutate(exports) ? true : false;", false),
    ("for (let x = mutate(exports); x; x--) {}", false),
    ("(function () { mutate(exports); }).call(null);", false),
    ("(function () { mutate(exports); }).apply(null, []);", false),
    (
        "if (flag) (function () { mutate(exports); }).bind(null);",
        false,
    ),
    ("if (flag) mutate(exports);", true),
    ("if (flag) new Mutator(exports);", true),
    ("if (flag) mutate(module);", true),
    ("if (flag) mutate((module));", true),
    ("if (flag) new Mutator(module);", true),
    ("if (flag) new Mutator((module));", true),
    ("if (flag) new Mutator(other);", false),
    ("if (flag) (function () { mutate(exports); })();", true),
    (
        "if (flag) (function () { mutate(exports); }).call(null);",
        true,
    ),
    (
        "if (flag) (function () { mutate(exports); }).apply(null, []);",
        true,
    ),
    (
        "if (flag) (function () { mutate(other); }).call(null);",
        false,
    ),
    ("const x = flag && mutate(exports);", true),
    ("const x = flag ? mutate(exports) : false;", true),
    ("switch (flag) { case 1: mutate(exports); }", true),
];

/// An initializer executes at module load; only control flow makes its export effects incomplete.
fn assert_initializer(
    root: &std::path::Path,
    steps: &str,
    source: &str,
    forward: &str,
    middle_path: &str,
) {
    let barrel = root.join("barrel.js");
    let previous = std::fs::read_to_string(&barrel).unwrap();
    write(root, "barrel.js", "export const helper = () => {};");
    write(
        root,
        forward,
        "export { defineFeature as liveSuite } from 'jest-cucumber'; export * from './middle';",
    );
    for &(call, incomplete) in INITIALIZER_CALLS {
        write(
            root,
            middle_path,
            &format!("export {{ defineFeature as missingSuite }} from 'jest-cucumber'; {call}"),
        );
        write(
            root,
            steps,
            &format!("{source}\nrequire('./forward').missingSuite(feature, test => test('two', steps => steps.given('other', () => work())));"),
        );
        assert_initializer_result(root, call, incomplete);
    }
    write(root, "barrel.js", &previous);
}

/// Check both the surviving registration and the independent strict-incomplete outcome.
fn assert_initializer_result(root: &std::path::Path, call: &str, incomplete: bool) {
    let output = run_strict_changed(root);
    assert_eq!(
        output.status.code(),
        Some(if incomplete { 2 } else { 1 }),
        "{call}"
    );
    let stderr = checked_stderr(&output, if incomplete { 2 } else { 1 });
    let report = summary(&output.stdout);
    assert_eq!(
        report["summary"]["definitionsAnalyzed"], 2,
        "{call}: {stderr}"
    );
    assert_eq!(
        report["summary"]["byRule"]["duplicate-handler"], 1,
        "{call}: {stderr}"
    );
    assert_eq!(
        report["corpus"]["incomplete"], incomplete,
        "{call}: {stderr}"
    );
}
