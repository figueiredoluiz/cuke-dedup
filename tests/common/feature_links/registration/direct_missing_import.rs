use super::{run_on, summary, write, READY_FEATURE};

const SECOND_DEFINITION: &str =
    "  missingSuite(feature, test => test('two', steps => steps.given('ready', () => work())));";
const SHADOWED_CALL: &str = "function shadow(missingSuite) { missingSuite(feature, test => test('two', steps => steps.given('ready', () => work()))); }";
const STEP_CALL: &str = "  missingSuite('ready', () => work());";

struct Case {
    label: &'static str,
    esm: bool,
    exported: &'static str,
    type_only: bool,
    target: Option<&'static str>,
    call: &'static str,
    status: i32,
    definitions: u64,
    incomplete: bool,
}

const CASES: &[Case] = &[
    Case {
        label: "TypeScript missing callback entrypoint",
        esm: false,
        exported: "defineFeature",
        type_only: false,
        target: None,
        call: SECOND_DEFINITION,
        status: 2,
        definitions: 1,
        incomplete: true,
    },
    Case {
        label: "ESM TypeScript missing callback entrypoint",
        esm: true,
        exported: "defineFeature",
        type_only: false,
        target: None,
        call: SECOND_DEFINITION,
        status: 2,
        definitions: 1,
        incomplete: true,
    },
    Case {
        label: "missing auto-bind entrypoint",
        esm: false,
        exported: "autoBindSteps",
        type_only: false,
        target: None,
        call: "  missingSuite();",
        status: 2,
        definitions: 1,
        incomplete: true,
    },
    Case {
        label: "missing factory entrypoint",
        esm: false,
        exported: "createBdd",
        type_only: false,
        target: None,
        call: "  missingSuite();",
        status: 2,
        definitions: 1,
        incomplete: true,
    },
    Case {
        label: "existing missing step import",
        esm: false,
        exported: "Given",
        type_only: false,
        target: None,
        call: STEP_CALL,
        status: 2,
        definitions: 1,
        incomplete: true,
    },
    Case {
        label: "uncalled missing import",
        esm: false,
        exported: "defineFeature",
        type_only: false,
        target: None,
        call: "",
        status: 0,
        definitions: 1,
        incomplete: false,
    },
    Case {
        label: "shadowed missing import",
        esm: false,
        exported: "defineFeature",
        type_only: false,
        target: None,
        call: SHADOWED_CALL,
        status: 0,
        definitions: 1,
        incomplete: false,
    },
    Case {
        label: "ordinary missing helper",
        esm: false,
        exported: "helper",
        type_only: false,
        target: None,
        call: SECOND_DEFINITION,
        status: 0,
        definitions: 1,
        incomplete: false,
    },
    Case {
        label: "erased type-only import",
        esm: false,
        exported: "defineFeature",
        type_only: true,
        target: None,
        call: "",
        status: 0,
        definitions: 1,
        incomplete: false,
    },
    Case {
        label: "materialized registration",
        esm: false,
        exported: "defineFeature",
        type_only: false,
        target: Some("export { defineFeature } from 'jest-cucumber';"),
        call: SECOND_DEFINITION,
        status: 1,
        definitions: 2,
        incomplete: false,
    },
];

/// Missing direct callback entrypoints stay incomplete only when their own binding is reached.
#[test]
fn direct_missing_registration_imports_preserve_final_outcomes() {
    let mut failures = Vec::new();
    for case in CASES {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write_case(root, case);
        let output = run_on(root, &["--reporters", "jsonl", "--fail-on-incomplete"]);
        let stderr = std::str::from_utf8(&output.stderr).unwrap();
        let report = summary(&output.stdout);
        let actual = (
            output.status.code(),
            report["summary"]["definitionsAnalyzed"].as_u64(),
            report["corpus"]["incomplete"].as_bool(),
            report["summary"]["byRule"]["duplicate-handler"] == 1,
        );
        let expected = (
            Some(case.status),
            Some(case.definitions),
            Some(case.incomplete),
            case.status == 1,
        );
        if actual != expected || module_warning(stderr, case) != case.incomplete {
            failures.push(format!(
                "{}: expected {expected:?}, got {actual:?}; {stderr}",
                case.label
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Checks that a strict warning names the source and unresolved emitted specifier.
fn module_warning(stderr: &str, case: &Case) -> bool {
    let emitted = if case.esm { ".mjs" } else { "" };
    let source = if case.esm { "steps.mts" } else { "steps.ts" };
    stderr.contains(&format!("module `./absent{emitted}`"))
        && stderr.contains(&format!("{source}:6:3"))
}

/// Writes one direct import with an independent supported definition as its positive control.
fn write_case(root: &std::path::Path, case: &Case) {
    let extension = if case.esm { "mts" } else { "ts" };
    let emitted = if case.esm { ".mjs" } else { "" };
    let type_only = if case.type_only { "type " } else { "" };
    write(root, "login.feature", READY_FEATURE);
    if let Some(target) = case.target {
        write(root, &format!("absent.{extension}"), target);
    }
    write(
        root,
        &format!("steps.{extension}"),
        &format!("// Direct registration import with a known control.\nimport {{ loadFeature, defineFeature as liveSuite }} from 'jest-cucumber';\nimport {type_only}{{ {} as missingSuite }} from './absent{emitted}';\nconst feature = loadFeature('login.feature');\nliveSuite(feature, test => test('one', steps => steps.given('ready', () => work())));\n{}", case.exported, case.call),
    );
}
