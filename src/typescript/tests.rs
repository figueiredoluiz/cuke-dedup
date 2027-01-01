use super::*;
use crate::model::Rule;
use crate::typescript::frameworks::{CUCUMBER_JS, CYPRESS_CUCUMBER, PLAYWRIGHT_BDD};
use std::fs;
use std::path::{Path, PathBuf};

/// Verify TypeScript control-flow kinds map to typed events and unknown kinds retain legacy spellings.
#[test]
fn control_flow_behavior_events_map_typescript_node_kinds_only() {
    use crate::model::{BehaviorEvent, ControlFlowOperation};

    let cases = [
        ("if_statement", ControlFlowOperation::If),
        ("switch_statement", ControlFlowOperation::Switch),
        ("for_statement", ControlFlowOperation::For),
        ("for_in_statement", ControlFlowOperation::ForIn),
        ("while_statement", ControlFlowOperation::While),
        ("do_statement", ControlFlowOperation::Do),
        ("return_statement", ControlFlowOperation::Return),
        ("throw_statement", ControlFlowOperation::Throw),
    ];

    for (node_kind, operation) in cases {
        let event = super::handler::control_flow_behavior_event(node_kind);
        assert_eq!(event, BehaviorEvent::ControlFlow(operation));
        assert_eq!(event.into_legacy(), node_kind);
    }

    let unknown = super::handler::control_flow_behavior_event("custom_statement");
    assert_eq!(
        unknown,
        BehaviorEvent::Legacy("custom_statement".to_owned())
    );
    assert_eq!(unknown.into_legacy(), "custom_statement");
}

/// Extract definitions from a TypeScript fixture using the standard test file.
fn extract_ts(source: &str) -> Vec<crate::model::StepDefinition> {
    extract(source, &file(TYPESCRIPT)).unwrap()
}

/// Build the standard step-file descriptor for the requested source language.
fn file(language: SourceLanguage) -> SourceFile {
    SourceFile {
        path: PathBuf::from("features/steps/example.ts"),
        language,
    }
}

/// Writes `source` to `name` under `directory` and extracts it as TypeScript through `session`.
fn extract_written(
    directory: &Path,
    name: &str,
    source: &str,
    session: &mut TypeScriptExtractionSession,
) -> Extraction {
    let path = directory.join(name);
    fs::write(&path, source).unwrap();
    let file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    extract_detailed_impl(source, &file, session).unwrap()
}

/// Verify supported framework entrypoints preserve duplicate-matcher findings and attribution while unsupported paths yield none.
#[test]
fn framework_entrypoints_preserve_duplicate_findings_and_attribution() {
    let directory = tempfile::tempdir().unwrap();
    let config = crate::config::Config::load(directory.path(), Default::default()).unwrap();
    for (module, framework) in [
        ("@cucumber/cucumber", CUCUMBER_JS),
        ("cucumber", CUCUMBER_JS),
        ("playwright-bdd", PLAYWRIGHT_BDD),
        ("playwright-bdd/decorators", PLAYWRIGHT_BDD),
        ("@badeball/cypress-cucumber-preprocessor", CYPRESS_CUCUMBER),
        ("cypress-cucumber-preprocessor/steps", CYPRESS_CUCUMBER),
        ("cypress-cucumber-preprocessor", Framework::UNKNOWN),
        ("playwright-bdd/decorators-extra", Framework::UNKNOWN),
        ("@cucumber/cucumber-extra", Framework::UNKNOWN),
        ("@cucumber/cucumber/unknown", Framework::UNKNOWN),
    ] {
        for binding in [
            format!("import {{ Given as Setup }} from '{module}';"),
            format!("const {{ Given: Setup }} = require('{module}');"),
        ] {
            let body = if module == "playwright-bdd/decorators" {
                "class Steps {
                    @Setup('same step') first() { firstAction(); }
                    @Setup('same step') second() { secondAction(); }
                }"
            } else {
                "Setup('same step', () => firstAction());
                 Setup('same step', () => secondAction());"
            };
            let definitions = extract_ts(&format!("{binding}\n{body}"));
            let supported = framework != Framework::UNKNOWN;
            assert_eq!(
                definitions.len(),
                if supported { 2 } else { 0 },
                "{binding}"
            );
            assert!(
                definitions
                    .iter()
                    .all(|definition| definition.framework == framework),
                "{binding}"
            );
            let result = crate::analysis::analyze(definitions, vec![], &config).unwrap();
            assert_eq!(
                result
                    .findings
                    .iter()
                    .filter(|finding| finding.rule == Rule::DuplicateMatcher)
                    .count(),
                usize::from(supported),
                "{binding}",
            );
            if !supported {
                assert!(result.findings.is_empty(), "{binding}");
            }
        }
    }
}

/// Verify aliased Cucumber imports and regex registrations retain canonical names and matcher data.
#[test]
fn extracts_cucumber_import_alias_and_regex() {
    let source = r#"
import { Given as G, Then } from '@cucumber/cucumber';
G('a user named {string}', async (name: string) => {
  await createUser(name);
});
Then(/^the user exists$/, function () { expect(this.user).toBeTruthy(); });
"#;
    let definitions = extract(source, &file(TYPESCRIPT)).unwrap();
    assert_eq!(definitions.len(), 2);
    assert_eq!(definitions[0].registration, "Given");
    assert_eq!(definitions[0].normalized_matcher, "a user named {string}");
    assert_eq!(definitions[1].matcher_kind, MatcherKind::RegularExpression);
    assert_eq!(definitions[1].matcher, "^the user exists$");
}

/// Verify destructured Playwright factory aliases retain registration and framework provenance.
#[test]
fn extracts_playwright_bdd_destructuring_alias() {
    let source = r#"
import { createBdd } from 'playwright-bdd';
const { Given: Setup, Then } = createBdd(test);
Setup(`a loaded page`, async ({ page }) => { await page.goto('/'); });
"#;
    let definitions = extract(source, &file(TYPESCRIPT)).unwrap();
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].framework, PLAYWRIGHT_BDD);
    assert_eq!(definitions[0].registration, "Given");
}

/// Verify Cypress Cucumber imports attribute extracted definitions to the Cypress framework.
#[test]
fn extracts_cypress_cucumber_preprocessor_definitions() {
    let source = r#"
import { Given as Setup, Then } from '@badeball/cypress-cucumber-preprocessor';
Setup('a Cypress project', () => cy.visit('/'));
Then('the page is visible', () => cy.get('main').should('be.visible'));
"#;
    let definitions = extract(source, &file(TYPESCRIPT)).unwrap();
    assert_eq!(definitions.len(), 2);
    assert!(definitions
        .iter()
        .all(|definition| definition.framework == CYPRESS_CUCUMBER));
}

/// Verify supported legacy registration modules work through both ESM aliases and CommonJS namespaces.
#[test]
fn extracts_supported_legacy_cucumber_registration_modules_in_esm_and_cjs() {
    for (module, expected_framework) in [
        ("cucumber", CUCUMBER_JS),
        ("cypress-cucumber-preprocessor/steps", CYPRESS_CUCUMBER),
    ] {
        for (syntax, matcher) in [
            (
                format!(
                    "import {{ Given as Setup }} from '{module}';\nSetup('esm {module}', () => work());"
                ),
                format!("esm {module}"),
            ),
            (
                format!(
                    "const legacy = require('{module}');\nlegacy.Given('cjs {module}', () => work());"
                ),
                format!("cjs {module}"),
            ),
        ] {
            let definitions = extract_ts(&syntax);
            assert_eq!(definitions.len(), 1, "{module}: {syntax}");
            assert_eq!(definitions[0].matcher, matcher);
            assert_eq!(definitions[0].registration, "Given");
            assert_eq!(definitions[0].framework, expected_framework);
        }
    }
}

/// Verify the legacy Cypress root and similar unsupported subpaths do not supply registrations.
#[test]
fn legacy_cypress_preprocessor_root_and_similar_prefixes_are_not_registration_modules() {
    for module in [
        "cypress-cucumber-preprocessor",
        "cypress-cucumber-preprocessor/steps-extra",
    ] {
        let source = format!(
            "import {{ Given as Setup }} from '{module}';\nSetup('not a registration export', () => work());"
        );
        assert!(extract_ts(&source).is_empty(), "{module}");
    }
}

/// Verify decorator-only `Step` and fixture exports are not invented as ordinary registration APIs.
#[test]
fn playwright_step_decorator_name_is_not_invented_for_other_framework_modules() {
    for source in [
        "import { Step } from '@cucumber/cucumber';\nStep('not exported', () => work());",
        "const { Step } = require('@badeball/cypress-cucumber-preprocessor');\nStep('not exported', () => work());",
    ] {
        assert!(extract_ts(source).is_empty(), "{source}");
    }

    assert!(extract_ts(
        "import { Fixture as Given } from 'playwright-bdd/decorators';\nGiven('not a step registration', () => work());"
    )
    .is_empty());
}

/// Verify aliased Playwright decorators retain matchers, metadata, and equivalent renamed method fingerprints.
#[test]
fn extracts_playwright_bdd_method_decorators_with_aliases_and_options() {
    let source = r#"
import { Fixture, Given as Setup, Step } from 'playwright-bdd/decorators';

export class TodoSteps {
  @Fixture('ignored fixture metadata')
  page = {};

  @Setup('a prepared todo', { timeout: 1000 })
  async prepare({ page: localPage }) { await localPage.goto('/todos'); }

  @Step(`the todo is visible`)
  async verify({ page }) { await page.goto('/todos'); }
}
"#;

    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 2);
    assert_eq!(definitions[0].matcher, "a prepared todo");
    assert_eq!(definitions[0].registration, "Given");
    assert_eq!(definitions[1].matcher, "the todo is visible");
    assert_eq!(definitions[1].registration, "Step");
    assert!(definitions
        .iter()
        .all(|definition| definition.framework == PLAYWRIGHT_BDD));
    assert!(definitions
        .iter()
        .all(|definition| definition.handler.comparable));
    assert_eq!(
        definitions[0].handler.alpha_normalized,
        definitions[1].handler.alpha_normalized
    );
    assert!(definitions[0]
        .handler
        .source_snippet
        .contains("localPage.goto"));
    assert!(!definitions[0].handler.source_snippet.contains("prepare"));
}

/// Verify CommonJS decorator namespaces retain Playwright registration provenance.
#[test]
fn extracts_playwright_bdd_method_decorators_from_cjs_namespaces() {
    let source = r#"
const decorators = require('playwright-bdd/decorators');
class WorkspaceSteps {
  @decorators.Given('a CJS decorator')
  async prepare() { await work(); }
}
"#;

    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].matcher, "a CJS decorator");
    assert_eq!(definitions[0].registration, "Given");
    assert_eq!(definitions[0].framework, PLAYWRIGHT_BDD);
}

/// Verify Playwright method decorators extract without diagnostics under both JavaScript file extensions.
#[test]
fn extracts_playwright_bdd_method_decorators_with_javascript_grammar() {
    let source = r#"
import { Given } from 'playwright-bdd/decorators';
class JavaScriptSteps {
  @Given('a JavaScript decorator')
  async prepare() { await work(); }
}
"#;
    for extension in ["js", "jsx"] {
        let source_file = SourceFile {
            path: PathBuf::from(format!("features/steps/example.{extension}")),
            language: JAVASCRIPT,
        };
        let extracted = extract_detailed(source, &source_file).unwrap();
        assert!(extracted.diagnostics.is_empty(), "{extension}");
        assert_eq!(extracted.definitions.len(), 1, "{extension}");
        assert_eq!(extracted.definitions[0].matcher, "a JavaScript decorator");
        assert_eq!(extracted.definitions[0].framework, PLAYWRIGHT_BDD);
    }
}

/// Verify unsupported CommonJS exports shadow ambient registration names rather than creating definitions.
#[test]
fn unsupported_cjs_destructured_exports_shadow_ambient_registration_names() {
    for source in [
        r#"
const { Fixture: Given } = require('playwright-bdd/decorators');
Given('not a decorator registration', () => work());
"#,
        r#"
const { unsupported: Given } = require('cypress-cucumber-preprocessor/steps');
Given('not a legacy Cypress registration', () => work());
"#,
    ] {
        assert!(extract_ts(source).is_empty(), "{source}");
    }
}

/// Verify call and decorator APIs are not interchangeable and factory results do not invent `Step`.
#[test]
fn call_and_decorator_registration_apis_are_not_interchangeable() {
    let decorator_as_call = r#"
import { Given } from 'playwright-bdd/decorators';
Given('not an ordinary registration', () => work());
"#;
    assert!(extract_ts(decorator_as_call).is_empty());

    let call_as_decorator = r#"
import { createBdd } from 'playwright-bdd';
const { Given } = createBdd();
class InvalidSteps {
  @Given('not a decorator registration')
  async prepare() { await work(); }
}
"#;
    assert!(extract_ts(call_as_decorator).is_empty());

    let cucumber_call_as_decorator = r#"
import { Given } from '@cucumber/cucumber';
class InvalidCucumberSteps {
  @Given('not a Cucumber decorator')
  prepare() { work(); }
}
"#;
    assert!(extract_ts(cucumber_call_as_decorator).is_empty());

    let unsupported_create_bdd_export = r#"
import { createBdd } from 'playwright-bdd';
const { Step } = createBdd();
Step('not exported by createBdd', () => work());
"#;
    assert!(extract_ts(unsupported_create_bdd_export).is_empty());
}

/// Verify local re-exports retain Playwright decorator registration provenance.
#[test]
fn project_reexports_preserve_playwright_decorator_registration_provenance() {
    let source = r#"
import { Setup } from './decorators';
class WorkspaceSteps {
  @Setup('a re-exported decorator')
  async prepare() { await work(); }
}
"#;
    let extracted = extract_in_project(
        &[(
            "decorators.ts",
            "export { Given as Setup } from 'playwright-bdd/decorators';\n",
        )],
        source,
    );
    assert!(extracted.diagnostics.is_empty());
    assert_eq!(extracted.definitions.len(), 1);
    assert_eq!(extracted.definitions[0].registration, "Given");
    assert_eq!(extracted.definitions[0].framework, PLAYWRIGHT_BDD);
}

/// Verify dynamic decorator matchers warn without creating definitions.
#[test]
fn dynamic_playwright_bdd_decorator_matchers_warn_without_inventing_definitions() {
    let source = r#"
import { Given } from 'playwright-bdd/decorators';
class DynamicSteps {
  @Given(computeMatcher())
  async prepare() { await work(); }
}
"#;
    let file = file(TYPESCRIPT);
    let extracted = extract_detailed(source, &file).unwrap();

    assert!(extracted.definitions.is_empty());
    assert!(extracted.diagnostics.iter().any(|diagnostic| diagnostic
        .message
        .contains("dynamic or unsupported step matcher")));
}

/// Verify decorated pending and unimplemented methods remain trivial handlers.
#[test]
fn decorated_stub_methods_keep_the_existing_trivial_handler_guard() {
    let source = r#"
import { Given, Then } from 'playwright-bdd/decorators';
class PendingSteps {
  @Given('a pending setup')
  async prepare() { await pending(); }

  @Then('a pending result')
  verify() { throw new Error('not implemented'); }
}
"#;
    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 2);
    assert!(definitions
        .iter()
        .all(|definition| definition.handler.trivial));
}

/// Verify method fingerprints preserve async, static, generator, and default-initializer semantics while tolerating parameter renames.
#[test]
fn decorated_method_fingerprints_include_runtime_declaration_semantics() {
    let source = r#"
import { Given, When, Then, Step } from 'playwright-bdd/decorators';
class RuntimeSemantics {
  @Given('async handler')
  async asyncHandler(value) { return work(value); }

  @When('sync handler')
  syncHandler(value) { return work(value); }

  @Then('first default')
  withFirstDefault(value = first()) { return work(value); }

  @Step('second default')
  withSecondDefault(value = second()) { return work(value); }

  @Given('renamed default one')
  renamedDefaultOne(value = seed()) { return work(value); }

  @When('renamed default two')
  renamedDefaultTwo(renamed = seed()) { return work(renamed); }

  @Then('static handler')
  static staticHandler(value) { return work(value); }

  @Step('instance handler')
  instanceHandler(value) { return work(value); }

  @Given('generator handler')
  *generatorHandler(value) { return work(value); }
}
"#;
    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 9);
    assert_ne!(
        definitions[0].handler.alpha_normalized, definitions[1].handler.alpha_normalized,
        "async and sync methods are behaviorally distinct"
    );
    assert_ne!(
        definitions[2].handler.alpha_normalized, definitions[3].handler.alpha_normalized,
        "different default initializers must remain visible"
    );
    assert!(definitions[2]
        .handler
        .behavior_signature
        .iter()
        .any(|event| event == "call:first"));
    assert!(!definitions[2].handler.trivial);
    assert_eq!(
        definitions[4].handler.alpha_normalized, definitions[5].handler.alpha_normalized,
        "renaming a parameter must not change an equivalent defaulted handler"
    );
    assert_ne!(
        definitions[6].handler.alpha_normalized, definitions[7].handler.alpha_normalized,
        "static and instance methods are behaviorally distinct"
    );
    assert_ne!(
        definitions[7].handler.alpha_normalized, definitions[8].handler.alpha_normalized,
        "generator and ordinary methods are behaviorally distinct"
    );
}

/// Verify comments between method modifiers and names do not erase async or static identity.
#[test]
fn decorated_method_modifiers_are_detected_across_comments() {
    let source = r#"
import { Given, When, Then, Step } from 'playwright-bdd/decorators';
class CommentedModifiers {
  @Given('commented async')
  async/**/commentedAsync(value) { return work(value); }

  @When('ordinary sync')
  ordinarySync(value) { return work(value); }

  @Then('commented static')
  static/* note */commentedStatic(value) { return work(value); }

  @Step('ordinary instance')
  ordinaryInstance(value) { return work(value); }
}
"#;
    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 4);
    assert_ne!(
        definitions[0].handler.alpha_normalized,
        definitions[1].handler.alpha_normalized
    );
    assert_ne!(
        definitions[2].handler.alpha_normalized,
        definitions[3].handler.alpha_normalized
    );
}

/// Verify missing matchers and decorators on non-method members warn without creating definitions.
#[test]
fn malformed_decorator_registrations_warn_without_crossing_class_members() {
    let source = r#"
import { Given } from 'playwright-bdd/decorators';
class InvalidSteps {
  @Given()
  emptyMatcher() { work(); }

  @Given('not attached to a method')
  value = 1;
}
"#;
    let extracted = extract_detailed(source, &file(TYPESCRIPT)).unwrap();
    assert!(extracted.definitions.is_empty());
    assert!(extracted.diagnostics.iter().any(|diagnostic| diagnostic
        .message
        .contains("dynamic or unsupported step matcher")));
    let dropped = extracted
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message.contains("no static handler"))
        .unwrap();
    assert!(crate::source_adapter::is_completeness_diagnostic(dropped));
    assert_eq!((dropped.location.line, dropped.location.column), (7, 4));
}

/// Verify project imports and workspace exports propagate the resolved framework to definitions.
#[test]
fn project_resolved_registrations_propagate_framework_metadata() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("support")).unwrap();
    fs::create_dir_all(directory.path().join("packages/bdd/src")).unwrap();
    fs::write(
        directory.path().join("package.json"),
        r##"{"imports":{"#bdd":"./support/world.ts"},"workspaces":["packages/*"]}"##,
    )
    .unwrap();
    fs::write(
        directory.path().join("support/world.ts"),
        "export { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("packages/bdd/package.json"),
        r#"{"name":"@example/bdd","exports":"./src/index.ts"}"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("packages/bdd/src/index.ts"),
        "export { Given } from 'playwright-bdd';\n",
    )
    .unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    for (name, module, expected) in [
        ("imports.ts", "#bdd", CUCUMBER_JS),
        ("workspace.ts", "@example/bdd", PLAYWRIGHT_BDD),
    ] {
        let extracted = extract_written(
            directory.path(),
            name,
            &format!("import {{ Given }} from '{module}';\nGiven('resolved', () => work());\n"),
            &mut session,
        );
        assert_eq!(extracted.definitions.len(), 1, "{module}");
        assert_eq!(extracted.definitions[0].framework, expected, "{module}");
    }
}

/// Each edge selects a package condition by its own syntax, independent of session order.
#[test]
fn package_registration_conditions_follow_loader_syntax() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("package.json"),
        r##"{
          "name":"fixture-bdd","workspaces":["packages/*"],
          "exports":{".":{"node":{"import":"./module.mjs"},"require":"./module.cjs"},"./array":[{"import":"./module.mjs","require":"./module.cjs"},42]},
          "imports":{
            "#local":{"require":"./module.cjs","import":"./module.mjs"},
            "#forward":"fixture-bdd",
            "#esm-only":{"import":"./module.mjs"},
            "#cjs-only":{"require":"./module.cjs"},
            "#blocked":{"node":{"require":null},"default":"./module.mjs"},
            "#alternatives":{"node":[{"import":"./module.mjs"}],"require":"./module.cjs"},
            "#nested":{"node":[[{"require":"./module.cjs"}]],"default":"./module.mjs"},
            "#empty":{"node":[],"default":"./module.mjs"},
            "#null":{"node":[null,{"import":"./module.mjs"}],"default":"./module.cjs"},
            "#array":{"import":["./module.mjs",42],"require":[["./module.cjs",false],42]},
            "#retry":["./missing.ts","#local",false],
            "#priority":{"default":"./module.cjs","import":"./module.mjs"}
          }
        }"##,
    )
    .unwrap();
    let package = root.join("packages/world");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"@test/world","exports":{"import":"./empty.mjs","require":"./world.cjs"}}"#,
    )
    .unwrap();
    fs::write(package.join("empty.mjs"), "export {};").unwrap();
    fs::write(
        package.join("world.cjs"),
        "const { Then } = require('@cucumber/cucumber'); module.exports = { register: Then };",
    )
    .unwrap();
    for (file, source) in [
        (
            "module.mjs",
            "export { Given as register } from '@cucumber/cucumber';",
        ),
        (
            "module.cjs",
            "const { When } = require('@cucumber/cucumber'); module.exports = { register: When };",
        ),
        (
            "bridge.mjs",
            "import { register as bound } from '#local'; export { bound as register };",
        ),
        (
            "bridge.cjs",
            "exports.register = require('#local').register;",
        ),
        ("forward.cjs", "module.exports = require('#local');"),
        ("spread.cjs", "module.exports = { ...require('#local') };"),
    ] {
        fs::write(root.join(file), source).unwrap();
    }
    for (module, imported, required) in [
        ("@test/world", None, Some("Then")),
        ("#local", Some("Given"), Some("When")),
        ("fixture-bdd", Some("Given"), Some("When")),
        ("fixture-bdd/array", Some("Given"), Some("When")),
        ("#forward", Some("Given"), Some("When")),
        ("#esm-only", Some("Given"), None),
        ("#cjs-only", None, Some("When")),
        ("#blocked", Some("Given"), None),
        ("#alternatives", Some("Given"), Some("When")),
        ("#nested", Some("Given"), Some("When")),
        ("#empty", None, None),
        ("#null", Some("Given"), None),
        ("#array", Some("Given"), Some("When")),
        ("#retry", Some("Given"), Some("When")),
        ("#priority", Some("When"), Some("When")),
        ("./bridge.mjs", Some("Given"), Some("Given")),
        ("./bridge.cjs", Some("When"), Some("When")),
        ("./forward.cjs", Some("When"), Some("When")),
        ("./spread.cjs", Some("When"), Some("When")),
    ] {
        for order in [[true, false], [false, true]] {
            let mut session = TypeScriptExtractionSession::for_root(root, &[], &[]);
            for require in order {
                let (name, binding, expected) = if require {
                    (
                        "steps.cjs",
                        format!("const {{ register }} = require('{module}');"),
                        required,
                    )
                } else {
                    (
                        "steps.mjs",
                        format!("import {{ register }} from '{module}';"),
                        imported,
                    )
                };
                let result = extract_written(
                    root,
                    name,
                    &format!("{binding}\nregister('parcel ready', () => shipParcel());"),
                    &mut session,
                );
                let actual: Vec<_> = result
                    .definitions
                    .iter()
                    .map(|d| d.registration.as_str())
                    .collect();
                assert_eq!(
                    actual,
                    expected.into_iter().collect::<Vec<_>>(),
                    "{module} {name} {order:?}"
                );
            }
        }
    }
    let mut session = TypeScriptExtractionSession::for_root(root, &[], &[]);
    let result = extract_written(
        root, "mixed.ts",
        "import { register } from '#local'; import b = require('#local'); register('one', () => a()); b.register('two', () => z());",
        &mut session,
    );
    let actual: Vec<_> = result
        .definitions
        .iter()
        .map(|d| d.registration.as_str())
        .collect();
    assert_eq!(actual, ["Given", "When"]);
}

/// A missing require target retains the package at reached registration aliases without granting trust.
#[test]
fn unresolved_require_bindings_report_the_package_at_the_call() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("package.json"),
        r#"{"name":"steps","exports":{"import":"./api.cjs"}}"#,
    )
    .unwrap();
    fs::write(
        root.join("api.cjs"),
        "const { Given } = require('@cucumber/cucumber'); module.exports = { Given };",
    )
    .unwrap();
    let mut session = TypeScriptExtractionSession::for_root(root, &[], &[]);
    for (binding, call, definitions, missing) in [
        ("const { Given: step } = require('steps');", "step", 0, true),
        ("import { Given as step } from 'steps';", "step", 1, false),
        ("const api = require('steps');", "api.Given", 0, true),
        (
            "const api = require('steps'); const { Given: step } = api;",
            "step",
            0,
            true,
        ),
        (
            "const api = require('steps'); const step = api.Given;",
            "step",
            0,
            true,
        ),
        (
            "const api = require('steps'); let step; step = api['Given'];",
            "step",
            0,
            true,
        ),
        (
            "const { Given: G } = require('steps'); const step = G;",
            "step",
            0,
            true,
        ),
        (
            "const { other: step } = require('steps');",
            "step",
            0,
            false,
        ),
        (
            "const { Given: step } = require('steps');",
            "other",
            0,
            false,
        ),
        (
            "const api = require('steps'); const step = api.helper.Given;",
            "step",
            0,
            false,
        ),
        (
            "const api = require('steps'); const step = api[dynamic];",
            "step",
            0,
            false,
        ),
        (
            "const { Given: step } = require('steps'); function f(step) { step('x', work); }",
            "other",
            0,
            false,
        ),
        ("const api = require('steps');", "api.then", 0, false),
        ("const { then: step } = require('steps');", "step", 0, false),
        (
            "const require = mock; const { Given: step } = require('steps');",
            "step",
            0,
            false,
        ),
    ] {
        let source = format!("\n{binding}\n  {call}('sample', () => run());");
        let result = extract_written(root, "case.ts", &source, &mut session);
        assert_eq!(result.definitions.len(), definitions, "{source}");
        let warnings = result
            .diagnostics
            .iter()
            .filter(|d| crate::source_adapter::is_completeness_diagnostic(d))
            .collect::<Vec<_>>();
        assert_eq!(
            warnings.len(),
            usize::from(missing),
            "{source}: {warnings:?}"
        );
        for warning in warnings {
            assert_eq!((warning.location.line, warning.location.column), (3, 3));
            assert!(
                warning.message.contains("unresolved module `steps`"),
                "{source}: {warning:?}"
            );
        }
    }
}

/// A helper replacement changes only later calls to that same package alias.
#[test]
fn partial_package_alias_warnings_follow_straight_line_replacements() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("package.json"),
        r#"{"name":"pkg","exports":"./steps.cjs"}"#,
    )
    .unwrap();
    fs::write(
        root.join("steps.cjs"),
        "const { Given } = require('@cucumber/cucumber'); exports.sibling = Given;",
    )
    .unwrap();
    let mut session = TypeScriptExtractionSession::for_root(root, &[], &[]);
    let call = "step('parcel', () => ship());";
    let bindings = [
        "let step = api.register;",
        "let step = api['register'];",
        "let { register: step } = require('pkg');",
        "let { 'register': step } = api;",
    ];
    let mut check = |binding: &str, before: &str, after: &str, line: Option<usize>| {
        let source = format!(
            "const api = require('pkg');\napi.sibling('live', () => work());\n{binding}\n{before}\n  {call}{after}"
        );
        let result = extract_written(root, "case.ts", &source, &mut session);
        assert_eq!(result.definitions.len(), 1, "{source}");
        let warnings: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| crate::source_adapter::is_completeness_diagnostic(d))
            .collect();
        assert_eq!(
            warnings.len(),
            usize::from(line.is_some()),
            "{source}: {warnings:?}"
        );
        if let Some(line) = line {
            let warning = warnings[0];
            assert_eq!(
                (warning.location.line, warning.location.column),
                (line, 3),
                "{source}"
            );
            assert!(
                warning.message.contains("1 call(s)")
                    && warning.message.contains("unresolved module `pkg`"),
                "{warning:?}"
            );
        }
    };
    for binding in bindings {
        for (before, after, warn) in [
            ("", "", true),
            ("step = () => {};", "", false),
            ("step = function() {}; work();", "", false),
            ("step = function*() {};", "", false),
            ("", "step = () => {};", true),
            ("", "step = () => {}; step('later', () => ship());", true),
            ("if (flag) step = () => {};", "", true),
            ("step = () => {}; step &&= api.register;", "", true),
            (
                "step = () => {}; if (flag) { step = api.register; }",
                "",
                true,
            ),
            ("step = () => {};", "step = api.register;", false),
            ("step = () => {}; function later() {", "}", true),
            ("function later() { step = () => {}; }", "", true),
            ("{ let step; step = () => {}; }", "", true),
            ("step = () => {}; step = api.register;", "", true),
            ("function run() { step = () => {};", "}", false),
        ] {
            check(binding, before, after, warn.then_some(5));
        }

        let first = binding.replacen("let", "var", 1);
        let replaced = format!("{first} step = () => {{}};");
        for helper in [
            "var step = () => {};",
            "var before = 1, step = function() {}, after = 1;",
            "var step = (function*() {});",
            "var step = (() => {}) as any;",
        ] {
            check(&first, helper, "", None);
            check(&replaced, helper, "", None);
            check(&first, "", helper, Some(5));
            check(&replaced, "", helper, None);
            check(&first, &format!("{helper} {first}"), "", Some(5));
            check(&first, &format!("if (flag) {helper}"), "", Some(5));
            check(&first, &format!("if (flag) {{ {helper} }}"), "", Some(5));
        }
        check(&first, "var { step } = () => {};", "", Some(5));
        for (function, warning) in [
            ("(text, handler) => api.register(text, handler)", Some(5)),
            ("function(t, h) { return api['register'](t, h); }", Some(5)),
            ("function*(t, h) { yield api.register(t, h); }", Some(5)),
            ("(...args) => api.register(...args)", Some(5)),
            ("(t, h, x = api.register(t, h)) => {}", Some(5)),
            ("({ x = api.register(text, handler) }) => {}", Some(5)),
            ("(text: string, handler) => { /* empty */ ; }", None),
            ("function(t, h) { /* empty */ }", None),
            ("text => {}", None),
        ] {
            check(binding, &format!("step = {function};"), "", warning);
            check(&replaced, &format!("var step = {function};"), "", warning);
        }
        let saved = format!("{first} var saved = step; step = () => {{}};");
        for restore in [
            "var step = saved;",
            "var step = unknown();",
            "var { x: step } = { x: saved };",
            "var [step] = [saved];",
        ] {
            check(&saved, restore, "", Some(5));
            check(&saved, "", restore, None);
            check(&saved, &format!("{restore} step = () => {{}};"), "", None);
        }
        check(&saved, "var step;", "", None);
        check(&saved, "{ let step = saved; }", "", None);
        check("function later() {", "", &format!("}} {first}"), Some(5));
        check("", "step = () => {};", &first, None);
        for next in bindings {
            let restore = next.replacen("let", "var", 1);
            let helper = "step = () => {};";
            check(&first, helper, &restore, None);
            check(&first, &format!("{helper} {restore}"), "", Some(5));
            check(&first, helper, &format!("\n{restore}\n  {call}"), Some(7));
        }
    }
}

/// Only reached registration-shaped calls through missing package exports are incomplete.
#[test]
fn missing_package_registration_aliases_are_diagnostic_only() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("package.json"),
        r##"{"name":"pkg","exports":{"./bridge":"./bridge.ts","./esm-*":"./esm-*.mjs","./*":{"require":"./*.cjs","import":"./valid.cjs"}}}"##,
    )
    .unwrap();
    let partial = "const local = () => {}; module.exports = { sibling: Given, helper: () => {}, local, method() {} };";
    let forward = "exports.register = require('./absent.cjs').register;";
    for (name, body) in [
        ("valid", "module.exports = { register: Given };"),
        ("methods", "function register() {} module.exports = { sibling: Given, register, When: () => {}, 1() {} };"),
        ("partial", partial),
        ("forward", &format!("exports.sibling = Given; {forward}")),
        ("sole", forward),
        ("chain", "exports.register = require('./sole.cjs').register;"),
        ("relay", "module.exports = require('./chain.cjs');"),
        ("copy", "module.exports = require('./partial.cjs');"),
        ("named", "exports.sibling = Given; exports.register = require('./copy.cjs').helper;"),
        ("masked", "module.exports = { ...require('./relay.cjs'), register: () => {} };"),
        ("lost", "module.exports = { ...require('./named.cjs') }; module.exports.register = require('./sole.cjs').register;"),
        ("replaced", &format!("exports.register = () => {{}}; exports.sibling = Given; {forward}")),
        ("indirect", "const register = require('./absent.cjs').register; module.exports = { sibling: Given, register };"),
    ] {
        fs::write(root.join(format!("{name}.cjs")), format!("const {{ Given }} = require('@cucumber/cucumber'); {body}")).unwrap();
    }
    fs::write(
        root.join("other-helper.cjs"),
        "module.exports = { helper: () => {} };",
    )
    .unwrap();
    fs::write(
        root.join("provider.mjs"),
        "export { Given as helper } from '@cucumber/cucumber';",
    )
    .unwrap();
    fs::write(
        root.join("bridge.ts"),
        "import { register } from './valid.cjs'; module.exports = { register };",
    )
    .unwrap();
    fs::write(
        root.join("esm-incomplete.mjs"),
        "export { defineFeature as suite } from 'jest-cucumber'; export * from './absent.mjs';",
    )
    .unwrap();
    let conflict = "export * from './other-helper.cjs';";
    let explicit = "export { helper } from './partial.cjs';";
    let star = "export * from './partial.cjs';";
    let missing = "export { register as helper } from './absent.cjs';";
    for (name, exports) in [
        (
            "named",
            "export { helper as register } from './partial.cjs';",
        ),
        ("star", star),
        (
            "relay",
            "export { helper as register } from './esm-star.mjs';",
        ),
        (
            "provider",
            &format!("{star} export * from './provider.mjs';"),
        ),
        ("conflict", &format!("{star} {conflict}")),
        ("reverse", &format!("{conflict} {star}")),
        ("nested", "export * from './esm-conflict.mjs';"),
        (
            "diamond",
            &format!("{star} export * from './esm-star.mjs';"),
        ),
        ("winner", &format!("{explicit} {star} {conflict}")),
        ("winner-last", &format!("{conflict} {star} {explicit}")),
        ("before", &format!("{missing} {star}")),
        ("after", &format!("{star} {missing}")),
    ] {
        fs::write(
            root.join(format!("esm-{name}.mjs")),
            format!("export {{ Given as sibling }} from '@cucumber/cucumber'; {exports}"),
        )
        .unwrap();
    }
    let mut session = TypeScriptExtractionSession::for_root(root, &[], &[]);
    let binding = "const { register: step } = require('pkg/TARGET');";
    let api = "const api = require('pkg/TARGET');";
    let member = "const api = require('pkg/TARGET'); const step = api['register'];";
    let alias = "const api = require('pkg/TARGET'); const { register: f } = api; const step = f;";
    let external = "const { register: step } = require('external');";
    let shadow = "function run(step) { step('parcel', () => ship()); }";
    let mock = "const require = mock; const { register: step } = require('pkg/TARGET');";
    let call = "step('parcel', () => ship());";
    let mut check = |target: &str, declaration: &str, invocation: &str, incomplete: bool| {
        let source = format!("{}\n  {invocation}", declaration.replace("TARGET", target));
        let result = extract_written(root, "case.ts", &source, &mut session);
        assert_eq!(
            result.definitions.len(),
            usize::from(matches!(target, "valid" | "bridge")),
            "{source}"
        );
        let mut warnings = result
            .diagnostics
            .iter()
            .filter(|d| crate::source_adapter::is_completeness_diagnostic(d));
        if incomplete {
            let warning = warnings
                .next()
                .unwrap_or_else(|| panic!("missing diagnostic for {source}"));
            assert_eq!((warning.location.line, warning.location.column), (2, 3));
            let package = format!("unresolved module `pkg/{target}`");
            assert!(warning.message.contains(&package), "{warning:?}");
        }
        assert_eq!(warnings.count(), 0, "{source}: {:?}", result.diagnostics);
    };
    for (target, declaration, invocation, incomplete) in [
        ("bridge", binding, call, false),
        (
            "esm-incomplete",
            "import { missingSuite as run } from 'pkg/TARGET';",
            "run(feature, test => test('parcel', () => ship()));",
            true,
        ),
        ("valid", binding, call, false),
        ("absent", binding, call, true),
        ("partial", binding, call, true),
        ("forward", binding, call, true),
        ("sole", binding, call, true),
        ("chain", binding, call, true),
        ("relay", binding, call, true),
        ("copy", api, "api.helper('x', () => ship());", false),
        ("named", binding, call, false),
        ("masked", binding, call, false),
        ("lost", binding, call, true),
        ("absent", binding, "step(`x${value}`, () => ship());", false),
        ("absent", binding, "step(`parcel`, () => ship());", true),
        (
            "absent",
            binding,
            r"step(`x\${value}`, () => ship());",
            true,
        ),
        ("replaced", binding, call, true),
        ("indirect", binding, call, true),
        ("absent", api, "api.register(/x/, {}, function() {});", true),
        ("methods", binding, call, false),
        ("partial", member, call, true),
        ("partial", alias, call, true),
        ("partial", api, "api.helper('x', () => ship());", false),
        ("partial", api, "api.local('x', () => ship());", false),
        ("partial", api, "api.method('x', () => ship());", false),
        ("absent", binding, "step('message');", false),
        ("absent", binding, "step(42, () => ship());", false),
        ("absent", binding, shadow, false),
        ("absent", mock, call, false),
        ("absent", api, "api.then('x', () => ship());", false),
        ("absent", external, call, false),
    ] {
        check(target, declaration, invocation, incomplete);
    }

    for (target, key, incomplete) in [
        ("methods", "When", false),
        ("methods", "Then", true),
        ("valid", "'register'", false),
        ("valid", "['register']", false),
        ("partial", "'register'", true),
        ("partial", "'helper'", false),
        ("partial", r#"["he\u006cper"]"#, false),
        ("partial", "[key]", false),
        ("esm-named", "register", false),
        ("esm-named", "helper", true),
        ("esm-relay", "register", false),
        ("esm-star", "helper", false),
        ("esm-star", "'helper'", false),
        ("esm-star", "register", true),
        ("esm-provider", "helper", true),
        ("esm-conflict", "helper", true),
        ("esm-reverse", "helper", true),
        ("esm-nested", "helper", true),
        ("esm-diamond", "helper", false),
        ("esm-winner", "helper", false),
        ("esm-winner-last", "helper", false),
        ("esm-before", "helper", true),
        ("esm-after", "helper", true),
    ] {
        for value in ["require('pkg/TARGET')", "api"] {
            let prefix = if value == "api" { api } else { "" };
            let declaration = format!("{prefix} const {{ {key}: step }} = {value};");
            check(target, &declaration, call, incomplete);
        }
    }

    // A later unresolved spread invalidates earlier helper evidence, but a later helper restores its own key.
    fs::write(
        root.join("local.cjs"),
        "const f = () => {}; exports.register = f;",
    )
    .unwrap();
    fs::write(root.join("direct.cjs"), "exports.register = () => {};").unwrap();
    fs::write(
        root.join("incomplete.cjs"),
        "module.exports = { ...require('./absent.cjs') };",
    )
    .unwrap();
    for name in ["register", "other"] {
        fs::write(
            root.join(format!("{name}.cjs")),
            format!("exports.{name} = require('./incomplete.cjs').original;"),
        )
        .unwrap();
        fs::write(
            root.join(format!("{name}-relay.cjs")),
            format!("module.exports = require('./{name}.cjs');"),
        )
        .unwrap();
    }
    for (form, helper) in [
        ("local", "...require('./local.cjs')"),
        ("direct", "...require('./direct.cjs')"),
        ("inline", "register: () => {}"),
    ] {
        for (child, affects_register) in [
            ("absent", true),
            ("sole", true),
            ("register", true),
            ("register-relay", true),
            ("other", false),
            ("other-relay", false),
        ] {
            let missing = format!("...require('./{child}.cjs')");
            for (first, last, missing_last) in [
                (helper, missing.as_str(), true),
                (missing.as_str(), helper, false),
            ] {
                let target = format!("{form}-{child}-{missing_last}");
                let body = format!("module.exports = {{ {first}, {last} }};");
                fs::write(root.join(format!("{target}.cjs")), body).unwrap();
                check(&target, binding, call, missing_last && affects_register);
            }
        }
    }
}

/// Failures remain attached to the loader that selected the target, including local aliases.
#[test]
fn package_condition_diagnostics_keep_loader_provenance() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(
        root.join("package.json"),
        r##"{"imports":{"#x":{"import":"../bad.mjs","require":"../bad.cjs"},"#same":"../bad.js"}}"##,
    )
    .unwrap();
    let mut session = TypeScriptExtractionSession::for_root(root, &[], &[]);
    for (source, esm, cjs) in [
        ("import { Given } from '#x';\nconst x = require('#x');", (3, 3), (4, 13)),
        ("const x = require('#x');\nimport { Given } from '#x';", (4, 3), (3, 13)),
        ("import '#x';\nconst x = require('#x');\nimport '#x';", (3, 3), (4, 13)),
        ("import '#x';\nimport { Given } from '#x';\nconst x = require('#x');", (4, 3), (5, 13)),
        ("require('#x').Given('x', () => f());\nconst x = require('#x');\nimport { Given } from '#x';", (5, 3), (4, 13)),
        ("import { Given } from '#x';\nrequire('#x').Given('x', () => f());", (3, 3), (4, 3)),
        ("import { Given as step } from '#x';\nimport x = require('#x');\nconst other = x.Given;\nother('a', () => f());\nstep('b', () => g());", (7, 3), (4, 3)),
        ("import { Given as step } from '#x';\nimport x = require('#x');\nconst { Given: other } = x;\nother('a', () => f());\nstep('b', () => g());", (7, 3), (6, 3)),
    ] {
        let source = format!("\n\n  {}", source.replace('\n', "\n  "));
        let result = extract_written(root, "mixed.ts", &source, &mut session);
        assert!(result.definitions.is_empty(), "{source}");
        let failures: Vec<_> = result.diagnostics.iter()
            .filter(|d| crate::source_adapter::is_completeness_diagnostic(d) && d.message.contains("../bad."))
            .map(|d| ((d.location.line, d.location.column), d.message.as_str()))
            .collect();
        assert_eq!(failures.len(), 2, "{source}: {failures:?}");
        for (position, target) in [(esm, "../bad.mjs"), (cjs, "../bad.cjs")] {
            assert!(failures.iter().any(|(actual, message)| *actual == position && message.contains(target)), "{source}: {failures:?}");
        }
    }
    let imports = "\n\n  import x = require('#same');\n  import { Given } from '#same';";
    for (calls, row, message) in [
        ("", 3, "could not be resolved statically"),
        (
            "\n  x.Given('a', () => f());\n  Given('b', () => g());",
            5,
            "2 call(s)",
        ),
    ] {
        let result = extract_written(root, "same.ts", &format!("{imports}{calls}"), &mut session);
        assert!(result.definitions.is_empty());
        assert_eq!(result.diagnostics.len(), 1, "{:?}", result.diagnostics);
        let warning = &result.diagnostics[0];
        assert_eq!((warning.location.line, warning.location.column), (row, 3));
        assert!(
            warning.message.contains("../bad.js") && warning.message.contains(message),
            "{}",
            warning.message
        );
    }
}

/// Verify a shared extraction session keeps framework attribution local to each source file.
#[test]
fn mixed_framework_detection_is_scoped_to_each_source_file() {
    let directory = tempfile::tempdir().unwrap();
    let cases = [
        (
            "playwright.steps.ts",
            "import { createBdd } from 'playwright-bdd';\nconst { Given } = createBdd();\nGiven('playwright step', () => work());\n",
            PLAYWRIGHT_BDD,
        ),
        (
            "cucumber.steps.ts",
            "import { Given } from '@cucumber/cucumber';\nGiven('cucumber step', () => work());\n",
            CUCUMBER_JS,
        ),
        (
            "cypress.steps.ts",
            "import { Given } from '@badeball/cypress-cucumber-preprocessor';\nGiven('cypress step', () => work());\n",
            CYPRESS_CUCUMBER,
        ),
    ];
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    for (name, source, expected) in cases {
        let path = directory.path().join(name);
        fs::write(&path, source).unwrap();
        let source_file = SourceFile {
            path,
            language: TYPESCRIPT,
        };
        let extracted = extract_detailed_impl(source, &source_file, &mut session).unwrap();
        assert_eq!(extracted.definitions.len(), 1, "{name}");
        assert_eq!(extracted.definitions[0].framework, expected, "{name}");
    }
}

/// Verify Playwright factory aliases require supported import evidence and reject same-named local factories.
#[test]
fn playwright_bdd_factory_requires_import_evidence_and_supports_aliases() {
    for source in [
        "import { createBdd as makeBdd } from 'playwright-bdd';\n\
         const { Given } = makeBdd();\nGiven('aliased esm', () => work());",
        "const { createBdd: makeBdd } = require('playwright-bdd');\n\
         const { Given } = makeBdd();\nGiven('aliased cjs', () => work());",
        "const { createBdd } = require('playwright-bdd');\n\
         const { Given } = createBdd();\nGiven('shorthand cjs', () => work());",
    ] {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert_eq!(definitions[0].framework, PLAYWRIGHT_BDD);
    }

    let unrelated = extract_ts(
        "const createBdd = () => ({ Given: () => {} });\n\
         const { Given } = createBdd();\nGiven('not a step', () => work());",
    );
    assert!(unrelated.is_empty());
}

/// Verify mixed framework imports retain per-registration attribution regardless of import order.
#[test]
fn mixed_framework_bindings_keep_per_registration_provenance_in_any_import_order() {
    for imports in [
        r#"
import { Given as CypressGiven } from '@badeball/cypress-cucumber-preprocessor';
import { Given as DecoratorGiven } from 'playwright-bdd/decorators';
import { Then as CucumberThen } from '@cucumber/cucumber';
"#,
        r#"
import { Then as CucumberThen } from '@cucumber/cucumber';
import { Given as DecoratorGiven } from 'playwright-bdd/decorators';
import { Given as CypressGiven } from '@badeball/cypress-cucumber-preprocessor';
"#,
    ] {
        let source = format!(
            r#"{imports}
CypressGiven('a Cypress step', () => cy.visit('/'));
CucumberThen('a Cucumber step', () => work());
class MixedSteps {{
  @DecoratorGiven('a Playwright decorator')
  async prepare() {{ await work(); }}
}}
"#
        );
        let definitions = extract_ts(&source);
        assert_eq!(definitions.len(), 3, "{source}");
        let frameworks = definitions
            .iter()
            .map(|definition| (definition.matcher.as_str(), definition.framework))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(frameworks.get("a Cypress step"), Some(&CYPRESS_CUCUMBER));
        assert_eq!(frameworks.get("a Cucumber step"), Some(&CUCUMBER_JS));
        assert_eq!(
            frameworks.get("a Playwright decorator"),
            Some(&PLAYWRIGHT_BDD)
        );
    }
}

/// Verify project path aliases resolve factory-created and renamed Playwright registrations exported by local fixtures.
#[test]
fn project_resolves_playwright_bdd_registrations_created_and_exported_by_local_fixture() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("fixtures")).unwrap();
    fs::create_dir_all(directory.path().join("steps")).unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"~/*":["./*"]}}}"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("fixtures/test.ts"),
        r#"
import { createBdd as makeBdd } from 'playwright-bdd';
const test = {};
export const { Given, When: Action, Then } = makeBdd(test);
"#,
    )
    .unwrap();
    let path = directory.path().join("steps/example.steps.ts");
    fs::write(
        &path,
        r#"
import { Given, Action, Then } from '~/fixtures/test';
Given('a local fixture', () => prepare());
Action('an aliased registration', () => act());
Then('the result is visible', () => verify());
"#,
    )
    .unwrap();
    let file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    let source = fs::read_to_string(&file.path).unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    let extracted = extract_detailed_impl(&source, &file, &mut session).unwrap();

    assert!(extracted.diagnostics.is_empty());
    assert_eq!(extracted.definitions.len(), 3);
    assert_eq!(extracted.definitions[0].registration, "Given");
    assert_eq!(extracted.definitions[1].registration, "When");
    assert_eq!(extracted.definitions[2].registration, "Then");
    assert!(extracted
        .definitions
        .iter()
        .all(|definition| definition.framework == PLAYWRIGHT_BDD));
}

/// Verify resolved framework facades trust direct assertion imports across equivalent specifiers while rejecting namespace and unrelated assertions.
#[test]
fn resolved_framework_facades_provide_expect_import_provenance() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("fixtures")).unwrap();
    fs::create_dir_all(directory.path().join("steps")).unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"~/*":["./*"]}}}"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("fixtures/test.ts"),
        r#"
import { createBdd } from 'playwright-bdd';
export const { Then } = createBdd({});
export const expect = createAssertionFactory();
"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("fixtures/lookalike.ts"),
        r#"
export const Then = makeLocalCallback();
export const expect = makeLocalAssertionFactory();
"#,
    )
    .unwrap();
    let path = directory.path().join("steps/example.steps.ts");
    let source = r#"
import { Then } from '~/fixtures/test';
import { expect } from '~/fixtures/test';
import * as api from '~/fixtures/test';
import { Given } from '@cucumber/cucumber';
import { Then as helper, expect as localCheck } from '~/fixtures/lookalike';
Then('a facade assertion', ({ state }) => expect(state).toBe('ready'));
api.Then('a facade namespace is not assertion provenance', ({ state }) => api.expect(state).toBe('ready'));
Given('an unrelated module is not assertion provenance', ({ state }) => localCheck(state).toBe('ready'));
"#;
    fs::write(&path, source).unwrap();
    let file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    let extracted = extract_detailed_impl(source, &file, &mut session).unwrap();

    assert!(extracted.diagnostics.is_empty());
    assert_eq!(extracted.definitions.len(), 3);
    assert_eq!(extracted.definitions[0].handler.behavior_signature.len(), 1);
    assert!(
        extracted.definitions[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:")
    );
    assert!(extracted.definitions[1]
        .handler
        .behavior_signature
        .iter()
        .all(|event| !event.starts_with("assert:")));
    assert!(extracted.definitions[2]
        .handler
        .behavior_signature
        .iter()
        .all(|event| !event.starts_with("assert:")));
    for specifier in [
        "../fixtures/test",
        "../fixtures/test.ts",
        "~/fixtures/test.ts",
    ] {
        let split_source = source.replace(
            "import { expect } from '~/fixtures/test';",
            &format!("import {{ expect }} from '{specifier}';"),
        );
        let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);
        let split = extract_detailed_impl(&split_source, &file, &mut session).unwrap();
        assert!(split.diagnostics.is_empty());
        assert_eq!(
            split.definitions[0].handler.behavior_signature,
            extracted.definitions[0].handler.behavior_signature,
            "{specifier}"
        );
    }
}

/// Verify CommonJS Playwright factory aliases remain trusted when their created registrations are exported locally.
#[test]
fn project_resolves_commonjs_playwright_bdd_factory_aliases() {
    for (name, fixture) in [
        (
            "alias",
            "const { createBdd: makeBdd } = require('playwright-bdd');\n\
             export const { Given } = makeBdd(test);\n",
        ),
        (
            "shorthand",
            "const { createBdd } = require('playwright-bdd');\n\
             export const { Given } = createBdd(test);\n",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("package.json"), "{}").unwrap();
        fs::write(directory.path().join("fixture.ts"), fixture).unwrap();
        let path = directory.path().join(format!("{name}.steps.ts"));
        fs::write(
            &path,
            "import { Given } from './fixture';\nGiven('from cjs fixture', () => work());\n",
        )
        .unwrap();
        let file = SourceFile {
            path,
            language: TYPESCRIPT,
        };
        let source = fs::read_to_string(&file.path).unwrap();
        let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

        let extracted = extract_detailed_impl(&source, &file, &mut session).unwrap();

        assert!(extracted.diagnostics.is_empty(), "{name}");
        assert_eq!(extracted.definitions.len(), 1, "{name}");
        assert_eq!(extracted.definitions[0].framework, PLAYWRIGHT_BDD);
    }
}

/// Verify imported ESM and CommonJS registration aliases retain provenance through explicit local exports.
#[test]
fn project_resolves_reexported_runtime_registration_imports() {
    for source in [
        "import { Given as Setup } from '@cucumber/cucumber';\nexport { Setup as Given };\n",
        "const { Given: Setup } = require('@cucumber/cucumber');\nexport { Setup as Given };\n",
        "const { Given } = require('@cucumber/cucumber');\nexport { Given };\n",
    ] {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("package.json"), "{}").unwrap();
        fs::write(directory.path().join("barrel.ts"), source).unwrap();
        let path = directory.path().join("example.steps.ts");
        fs::write(
            &path,
            "import { Given } from './barrel';\nGiven('through import barrel', () => work());\n",
        )
        .unwrap();
        let file = SourceFile {
            path,
            language: TYPESCRIPT,
        };
        let source = fs::read_to_string(&file.path).unwrap();
        let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

        let extracted = extract_detailed_impl(&source, &file, &mut session).unwrap();

        assert!(extracted.diagnostics.is_empty(), "{source}");
        assert_eq!(extracted.definitions.len(), 1, "{source}");
        assert_eq!(extracted.definitions[0].framework, CUCUMBER_JS);
    }
}

/// A source opened through an alias still resolves its sibling under an inferred or configured root.
#[cfg(unix)]
#[test]
fn source_alias_preserves_package_relative_registrations() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join("package");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("package.json"), "{}").unwrap();
    let barrel = "export { Given } from '@cucumber/cucumber';";
    fs::write(root.join("barrel.ts"), barrel).unwrap();
    fs::write(sandbox.path().join("outside.ts"), barrel).unwrap();
    let alias = sandbox.path().join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    for directory in [root, alias] {
        let file = SourceFile {
            path: directory.join("steps.ts"),
            language: TYPESCRIPT,
        };
        let source = "import { Given } from './barrel';\nGiven('step', () => work());";
        for configured in [false, true] {
            let mut session = TypeScriptExtractionSession::for_root(&directory, &[], &[]);
            let mut extract = |input: &str| {
                if configured {
                    extract_detailed_impl(input, &file, &mut session)
                } else {
                    extract_detailed(input, &file)
                }
            };
            let local = extract(source).unwrap();
            assert_eq!(local.definitions.len(), 1, "{:?}", local.diagnostics);
            assert_eq!(local.definitions[0].framework, CUCUMBER_JS);
            assert!(local.diagnostics.is_empty());
            let refused = extract(&source.replace("./barrel", "../outside")).unwrap();
            assert!(refused.definitions.is_empty());
            assert!(refused
                .diagnostics
                .iter()
                .any(|d| d.message.contains("outside package or analysis root")));
        }
    }
}

/// Absolute base URLs can use only the project alias selected by the caller.
#[cfg(unix)]
#[test]
fn configured_project_alias_resolves_inherited_base_url() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join("package");
    let alias = sandbox.path().join("selected");
    let other = sandbox.path().join("unselected");
    fs::create_dir_all(root.join("lib")).unwrap();
    for link in [&alias, &other] {
        std::os::unix::fs::symlink(&root, link).unwrap();
    }
    fs::write(
        root.join("lib/barrel.ts"),
        "export { Given } from '@cucumber/cucumber';",
    )
    .unwrap();
    fs::write(root.join("tsconfig.json"), r#"{"extends":"./base.json"}"#).unwrap();
    let file = SourceFile {
        path: root.join("steps.ts"),
        language: TYPESCRIPT,
    };
    let source = "import { Given } from '@steps';\nGiven('step', () => work());";
    for (base, accepted) in [(&root, true), (&alias, true), (&other, false)] {
        let config = serde_json::json!({
            "compilerOptions": {"baseUrl": base.join("lib"), "paths": {"@steps": ["barrel"]}}
        });
        fs::write(root.join("base.json"), config.to_string()).unwrap();
        let mut session = TypeScriptExtractionSession::for_root(&alias, &[], &[]);
        let result = extract_detailed_impl(source, &file, &mut session).unwrap();
        if accepted {
            assert_eq!(
                result.definitions.len(),
                1,
                "{base:?}: {:?}",
                result.diagnostics
            );
            assert_eq!(result.definitions[0].framework, CUCUMBER_JS);
            assert!(result.diagnostics.is_empty());
        } else {
            assert!(result.definitions.is_empty());
            assert!(result
                .diagnostics
                .iter()
                .any(|d| d.message.contains("outside the analysis root")));
        }
    }
}

/// Verify chained registration and factory re-exports preserve their separate framework identities.
#[test]
fn project_resolves_chained_import_then_export_provenance() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("registration-source.ts"),
        "export { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("registration-barrel.ts"),
        "import { Given as Setup } from './registration-source';\nexport { Setup as Given };\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("factory-source.ts"),
        "export { createBdd } from 'playwright-bdd';\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("factory-barrel.ts"),
        "import { createBdd as makeBdd } from './factory-source';\nexport { makeBdd };\n",
    )
    .unwrap();
    let path = directory.path().join("example.steps.ts");
    fs::write(
        &path,
        r#"
import { Given as CucumberGiven } from './registration-barrel';
import { makeBdd as buildBdd } from './factory-barrel';
const { Given: PlaywrightGiven } = buildBdd(test);
CucumberGiven('through a registration chain', () => prepare());
PlaywrightGiven('through a factory chain', () => act());
"#,
    )
    .unwrap();
    let file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    let source = fs::read_to_string(&file.path).unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    let extracted = extract_detailed_impl(&source, &file, &mut session).unwrap();

    assert!(extracted.diagnostics.is_empty());
    assert_eq!(extracted.definitions.len(), 2);
    assert_eq!(extracted.definitions[0].framework, CUCUMBER_JS);
    assert_eq!(extracted.definitions[1].framework, PLAYWRIGHT_BDD);
}

/// Verify a failed registration module is kept for the run and clears its active path. The module
/// is repaired on disk after the first import fails; the second import still reports the same
/// failure, where a re-read would resolve it and a leaked active marker would pass it as a cycle
/// with no diagnostic.
#[test]
fn failed_registration_modules_are_kept_and_clear_their_active_path() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let module = directory.path().join("fixture.ts");
    fs::write(&module, "export { Given from '@cucumber/cucumber';\n").unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);
    // The call sits off line 1 and column 1, so a diagnostic at a fallback location cannot pass.
    let source =
        "// steps\nimport { Given } from './fixture';\n  Given('attempt', () => work());\n";

    let first = extract_written(directory.path(), "first.steps.ts", source, &mut session);
    fs::write(&module, "export { Given } from '@cucumber/cucumber';\n").unwrap();
    let second = extract_written(directory.path(), "second.steps.ts", source, &mut session);
    assert!(second.definitions.is_empty());
    let reported = |extracted: &Extraction| {
        extracted
            .diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.location.line,
                    diagnostic.location.column,
                    diagnostic.message.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert!(reported(&first)
        .iter()
        .any(|(line, column, message)| (*line, *column) == (3, 3)
            && message.contains("syntax errors")));
    assert_eq!(reported(&second), reported(&first));
}

/// Verify explicit trusted factory-result exports resolve while local `createBdd` lookalikes remain untrusted.
#[test]
fn project_resolves_explicit_exports_but_rejects_untrusted_create_bdd_lookalikes() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("fixture.ts"),
        r#"
import { createBdd } from 'playwright-bdd';
const { Given: Setup } = createBdd(test);
export { Setup as Given };
"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("lookalike.ts"),
        r#"
const createBdd = () => ({ Given: () => {} });
export const { Given } = createBdd();
"#,
    )
    .unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    for (module, expected_definitions) in [("./fixture", 1), ("./lookalike", 0)] {
        let path = directory.path().join(format!("{}.steps.ts", &module[2..]));
        fs::write(
            &path,
            format!(
                "import {{ Given }} from '{module}';\nGiven('resolved safely', () => work());\n"
            ),
        )
        .unwrap();
        let file = SourceFile {
            path,
            language: TYPESCRIPT,
        };
        let source = fs::read_to_string(&file.path).unwrap();
        let extracted = extract_detailed_impl(&source, &file, &mut session).unwrap();
        assert_eq!(
            extracted.definitions.len(),
            expected_definitions,
            "{module}"
        );
    }
}

/// Verify transparent wrappers around factory results preserve registration provenance through star exports.
#[test]
fn project_resolves_wrapped_create_bdd_results_through_star_exports() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("fixture.ts"),
        r#"
import { createBdd } from 'playwright-bdd';
export const { Given } = (createBdd(test) as ReturnType<typeof createBdd>)!;
"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("barrel.ts"),
        "export * from './fixture';\n",
    )
    .unwrap();
    let path = directory.path().join("example.steps.ts");
    fs::write(
        &path,
        "import { Given } from './barrel';\nGiven('through a barrel', () => work());\n",
    )
    .unwrap();
    let file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    let source = fs::read_to_string(&file.path).unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    let extracted = extract_detailed_impl(&source, &file, &mut session).unwrap();

    assert!(extracted.diagnostics.is_empty());
    assert_eq!(extracted.definitions.len(), 1);
    assert_eq!(extracted.definitions[0].registration, "Given");
    assert_eq!(extracted.definitions[0].framework, PLAYWRIGHT_BDD);
}

/// Verify type-only factory imports cannot supply runtime registrations and produce unresolved diagnostics.
#[test]
fn project_does_not_trust_type_only_create_bdd_imports() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("fixture.ts"),
        r#"
import { type createBdd as Factory } from 'playwright-bdd';
export const { Given } = Factory(test);
"#,
    )
    .unwrap();
    let path = directory.path().join("example.steps.ts");
    fs::write(
        &path,
        "import { Given } from './fixture';\nGiven('not trusted', () => work());\n",
    )
    .unwrap();
    let file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    let source = fs::read_to_string(&file.path).unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    let extracted = extract_detailed_impl(&source, &file, &mut session).unwrap();

    assert!(extracted.definitions.is_empty());
    assert_eq!(extracted.diagnostics.len(), 1);
    assert!(extracted.diagnostics[0]
        .message
        .contains("could not be resolved"));
}

/// Verify alpha fingerprints tolerate local renames while preserving opposite assertion polarity.
#[test]
fn alpha_fingerprint_ignores_local_renames_but_not_opposite_assertions() {
    let first = extract(
            "Then('visible', async ({ page }) => { const item = page.locator('x'); await expect(item).toBeVisible(); });",
            &file(TYPESCRIPT),
        )
        .unwrap()
        .remove(0);
    let renamed = extract(
            "Then('shown', async ({ page }) => { const element = page.locator('x'); await expect(element).toBeVisible(); });",
            &file(TYPESCRIPT),
        )
        .unwrap()
        .remove(0);
    let opposite = extract(
            "Then('hidden', async ({ page }) => { const item = page.locator('x'); await expect(item).not.toBeVisible(); });",
            &file(TYPESCRIPT),
        )
        .unwrap()
        .remove(0);
    assert_eq!(
        first.handler.alpha_normalized,
        renamed.handler.alpha_normalized
    );
    assert_ne!(
        first.handler.alpha_normalized,
        opposite.handler.alpha_normalized
    );
}

/// Verify source snippets normalize line endings and obey character and byte-preserving truncation boundaries.
#[test]
fn handler_source_snippets_are_normalized_and_bounded() {
    let source = format!("  {}\r\n", "界".repeat(MAX_HANDLER_SNIPPET_CHARS + 1));
    let snippet = bounded_source_snippet(&source, MAX_HANDLER_SNIPPET_CHARS, false);
    assert_eq!(snippet.chars().count(), MAX_HANDLER_SNIPPET_CHARS);
    assert!(snippet.ends_with('…'));
    assert!(!snippet.contains('\r'));

    for (source, max_chars, preserve_prefix_bytes, expected) in [
        ("", 0, false, ""),
        ("abc", 0, false, ""),
        ("abc", 1, false, "…"),
        ("abc", 2, false, "a…"),
        ("ab", 2, false, "ab"),
        ("abc", 0, true, ""),
        ("abc", 1, true, ""),
        ("abc", 2, true, ""),
        ("abcd", 3, true, "…"),
        ("abcde", 4, true, "a…"),
        ("界界", 1, true, "…"),
    ] {
        assert_eq!(
            bounded_source_snippet(source, max_chars, preserve_prefix_bytes),
            expected,
            "source={source:?} max_chars={max_chars} preserve_prefix_bytes={preserve_prefix_bytes}"
        );
    }
}

/// Verify valid inline suppressions retain rule scope and malformed directives report specific errors.
#[test]
fn extracts_rule_scoped_inline_suppressions_and_rejects_malformed_directives() {
    let extracted = extract_detailed(
        r#"
// cuke-dedup:ignore duplicate-matcher -- wording fixed by an external contract
// cuke-dedup:ignore unused-definition -- exercised by a remote suite
Given('external wording', () => work());
// cuke-dedup:ignore duplicate-handler
Then('broken directive', () => other());
// cuke-dedup:ignore unknown-rule -- not a real rule
When('unknown rule', () => another());
// cuke-dedup:ignore unused-definition --
When('empty reason', () => finalAction());
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();

    assert_eq!(extracted.definitions[0].inline_suppressions.len(), 2);
    assert_eq!(
        extracted.definitions[0].inline_suppressions[0].rule,
        Rule::DuplicateMatcher
    );
    assert_eq!(extracted.diagnostics.len(), 3);
    assert_eq!(
        extracted.diagnostics[0].level,
        ExtractionDiagnosticLevel::Error
    );
    assert!(extracted.diagnostics[0]
        .message
        .contains("cuke-dedup:ignore RULE -- REASON"));
    assert!(extracted.diagnostics[1].message.contains("unknown rule"));
    assert!(extracted.diagnostics[2]
        .message
        .contains("reason must not be empty"));
}

/// Verify oversized suppression reasons are rejected with the configured length diagnostic.
#[test]
fn rejects_oversized_inline_suppression_reasons() {
    let reason = "x".repeat(crate::resource_limits::MAX_SUPPRESSION_REASON_CHARS + 1);
    let extracted = extract_detailed(
        &format!(
            "// cuke-dedup:ignore duplicate-handler -- {reason}\nGiven('step', () => work());"
        ),
        &file(TYPESCRIPT),
    )
    .unwrap();

    assert!(extracted.definitions[0].inline_suppressions.is_empty());
    assert!(extracted.diagnostics[0]
        .message
        .contains("512-character limit"));
}

/// Verify structural fingerprints mask string values while alpha fingerprints retain them.
#[test]
fn structural_fingerprint_masks_string_literal_contents() {
    let first = extract(
        "Then('save', async ({ page }) => { await page.locator('#save').click(); });",
        &file(TYPESCRIPT),
    )
    .unwrap()
    .remove(0);
    let second = extract(
        "Then('saves', async ({ page }) => { await page.locator('#saves').click(); });",
        &file(TYPESCRIPT),
    )
    .unwrap()
    .remove(0);
    assert_ne!(
        first.handler.alpha_normalized,
        second.handler.alpha_normalized
    );
    assert_eq!(first.handler.structural, second.handler.structural);
}

/// Verify behavior signatures canonicalize call receivers without adding `await` events.
#[test]
fn behavior_signatures_canonicalize_calls_without_treating_await_as_behavior() {
    struct Case {
        name: &'static str,
        source: &'static str,
        expected: &'static [&'static str],
    }

    for case in [
        Case {
            name: "direct member call",
            source: "Given('step', async function () { await this.page.click('#save'); });",
            expected: &["call:this.page#click"],
        },
        Case {
            name: "fluent member call",
            source:
                "Given('step', async function () { await this.page.locator('#save').click(); });",
            expected: &["call:this.page#click", "call:this.page#locator"],
        },
        Case {
            name: "parenthesized awaited receiver",
            source:
                "Given('step', async function () { await (await this.page.locator('#save')).click(); });",
            expected: &["call:this.page#click", "call:this.page#locator"],
        },
        Case {
            name: "factory call receiver",
            source: "Given('step', async function () { await browser().click('#save'); });",
            expected: &["call:browser#click", "call:browser"],
        },
        Case {
            name: "free local callback",
            source: "Given('step', async (perform) => { await perform(); });",
            expected: &["call:v0"],
        },
        Case {
            name: "receiver identity",
            source: "Given('step', async ({ audit }) => { await audit.click(); });",
            expected: &["call:v0#click"],
        },
    ] {
        let definition = extract(case.source, &file(TYPESCRIPT))
            .unwrap()
            .remove(0);
        assert_eq!(
            definition.handler.behavior_signature, case.expected,
            "{}",
            case.name
        );
    }
}

/// Verify parameter renames preserve alpha fingerprints and canonical receiver-call signatures.
#[test]
fn behavior_signatures_alpha_normalize_declared_receivers() {
    let definitions = extract_ts(
        "Given('first', async (page) => { await page.goto('/'); });\n\
         Given('second', async (browser) => { await browser.goto('/'); });\n\
         Given('third', page => page.goto('/'));\n\
         Given('fourth', browser => browser.goto('/'));",
    );
    assert_eq!(definitions.len(), 4);
    assert_eq!(
        definitions[0].handler.alpha_normalized,
        definitions[1].handler.alpha_normalized
    );
    assert_eq!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
    assert_eq!(definitions[0].handler.behavior_signature, ["call:v0#goto"]);
    assert_eq!(
        definitions[2].handler.alpha_normalized,
        definitions[3].handler.alpha_normalized
    );
    assert_eq!(definitions[2].handler.behavior_signature, ["call:v0#goto"]);
}

/// Verify assertion events retain subject identity, polarity, and expected-value differences.
#[test]
fn behavior_signatures_preserve_assertion_subjects_and_polarity() {
    let definitions = extract_ts(
        r#"
Then('primary value', async ({ page }, expected) => {
  await expect(new Form(page).primaryInput).toHaveValue(expected);
});
Then('secondary value', async ({ page }, expected) => {
  await expect(new Form(page).secondaryInput).toHaveValue(expected);
});
Then('panel active', async ({ page }) => {
  await expect(new Navigation(page).panel).toHaveClass(/active/);
});
Then('panel inactive', async ({ page }) => {
  await expect(new Navigation(page).panel).not.toHaveClass(/active/);
});
Then('status active', async ({ page }) => {
  await expect(new Navigation(page).status).toBe('active');
});
Then('status inactive', async ({ page }) => {
  await expect(new Navigation(page).status).toBe('inactive');
});
"#,
    );

    assert_eq!(definitions.len(), 6);
    assert_ne!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
    assert_ne!(
        definitions[2].handler.behavior_signature,
        definitions[3].handler.behavior_signature
    );
    assert_ne!(
        definitions[4].handler.behavior_signature,
        definitions[5].handler.behavior_signature
    );
    assert!(definitions.iter().all(|definition| {
        definition.handler.behavior_signature.len() == 1
            && definition.handler.behavior_signature[0].starts_with("assert:expect")
    }));
    assert!(definitions[3].handler.behavior_signature[0].contains(".not#toHaveClass"));
}

/// Verify equivalent local assertion-subject renames preserve behavior signatures.
#[test]
fn behavior_signatures_still_alpha_normalize_assertion_subject_locals() {
    let definitions = extract_ts(
        r#"
Then('first assertion', async ({ page }) => {
  const item = page.locator('#status');
  await expect(item).toBeVisible();
});
Then('second assertion', async ({ page }) => {
  const element = page.locator('#status');
  await expect(element).toBeVisible();
});
"#,
    );

    assert_eq!(definitions.len(), 2);
    assert_eq!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
}

/// Verify safe local constants resolve assertion subjects and expected values without erasing meaningful differences.
#[test]
fn assertion_values_resolve_safe_local_constant_initializers() {
    let definitions = extract_ts(
        r#"
Then('first subject', ({ page }) => {
  const target = new Form(page).primaryInput;
  expect(target).toHaveValue('ready');
});
Then('second subject', ({ page }) => {
  const target = new Form(page).secondaryInput;
  expect(target).toHaveValue('ready');
});
Then('first expected value', ({ state }) => {
  const expected = 'ready';
  expect(state).toBe(expected);
});
Then('second expected value', ({ state }) => {
  const expected = 'idle';
  expect(state).toBe(expected);
});
Then('renamed equivalent constant', ({ state }) => {
  const wanted = 'ready';
  expect(state).toBe(wanted);
});
Then('chained ready constant', ({ state }) => {
  const base = 'ready';
  const expected = base;
  expect(state).toBe(expected);
});
Then('chained idle constant', ({ state }) => {
  const base = 'idle';
  const expected = base;
  expect(state).toBe(expected);
});
"#,
    );

    assert_eq!(definitions.len(), 7);
    assert_ne!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
    assert_ne!(
        definitions[2].handler.behavior_signature,
        definitions[3].handler.behavior_signature
    );
    assert_eq!(
        definitions[2].handler.behavior_signature,
        definitions[4].handler.behavior_signature
    );
    assert_ne!(
        definitions[5].handler.behavior_signature,
        definitions[6].handler.behavior_signature
    );
}

/// Verify supported TypeScript expression wrappers preserve assertion-chain recognition.
#[test]
fn assertion_chains_unwrap_typescript_expression_wrappers() {
    for source in [
        "Then('as wrapper', ({ state }) => (expect(state) as any).toBe('ready'));",
        "Then('satisfies wrapper', ({ state }) => (expect(state) satisfies Assertion).toBe('ready'));",
        "Then('non-null wrapper', ({ state }) => expect(state)!.toBe('ready'));",
        "Then('type assertion wrapper', ({ state }) => (<Assertion>expect(state)).toBe('ready'));",
        "Then('generic call', ({ state }) => expect<string>(state).toBe('ready'));",
    ] {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert!(
            definitions[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
    }
}

/// Verify assertion trust and constant resolution respect nested, namespace, module, and property-name scope boundaries.
#[test]
fn assertion_review_scope_boundaries() {
    for body in [
        "const run = () => { const expected = 'ready'; expect(state).toBe(expected); }; run();",
        "const expected = 'ready'; items.forEach(expected => expect(state).toBe(expected));",
    ] {
        let definitions = extract_ts(&format!("Then('nested', () => {{ {body} }});"));
        assert_eq!(definitions.len(), 1);
        assert!(definitions[0]
            .handler
            .behavior_signature
            .iter()
            .all(|event| !event.starts_with("assert:")));
    }
    for body in [
        "const status = VALUE; expect(page.status).toBe('ready');",
        "const status = VALUE; expect({ status: page.value }).toBe('ready');",
        "class X { static { const expected = VALUE; } } expect(state).toBe(expected);",
    ] {
        let signatures: Vec<_> = ["'ready'", "'idle'"]
            .into_iter()
            .map(|value| {
                extract_ts(&format!(
                    "Then('scope', () => {{ {} }});",
                    body.replace("VALUE", value)
                ))[0]
                    .handler
                    .behavior_signature
                    .clone()
            })
            .collect();
        assert_eq!(signatures[0], signatures[1], "{body}");
    }
    for keyword in ["namespace", "module"] {
        for binding in ["var", "const"] {
            let source = format!("{keyword} Helpers {{ {binding} expect = custom; Then('inner', () => expect(state).toBe('ready')); }} Then('outer', () => expect(state).toBe('ready'));");
            let definitions = extract_ts(&source);
            assert_eq!(definitions.len(), 2);
            assert!(
                definitions[0]
                    .handler
                    .behavior_signature
                    .iter()
                    .all(|event| !event.starts_with("assert:")),
                "{source}"
            );
            assert!(
                definitions[1]
                    .handler
                    .behavior_signature
                    .iter()
                    .any(|event| event.starts_with("assert:")),
                "{source}"
            );
        }
    }
}

/// Verify soft and polled assertions retain typed events while incomplete chains fall back to call events.
#[test]
fn behavior_signatures_cover_supported_expect_variants_and_incomplete_chains() {
    let definitions = extract_ts(
        r#"
Then('soft assertion', async ({ page }) => {
  await expect.soft(page.locator('#status')).toBeVisible();
});
Then('polled assertion', async ({ state }) => {
  await expect.poll(() => state.value).toBe('ready');
});
Then('standalone expect call', ({ value }) => {
  expect(value);
});
Then('missing assertion subject', () => {
  expect().toBeVisible();
});
"#,
    );

    assert_eq!(definitions.len(), 4);
    assert_eq!(definitions[0].handler.behavior_signature.len(), 1);
    assert!(definitions[0].handler.behavior_signature[0].starts_with("assert:expect.soft#"));
    assert_eq!(definitions[1].handler.behavior_signature.len(), 1);
    assert!(definitions[1].handler.behavior_signature[0].starts_with("assert:expect.poll#"));
    assert_eq!(definitions[2].handler.behavior_signature, ["call:expect"]);
    assert_eq!(
        definitions[3].handler.behavior_signature,
        ["call:expect#toBeVisible", "call:expect"]
    );

    let deep_chain = format!(
        "Then('bounded chain', ({{ value }}) => expect(value){}.toBeVisible());",
        ".not".repeat(20)
    );
    let definition = extract_ts(&deep_chain).remove(0);
    assert!(!definition.handler.behavior_signature.is_empty());
}

/// Verify trusted ESM and CommonJS assertion imports canonicalize aliases and namespaces.
#[test]
fn behavior_signatures_resolve_trusted_expect_imports_and_requires() {
    let cases = [
        r#"
import { expect as check } from '@playwright/test';
Then('aliased ESM assertion', ({ state }) => check(state).toBe('ready'));
"#,
        r#"
import * as testApi from '@playwright/test';
Then('namespaced ESM assertion', ({ state }) => testApi.expect(state).toBe('ready'));
"#,
        r#"
const { expect: verify } = require('@jest/globals');
Then('aliased CJS assertion', ({ state }) => verify(state).toBe('ready'));
"#,
        r#"
const testApi = require('@playwright/test');
Then('namespaced CJS assertion', ({ state }) => testApi.expect(state).toBe('ready'));
"#,
        r#"
import check from 'expect';
Then('default assertion import', ({ state }) => check(state).toBe('ready'));
"#,
    ];

    for source in cases {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert_eq!(
            definitions[0].handler.behavior_signature.len(),
            1,
            "{source}"
        );
        assert!(
            definitions[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
    }
}

/// Verify assertion aliases imported from unrelated modules retain generic call events.
#[test]
fn behavior_signatures_do_not_trust_expect_aliases_from_unrelated_modules() {
    let definition = extract_ts(
        r#"
import { expect as check } from 'unrelated-assertion-library';
Then('unrelated assertion alias', ({ state }) => check(state).toBe('ready'));
"#,
    )
    .remove(0);

    assert_eq!(
        definition.handler.behavior_signature,
        ["call:check#toBe", "call:check"]
    );
}

/// Verify runtime declarations, assignments, parameters, and lexical bindings withdraw ambient assertion trust.
#[test]
fn runtime_expect_bindings_shadow_the_ambient_assertion_factory() {
    let cases = [
        r#"
import { expect } from 'unrelated-assertion-library';
Then('shadowed by ESM import', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
const expect = require('unrelated-assertion-library');
Then('shadowed by CJS require', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
const expect = makeAssertionFactory();
Then('shadowed by variable', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
if (enabled) { var expect = makeAssertionFactory(); }
Then('shadowed by module var hoisting', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
for (var expect of factories) { consume(expect); }
Then('shadowed by module loop var hoisting', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
if (enabled) { var require = makeLoader(); }
const { expect: check } = require('@playwright/test');
Then('shadowed module require var has no provenance', ({ state }) => check(state).toBe('ready'));
"#,
        r#"
function expect(value) { return makeAssertion(value); }
Then('shadowed by declaration', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
Then('shadowed by parameter', (expect, state) => expect(state).toBe('ready'));
"#,
        r#"
expect = makeAssertionFactory();
Then('shadowed by assignment', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
import { expect as check } from '@playwright/test';
Then('trusted alias shadowed by parameter', (check, state) => check(state).toBe('ready'));
"#,
        r#"
import { expect as check } from '@playwright/test';
Then('trusted alias shadowed by one parameter', check => check(state).toBe('ready'));
"#,
        r#"
function helper() {
  const { expect: check } = require('@playwright/test');
  return check;
}
Then('nested trusted binding does not leak', ({ state }) => check(state).toBe('ready'));
"#,
        r#"
function require() { return unrelatedModule(); }
const { expect: check } = require('@playwright/test');
Then('shadowed require has no provenance', ({ state }) => check(state).toBe('ready'));
"#,
        r#"
Then('named function expression shadows ambient', function expect(state) {
  expect(state).toBe('ready');
});
"#,
        r#"
Then('shadowed by catch binding', async ({ state }) => {
  try { await work(); } catch (expect) { expect(state).toBe('ready'); }
});
"#,
        r#"
Then('shadowed by loop binding', ({ state, factories }) => {
  for (const expect of factories) { expect(state).toBe('ready'); }
});
"#,
        r#"
Then('shadowed by function var binding', ({ state, enabled }) => {
  if (enabled) { var expect = makeAssertionFactory(); }
  expect(state).toBe('ready');
});
"#,
        r#"
Then('shadowed by function loop var binding', ({ state, factories }) => {
  for (var expect of factories) { consume(expect); }
  expect(state).toBe('ready');
});
"#,
        r#"
Then('shadowed across switch cases', ({ state }) => {
  switch (state.kind) {
    case 'local': let expect = makeAssertionFactory(); break;
    case 'assert': expect(state).toBe('ready'); break;
  }
});
"#,
        r#"
({ expect } = assertionFactories);
Then('shadowed by destructuring assignment', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
enum expect { Ready }
Then('shadowed by runtime enum', ({ state }) => expect(state).toBe('ready'));
"#,
    ];

    for source in cases {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert!(
            definitions[0]
                .handler
                .behavior_signature
                .iter()
                .all(|event| !event.starts_with("assert:")),
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
    }
}

/// Verify runtime namespaces shadow assertion factories while ambient declarations leave runtime trust intact.
#[test]
fn typescript_runtime_and_erased_declarations_have_distinct_assertion_shadowing() {
    let cases = [
        (
            r#"
namespace expect { export const custom = true; }
Then('runtime namespace shadows ambient', ({ state }) => expect(state).toBe('ready'));
"#,
            false,
        ),
        (
            r#"
module expect { export const custom = true; }
Then('runtime module shadows ambient', ({ state }) => expect(state).toBe('ready'));
"#,
            false,
        ),
        (
            r#"
declare namespace expect { const custom: boolean; }
Then('declared namespace is erased', ({ state }) => expect(state).toBe('ready'));
"#,
            true,
        ),
        (
            r#"
declare const expect: AssertionFactory;
Then('declared constant is erased', ({ state }) => expect(state).toBe('ready'));
"#,
            true,
        ),
    ];

    for (source, expected_assertion) in cases {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert_eq!(
            definitions[0]
                .handler
                .behavior_signature
                .iter()
                .any(|event| event.starts_with("assert:")),
            expected_assertion,
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
    }
}

/// Verify namespaces named `expect` shadow the ambient callable while retaining trusted `.expect` properties.
#[test]
fn assertion_namespaces_named_expect_do_not_restore_the_callable_ambient() {
    for source in [
        r#"
import * as expect from '@playwright/test';
Then('ESM namespace occupies expect', ({ state }) => expect(state).toBe('ready'));
Then('ESM namespace property remains trusted', ({ state }) => expect.expect(state).toBe('ready'));
"#,
        r#"
const expect = require('@playwright/test');
Then('CJS namespace occupies expect', ({ state }) => expect(state).toBe('ready'));
Then('CJS namespace property remains trusted', ({ state }) => expect.expect(state).toBe('ready'));
"#,
    ] {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 2, "{source}");
        assert!(
            definitions[0]
                .handler
                .behavior_signature
                .iter()
                .all(|event| !event.starts_with("assert:")),
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
        assert!(
            definitions[1]
                .handler
                .behavior_signature
                .iter()
                .any(|event| event.starts_with("assert:")),
            "{source}: {:?}",
            definitions[1].handler.behavior_signature
        );
    }
}

/// Verify helper-local shadows leave assertion provenance intact in other handlers.
#[test]
fn handler_local_shadows_do_not_disable_assertions_in_other_handlers() {
    let cases = [
        r#"
const { expect: check } = require('@playwright/test');
function helper(require) { return require('local-helper'); }
Then('module CJS assertion remains trusted', ({ state }) => check(state).toBe('ready'));
"#,
        r#"
import { expect as check } from '@playwright/test';
const helper = check => check;
Then('module ESM assertion remains trusted', ({ state }) => check(state).toBe('ready'));
"#,
        r#"
Then('local function name is shadowed', function expect(state) {
  expect(state).toBe('ready');
});
Then('ambient assertion remains trusted elsewhere', ({ state }) => expect(state).toBe('ready'));
"#,
    ];

    for source in cases {
        let definitions = extract_ts(source);
        let trusted = definitions.last().expect("assertion step");
        assert!(
            trusted
                .handler
                .behavior_signature
                .iter()
                .any(|event| event.starts_with("assert:")),
            "{source}: {:?}",
            trusted.handler.behavior_signature
        );
        if definitions.len() == 2 {
            assert!(definitions[0]
                .handler
                .behavior_signature
                .iter()
                .all(|event| !event.starts_with("assert:")));
        }
    }
}

/// Verify a nested helper parameter cannot suppress an outer assertion in the same handler.
#[test]
fn nested_scope_shadows_do_not_disable_outer_assertions_in_the_same_handler() {
    let definition = extract_ts(
        r#"
Then('outer assertion remains trusted', ({ state }) => {
  expect(state).toBe('ready');
  function helper(expect) { return expect(state).toBe('local'); }
});
"#,
    )
    .remove(0);

    assert_eq!(
        definition
            .handler
            .behavior_signature
            .iter()
            .filter(|event| event.starts_with("assert:"))
            .count(),
        1
    );
}

/// Verify property writes and local assignments preserve assertion provenance while unresolved outer mutations withdraw it.
#[test]
fn property_and_lexically_resolved_assignments_preserve_assertion_provenance() {
    let cases = [
        r#"
import * as pw from '@playwright/test';
Then('namespace property assignment', ({ state }) => {
  pw.someConfig = true;
  pw.expect(state).toBe('ready');
});
"#,
        r#"
Then('bare assertion property assignment', ({ state }) => {
  expect.custom = true;
  expect(state).toBe('ready');
});
"#,
        r#"
Then('destructured assertion property assignment', ({ state, source }) => {
  ({ value: expect.custom } = source);
  expect(state).toBe('ready');
});
"#,
        r#"
import * as pw from '@playwright/test';
Then('array namespace property assignment', ({ state, source }) => {
  [pw.value] = source;
  pw.expect(state).toBe('ready');
});
"#,
        r#"
{ let expect; expect = makeAssertionFactory(); }
Then('block assignment stays local', ({ state }) => expect(state).toBe('ready'));
"#,
    ];

    for source in cases {
        let definition = extract_ts(source).remove(0);
        assert!(
            definition
                .handler
                .behavior_signature
                .iter()
                .any(|event| event.starts_with("assert:")),
            "{source}: {:?}",
            definition.handler.behavior_signature
        );
    }

    let definition = extract_ts(
        r#"
function mutate() { expect = makeAssertionFactory(); }
Then('unresolved outer mutation is conservative', ({ state }) => expect(state).toBe('ready'));
"#,
    )
    .remove(0);
    assert!(definition
        .handler
        .behavior_signature
        .iter()
        .all(|event| !event.starts_with("assert:")));
}

/// Verify JavaScript `using` loop bindings shadow the ambient assertion factory.
#[test]
fn javascript_using_loop_bindings_shadow_ambient_expect() {
    let source = r#"
Then('using loop binding', ({ state, resources }) => {
  for (using expect of resources) { expect(state).toBe('ready'); }
});
"#;
    let definitions = extract(source, &file(JAVASCRIPT)).unwrap();
    assert_eq!(definitions.len(), 1);
    assert!(definitions[0]
        .handler
        .behavior_signature
        .iter()
        .all(|event| !event.starts_with("assert:")));
}

/// Verify class names shadow assertions within methods and only named class expressions preserve the outer ambient factory.
#[test]
fn runtime_class_names_shadow_ambient_expect_only_inside_the_class() {
    for class in [
        "class expect",
        "const Wrapper = class expect",
        "abstract class expect",
    ] {
        let source = format!(
            r#"
import {{ Then }} from 'playwright-bdd/decorators';
import {{ Given }} from '@cucumber/cucumber';
{class} {{
  @Then('class name is runtime binding')
  verify(state) {{ expect(state).toBe('ready'); }}
}}
Given('ambient remains trusted outside the class', ({{ state }}) => expect(state).toBe('ready'));
"#
        );
        let definitions = extract_ts(&source);
        assert_eq!(definitions.len(), 2, "{source}");
        assert!(
            definitions[0]
                .handler
                .behavior_signature
                .iter()
                .all(|event| !event.starts_with("assert:")),
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
        assert_eq!(
            definitions[1]
                .handler
                .behavior_signature
                .iter()
                .any(|event| event.starts_with("assert:")),
            class.starts_with("const "),
            "{source}: {:?}",
            definitions[1].handler.behavior_signature
        );
    }
}

/// Verify block declarations and class-static bindings do not leak assertion shadowing into outer scopes.
#[test]
fn block_and_class_static_bindings_stay_within_their_lexical_scopes() {
    let cases = [
        r#"
{ class expect {} }
Then('block class does not shadow ambient assertion', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
{ function expect(value) { return value; } }
Then('block function does not shadow ambient assertion', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
Then('class static var stays local', ({ state }) => {
  class Helper { static { var expect = makeAssertionFactory(); consume(expect); } }
  expect(state).toBe('ready');
});
"#,
    ];

    for source in cases {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert_eq!(
            definitions[0]
                .handler
                .behavior_signature
                .iter()
                .filter(|event| event.starts_with("assert:"))
                .count(),
            1,
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
    }
}

/// Verify method names do not create lexical bindings that shadow assertion factories in their bodies.
#[test]
fn method_names_do_not_shadow_assertion_bindings_inside_their_bodies() {
    let definitions = extract_ts(
        r#"
import { Then } from 'playwright-bdd/decorators';
class Assertions {
  @Then('method name is not a lexical binding')
  expect({ state }) { expect(state).toBe('ready'); }
}
"#,
    );

    assert_eq!(definitions.len(), 1);
    assert!(definitions[0]
        .handler
        .behavior_signature
        .iter()
        .any(|event| event.starts_with("assert:")));
}

/// Verify untrusted `expect` calls retain generic signatures even when expected literals differ.
#[test]
fn shadowed_expect_calls_retain_generic_behavior_comparison() {
    let definitions = extract_ts(
        r#"
import { expect } from 'unrelated-assertion-library';
Then('the local state shows the first condition', ({ state }) => expect(state).toBe('ready'));
Then('the local state shows the final condition', ({ state }) => expect(state).toBe('idle'));
"#,
    );

    assert_eq!(definitions.len(), 2);
    assert_eq!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
    assert!(definitions[0]
        .handler
        .behavior_signature
        .iter()
        .all(|event| !event.starts_with("assert:")));
}

/// Verify trusted runtime assertion imports and erased type-only imports preserve assertion semantics.
#[test]
fn trusted_and_type_only_expect_imports_preserve_assertion_semantics() {
    for source in [
        r#"
import { expect } from '@playwright/test';
Then('trusted runtime binding', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
import type { expect } from 'unrelated-types';
Then('ambient binding remains', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
const check = require('expect');
Then('standalone CJS binding', ({ state }) => check(state).toBe('ready'));
"#,
        r#"
const { expect } = require('@playwright/test');
Then('shorthand CJS binding', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
import check = require('expect');
Then('TypeScript import require binding', ({ state }) => check(state).toBe('ready'));
"#,
    ] {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert_eq!(
            definitions[0].handler.behavior_signature.len(),
            1,
            "{source}"
        );
        assert!(
            definitions[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
            "{source}: {:?}",
            definitions[0].handler.behavior_signature
        );
    }
}

/// Verify ambient `expect` and `require` declarations do not replace runtime assertion provenance.
#[test]
fn ambient_variable_declarations_do_not_shadow_runtime_assertion_provenance() {
    for source in [
        r#"
declare var expect: unknown;
Then('ambient expect remains available', ({ state }) => expect(state).toBe('ready'));
"#,
        r#"
declare var require: unknown;
const { expect } = require('@playwright/test');
Then('CommonJS expect remains available', ({ state }) => expect(state).toBe('ready'));
"#,
    ] {
        let definitions = extract_ts(source);

        assert_eq!(definitions.len(), 1, "{source}");
        assert!(
            definitions[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
            "{source}"
        );
    }
}

/// Verify decorated method events include method metadata and preserve conflicting assertion values.
#[test]
fn decorated_method_metadata_does_not_inflate_executable_behavior_similarity() {
    let definitions = extract_ts(
        r#"
import { Given } from 'playwright-bdd/decorators';
import { expect as check } from '@playwright/test';
class StatusSteps {
  @Given('the account status shows the first condition')
  first({ page }) { check(page.status).toBe('ready'); }

  @Given('the account status shows the final condition')
  second({ page }) { check(page.status).toBe('idle'); }
}
"#,
    );

    assert_eq!(definitions.len(), 2);
    assert!(definitions.iter().all(|definition| {
        definition.handler.behavior_signature.len() == 2
            && definition.handler.behavior_signature[0] == "method:instance sync"
            && definition.handler.behavior_signature[1].starts_with("assert:expect#toBe:")
    }));
    assert_ne!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
}

/// Verify declaration order, rather than identifier spelling, determines alpha-normalized parameter identity.
#[test]
fn alpha_fingerprints_assign_identifiers_by_declaration_order() {
    let definitions = extract_ts(
        "Given('first', (z, a) => z.goto(a));\n\
         Given('second', (b, y) => b.goto(y));",
    );

    assert_eq!(definitions.len(), 2);
    assert_eq!(
        definitions[0].handler.alpha_normalized,
        definitions[1].handler.alpha_normalized
    );
    assert_eq!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
}

/// Verify defaulted destructured parameter renames preserve initializer calls and nontrivial behavior.
#[test]
fn defaulted_destructured_parameters_preserve_initializer_behavior() {
    let definitions = extract_ts(
        "Given('first', ({ page: browser = makePage() } = {}) => browser.goto('/'));\n\
         Given('second', ({ page: tab = makePage() } = {}) => tab.goto('/'));",
    );
    assert_eq!(definitions.len(), 2);
    assert_eq!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
    assert_eq!(
        definitions[0].handler.behavior_signature,
        ["call:makePage", "call:v0#goto"]
    );
    assert!(definitions
        .iter()
        .all(|definition| !definition.handler.trivial));
}

/// Verify dynamic computed callees retain structural call-event fallback.
#[test]
fn computed_callees_keep_the_structural_fallback() {
    let definition = extract(
        "Given('step', ({ page, method }) => page[method]());",
        &file(TYPESCRIPT),
    )
    .unwrap()
    .remove(0);
    assert_eq!(definition.handler.behavior_signature.len(), 1);
    assert!(definition.handler.behavior_signature[0].starts_with("call:(subscript_expression"));
}

/// Verify unrelated member calls and destructured imports do not create step definitions.
#[test]
fn ignores_unrelated_member_calls_and_destructuring_aliases() {
    let source = r#"
somePromise.then('not a step', () => {});
const { Given: G } = require('unrelated-lib');
G('also not a step', () => {});
"#;
    assert!(extract(source, &file(JAVASCRIPT)).unwrap().is_empty());
}

/// Verify extraction retains regex flags and decodes JavaScript hexadecimal and Unicode matcher escapes.
#[test]
fn retains_regex_flags_and_decodes_javascript_hex_escapes() {
    let definitions = extract(
        r#"Then(/^THE USER$/i, namedHandler); Given("letter \x41 and \u{1F600}", namedHandler);"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 2);
    assert_eq!(definitions[0].matcher_flags, "i");
    assert_eq!(definitions[1].matcher, "letter A and 😀");
}

/// Verify raw regex flags are retained while matcher identity includes only canonical semantic flags.
#[test]
fn preserves_all_flags_but_normalizes_only_semantic_regex_flags() {
    let definition = extract(r"Then(/^VALUE$/ygusm, () => work());", &file(JAVASCRIPT))
        .unwrap()
        .remove(0);
    assert_eq!(definition.matcher_flags, "ygusm");
    assert_eq!(definition.normalized_matcher, "[regex-flags:msu] ^VALUE$");
}

/// Verify same-named handlers in separate files resolve to their own comparable bodies.
#[test]
fn resolves_named_handlers_to_bodies_without_cross_file_name_collisions() {
    let first = extract(
        "function handler() { doAlpha(); } Given('alpha step', handler);",
        &SourceFile {
            path: PathBuf::from("steps/a.ts"),
            language: TYPESCRIPT,
        },
    )
    .unwrap()
    .remove(0);
    let second = extract(
        "function handler() { doBetaDifferently(); } Given('bravo step', handler);",
        &SourceFile {
            path: PathBuf::from("steps/b.ts"),
            language: TYPESCRIPT,
        },
    )
    .unwrap()
    .remove(0);

    assert!(first.handler.comparable);
    assert!(second.handler.comparable);
    assert!(first.handler.source_snippet.contains("doAlpha"));
    assert_ne!(
        first.handler.alpha_normalized,
        second.handler.alpha_normalized
    );
}

/// Creates an extraction session with the budget used by the handler work regression matrix.
fn handler_work_session(root: &Path, limit: usize) -> SourceExtractionSession {
    let mut session = SourceExtractionSession::new(root);
    session
        .state::<TypeScriptExtractionSession>()
        .unwrap()
        .handler_work = WorkBudget::new(limit);
    session
}

/// Checks exact admission, final comparisons, and sticky refusal across the JS and TS adapters.
#[test]
fn handler_fingerprint_work_preserves_matcher_findings_after_refusal() {
    use crate::analysis::fingerprints::write_fingerprints;
    use crate::analysis::pair_records::{write_pairs, PairRecords};
    use crate::analysis::{analyze_for_cli, UNUSED_FINDING_LIMITS};

    const BODY: &str = "function handler() { load(); publish(); }";
    let source = format!(
        "{BODY}\nGiven('account ready', handler);\nGiven('report published', handler);\nGiven('shared step', handler);\nThen('shared step', handler);"
    );
    let directory = tempfile::tempdir().unwrap();
    let config = crate::config::Config::load(directory.path(), Default::default()).unwrap();
    let source_file = file(TYPESCRIPT);
    let later_file = SourceFile {
        path: "other.js".into(),
        language: JAVASCRIPT,
    };

    for (limit, comparable) in [(0, 0), (BODY.len() * 2 - 1, 1), (BODY.len() * 2, 2)] {
        let mut session = handler_work_session(directory.path(), limit);
        let first = TYPESCRIPT_ADAPTER
            .extract_with_session(&source, &source_file, &mut session)
            .unwrap();
        assert_eq!(
            first
                .definitions
                .iter()
                .map(|definition| definition.matcher.as_str())
                .collect::<Vec<_>>(),
            [
                "account ready",
                "report published",
                "shared step",
                "shared step"
            ],
            "limit {limit}"
        );
        assert_eq!(
            first
                .definitions
                .iter()
                .filter(|definition| definition.handler.comparable)
                .count(),
            comparable,
            "limit {limit}"
        );
        let [diagnostic] = first.diagnostics.as_slice() else {
            panic!(
                "expected one work limit diagnostic at {limit}: {:?}",
                first.diagnostics
            );
        };
        assert!(crate::source_adapter::is_completeness_diagnostic(
            diagnostic
        ));
        assert!(diagnostic
            .message
            .contains("handler fingerprint work limit"));
        assert_eq!(diagnostic.location.line, comparable + 2);

        let later = JAVASCRIPT_ADAPTER
            .extract_with_session(
                "function h() {} Given('a later step', h);",
                &later_file,
                &mut session,
            )
            .unwrap();
        assert_eq!(later.definitions[0].matcher, "a later step");
        assert!(!later.definitions[0].handler.comparable, "limit {limit}");
        assert!(later
            .diagnostics
            .iter()
            .any(crate::source_adapter::is_completeness_diagnostic));

        let step = crate::model::FeatureStep {
            keyword: "Given".into(),
            text: "shared step".into(),
            location: SourceLocation::new("steps.feature", 3, 5, 3, 22),
        };
        let mut pairs = PairRecords::default();
        let (outcome, _, _) = analyze_for_cli(
            &Default::default(),
            first
                .definitions
                .into_iter()
                .chain(later.definitions)
                .collect(),
            vec![step],
            &config,
            Some(&mut pairs),
            Some(UNUSED_FINDING_LIMITS),
        )
        .unwrap();
        assert!(outcome.incomplete.is_empty());
        let result = outcome.result;
        let duplicate = result
            .findings
            .iter()
            .find(|finding| finding.rule == Rule::DuplicateMatcher)
            .expect("the matcher-only finding survives");
        assert!(
            duplicate.evidence.handler_similarity.is_none(),
            "limit {limit}"
        );
        assert_eq!(
            duplicate.evidence.handler_evidence,
            "Handler fingerprint unavailable"
        );
        assert!(result
            .findings
            .iter()
            .any(|finding| finding.rule == Rule::AmbiguousStep));
        let handler_findings = result
            .findings
            .iter()
            .filter(|finding| {
                matches!(
                    finding.rule,
                    Rule::DuplicateHandler
                        | Rule::NearDuplicateStep
                        | Rule::ParameterizationCandidate
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            handler_findings.len(),
            usize::from(comparable == 2),
            "limit {limit}"
        );
        if let [finding] = handler_findings.as_slice() {
            assert_eq!(finding.rule, Rule::DuplicateHandler);
            assert_eq!(finding.primary.line, 2);
            assert_eq!(finding.related[0].line, 3);
        }

        let mut artifact = Vec::new();
        write_pairs(&result.definitions, &pairs, directory.path(), &mut artifact).unwrap();
        let rows = serde_json::Deserializer::from_slice(&artifact)
            .into_iter::<serde_json::Value>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let first_with_rule = |rule: Rule| {
            rows.iter().find(|row| {
                row["rules"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|record_rule| record_rule == rule.as_str())
            })
        };
        let pair = first_with_rule(Rule::DuplicateMatcher).unwrap();
        let relationships = &pair["relationships"];
        assert_eq!(relationships["exactMatcher"], true);
        for axis in [
            "sameHandler",
            "sameHandlerStructure",
            "sameStructure",
            "sameDeferredAssertions",
        ] {
            assert_eq!(relationships[axis], false, "limit {limit}: {relationships}");
        }
        assert!(pair["handlerSimilarity"].is_null());

        artifact.clear();
        write_fingerprints(&result.definitions, directory.path(), &mut artifact).unwrap();
        let fingerprints = serde_json::Deserializer::from_slice(&artifact)
            .into_iter::<serde_json::Value>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(fingerprints.len(), result.definitions.len());
        for (record, definition) in fingerprints.iter().zip(&result.definitions) {
            let handler = record["handler"].as_object().unwrap();
            if definition.handler.has_representation() {
                assert!(!handler.contains_key("available"));
            } else {
                assert_eq!(handler["available"], false, "limit {limit}: {record}");
                assert_eq!(handler["comparable"], false);
            }
        }
        for side in [&pair["left"], &pair["right"]] {
            let fingerprint = fingerprints
                .iter()
                .find(|record| record["path"] == side["path"] && record["line"] == side["line"])
                .unwrap();
            assert_eq!(
                fingerprint["definitionFingerprint"],
                side["definitionFingerprint"]
            );
            assert_eq!(fingerprint["handler"]["available"], false);
        }
        if comparable == 2 {
            let pair = first_with_rule(Rule::DuplicateHandler).unwrap();
            assert_eq!(pair["relationships"]["sameHandler"], true);
            assert_eq!(pair["handlerSimilarity"], 1.0);
        }
    }
}

/// Checks that secondary behavior walks share the handler fingerprint allowance.
#[test]
fn handler_fingerprint_work_charges_repeated_analysis() {
    const HELPER: &str = "function saveEntry() { writeRecord(); }";
    let statements = format!("{HELPER} saveEntry(); saveEntry();");
    let handler = format!("function updateReport() {{ {statements} }}");
    let ordinary = format!("{handler}\nGiven('report updated', updateReport);");
    let bound_handler = "function updateReport() { announce(); }";
    let arguments = format!("(null, (() => {{ {statements} }})())");
    let bound = format!("{bound_handler}\nGiven('report updated', updateReport.bind{arguments});");
    let decorated = format!(
        "import {{ Given }} from 'playwright-bdd/decorators';\nclass Steps {{ @Given('report updated') updateReport() {{ {statements} }} }}"
    );

    let nested_callee = "composeReport()";
    let nested_handler = format!("function writeReport() {{ {nested_callee}(); }}");
    let nested = format!("{nested_handler}\nGiven('report updated', writeReport);");
    let member_callee = "reports.audit.save";
    let member_handler = format!("function writeReport() {{ {member_callee}(); }}");
    let member = format!("{member_handler}\nGiven('report updated', writeReport);");

    // The method, class body and class declaration are the existing initial charge.
    let mut parser = Parser::new();
    parser.set_language(&grammar(TYPESCRIPT).unwrap()).unwrap();
    let tree = parser.parse(&decorated, None).unwrap();
    let class = tree.root_node().named_child(1).unwrap();
    let class_body = class.child_by_field_name("body").unwrap();
    let mut cursor = class_body.walk();
    let method = class_body
        .named_children(&mut cursor)
        .find(|node| node.kind() == "method_definition")
        .unwrap();
    let decorated_charge: usize = [class, class_body, method]
        .map(|node| node.byte_range().len())
        .iter()
        .sum();

    let directory = tempfile::tempdir().unwrap();
    let config = crate::config::Config::load(directory.path(), Default::default()).unwrap();
    let helper_charge = HELPER.len() * 2;
    for (case, adapter, language, suffix, source, charge) in [
        (
            "ordinary",
            &JAVASCRIPT_ADAPTER,
            JAVASCRIPT,
            "js",
            ordinary.as_str(),
            handler.len() + helper_charge,
        ),
        (
            "bound arguments",
            &JAVASCRIPT_ADAPTER,
            JAVASCRIPT,
            "js",
            bound.as_str(),
            bound_handler.len() + arguments.len() + helper_charge,
        ),
        (
            "decorated",
            &TYPESCRIPT_ADAPTER,
            TYPESCRIPT,
            "ts",
            decorated.as_str(),
            decorated_charge + helper_charge,
        ),
        (
            "nested callee",
            &JAVASCRIPT_ADAPTER,
            JAVASCRIPT,
            "js",
            nested.as_str(),
            nested_handler.len() + nested_callee.len(),
        ),
        (
            "static member callee",
            &JAVASCRIPT_ADAPTER,
            JAVASCRIPT,
            "js",
            member.as_str(),
            member_handler.len() + member_callee.len(),
        ),
    ] {
        for (limit, both_fit) in [(charge * 2, true), (charge * 2 - 1, false)] {
            let mut session = handler_work_session(directory.path(), limit);
            let mut extract = |name| {
                adapter
                    .extract_with_session(
                        source,
                        &SourceFile {
                            path: format!("{name}.{suffix}").into(),
                            language,
                        },
                        &mut session,
                    )
                    .unwrap()
            };
            let (first, second) = (extract("first"), extract("second"));
            assert_eq!(first.definitions[0].matcher, "report updated");
            assert_eq!(second.definitions[0].matcher, "report updated");
            assert!(first.definitions[0].handler.comparable, "{case}, {limit}");
            assert!(first.diagnostics.is_empty(), "{case}, {limit}");
            assert_eq!(
                second.definitions[0].handler.has_representation(),
                both_fit,
                "{case}, {limit}"
            );
            assert_eq!(second.diagnostics.len(), usize::from(!both_fit));
            if let [diagnostic] = second.diagnostics.as_slice() {
                assert!(crate::source_adapter::is_completeness_diagnostic(
                    diagnostic
                ));
                assert!(diagnostic
                    .message
                    .contains("handler fingerprint work limit"));
                assert!(second.definitions[0].handler.behavior_signature.is_empty());
            }
            let result = crate::analysis::analyze(
                first
                    .definitions
                    .into_iter()
                    .chain(second.definitions)
                    .collect(),
                vec![],
                &config,
            )
            .unwrap();
            let finding = result
                .findings
                .iter()
                .find(|finding| finding.rule == Rule::DuplicateMatcher)
                .expect("both definitions retain their matcher");
            assert_eq!(finding.evidence.handler_similarity, both_fit.then_some(1.0));
        }
    }
}

/// Charges argument syntax and uncached enclosing declarations before computing the handler.
#[test]
fn handler_fingerprint_work_counts_bound_arguments_and_uncached_declarations() {
    const BODY: &str = "function handler(value) { publish(value); }";
    const ARGUMENTS: &str = "(null, 1)";
    const SETTINGS: &str = "const settings = { label: 'ready' };";
    let directory = tempfile::tempdir().unwrap();
    let budget = BODY.len() + ARGUMENTS.len() + SETTINGS.len();
    for (declaration, limit, expected) in [
        (SETTINGS, budget - 1, false),
        (SETTINGS, budget, true),
        (
            "const settings = 'ready';",
            BODY.len() + ARGUMENTS.len(),
            true,
        ),
    ] {
        let source =
            format!("{declaration}\n{BODY}\nGiven('publish a report', handler.bind{ARGUMENTS});");
        let mut session = handler_work_session(directory.path(), limit);
        let extracted = TYPESCRIPT_ADAPTER
            .extract_with_session(&source, &file(TYPESCRIPT), &mut session)
            .unwrap();
        assert_eq!(extracted.definitions.len(), 1);
        assert_eq!(
            extracted.definitions[0].handler.comparable, expected,
            "{source}"
        );
        assert_eq!(extracted.diagnostics.len(), usize::from(!expected));
        if expected {
            assert!(extracted.definitions[0]
                .handler
                .source_snippet
                .contains(ARGUMENTS));
        } else {
            assert!(extracted.definitions[0].handler.source_snippet.is_empty());
        }
    }
}

/// Checks decorated matchers survive both method and enclosing-scope budget refusals.
#[test]
fn decorated_fingerprint_work_uses_the_same_session_allowance() {
    let source = r#"
import { Given } from 'playwright-bdd/decorators';
class Steps {
  @Given('account ready')
  first() { load(); publish(); }

  @Given('report published')
  second() { load(); publish(); }

  @Given('payment rejected')
  third() { refund(); warn(); }

  @Given('shared step')
  fourth() { load(); publish(); }

  @Given('shared step')
  fifth() { load(); publish(); }
}
"#;
    let directory = tempfile::tempdir().unwrap();
    let config = crate::config::Config::load(directory.path(), Default::default()).unwrap();
    // A 64-byte allowance fits the first method and is smaller than its enclosing class body.
    for (budget, comparable) in [(0, false), (64, false), (1024 * 1024, true)] {
        let mut session = handler_work_session(directory.path(), budget);
        let extracted = TYPESCRIPT_ADAPTER
            .extract_with_session(source, &file(TYPESCRIPT), &mut session)
            .unwrap();
        assert_eq!(extracted.definitions.len(), 5);
        assert_eq!(extracted.diagnostics.len(), usize::from(!comparable));
        assert!(extracted
            .definitions
            .iter()
            .all(|definition| definition.handler.comparable == comparable));
        let result = crate::analysis::analyze(extracted.definitions, vec![], &config).unwrap();
        let matcher = result
            .findings
            .iter()
            .find(|finding| finding.rule == Rule::DuplicateMatcher)
            .expect("both decorated definitions still contribute their matcher");
        assert_eq!(
            matcher.evidence.handler_similarity,
            comparable.then_some(1.0)
        );
        let duplicates = result
            .findings
            .iter()
            .filter(|finding| finding.rule == Rule::DuplicateHandler)
            .collect::<Vec<_>>();
        assert_eq!(duplicates.len(), if comparable { 3 } else { 0 });
        assert!(duplicates.iter().all(|finding| {
            finding.primary.line != 10 && finding.related.iter().all(|location| location.line != 10)
        }));
    }
}

/// Verify binding a resolved named handler preserves its comparable body and definition.
#[test]
fn resolves_bound_named_handlers_without_dropping_the_definition() {
    let definition = extract(
        "function handler() { doWork(); } Given('bound step', handler.bind(world));",
        &file(TYPESCRIPT),
    )
    .unwrap()
    .remove(0);
    assert!(definition.handler.comparable);
    assert!(definition.handler.source_snippet.contains("doWork"));
}

/// A bounded registration keeps its handler, while a limit in either argument position is incomplete.
#[test]
fn registration_extraction_limits_bound_handler_resolution() {
    use ExtractionDiagnosticKind::Incomplete;

    let cases = [
        (63, false, None),
        (64, false, None),
        (65, false, Some(("64-call bound handler depth limit", 16))),
        (
            64,
            true,
            Some(("step registration has no static handler", 1)),
        ),
        (65, true, Some(("64-call bound handler depth limit", 16))),
    ];
    for (depth, competing, expected_diagnostic) in cases {
        let handler = format!("handler{}", ".bind(null)".repeat(depth));
        let later = if competing { ", () => otherWork()" } else { "" };
        let source = format!(
            "function handler() {{ doWork(); }}\n\
             Given('before', () => control());\n\
             Given('bound', {handler}{later});\n\
             Given('after', () => control());"
        );
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        let labels: Vec<_> = extracted
            .definitions
            .iter()
            .map(|d| d.matcher.as_str())
            .collect();
        let label = format!("depth {depth}, competing {competing}");
        if let Some((message, column)) = expected_diagnostic {
            assert_eq!(labels, ["before", "after"], "{label}");
            let [diagnostic] = extracted.diagnostics.as_slice() else {
                panic!(
                    "expected one diagnostic at {label}: {:?}",
                    extracted.diagnostics
                );
            };
            assert_eq!(diagnostic.kind, Incomplete, "{label}");
            assert_eq!(
                diagnostic.level,
                ExtractionDiagnosticLevel::Warning,
                "{label}"
            );
            assert_eq!(
                (diagnostic.location.line, diagnostic.location.column),
                (3, column),
                "{label}"
            );
            assert!(
                diagnostic.message.contains(message),
                "{label}: {diagnostic:?}"
            );
        } else {
            assert_eq!(labels, ["before", "bound", "after"], "{label}");
            assert!(extracted.diagnostics.is_empty(), "{label}");
            let bound = &extracted.definitions[1].handler;
            assert!(bound.comparable, "{label}");
            assert!(bound.source_snippet.contains("doWork"), "{label}");
        }
        let first = &extracted.definitions[0].handler;
        let last = &extracted.definitions.last().unwrap().handler;
        assert!(first.comparable && last.comparable, "{label}");
        assert_eq!(first.alpha_normalized, last.alpha_normalized, "{label}");
    }
}

/// Verify a small regex limit is applied to callback and decorator matchers through extraction.
#[test]
fn registration_extraction_limits_regex_diagnostic() {
    let source = "
import { Given as Decorate } from 'playwright-bdd/decorators';
Given(/call/u, () => callWork());
Given((/longer/u as RegExp), () => callWork());
class Steps {
  @Decorate(/step/i) supported() { methodWork(); }
  @Decorate(/longer/i) omitted() { methodWork(); }
}";
    let typescript = file(TYPESCRIPT);
    let normal = extract_detailed(source, &typescript).unwrap();
    assert_eq!(normal.definitions.len(), 4);
    assert!(normal.diagnostics.is_empty());

    let extracted = extract_detailed_with_regex_limit(
        source,
        &typescript,
        &mut TypeScriptExtractionSession::default(),
        4,
    )
    .unwrap();
    let matchers: Vec<_> = extracted
        .definitions
        .iter()
        .map(|definition| {
            (
                definition.matcher.as_str(),
                definition.matcher_flags.as_str(),
            )
        })
        .collect();
    assert_eq!(matchers, [("call", "u"), ("step", "i")]);
    assert_eq!(extracted.diagnostics.len(), 2);
    for (diagnostic, location) in extracted.diagnostics.iter().zip([(4, 8), (7, 13)]) {
        assert_eq!(diagnostic.kind, ExtractionDiagnosticKind::Incomplete);
        assert_eq!(diagnostic.level, ExtractionDiagnosticLevel::Warning);
        assert_eq!(
            (diagnostic.location.line, diagnostic.location.column),
            location
        );
        assert!(diagnostic.message.contains("4-byte regex resource limit"));
    }
}

/// Verify bound arguments affect handler identity while equal bindings preserve it and appear in snippets.
#[test]
fn bound_arguments_are_part_of_handler_identity() {
    let definitions = extract(
        r#"
function handler(value) { doWork(value); }
Given('one', handler.bind(null, 1));
Given('two', handler.bind(null, 2));
Given('another one', handler.bind(null, 1));
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();

    assert_ne!(
        definitions[0].handler.alpha_normalized,
        definitions[1].handler.alpha_normalized
    );
    assert_eq!(
        definitions[0].handler.alpha_normalized,
        definitions[2].handler.alpha_normalized
    );
    assert!(definitions[0]
        .handler
        .source_snippet
        .contains("bound with (null, 1)"));
}

/// Verify imported unresolved handlers remain non-comparable and nontrivial.
#[test]
fn unresolved_handler_references_are_not_comparable() {
    let definition = extract(
        "import { handler } from './shared'; Given('a step', handler);",
        &file(TYPESCRIPT),
    )
    .unwrap()
    .remove(0);
    assert!(!definition.handler.comparable);
    assert!(!definition.handler.trivial);
}

/// Verify named and inline pending, return, await, promise, and void stubs are trivial while real work is not.
#[test]
fn recognizes_resolved_and_inline_stub_handler_shapes() {
    let definitions = extract(
        r#"
function notImplemented() { throw new Error('pending'); }
Given('named stub', notImplemented);
Given('expression stub', () => pending());
Given('return stub', function () { return 'pending'; });
Given('await stub', async () => await pending());
Given('block await stub', async () => { await this.pending(); });
Given('return await stub', async function () { return await pending(); });
Given('promise stub', () => Promise.resolve());
Given('void stub', () => void 0);
Given('real handler', () => doWork());
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 9);
    assert!(
        definitions[0].handler.trivial,
        "resolved named stub: {:?}",
        definitions[0].handler
    );
    assert!(definitions[1].handler.trivial);
    assert!(definitions[2].handler.trivial);
    assert!(definitions[3].handler.trivial);
    assert!(definitions[4].handler.trivial);
    assert!(definitions[5].handler.trivial);
    assert!(definitions[6].handler.trivial);
    assert!(definitions[7].handler.trivial);
    assert!(!definitions[8].handler.trivial);
}

/// Verify ordinary work, domain errors, and non-pending return values are not marked trivial by text similarity.
#[test]
fn real_handlers_with_stub_like_text_remain_comparable() {
    let definitions = extract(
        r#"
Given('append', () => appending(row));
Given('timer', () => world.suspendingTimer());
Given('return value', () => { return 'the confirmed order id'; });
Given('domain error', () => { throw new DomainError(order.id); });
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 4);
    assert!(definitions
        .iter()
        .all(|definition| !definition.handler.trivial));
}

/// Verify structural template fingerprints preserve differences in interpolation behavior.
#[test]
fn structural_templates_preserve_substitution_behavior() {
    let definitions = extract(
        r#"
Given('user name', () => render(`${user.firstName} ${user.lastName}`));
Given('order total', () => render(`${order.subtotal + order.tax}`));
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();
    assert_ne!(
        definitions[0].handler.structural,
        definitions[1].handler.structural
    );
}

/// Verify lowercase registrations require supported runtime import evidence rather than names in comments or strings.
#[test]
fn lowercase_registrations_require_supported_import_evidence() {
    let unrelated = extract(
            "function fn() { work(); } then('not a step', fn); const alias = then; alias('also not a step', fn);",
            &file(JAVASCRIPT),
        )
        .unwrap();
    assert!(unrelated.is_empty());

    let supported = extract(
        r#"
import { createBdd } from 'playwright-bdd';
const { given } = createBdd(test);
given('a real step', () => work());
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();
    assert_eq!(supported.len(), 1);

    for source in [
        "// import { given } from '@cucumber/cucumber';\ngiven('phantom', () => work());",
        "const documentation = \"import { given } from 'playwright-bdd'\";\ngiven('phantom', () => work());",
    ] {
        assert!(extract(source, &file(TYPESCRIPT))
            .unwrap()
            .is_empty());
    }
}

/// Verify regex flag encoding cannot collide with literal Cucumber matcher text.
#[test]
fn regex_flag_encoding_cannot_collide_with_literal_matcher_text() {
    let definitions = extract(
        r#"
Given(/^a step here$/i, () => first());
Given('a step here /i', () => second());
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();
    assert_ne!(
        definitions[0].normalized_matcher,
        definitions[1].normalized_matcher
    );
}

/// Verify supported registration import forms, destructuring, and alias chains yield definitions.
#[test]
fn resolves_supported_registration_import_shapes_and_alias_chains() {
    for source in [
        "export { given } from '@cucumber/cucumber'; given('step', () => work());",
        "import * as c from '@cucumber/cucumber'; const { given } = c; given('step', () => work());",
        "const G = Given; const H = G; H('step', () => work());",
        "const { given: g } = require('@cucumber/cucumber'); const h = g; h('step', () => work());",
    ] {
        let definitions = extract(source, &file(TYPESCRIPT)).unwrap();
        assert_eq!(definitions.len(), 1, "source: {source}");
    }
}

/// Verify erased or shadowed registration bindings do not yield phantom definitions.
#[test]
fn runtime_absent_and_shadowed_registrations_are_ignored() {
    for source in [
        "import type { given } from '@cucumber/cucumber'; given('phantom', () => work());",
        "function Given(name, handler) { return handler; } Given('phantom', () => work());",
        "const Given = (name, handler) => handler; Given('phantom', () => work());",
        "let Given; Given = wrap; Given('phantom', () => work());",
        "const Given = wrap; Given('phantom', () => work());",
        "class Given {} Given('phantom', () => work());",
        "type Given = (name: string) => void; export type { Given }; Given('phantom', () => work());",
    ] {
        let definitions = extract(source, &file(TYPESCRIPT)).unwrap();
        assert!(definitions.is_empty(), "source: {source}");
    }
}

/// Verify type-only imports avoid module resolution and leave ambient runtime registrations available.
#[test]
fn type_only_imports_neither_resolve_modules_nor_shadow_runtime_globals() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("broken.ts"),
        "export { Given } from '@cucumber/cucumber'; const broken = ;\n",
    )
    .unwrap();
    let path = directory.path().join("steps.ts");
    let source = r#"
import /* comment */ type { Given } from './broken';
import { type Then } from './missing';
Given('ambient runtime registration', () => work());
"#;
    fs::write(&path, source).unwrap();
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);
    let extracted = extract_detailed_impl(
        source,
        &SourceFile {
            path,
            language: TYPESCRIPT,
        },
        &mut session,
    )
    .unwrap();

    assert!(extracted.diagnostics.is_empty());
    assert_eq!(extracted.definitions.len(), 1);
    assert_eq!(
        extracted.definitions[0].matcher,
        "ambient runtime registration"
    );
    assert_eq!(extracted.definitions[0].framework, Framework::UNKNOWN);
}

/// Verify side-effect framework imports supply framework metadata to ambient registrations.
#[test]
fn side_effect_framework_imports_preserve_runtime_framework_metadata() {
    for (module, expected) in [
        ("@cucumber/cucumber", CUCUMBER_JS),
        ("@badeball/cypress-cucumber-preprocessor", CYPRESS_CUCUMBER),
    ] {
        let definitions = extract_ts(&format!(
            "import '{module}';\nGiven('side effect framework', () => work());\n"
        ));
        assert_eq!(definitions.len(), 1, "{module}");
        assert_eq!(definitions[0].framework, expected, "{module}");
    }
}

/// Verify unsupported regexes and malformed string matchers report distinct diagnostics while retaining extractable definitions.
#[test]
fn reports_unsupported_regexes_and_malformed_string_matchers() {
    let extracted = extract_detailed(
        r#"
Given(/value (?=ahead)/, () => work());
Given('broken \xZZ', () => broken());
Given('valid step', () => valid());
"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(extracted.definitions.len(), 2);
    assert_eq!(extracted.diagnostics.len(), 3);
    assert!(extracted.diagnostics.iter().any(|diagnostic| {
        // A whole-file parse failure is a tolerated completeness warning, not a hard error; the
        // CLI decides fatality via `--fail-on-unparseable`/`--fail-on-incomplete`.
        diagnostic.level == ExtractionDiagnosticLevel::Warning
            && diagnostic.message.contains("syntax errors")
    }));
    assert!(extracted.diagnostics.iter().any(|diagnostic| {
        diagnostic.level == ExtractionDiagnosticLevel::Warning
            && diagnostic
                .message
                .contains("unsupported by static usage analysis")
    }));
    assert!(extracted.diagnostics.iter().any(|diagnostic| {
        diagnostic.level == ExtractionDiagnosticLevel::Error
            && diagnostic.message.contains("invalid JavaScript escape")
    }));
}

/// Verify supported regex patterns and flags remain statically supported under resource limits.
#[test]
fn supported_regexes_remain_authoritative_under_resource_limits() {
    for (matcher, flags) in [
        (r"^the user exists$", ""),
        (r"^the USER exists$", "i"),
        (r"^(?:one|two|three) users$", "u"),
    ] {
        assert_eq!(
            rust_regex_support(matcher, flags),
            RegexSupport::Supported,
            "{matcher}/{flags}"
        );
    }
}

// Canary for valid constructs outside the pinned grammars. When an upgrade accepts a row, move its
// expectation to the parseable controls rather than deleting coverage. Every case is synthetic.
/// Verify known grammar limitations emit one incompleteness warning while supported control syntax stays clean.
#[test]
fn grammar_limitations_stay_incomplete() {
    let controls = [
        (TSX, "const n=<panel>body</panel>; Given('clean',()=>n);"),
        (
            TYPESCRIPT,
            "const x=<T>(v:T)=>v; const b=1<2; Given('clean',()=>x(b));",
        ),
        (
            JAVASCRIPT,
            "import x from './x.json' with {type:'json'}; Given('clean',()=>x);",
        ),
    ];
    for (language, source) in controls {
        let extracted = extract_detailed(source, &file(language)).unwrap();
        assert!(extracted.diagnostics.is_empty(), "{source}");
        assert_eq!(extracted.definitions.len(), 1, "{source}");
    }
    let limitations = [
        (TYPESCRIPT, "const x=f<typeof import('x')>();"),
        (TYPESCRIPT, "const x=tag.a<{on:boolean}>`x`;"),
        (TYPESCRIPT, "export type * as ns from './x';"),
        (TYPESCRIPT, "type F=(string)=>void;"),
        (TYPESCRIPT, "type T=import('x').T[];"),
        (
            TYPESCRIPT,
            "const x={} as unknown as (typeof module)['key'];",
        ),
        (TSX, "const x=<a href='?a=1&b=2' />;"),
        (TSX, "const x=<a>a&b</a>;"),
        (TSX, "const x=<a>&#128465;</a>;"),
        (TSX, "const x=<a title='&#128465;' />;"),
        (JAVASCRIPT, "const x=<a href='?a=1&b=2' />;"),
        (JAVASCRIPT, "const x=<a>&#128465;</a>;"),
        (JAVASCRIPT, "const x=<button in />;"),
    ];
    for (language, construct) in limitations {
        let source =
            format!("Given('before',()=>first());\n{construct}\nGiven('after',()=>last());");
        let extracted = extract_detailed(&source, &file(language)).unwrap();
        let diagnostics: Vec<_> = extracted
            .diagnostics
            .iter()
            .filter(|diagnostic| crate::source_adapter::is_unparseable_diagnostic(diagnostic))
            .collect();
        assert_eq!(diagnostics.len(), 1, "{construct}");
        assert_eq!(
            diagnostics[0].level,
            ExtractionDiagnosticLevel::Warning,
            "{construct}"
        );
    }
}

/// Verify deeply nested handler expressions still extract a definition without stack failure.
#[test]
fn deeply_nested_handlers_do_not_use_the_process_stack() {
    let depth = 8_000;
    let source = format!(
        "Given('deep step', () => {}value{});",
        "[".repeat(depth),
        "]".repeat(depth)
    );
    let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
    assert_eq!(extracted.definitions.len(), 1);
}

/// Verify source columns count Unicode code points rather than UTF-8 bytes.
#[test]
fn source_locations_count_unicode_code_points() {
    let definition = extract(
        "const prefix = '日本語'; Given('unicode column', () => work());",
        &file(TYPESCRIPT),
    )
    .unwrap()
    .remove(0);
    assert_eq!(definition.location.column, 23);
}

/// Verify generator handlers extract as comparable definitions.
#[test]
fn generator_handlers_are_extracted_and_comparable() {
    let definitions = extract(
        "Given('generator', function* () { yield performWork(); });",
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 1);
    assert!(definitions[0].handler.comparable);
}

/// Verify dynamic matchers and unsupported handlers remain visible through diagnostics and non-comparable definitions where retained.
#[test]
fn dynamic_matchers_and_handlers_emit_diagnostics_instead_of_disappearing() {
    let extracted = extract_detailed(
        "Given(dynamicMatcher, () => work()); Given('wrapped', wrap(handler)); Given('object handler', { timeout: 1 }); Given('missing handler');",
        &file(TYPESCRIPT),
    )
    .unwrap();
    assert_eq!(extracted.definitions.len(), 1);
    assert!(!extracted.definitions[0].handler.comparable);
    assert!(extracted
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("step matcher")));
    assert!(extracted
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("step handler")));
}

/// Verify unresolved registration-shaped calls report incompleteness without flagging ordinary helpers or promise continuations.
#[test]
fn unresolved_registration_shaped_calls_are_visible_without_flagging_helpers() {
    let cases = [
        (
            "import { Given } from '@company/bdd';\nGiven('missing', () => work());",
            1,
        ),
        ("const bdd = {}; bdd.Then('missing', () => work());", 1),
        (
            "Step('missing', () => work()); And('also missing', () => work());",
            2,
        ),
        ("helper('ordinary call', () => work());", 0),
        ("load().then(() => work());", 0),
        (
            "import * as utilities from '@company/helpers'; utilities.log('ordinary call');",
            0,
        ),
    ];

    for (source, expected_calls) in cases {
        let extracted = extract_detailed(source, &file(TYPESCRIPT)).unwrap();
        assert!(extracted.definitions.is_empty(), "{source}");
        let completeness = extracted
            .diagnostics
            .iter()
            .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
            .collect::<Vec<_>>();
        if expected_calls == 0 {
            assert!(completeness.is_empty(), "{source}");
        } else {
            assert_eq!(completeness.len(), 1, "{source}");
            assert!(
                completeness[0]
                    .message
                    .contains(&format!("{expected_calls} call(s)")),
                "{source}"
            );
        }
    }
}

/// Verify unresolved registration diagnostics identify the imported module for direct and namespace calls.
#[test]
fn unresolved_registration_imports_name_the_module_in_diagnostics() {
    for source in [
        "import { Given } from '@company/bdd'; Given('missing', () => work());",
        "import * as bdd from '@company/bdd'; bdd.Given('missing', () => work());",
    ] {
        let extracted = extract_detailed(source, &file(TYPESCRIPT)).unwrap();
        let diagnostics = extracted
            .diagnostics
            .iter()
            .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 1, "{source}");
        assert!(
            diagnostics[0]
                .message
                .contains("unresolved module `@company/bdd`"),
            "{source}: {}",
            diagnostics[0].message
        );
    }
}

/// Extracts `source` and returns its definition count and completeness diagnostics.
fn definitions_and_completeness(source: &str) -> (usize, Vec<String>) {
    let extracted = extract_detailed(source, &file(TYPESCRIPT)).unwrap();
    let completeness = extracted
        .diagnostics
        .iter()
        .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    (extracted.definitions.len(), completeness)
}

/// Pins that registration evidence from an unresolved module follows a local alias exactly as
/// evidence from a resolved one does: through `const`, assignment, a chain, a nested function and
/// a destructured namespace, each reported against the module. The controls give the opposite
/// answer, so a report cannot come from the generic registration-name guess: an alias of another
/// value, a shadowed name, a sibling scope and a destructured non-registration report nothing.
#[test]
fn unresolved_registration_evidence_follows_local_aliases() {
    let module = "unresolved module `@company/bdd`";
    for (body, reported) in [
        ("import { Given } from '@company/bdd'; const G = Given; G('x', () => work());", true),
        ("import { Given as A } from '@company/bdd'; const B = A; const C = B; C('x', () => work());", true),
        ("import { Given } from '@company/bdd'; let G; G = Given; G('x', () => work());", true),
        ("import { Given } from '@company/bdd'; function f() { const G = Given; G('x', () => work()); }", true),
        ("import * as bdd from '@company/bdd'; const { Given: G } = bdd; G('x', () => work());", true),
        ("import * as bdd from '@company/bdd'; const { Given } = bdd; Given('x', () => work());", true),
        ("import * as bdd from '@company/bdd'; const { /* note */ Given: G } = bdd; G('x', () => work());", true),
        ("import * as bdd from '@company/bdd'; const { Given: G = fallback } = bdd; G('x', () => work());", true),
        ("import * as bdd from '@company/bdd'; const { Given = fallback } = bdd; Given('x', () => work());", true),
        ("import * as bdd from '@company/bdd'; import G = bdd.Given; G('x', () => work());", true),
        ("import * as bdd from '@company/bdd'; namespace N { import G = bdd.Given; G('x', () => work()); }", true),
        ("import * as bdd from '@company/bdd'; import W = bdd.World; W('x', () => work());", false),
        ("import { Given } from '@company/bdd'; const G = other; G('x', () => work());", false),
        ("import { Given } from '@company/bdd'; function f(Given) { const G = Given; G('x', () => work()); }", false),
        ("import { Given } from '@company/bdd'; function f() { const G = Given; } G('x', () => work());", false),
        ("import * as bdd from '@company/bdd'; const { World: W } = bdd; W('x', () => work());", false),
    ] {
        let (definitions, completeness) = definitions_and_completeness(body);
        assert_eq!(definitions, 0, "{body}");
        assert_eq!(
            completeness.iter().filter(|message| message.contains(module)).count(),
            usize::from(reported),
            "{body}: {completeness:?}"
        );
    }
}

/// Pins that a default value on a destructured registration does not hide it: the alias is the
/// registration whether the pattern reads a namespace import or a `require` result, and a default
/// on a name that is not a registration gives no definition.
#[test]
fn destructuring_defaults_keep_registration_aliases() {
    for (body, definitions) in [
        ("import * as cc from '@cucumber/cucumber'; const { Given: G = fallback } = cc; G('x', () => work());", 1),
        ("import * as cc from '@cucumber/cucumber'; const { Given = fallback } = cc; Given('x', () => work());", 1),
        ("const { Given: G = fallback } = require('@cucumber/cucumber'); G('x', () => work());", 1),
        ("import * as cc from '@cucumber/cucumber'; const { World: W = fallback } = cc; W('x', () => work());", 0),
    ] {
        assert_eq!(extract_ts(body).len(), definitions, "{body}");
    }
}

/// Pins that `import X = Y.Z` binds `X` in the namespace holding it, so a call there is not the
/// outer import's registration and a top-level one is not the ambient global. A call outside the
/// namespace, a different bound name and an ambient namespace leave the registration intact, and
/// an alias of a registration exported by an imported namespace is that registration, in the
/// namespace that declares it and nowhere else.
#[test]
fn import_equals_aliases_bind_their_name_in_the_declaring_scope() {
    for (body, definitions, reported) in [
        ("import { Given } from '@cucumber/cucumber'; namespace N { import Given = Other.Given; Given('x', () => work()); }", 0, true),
        ("import { Given } from '@cucumber/cucumber'; namespace N { export import Given = Other.Given; Given('x', () => work()); }", 0, true),
        ("import Given = Other.Given; Given('x', () => work());", 0, true),
        ("import { Given } from '@cucumber/cucumber'; namespace N { import Given = Other.Given; } Given('x', () => work());", 1, false),
        ("import { Given } from '@cucumber/cucumber'; namespace N { import Other2 = A.B; Given('x', () => work()); }", 1, false),
        ("import { Given } from '@cucumber/cucumber'; declare namespace N { import Given = Other.Given; } Given('x', () => work());", 1, false),
        ("Given('x', () => work());", 1, false),
        ("import * as cc from '@cucumber/cucumber'; import Given = cc.Given; Given('x', () => work());", 1, false),
        ("import * as cc from '@cucumber/cucumber'; import G = cc.Given; G('x', () => work());", 1, false),
        ("import * as cc from '@cucumber/cucumber'; namespace N { import G = cc.Given; G('x', () => work()); }", 1, false),
        ("import * as cc from '@cucumber/cucumber'; namespace N { import G = cc.Given; } G('x', () => work());", 0, false),
        ("import * as cc from '@cucumber/cucumber'; import W = cc.World; W('x', () => work());", 0, false),
        ("import * as cc from '@cucumber/cucumber'; namespace N { import Given = cc.Given; } Given('x', () => work());", 1, false),
        ("import * as cc from '@cucumber/cucumber'; const G = other; declare namespace N { import G = cc.Given; } G('x', () => work());", 0, false),
        ("import * as pw from 'playwright-bdd'; import make = pw.createBdd; const { Given } = make(); Given('x', () => work());", 0, true),
        ("import * as pw from 'playwright-bdd'; import make = pw.createBdd; make('x', () => work());", 0, false),
    ] {
        let (found, completeness) = definitions_and_completeness(body);
        assert_eq!(found, definitions, "{body}");
        assert_eq!(!completeness.is_empty(), reported, "{body}: {completeness:?}");
    }
}

/// Verify ambient declarations are erased for every scoped pass, in each ambient form: none aborts
/// extraction, and each file keeps the definitions of the same file without the block.
#[test]
fn ambient_declarations_do_not_abort_or_change_extraction() {
    let handler = (
        "import { Given } from '@cucumber/cucumber';\n",
        "Given('one', function () { expect(1).toBe(1); });\n",
    );
    let callback = (
        "import { defineFeature, loadFeature } from 'jest-cucumber';\nconst feature = loadFeature('a.feature');\n",
        "defineFeature(feature, (test) => { test('s', ({ given }) => { given('one', () => work()); given('two', () => work()); }); });\n",
    );
    for (import, runtime, expected) in [(handler, 1), (callback, 2)]
        .map(|((import, runtime), expected)| (import, runtime, expected))
    {
        for ambient in [
            "",
            "declare namespace N { const a = b; }",
            "declare namespace N { const VERSION = 1; }",
            "declare namespace N { namespace M { const a = b; } }",
            "declare namespace N { const a = require('x'); const h = { given: 1 }; const z = h.given; }",
            "declare module 'x' { const a = b; }",
            "declare module M { const a = b; }",
            "declare global { const a = b; }",
            "export declare namespace N { const a = b; }",
            "export declare const a = b;",
            "declare class C { m(a = 1): void; }",
            "function outer() { declare namespace N { const a = b; } }",
            "const o = { f() { declare const a = b; } }; escape(o);",
            "export default () => { declare const a = b; };",
            "const o = { f() { declare namespace N { return x; } } };",
            "work(function* () { declare namespace N { yield x; } });",
            "work(() => { declare global { return x; } });",
        ] {
            let source = format!("{import}{ambient}\n{runtime}");
            let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
            assert_eq!(extracted.definitions.len(), expected, "{source}");
            let completeness = extracted
                .diagnostics
                .iter()
                .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic));
            assert_eq!(completeness.count(), 0, "{source}");
        }
    }
}

/// Verify an erased name never shadows or writes a jest-cucumber import, while the same shape at
/// runtime does. The runtime rows are the opposite answer that makes the ambient rows meaningful.
#[test]
fn ambient_declarations_do_not_shadow_callback_frameworks() {
    let import = "import { defineFeature, loadFeature } from 'jest-cucumber';\nconst feature = loadFeature('a.feature');\n";
    let scenario = "defineFeature(feature, (test) => { test('s', ({ given }) => { given('one', () => work()); given('two', () => work()); }); });\n";
    for (shape, expected) in [
        ("declare namespace N { function defineFeature() {} }", 2),
        ("function defineFeature() {}", 0),
        ("declare namespace N { const f = (defineFeature) => 1; }", 2),
        ("declare namespace N { defineFeature = 1; }", 2),
        ("defineFeature = 1;", 0),
        (
            "declare module 'x' { import { defineFeature } from 'jest-cucumber'; }",
            2,
        ),
    ] {
        let source = format!("{import}{shape}\n{scenario}");
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        assert_eq!(extracted.definitions.len(), expected, "{source}");
    }
    let erased = format!("{import}declare namespace N {{ {scenario} }}\n");
    let extracted = extract_detailed(&erased, &file(TYPESCRIPT)).unwrap();
    assert!(extracted.definitions.is_empty(), "{erased}");
}

/// Verify an erased write or import leaves the CommonJS loader available, while a runtime write
/// removes it.
#[test]
fn ambient_declarations_do_not_shadow_the_commonjs_loader() {
    for (shape, expected) in [
        ("", 1),
        ("declare namespace N { require = make(); }", 1),
        ("declare module 'x' { import require from 'y'; }", 1),
        ("require = make();", 0),
    ] {
        let source = format!(
            "{shape}\nconst {{ Given }} = require('@cucumber/cucumber');\nGiven('one', function () {{ expect(1).toBe(1); }});\n"
        );
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        assert_eq!(extracted.definitions.len(), expected, "{source}");
    }
}

/// Verify erased declarations leave assertion trust alone: each ambient row keeps the signature of
/// the file without it, and the runtime form of the same shape changes it.
#[test]
fn ambient_declarations_do_not_change_assertion_trust() {
    let signature = |declaration: &str| {
        let source = format!(
            "import {{ Given }} from '@cucumber/cucumber';\nimport {{ expect }} from 'vitest';\n{declaration}\na.objectContaining = make();\nGiven('one', function (state) {{ expect(state).toEqual(expect.objectContaining({{ a: 1 }})); }});\n"
        );
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        extracted.definitions[0].handler.behavior_signature.clone()
    };
    let trusted = signature("");
    for (declaration, keeps_trust) in [
        ("declare namespace N { const a = expect; }", true),
        ("const a = expect;", false),
        ("declare namespace N { expect = make(); }", true),
        ("expect = make();", false),
        (
            "declare module 'x' { import { expect } from 'unrelated'; }",
            true,
        ),
    ] {
        assert_eq!(
            signature(declaration) == trusted,
            keeps_trust,
            "{declaration}"
        );
    }
}

/// Verify parentheses and type syntax around a handler change nothing: each wrapped form has the
/// bare handler's behaviour, and a different handler in the same wrapper does not.
#[test]
fn wrapped_handlers_are_the_handler_they_wrap() {
    let signature = |arguments: &str| {
        let source = format!(
            "import {{ Given }} from '@cucumber/cucumber';\ndeclare const opts: Options;\nconst run = function () {{ expect(1).toBe(1); }};\nconst other = function () {{ expect(2).toBe(2); }};\nGiven('x', {arguments});\n"
        );
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        assert_eq!(extracted.definitions.len(), 1, "{source}");
        assert!(extracted.diagnostics.is_empty(), "{source}");
        extracted.definitions[0].handler.behavior_signature.clone()
    };
    let named = signature("run");
    for arguments in [
        "(run)",
        "((run))",
        "run as any",
        "run satisfies Fn",
        "run!",
        "<any>run",
        "((run as any)!)",
        "{ timeout: 1 }, run as any",
        "opts, run as any",
        "/* note */ run as any",
        "run /* note */",
        "run, { timeout: 1 }",
        "run, ({ timeout: 1 })",
        "run, { timeout: 1 } as const",
    ] {
        assert_eq!(signature(arguments), named, "{arguments}");
    }
    assert_ne!(signature("other as any"), named);
    let inline = signature("function () { expect(1).toBe(1); }");
    for arguments in [
        "(function () { expect(1).toBe(1); })",
        "(function () { expect(1).toBe(1); }) as Fn",
        "{ timeout: 1 }, (function () { expect(1).toBe(1); } as Fn)",
    ] {
        assert_eq!(signature(arguments), inline, "{arguments}");
    }
    assert_ne!(
        signature("(function () { expect(2).toBe(2); }) as Fn"),
        inline
    );
}

/// Verify wrappers stay transparent wherever a handler or matcher is followed: a wrapped initializer,
/// a wrapped `.bind` receiver, a wrapped forwarder and a wrapped matcher, each against its bare form.
#[test]
fn wrappers_are_transparent_through_bindings_forwarders_and_matchers() {
    let extract = |body: &str| {
        let source = format!(
            "import {{ Given }} from '@cucumber/cucumber';\ndeclare const fn0: Fn;\n{body}\n"
        );
        extract_detailed(&source, &file(TYPESCRIPT)).unwrap()
    };
    let handler = |body: &str| {
        let extracted = extract(body);
        assert_eq!(extracted.definitions.len(), 1, "{body}");
        assert!(extracted.diagnostics.is_empty(), "{body}");
        let definition = &extracted.definitions[0];
        assert!(definition.handler.comparable, "{body}");
        definition.handler.behavior_signature.clone()
    };
    let bare = handler("const run = function () { expect(1).toBe(1); };\nGiven('x', run);");
    for body in [
        "const run = (function () { expect(1).toBe(1); }) as Fn;\nGiven('x', run);",
        "const run = <Fn>function () { expect(1).toBe(1); };\nGiven('x', run);",
        "const run = function () { expect(1).toBe(1); };\nGiven('x', (run as any).bind(this));",
        "const run = function () { expect(1).toBe(1); };\nGiven('x', run!.bind(this));",
    ] {
        assert_eq!(handler(body), bare, "{body}");
    }
    assert_ne!(
        handler("const run = (function () { expect(2).toBe(2); }) as Fn;\nGiven('x', run);"),
        bare
    );
    let forwarder = |forwarded: &str| {
        extract(&format!(
            "function step(p: string, fn: any) {{ Given({forwarded}); }}\nstep('one', () => a());\nstep('two', () => b());"
        ))
    };
    for forwarded in [
        "p, fn",
        "p, fn as any",
        "p as string, fn!",
        "(p), (fn)",
        "p, /* note */ fn",
        "p, { timeout: 1 }, fn",
        "p, fn, { timeout: 1 }",
    ] {
        let extracted = forwarder(forwarded);
        assert_eq!(extracted.definitions.len(), 2, "{forwarded}");
        assert!(extracted.diagnostics.is_empty(), "{forwarded}");
    }
    // Frameworks disagree on which of two functions runs, so the wrapper proves nothing.
    for forwarded in [
        "p, fn, () => other()",
        "p as string, fn as Fn, () => other()",
    ] {
        let extracted = forwarder(forwarded);
        assert!(extracted.definitions.is_empty(), "{forwarded}");
        assert!(
            extracted
                .diagnostics
                .iter()
                .any(crate::source_adapter::is_completeness_diagnostic),
            "{forwarded}"
        );
    }
    for matcher in [
        "'one'",
        "'one' as string",
        "('one')",
        "<string>'one'",
        "/* note */ 'one'",
    ] {
        let extracted = extract(&format!("Given({matcher}, () => a());"));
        assert_eq!(extracted.definitions.len(), 1, "{matcher}");
        assert_eq!(extracted.definitions[0].matcher, "one", "{matcher}");
    }
}

/// Verify a subscripted handler stays a definition, as a member handler does, because the step
/// exists at runtime even though its body cannot be compared.
#[test]
fn subscript_handlers_are_definitions() {
    for handler in ["o.m", "o['m']", "o[name]", "o['m'] as Fn"] {
        let source =
            format!("import {{ Given }} from '@cucumber/cucumber';\nGiven('x', {handler});\n");
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        assert_eq!(extracted.definitions.len(), 1, "{source}");
        assert!(!extracted.definitions[0].handler.comparable, "{source}");
        assert!(extracted.diagnostics.is_empty(), "{source}");
    }
}

/// Verify a resolved registration that yields no definition marks the corpus incomplete at the
/// call. Each row is an unmodeled handler shape, so a new one fails closed rather than vanishing.
#[test]
fn registrations_without_a_static_handler_are_incomplete() {
    for arguments in [
        "'x'",
        "'x', ...rest",
        "'x', { timeout: 1 }, ...rest",
        "'x', flag ? run : other",
        "'x', run || other",
        "'x', (0, run)",
        "'x', await make()",
        "'x', null",
        "'x', undefined",
        "'x', 'text'",
        "'x', { handler: run }",
        "'x', run, ...rest",
        "'x', run, flag ? run : other",
        "'x', opts, ...rest",
        "'x' /* note */",
        "'x', run, other",
        "'x', run, other as any",
        "'x', (run), () => work()",
        "'x', function () {}, other",
        "'x', run.bind(this), other",
        "'x', [run]",
        "'x', class {}",
        "'x', `t`",
        "'x', new Handler()",
    ] {
        let source =
            format!("import {{ Given }} from '@cucumber/cucumber';\nconst run = function () {{}};\nconst other = function () {{}};\n  Given({arguments});\n");
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        assert!(extracted.definitions.is_empty(), "{source}");
        let completeness: Vec<_> = extracted
            .diagnostics
            .iter()
            .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
            .collect();
        assert_eq!(completeness.len(), 1, "{source}: {completeness:?}");
        assert!(
            completeness[0].message.contains("no static handler"),
            "{source}"
        );
        let location = &completeness[0].location;
        assert_eq!((location.line, location.column), (4, 3), "{source}");
    }
}

/// Verify only an unshadowed binding of an unresolved import names its module; a local binding of the
/// same name is unknown code, and each `true` row is the opposite-answer control for its import form.
#[test]
fn shadowed_unresolved_imports_do_not_name_the_module() {
    let named = "import { Given } from '@company/bdd';";
    let star = "import * as bdd from '@company/bdd';";
    let default = "import bdd from '@company/bdd';";
    let equals = "import bdd = require('@company/bdd');";
    let direct = "Given('missing', () => work());";
    let member = "bdd.Given('missing', () => work());";
    let subscript = "bdd['Given']('missing', () => work());";
    let nested = "function wrap() { CALL }";
    let parameter = "function wrap(PARAMETER) { CALL }";
    let block = "{ const PARAMETER = make(); CALL }";
    let catch = "try { work(); } catch (PARAMETER) { CALL }";
    for (import, scope, call, name, names_module) in [
        (named, nested, direct, "Given", true),
        (named, parameter, direct, "Given", false),
        (named, block, direct, "Given", false),
        (named, catch, direct, "Given", false),
        (star, nested, member, "bdd", true),
        (star, parameter, member, "bdd", false),
        (star, block, member, "bdd", false),
        (star, nested, subscript, "bdd", true),
        (star, parameter, subscript, "bdd", false),
        (default, nested, member, "bdd", true),
        (default, parameter, member, "bdd", false),
        (equals, nested, member, "bdd", true),
        (equals, parameter, member, "bdd", false),
    ] {
        let body = scope.replace("PARAMETER", name).replace("CALL", call);
        let source = format!("{import}\n{body}");
        let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();
        let completeness: Vec<_> = extracted
            .diagnostics
            .iter()
            .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
            .collect();
        assert_eq!(completeness.len(), 1, "{source}: {completeness:?}");
        assert_eq!(
            completeness[0]
                .message
                .contains("unresolved module `@company/bdd`"),
            names_module,
            "{source}: {}",
            completeness[0].message
        );
        let location = &completeness[0].location;
        assert_eq!(
            (location.line, location.column),
            (2, body.find(call).unwrap() + 1),
            "{source}"
        );
    }
}

/// Verify an unsupported matcher on a resolved registration reports matcher incompleteness rather than unresolved provenance.
#[test]
fn resolved_registration_with_an_unsupported_matcher_is_not_called_unresolved() {
    let extracted =
        extract_detailed("Given(dynamicMatcher, () => work());", &file(TYPESCRIPT)).unwrap();

    assert!(extracted.definitions.is_empty());
    assert!(extracted
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("step matcher")));
    assert!(extracted
        .diagnostics
        .iter()
        .any(crate::source_adapter::is_completeness_diagnostic));
    assert!(!extracted.diagnostics.iter().any(|d| d
        .message
        .starts_with(UNRESOLVED_REGISTRATION_DIAGNOSTIC_PREFIX)));
}

/// Verify unresolved calls retain completeness diagnostics beside successfully extracted definitions.
#[test]
fn unresolved_calls_remain_visible_when_the_same_file_yields_definitions() {
    let extracted = extract_detailed(
        r#"
import { Given } from '@cucumber/cucumber';
import { Then } from '@company/bdd';
Given('visible step', () => visible());
Then('invisible step', () => invisible());
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();

    assert_eq!(extracted.definitions.len(), 1);
    let completeness = extracted
        .diagnostics
        .iter()
        .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
        .collect::<Vec<_>>();
    assert_eq!(completeness.len(), 1);
    assert_eq!(completeness[0].location.line, 5);
    assert!(completeness[0].message.contains("1 call(s)"));
}

/// Verify transparent callee wrappers and decoded static subscripts extract registrations without completeness warnings.
#[test]
fn extracts_registrations_through_transparent_wrappers_and_static_subscripts() {
    let extracted = extract_detailed(
        r#"
import { Given } from '@cucumber/cucumber';
import * as bdd from '@cucumber/cucumber';
(Given)('parenthesized', () => first());
(Given as typeof Given)('asserted', () => second());
(Given satisfies typeof Given)('satisfied', () => third());
Given!('non-null', () => fourth());
(<typeof Given>Given)('type-asserted', () => fifth());
(Given<string>)('instantiated', () => sixth());
bdd['Then']('subscripted', () => seventh());
bdd['Th\u0065n']('escaped subscript', () => eighth());
(bdd as typeof bdd).When('wrapped namespace', () => ninth());
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();

    assert_eq!(extracted.definitions.len(), 9);
    assert_eq!(extracted.definitions[0].matcher, "parenthesized");
    assert_eq!(extracted.definitions[1].matcher, "asserted");
    assert_eq!(extracted.definitions[2].matcher, "satisfied");
    assert_eq!(extracted.definitions[3].matcher, "non-null");
    assert_eq!(extracted.definitions[4].matcher, "type-asserted");
    assert_eq!(extracted.definitions[5].matcher, "instantiated");
    assert_eq!(extracted.definitions[6].registration, "Then");
    assert_eq!(extracted.definitions[7].matcher, "escaped subscript");
    assert_eq!(extracted.definitions[8].matcher, "wrapped namespace");
    assert!(!extracted
        .diagnostics
        .iter()
        .any(crate::source_adapter::is_completeness_diagnostic));
}

/// Verify unresolved static-subscript registrations contribute completeness diagnostics beside valid definitions.
#[test]
fn static_subscript_registrations_are_included_in_completeness_diagnostics() {
    let extracted = extract_detailed(
        r#"
import { Given } from '@cucumber/cucumber';
import * as custom from '@company/bdd';
Given('visible step', () => visible());
custom['Then']('invisible step', () => invisible());
"#,
        &file(TYPESCRIPT),
    )
    .unwrap();

    assert_eq!(extracted.definitions.len(), 1);
    let completeness = extracted
        .diagnostics
        .iter()
        .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
        .collect::<Vec<_>>();
    assert_eq!(completeness.len(), 1);
    assert_eq!(completeness[0].location.line, 5);
}

/// Verify dynamic subscripts and lowercase promise-style calls do not establish registration evidence.
#[test]
fn computed_subscripts_and_lowercase_then_calls_are_not_registration_evidence() {
    let extracted = extract_detailed(
        "const property = 'Then'; custom[property]('dynamic', handler); promise['then'](handler);",
        &file(TYPESCRIPT),
    )
    .unwrap();

    assert!(extracted.definitions.is_empty());
    assert!(!extracted
        .diagnostics
        .iter()
        .any(crate::source_adapter::is_completeness_diagnostic));
}

/// Verify deeply parenthesized registration callees still extract the expected matcher.
#[test]
fn deeply_parenthesized_registration_callees_are_unwrapped_iteratively() {
    let depth = 1_000;
    let source = format!(
        "{}Given{}('deep', () => work());",
        "(".repeat(depth),
        ")".repeat(depth)
    );
    let extracted = extract_detailed(&source, &file(TYPESCRIPT)).unwrap();

    assert_eq!(extracted.definitions.len(), 1);
    assert_eq!(extracted.definitions[0].matcher, "deep");
}

/// Verify simple positional wrappers retain registrations while reordered, rewritten, deferred, conditional, and scoped forms are not inferred.
#[test]
fn positional_registration_wrappers_are_inferred_but_reordering_ones_are_not() {
    let inferred = extract_ts(
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { Given(text, handler); }
step("wrapped step", () => work());"#,
    );
    assert_eq!(inferred.len(), 1);
    assert_eq!(inferred[0].matcher, "wrapped step");
    // A wrapper resolves to the registration it forwards to, so the step is a Given.
    assert_eq!(inferred[0].registration, "Given");

    let returned = extract_ts(
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { return Given(text, handler); }
step("returned step", () => work());"#,
    );
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0].matcher, "returned step");

    // Every shape below breaks the positional correspondence the rule depends on, so extracting
    // argument 0 as the matcher would attribute the wrong text to the wrong handler.
    for source in [
        // Reordered forward.
        r#"import { Given } from "@cucumber/cucumber";
function step(handler, text) { Given(text, handler); }
step(() => work(), "wrapped step");"#,
        // Rewritten matcher.
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { Given("prefix " + text, handler); }
step("wrapped step", () => work());"#,
        // Destructured parameters carry no positional guarantee.
        r#"import { Given } from "@cucumber/cucumber";
function step({ text }, handler) { Given(text, handler); }
step({ text: "wrapped step" }, () => work());"#,
        // A local helper that never reaches a registration is not a wrapper.
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { return [text, handler]; }
step("wrapped step", () => work());"#,
        // A returned callback defers registration until that callback is invoked.
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { return () => Given(text, handler); }
step("wrapped step", () => work());"#,
        // A conditional call is not guaranteed to register when the wrapper is invoked.
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { if (enabled) Given(text, handler); }
step("wrapped step", () => work());"#,
        // Multiple statements require data-flow reasoning and use the explicit config escape hatch.
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { trace(text); Given(text, handler); }
step("wrapped step", () => work());"#,
        // Async bodies can suspend before reaching the registration call.
        r#"import { Given } from "@cucumber/cucumber";
async function step(text, handler) { Given(text, handler); }
step("wrapped step", () => work());"#,
        // Generator bodies do not run merely because the generator function is called.
        r#"import { Given } from "@cucumber/cucumber";
function* step(text, handler) { Given(text, handler); }
step("wrapped step", () => work());"#,
        // A nested declaration must not escape its lexical scope into a file-wide alias.
        r#"import { Given } from "@cucumber/cucumber";
function outer() { function step(text, handler) { Given(text, handler); } }
step("wrapped step", () => work());"#,
    ] {
        assert!(
            extract_ts(source).is_empty(),
            "must not infer a wrapper from: {source}"
        );
    }
}

/// Verify wrapper chains resolve to registrations while self-recursive lookalikes remain unresolved.
#[test]
fn wrapper_inference_follows_chains_without_looping_on_self_reference() {
    let chained = extract_ts(
        r#"import { Given } from "@cucumber/cucumber";
function inner(text, handler) { Given(text, handler); }
function outer(text, handler) { inner(text, handler); }
outer("chained step", () => work());"#,
    );
    assert_eq!(chained.len(), 1);
    assert_eq!(chained[0].matcher, "chained step");

    // A self-recursive helper never reaches a registration, so it must not resolve to itself.
    assert!(extract_ts(
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { step(text, handler); }
step("looping step", () => work());"#,
    )
    .is_empty());
}

/// Verify reverse-declared wrapper chains resolve at both small and large depths.
#[test]
fn wrapper_inference_resolves_long_chains_without_quadratic_work() {
    // Wrappers form a forward graph. Walking it from the known registrations visits each wrapper
    // once, so a chain declared in reverse order — the worst ordering for a naive fixpoint —
    // still resolves in linear time.
    let chain = |depth: usize| {
        let mut source = String::from("import { Given } from \"@cucumber/cucumber\";\n");
        for index in (1..depth).rev() {
            source.push_str(&format!(
                "function w{index}(text, handler) {{ w{}(text, handler); }}\n",
                index - 1
            ));
        }
        source.push_str("function w0(text, handler) { Given(text, handler); }\n");
        source.push_str(&format!("w{}(\"chained\", () => work());\n", depth - 1));
        source
    };

    assert_eq!(extract_ts(&chain(200)).len(), 1);
    assert_eq!(extract_ts(&chain(4000)).len(), 1);
}

/// Verify runtime aliases and positional wrappers retain registrations while erased bindings and untrusted factories do not.
#[test]
fn registration_discovery_covers_static_alias_and_shadowing_forms() {
    let source = r#"
import type { Given as TypeGiven } from '@cucumber/cucumber';
import /* comment before the modifier */ type { Given as CommentTypeGiven } from '@cucumber/cucumber';
import { type Then as SpecifierTypeThen } from '@cucumber/cucumber';
import { Given as ImportedGiven } from '@cucumber/cucumber';
export /* comment before the modifier */ type { When as ExportedTypeWhen } from '@cucumber/cucumber';
export { type Then as ExportedSpecifierTypeThen } from '@cucumber/cucumber';
const cucumber = require('@cucumber/cucumber');
const { When: RequiredWhen, Then } = require('@cucumber/cucumber');
const { Given: NamespaceGiven } = cucumber;
const AliasGiven = ImportedGiven;
let AssignedGiven;
AssignedGiven = AliasGiven;

export function wrapped(text: string, handler: () => void) {
  return (((ImportedGiven)))(text, handler);
}

ImportedGiven('imported', () => work());
cucumber.Then('namespace', () => work());
cucumber['When']('subscript', () => work());
RequiredWhen('required', () => work());
Then('destructured', () => work());
NamespaceGiven('namespace destructured', () => work());
AliasGiven('alias', () => work());
AssignedGiven('assigned', () => work());
wrapped('wrapped', () => work());
TypeGiven('type only', () => work());
CommentTypeGiven('commented type only', () => work());
SpecifierTypeThen('specifier type only', () => work());
ExportedTypeWhen('exported type only', () => work());
ExportedSpecifierTypeThen('exported specifier type only', () => work());
"#;
    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 9);
    assert!(definitions
        .iter()
        .all(|definition| definition.framework == CUCUMBER_JS));
    for matcher in [
        "type only",
        "commented type only",
        "specifier type only",
        "exported type only",
        "exported specifier type only",
    ] {
        assert!(!definitions
            .iter()
            .any(|definition| definition.matcher == matcher));
    }

    let untrusted_create_bdd = extract_ts(
        "const factory = createBdd(); const { Given } = factory; Given('not bdd', () => work());",
    );
    assert!(untrusted_create_bdd.is_empty());
}

/// Verify configured assertion modules grant trust to direct and namespace imports that remain untrusted by default.
#[test]
fn configured_assertion_modules_are_trusted_in_every_import_form() {
    let configured = vec!["./fixtures".to_owned()];
    let assertion = |header: &str, factory: &str, modules: &[String]| {
        let mut session =
            TypeScriptExtractionSession::for_root(std::path::Path::new("."), &[], modules);
        let source = format!(
            "{header}\nimport {{ Given }} from '@cucumber/cucumber';\n\
             Given('a declared factory', () => {factory}(gauge()).toBe(1));"
        );
        let extracted = extract_detailed_impl(&source, &file(TYPESCRIPT), &mut session).unwrap();
        assert_eq!(extracted.definitions.len(), 1, "{header}");
        extracted.definitions[0]
            .handler
            .behavior_signature
            .iter()
            .any(|event| event.starts_with("assert:"))
    };

    // A declared module carries the same provenance a recognized package does, so every import form
    // it supports is trusted. The namespace form was previously accepted only for a built-in
    // module, which made the setting silently depend on how the import was spelled.
    for (header, factory) in [
        ("import { expect } from './fixtures';", "expect"),
        ("import * as fixtures from './fixtures';", "fixtures.expect"),
    ] {
        assert!(
            assertion(header, factory, &configured),
            "declared module must be trusted: {header}"
        );
        assert!(
            !assertion(header, factory, &[]),
            "undeclared module must stay untrusted: {header}"
        );
    }
}

/// Verify configured registration names recognize otherwise uninferred wrapper calls once.
#[test]
fn configured_registration_names_override_inference_without_duplicating_known_aliases() {
    let configured = vec!["step".to_owned(), "Given".to_owned()];
    let mut session =
        TypeScriptExtractionSession::for_root(std::path::Path::new("."), &configured, &[]);
    let source = "function step(text, handler) { dynamic(text, handler); }\nstep('configured', () => work());";
    let extracted = extract_detailed_impl(source, &file(TYPESCRIPT), &mut session).unwrap();
    assert_eq!(extracted.definitions.len(), 1);
    assert_eq!(extracted.definitions[0].registration, "step");
}

/// Pins the wrapper forwards that may and may not be followed. Wrapping the forwarded call in
/// parentheses does not change what it calls, so the wrapper must still resolve; a namespaced
/// callee and a call that forwards fewer than two arguments both break the positional
/// correspondence the extractor depends on, so inferring a wrapper from them would pair a matcher
/// with a handler that never travelled together.
#[test]
fn wrapper_forwards_unwrap_parentheses_but_reject_namespaced_or_short_calls() {
    let parenthesized = extract_ts(
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { return (Given(text, handler)); }
step("parenthesized forward", () => work());"#,
    );
    assert_eq!(parenthesized.len(), 1);
    assert_eq!(parenthesized[0].matcher, "parenthesized forward");
    assert_eq!(parenthesized[0].registration, "Given");

    for source in [
        // A namespaced callee is not the positional identifier forward the rule accepts.
        r#"import * as bdd from "@cucumber/cucumber";
function step(text, handler) { bdd.Given(text, handler); }
step("namespaced forward", () => work());"#,
        // Fewer than two forwarded arguments cannot carry both the matcher and the handler.
        r#"import { Given } from "@cucumber/cucumber";
function step(text, handler) { Given(text); }
step("short forward", () => work());"#,
    ] {
        assert!(
            extract_ts(source).is_empty(),
            "must not infer a wrapper from: {source}"
        );
    }
}

/// Pins that a type-only specifier standing beside a runtime one never becomes a registration
/// binding, whether its module resolves or not. `import { type Given as Shape, Given as Setup }`
/// erases `Shape` at compile time, so treating it as an alias would invent a step definition for a
/// call that cannot exist — and, for an unresolved module, would overstate how many
/// registration-shaped calls the file actually lost.
#[test]
fn type_only_specifiers_never_alias_registrations_in_resolved_or_unresolved_imports() {
    let definitions = extract_ts(
        r#"import { type Given as Shape, Given as Setup } from '@cucumber/cucumber';
Setup('a step', () => work());
Shape('not a step', () => work());"#,
    );
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].matcher, "a step");
    assert_eq!(definitions[0].registration, "Given");

    let extracted = extract_detailed(
        r#"import { type Given as Shape, When as Setup } from '@company/bdd';
Setup('missing', () => work());
Shape('not a registration', () => work());"#,
        &file(TYPESCRIPT),
    )
    .unwrap();
    assert!(extracted.definitions.is_empty());
    let completeness = extracted
        .diagnostics
        .iter()
        .filter(|diagnostic| crate::source_adapter::is_completeness_diagnostic(diagnostic))
        .collect::<Vec<_>>();
    assert_eq!(completeness.len(), 1);
    assert!(
        completeness[0].message.contains("1 call(s)"),
        "{}",
        completeness[0].message
    );
}

/// Pins which names a re-export or a destructured `require` turns into registration aliases. Only
/// a name the framework actually exports counts: a re-exported `World`, a positional array
/// binding, and a rest element all name something the module never published as a registration, so
/// calling them must not be extracted as a step definition.
#[test]
fn re_exports_and_destructures_only_alias_names_the_framework_publishes() {
    let re_exported = extract_ts(
        r#"export { World, Given as Setup } from '@cucumber/cucumber';
Setup('a step', () => work());
World('not a step', () => work());"#,
    );
    assert_eq!(re_exported.len(), 1);
    assert_eq!(re_exported[0].matcher, "a step");
    assert_eq!(re_exported[0].registration, "Given");

    assert!(extract_ts(
        r#"const [Setup] = require('@cucumber/cucumber');
Setup('not a step', () => work());"#,
    )
    .is_empty());

    let with_rest = extract_ts(
        r#"const { Given: Setup, ...others } = require('@cucumber/cucumber');
Setup('a step', () => work());
others.Given('not a step', () => work());"#,
    );
    assert_eq!(with_rest.len(), 1);
    assert_eq!(with_rest[0].matcher, "a step");
    assert_eq!(with_rest[0].registration, "Given");
}

/// The language-specific adapters must refuse sources written in another language.
///
/// Each adapter owns one tree-sitter grammar. Parsing a `.js` file with the TypeScript grammar
/// silently changes how ambiguous syntax is read, so the mismatch has to surface as an error
/// naming the adapter and the file instead of producing definitions from the wrong grammar.
#[test]
fn language_adapters_reject_sources_from_another_language() {
    let error = TYPESCRIPT_ADAPTER
        .extract("Given('a step', () => work());", &file(JAVASCRIPT))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("typescript adapter cannot parse")
            && error.contains("`javascript`")
            && error.contains("features/steps/example.ts"),
        "{error}"
    );

    let error = JAVASCRIPT_ADAPTER
        .extract("Given('a step', () => work());", &file(TYPESCRIPT))
        .unwrap_err()
        .to_string();
    assert!(error.contains("javascript adapter cannot parse"), "{error}");
}

/// Default parameter initializers of a decorated method are part of that method's identity.
///
/// A default runs on every invocation, so two decorated steps that differ only in what their
/// defaults evaluate are not duplicates, while two that differ only in the local name bound to an
/// identical default are. An empty body with a default is also not a stub: the initializer still
/// executes, and calling it trivial would suppress real findings.
#[test]
fn decorated_method_parameter_defaults_are_part_of_handler_identity() {
    let definitions = extract_ts(
        r#"
import { Given } from 'playwright-bdd/decorators';
class Steps {
  @Given('the first page opens')
  first({ page: tab = makePage() }) { tab.goto('/'); }

  @Given('the second page opens')
  second({ page: view = makePage() }) { view.goto('/'); }

  @Given('the third page opens')
  third({ page: tab = makeOtherPage() }) { tab.goto('/'); }

  @Given('the fourth page is defaulted but empty')
  fourth({ page: tab = makePage() }) {}

  @Given('the fifth page is empty')
  fifth({ page: tab }) {}
}
"#,
    );

    assert_eq!(definitions.len(), 5);
    assert_eq!(
        definitions[0].handler.alpha_normalized,
        definitions[1].handler.alpha_normalized
    );
    assert_ne!(
        definitions[0].handler.alpha_normalized,
        definitions[2].handler.alpha_normalized
    );
    assert_eq!(
        definitions[0].handler.behavior_signature,
        ["method:instance sync", "call:makePage", "call:v0#goto"]
    );
    assert!(!definitions[3].handler.trivial);
    assert!(definitions[4].handler.trivial);
}

/// A bare default parameter of a decorated method is serialized with its initializer too.
///
/// The JavaScript grammar represents `value = 1` as a plain assignment pattern rather than the
/// TypeScript `required_parameter` shape, so the parameter serializer has to recognize both or
/// JavaScript decorated steps would compare as if they had no defaults at all.
#[test]
fn javascript_decorated_method_defaults_change_handler_identity() {
    let source = |initializer: &str| {
        format!(
            r#"
import {{ Given }} from 'playwright-bdd/decorators';
class Steps {{
  @Given('the page opens')
  open(page = {initializer}) {{ page.goto('/'); }}
}}
"#
        )
    };
    let first = extract(&source("makePage()"), &file(JAVASCRIPT)).unwrap();
    let renamed = extract(
        &source("makePage()").replace("page", "tab"),
        &file(JAVASCRIPT),
    )
    .unwrap();
    let other = extract(&source("makeOtherPage()"), &file(JAVASCRIPT)).unwrap();

    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0].handler.behavior_signature,
        ["method:instance sync", "call:makePage", "call:v0#goto"]
    );
    assert_eq!(
        first[0].handler.alpha_normalized,
        renamed[0].handler.alpha_normalized
    );
    assert_ne!(
        first[0].handler.alpha_normalized,
        other[0].handler.alpha_normalized
    );
}

/// A named handler resolves to the binding JavaScript scoping would actually run.
///
/// Two declarations can share a name: an inner function shadows an outer one, and a later
/// assignment in the same scope replaces an earlier one. Picking the wrong candidate would
/// fingerprint a body that never executes and report duplicates between unrelated steps.
#[test]
fn named_handlers_resolve_to_the_innermost_and_latest_binding() {
    let nested = extract(
        r#"
function run() { outerAction(); }
function register() {
  function run() { innerAction(); }
  Given('a nested registration', run);
}
"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].handler.behavior_signature, ["call:innerAction"]);

    let redeclared = extract(
        r#"
var run = () => firstAction();
var run = () => secondAction();
Given('a redeclared registration', run);
"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(redeclared.len(), 1);
    assert_eq!(
        redeclared[0].handler.behavior_signature,
        ["call:secondAction"]
    );
}

/// A handler named through a property read is not resolved to a body.
///
/// Nothing in one file proves what `steps.run` holds at registration time, so the definition has
/// to stay visible but uncomparable. Treating it as an empty body would also mark it a stub and
/// hide a real handler behind a pending-step finding.
#[test]
fn property_handler_expressions_stay_uncomparable() {
    for source in [
        "Given('a member handler', steps.run);",
        "Given('a bound member handler', steps.run.bind(steps));",
    ] {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert!(!definitions[0].handler.comparable, "{source}");
        assert!(!definitions[0].handler.trivial, "{source}");
    }
}

/// Handlers whose only effect is a nullish value or an explicit marker are stubs.
///
/// `() => null` and `() => undefined` execute nothing, and `throw pending` names the marker
/// directly rather than through a string. Failing to recognize these shapes would let unfinished
/// steps compare as real duplicate behavior.
#[test]
fn nullish_and_marker_handlers_are_recognized_as_stubs() {
    let definitions = extract(
        r#"
Given('null stub', () => null);
Given('undefined stub', () => undefined);
Given('thrown marker stub', () => { throw pending; });
Given('real handler', () => doWork());
"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 4);
    assert!(definitions[0].handler.trivial);
    assert!(definitions[1].handler.trivial);
    assert!(definitions[2].handler.trivial);
    assert!(!definitions[3].handler.trivial);
}

/// A call on a receiver with no static name keeps the structural spelling of that call.
///
/// `'text'.trim()` has no binding to normalize, so inventing a receiver name would make it
/// collide with every other `.trim()` call. The event must retain the serialized callee instead.
#[test]
fn calls_on_unnameable_receivers_keep_their_structural_callee() {
    let definitions = extract(
        r#"
Given('literal receiver', () => 'the value'.trim());
Given('other literal receiver', () => 'the value'.trimEnd());
"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 2);
    assert_eq!(definitions[0].handler.behavior_signature.len(), 1);
    assert!(
        definitions[0].handler.behavior_signature[0].starts_with("call:(member_expression"),
        "{:?}",
        definitions[0].handler.behavior_signature
    );
    assert_ne!(
        definitions[0].handler.behavior_signature,
        definitions[1].handler.behavior_signature
    );
}

/// Comments never contribute to a normalized handler fingerprint.
///
/// Tree-sitter keeps comments as named nodes, so a serializer that did not skip them would report
/// two identical handlers as different merely because one carries an explanatory note.
#[test]
fn comments_do_not_change_normalized_handler_fingerprints() {
    let definitions = extract(
        r#"
Given('with comment', () => { /* explain the wait */ work(); });
Given('without comment', () => { work(); });
"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 2);
    assert_eq!(
        definitions[0].handler.normalized,
        definitions[1].handler.normalized
    );
    assert_ne!(definitions[0].handler.exact, definitions[1].handler.exact);
}

/// A loop declaration named `expect` shadows the ambient assertion only where it is in scope.
///
/// `let` in a `for` head belongs to the loop, while `var` hoists to the enclosing function. Using
/// the wrong scope either keeps trusting a name the loop replaced or silently drops assertion
/// evidence from statements the loop never covered.
#[test]
fn loop_declarations_shadow_the_ambient_assertion_within_their_scope() {
    let lexical = extract_ts(
        r#"
Then('lexical loop declaration', ({ state }) => {
  for (let expect = 0; expect < 1; expect += 1) { expect(state).toBe('ready'); }
  expect(state).toBe('done');
});
"#,
    );
    assert_eq!(lexical.len(), 1);
    assert_eq!(
        lexical[0]
            .handler
            .behavior_signature
            .iter()
            .filter(|event| event.starts_with("assert:"))
            .count(),
        1,
        "{:?}",
        lexical[0].handler.behavior_signature
    );

    let hoisted = extract_ts(
        r#"
Then('hoisted loop declaration', ({ state }) => {
  for (var expect = 0; expect < 1; expect += 1) { record(expect); }
  expect(state).toBe('done');
});
"#,
    );
    assert_eq!(hoisted.len(), 1);
    assert!(
        hoisted[0]
            .handler
            .behavior_signature
            .iter()
            .all(|event| !event.starts_with("assert:")),
        "{:?}",
        hoisted[0].handler.behavior_signature
    );
}

/// A namespace declared inside a block shadows the ambient assertion only within that block.
///
/// A nested `namespace expect` is a runtime value, unlike a module-level one it is not file-wide.
/// Treating it as file-wide would erase assertion evidence from unrelated handlers; ignoring it
/// would attribute assertion semantics to a local object that is not the assertion factory.
#[test]
fn nested_namespace_declarations_shadow_assertions_only_inside_their_block() {
    let definitions = extract_ts(
        r#"
Then('assertion inside the namespace block', ({ state }) => {
  {
    namespace expect { export const custom = true; }
    expect(state).toBe('ready');
  }
});
Then('assertion beside the namespace block', ({ state }) => {
  { namespace expect { export const custom = true; } }
  expect(state).toBe('ready');
});
"#,
    );
    assert_eq!(definitions.len(), 2);
    assert!(
        definitions[0]
            .handler
            .behavior_signature
            .iter()
            .all(|event| !event.starts_with("assert:")),
        "{:?}",
        definitions[0].handler.behavior_signature
    );
    assert!(
        definitions[1]
            .handler
            .behavior_signature
            .iter()
            .any(|event| event.starts_with("assert:")),
        "{:?}",
        definitions[1].handler.behavior_signature
    );
}

/// `import ns = require('@playwright/test')` binds an assertion namespace, not the factory.
///
/// The TypeScript require form is the only import shape whose trust depends on the module: the
/// standalone `expect` package is itself callable, every other assertion package exposes `expect`
/// as a property. Conflating the two would either lose assertion evidence or invent it.
#[test]
fn import_require_clauses_bind_assertion_namespaces_by_module() {
    let namespaced = extract_ts(
        r#"
import testApi = require('@playwright/test');
Then('namespace property assertion', ({ state }) => testApi.expect(state).toBe('ready'));
"#,
    );
    assert_eq!(namespaced.len(), 1);
    assert!(
        namespaced[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
        "{:?}",
        namespaced[0].handler.behavior_signature
    );

    // The namespace itself is not callable, so calling it is ordinary behavior, not an assertion.
    let called = extract_ts(
        r#"
import testApi = require('@playwright/test');
Then('namespace called directly', ({ state }) => testApi(state).toBe('ready'));
"#,
    );
    assert_eq!(called.len(), 1);
    assert!(
        called[0]
            .handler
            .behavior_signature
            .iter()
            .all(|event| !event.starts_with("assert:")),
        "{:?}",
        called[0].handler.behavior_signature
    );
}

/// An asymmetric matcher is recognized through a namespaced factory exactly as through the global.
///
/// `testApi.expect.objectContaining(...)` and `expect.objectContaining(...)` describe the same
/// expected value, so they must record the same assertion event; otherwise the same assertion
/// written with a namespace import would never match its ambient spelling.
#[test]
fn asymmetric_matchers_are_recognized_through_namespaced_factories() {
    let namespaced = extract_ts(
        r#"
import * as testApi from '@playwright/test';
Then('namespaced matcher', ({ state }) =>
  testApi.expect(state).toEqual(testApi.expect.objectContaining({ ready: true })));
"#,
    );
    let ambient = extract_ts(
        r#"
Then('ambient matcher', ({ state }) =>
  expect(state).toEqual(expect.objectContaining({ ready: true })));
"#,
    );
    assert_eq!(namespaced.len(), 1);
    assert_eq!(ambient.len(), 1);
    assert!(
        namespaced[0].handler.behavior_signature[0].starts_with("assert:expect#toEqual:"),
        "{:?}",
        namespaced[0].handler.behavior_signature
    );
    assert_eq!(
        namespaced[0].handler.behavior_signature,
        ambient[0].handler.behavior_signature
    );

    // A plain call is not a matcher, so its value cannot be compared across files.
    let opaque = extract_ts(
        r#"
Then('opaque expected value', ({ state }) => expect(state).toEqual(buildExpected()));
"#,
    );
    assert_eq!(opaque.len(), 1);
    assert_ne!(
        opaque[0].handler.behavior_signature,
        ambient[0].handler.behavior_signature
    );
}

/// A require destructured into an array pattern never establishes assertion trust.
///
/// `const [expect] = require('expect')` reads index `0` of the module, not its `expect` export, so
/// the local name is an unrelated runtime binding that must shadow the ambient factory instead of
/// inheriting its provenance.
#[test]
fn array_destructured_requires_shadow_rather_than_trust_the_assertion_factory() {
    let definitions = extract_ts(
        r#"
const [expect] = require('expect');
Then('array destructured require', ({ state }) => expect(state).toBe('ready'));
"#,
    );
    assert_eq!(definitions.len(), 1);
    assert!(
        definitions[0]
            .handler
            .behavior_signature
            .iter()
            .all(|event| !event.starts_with("assert:")),
        "{:?}",
        definitions[0].handler.behavior_signature
    );
}

/// Type-only specifiers beside a runtime `expect` import neither shadow nor gain trust.
///
/// The erased names never exist at runtime, so folding them into the shadow set would revoke the
/// trust the runtime specifier in the same statement just established.
#[test]
fn type_only_specifiers_beside_a_runtime_expect_import_preserve_trust() {
    let definitions = extract_ts(
        r#"
import { expect, type Locator } from '@playwright/test';
Then('mixed specifier import', ({ state }) => expect(state).toBe('ready'));
"#,
    );
    assert_eq!(definitions.len(), 1);
    assert!(
        definitions[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
        "{:?}",
        definitions[0].handler.behavior_signature
    );
}

/// A registration decorator still finds its method across other decorators on the same member.
///
/// Tree-sitter lists decorators as siblings preceding the member, so the resolver has to skip
/// consecutive decorators. Stopping at the first sibling would drop every step whose method also
/// carries a logging or fixture decorator, in either order.
#[test]
fn decorator_registrations_skip_sibling_decorators_to_reach_their_method() {
    for source in [
        r#"
import { Given } from 'playwright-bdd/decorators';
class Steps {
  @Given('a decorated step')
  @log()
  run() { work(); }
}
"#,
        r#"
import { Given } from 'playwright-bdd/decorators';
class Steps {
  @log()
  @Given('a decorated step')
  run() { work(); }
}
"#,
    ] {
        let definitions = extract_ts(source);
        assert_eq!(definitions.len(), 1, "{source}");
        assert_eq!(definitions[0].matcher, "a decorated step", "{source}");
        assert_eq!(
            definitions[0].handler.behavior_signature,
            ["method:instance sync", "call:work"],
            "{source}"
        );
    }
}

/// An assertion chain remains recognizable through an angle-bracket type assertion.
///
/// `<any>expect(state)` is erased at runtime, so the assertion it wraps must record the same
/// behavior as the unwrapped spelling; otherwise a cast added for type reasons would silently
/// make two identical assertions incomparable.
#[test]
fn assertion_chains_unwrap_angle_bracket_type_assertions() {
    let asserted =
        extract_ts("Then('cast assertion', ({ state }) => (<any>expect(state)).toBe('ready'));");
    let plain = extract_ts("Then('plain assertion', ({ state }) => expect(state).toBe('ready'));");
    assert_eq!(asserted.len(), 1);
    assert_eq!(plain.len(), 1);
    assert!(
        asserted[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
        "{:?}",
        asserted[0].handler.behavior_signature
    );
    assert_eq!(
        asserted[0].handler.behavior_signature,
        plain[0].handler.behavior_signature
    );
}

/// An awaited angle-bracket cast still resolves to the assertion it wraps.
///
/// `await` is not erased the way a cast is, so the chain walker has to step through both. A cast
/// added purely for typing must not make an otherwise identical assertion incomparable.
#[test]
fn awaited_angle_bracket_casts_still_resolve_the_assertion_chain() {
    let cast = extract_ts(
        "Then('awaited cast assertion', async ({ state }) => (await <any>expect(state)).toBe('ready'));",
    );
    let plain = extract_ts(
        "Then('awaited assertion', async ({ state }) => (await expect(state)).toBe('ready'));",
    );
    assert_eq!(cast.len(), 1);
    assert_eq!(plain.len(), 1);
    assert!(
        cast[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
        "{:?}",
        cast[0].handler.behavior_signature
    );
    assert_eq!(
        cast[0].handler.behavior_signature,
        plain[0].handler.behavior_signature
    );
}

/// A `for` head that declares nothing leaves the surrounding bindings in place.
///
/// Only a declaration keyword introduces a loop binding. Treating the head of `for (;;)` as one
/// would invent a binding that shadows the ambient assertion factory and silently drop assertion
/// evidence from every statement in the loop body.
#[test]
fn loop_heads_without_a_declaration_introduce_no_binding() {
    let definitions = extract_ts(
        r#"
Then('loop without a declaration', ({ state }) => {
  for (;;) { expect(state).toBe('ready'); break; }
});
"#,
    );
    assert_eq!(definitions.len(), 1);
    assert_eq!(
        definitions[0].handler.behavior_signature[0],
        "for_statement"
    );
    assert!(
        definitions[0].handler.behavior_signature[1].starts_with("assert:expect#toBe:"),
        "{:?}",
        definitions[0].handler.behavior_signature
    );
}

/// A labelled module-level `var` is still a module binding and shadows the ambient factory.
///
/// A label wraps the declaration without introducing a scope, so the declaration belongs to the
/// module. Missing that would keep trusting an ambient `expect` the file has replaced.
#[test]
fn labelled_module_level_var_declarations_shadow_the_ambient_assertion() {
    let definitions = extract_ts(
        r#"
outer: var expect = makeLocalAssertion();
Then('labelled module var', ({ state }) => expect(state).toBe('ready'));
"#,
    );
    assert_eq!(definitions.len(), 1);
    assert!(
        definitions[0]
            .handler
            .behavior_signature
            .iter()
            .all(|event| !event.starts_with("assert:")),
        "{:?}",
        definitions[0].handler.behavior_signature
    );
}

/// Only a write that names a binding can revoke that binding's assertion trust.
///
/// `testApi.expect = custom` replaces the factory the namespace holds, while `makeApi().expect =
/// custom` writes to an object no binding in this file names. Treating the second as a write to
/// `testApi` would discard assertion evidence from every handler in the file.
#[test]
fn only_named_receivers_revoke_namespace_assertion_trust() {
    let assertion_events = |write: &str| {
        let definitions = extract_ts(&format!(
            r#"
import * as testApi from '@playwright/test';
{write}
Then('namespace assertion', ({{ state }}) => testApi.expect(state).toBe('ready'));
"#
        ));
        assert_eq!(definitions.len(), 1, "{write}");
        definitions[0]
            .handler
            .behavior_signature
            .iter()
            .filter(|event| event.starts_with("assert:"))
            .count()
    };

    assert_eq!(assertion_events("makeApi().expect = custom;"), 1);
    assert_eq!(assertion_events("testApi.expect = custom;"), 0);
}

/// A write resolves through the chain of enclosing scopes, not only the innermost and the module.
///
/// The receiver sits one block below the block that binds `testApi`, so resolving it correctly
/// requires walking the enclosing-scope chain past a scope that binds nothing. The discriminating
/// shape is that middle binding: with it, the write names a local and module trust survives;
/// without it, the same write reaches the module and revokes trust. A scope chain that jumped
/// straight to the module would answer the shadowed case wrongly.
#[test]
fn nested_block_writes_resolve_to_the_shadowing_binding_not_the_namespace() {
    let assertion_events = |binding: &str| {
        let definitions = extract_ts(&format!(
            r#"
import * as testApi from '@playwright/test';
function helper() {{
  {binding}
  {{
    testApi.expect = custom;
  }}
}}
Then('namespace assertion', ({{ state }}) => testApi.expect(state).toBe('ready'));
"#
        ));
        assert_eq!(definitions.len(), 1, "{binding}");
        definitions[0]
            .handler
            .behavior_signature
            .iter()
            .filter(|event| event.starts_with("assert:"))
            .count()
    };

    assert_eq!(assertion_events("let testApi = other;"), 1);
    assert_eq!(assertion_events("let unrelated = other;"), 0);
}

/// Assertion-alias discovery stays linear across deep scopes dense with assignment edges.
///
/// Every assignment resolves its receiver to an enclosing binding. Resolving that through the
/// parse tree's ancestors is quadratic in nesting depth, because tree-sitter restarts each parent
/// lookup from the root; deeply nested generated bundles reach that cost in practice. The
/// discriminating shape is the combination the naive walk is worst on: deep nesting, wide sibling
/// runs, and an assignment on every line. One statement per line keeps the mean line short, so the
/// content filter would analyze rather than skip a file of this shape. Pre-fix this effectively
/// hangs; the assertions only check that it terminates with the expected extraction.
#[test]
fn alias_provenance_resolves_deep_scopes_with_many_assignment_edges_without_quadratic_work() {
    let mut source = String::from("import { Given } from '@cucumber/cucumber';\n");
    for depth in 0..40 {
        source.push_str(&format!("function level{depth}() {{\n"));
        for index in 0..50 {
            source.push_str(&format!("var a{index} = b{index};\n"));
            source.push_str(&format!("a{index} = b{index};\n"));
        }
    }
    source.push_str("Given('deep', () => work());\n");
    source.push_str(&"}\n".repeat(40));

    let definitions = extract_ts(&source);
    assert_eq!(definitions.len(), 1);
}

/// Alias propagation terminates when the alias graph closes a positive-depth cycle.
///
/// An assignment through a dynamically-keyed subscript records a property-depth edge, and reused
/// names close those edges into a cycle whose depth rises on every lap. Because a write's effect on
/// trust is decided once its depth reaches the copy-cross ceiling, propagation saturates depth
/// there; without that, a graph that closes such a cycle raises the depth forever and never
/// finishes. The body below is reduced by delta-debugging from the `jquery-3.5.1.min.js` selector
/// engine — the smallest fragment of it that still hangs — because the trigger is a property of the
/// whole graph, not of any one statement: `while(a=a[l])` self-references `a` while the nested
/// cache assignments reach it through subscripts on the same name. Isolated pieces of it do not
/// reproduce, so the fragment is kept whole; the assertion only checks that extraction terminates
/// with the step still analyzed.
#[test]
fn alias_propagation_terminates_on_cyclic_subscript_reassignments() {
    let source = r#"
import { expect } from 'chai';
function child(a, c, e, f, h, k, l, m, o, p, r, s, u, x, y, S) {
  d = !1;
  if (c) {
    if (y) {
      while (l) {
        a = e;
        while (a = a[l]) if (x ? a.nodeName.toLowerCase() === f : 1 === a.nodeType) return !1;
        u = l = "only" === h && !u && "nextSibling";
      }
      return !0;
    }
    if (u = [m ? c.firstChild : c.lastChild], m && p) {
      d = (s = (r = (i = (o = (a = c)[S] || (a[S] = {}))[a.uniqueID] || (o[a.uniqueID] = {}))[h] || [])[0] === k && r[1]) && r[2];
    }
  }
}
Then('subscript cycle', ({ state }) => expect(state).toBe('ready'));
"#;

    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 1);
    assert_eq!(
        definitions[0]
            .handler
            .behavior_signature
            .iter()
            .filter(|event| event.starts_with("assert:"))
            .count(),
        1
    );
}

/// A matcher alias only carries writes back to its namespace when it really aliases a matcher.
///
/// `const { not = fallback } = testApi` binds the matcher container, so replacing a matcher
/// through it mutates what `testApi.expect` reaches. A defaulted binding for an unrelated property
/// reaches nothing the assertion factory uses, so writing through it must leave trust intact.
#[test]
fn defaulted_destructured_matcher_aliases_propagate_writes_but_unrelated_ones_do_not() {
    let matcher_event = |alias: &str| {
        let definitions = extract_ts(&format!(
            r#"
import * as testApi from '@playwright/test';
const {{ {alias} = fallback }} = testApi;
{alias}.objectContaining = custom;
Then('namespaced matcher', ({{ state }}) =>
  testApi.expect(state).toEqual(testApi.expect.objectContaining({{ ready: true }})));
"#
        ));
        assert_eq!(definitions.len(), 1, "{alias}");
        definitions[0].handler.behavior_signature[0].clone()
    };

    let unrelated = matcher_event("unrelated");
    let aliased = matcher_event("not");
    assert!(
        unrelated.starts_with("assert:expect#toEqual:"),
        "{unrelated}"
    );
    assert_ne!(unrelated, aliased);
}

/// A rest copy only aliases the namespace when the copy itself is a binding.
///
/// `({ ...copy } = testApi)` names a local that holds the same matcher objects, so a deep write
/// through it reaches `testApi`. `({ ...holder.copy } = testApi)` writes into a property instead,
/// which names no binding this file can reason about, so trust must survive.
#[test]
fn rest_copies_alias_the_namespace_only_through_a_bound_identifier() {
    let matcher_event = |target: &str| {
        let definitions = extract_ts(&format!(
            r#"
import * as testApi from '@playwright/test';
({{ ...{target} }} = testApi);
{target}.not.objectContaining = custom;
Then('namespaced matcher', ({{ state }}) =>
  testApi.expect(state).toEqual(testApi.expect.objectContaining({{ ready: true }})));
"#
        ));
        assert_eq!(definitions.len(), 1, "{target}");
        definitions[0].handler.behavior_signature[0].clone()
    };

    let property_target = matcher_event("holder.copy");
    let binding_target = matcher_event("copy");
    assert!(
        property_target.starts_with("assert:expect#toEqual:"),
        "{property_target}"
    );
    assert_ne!(property_target, binding_target);
}

/// A facade module grants assertion trust to its named `expect`, never to a namespace binding.
///
/// Only the exact assertion packages are known to expose `expect` as a property of their module
/// object. A project fixture that re-exports registrations may export anything under that name, so
/// `import facade = require('~/fixtures/test')` must not make `facade.expect(...)` an assertion,
/// even though `import { expect } from '~/fixtures/test'` is trusted.
#[test]
fn facade_require_imports_bind_namespaces_without_assertion_trust() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("fixtures")).unwrap();
    fs::create_dir_all(directory.path().join("steps")).unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::write(
        directory.path().join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"~/*":["./*"]}}}"#,
    )
    .unwrap();
    fs::write(
        directory.path().join("fixtures/test.ts"),
        r#"
import { createBdd } from 'playwright-bdd';
export const { Then } = createBdd({});
export const expect = createAssertionFactory();
"#,
    )
    .unwrap();
    let path = directory.path().join("steps/example.steps.ts");
    let source = r#"
import { Then } from '~/fixtures/test';
import { expect } from '~/fixtures/test';
import facade = require('~/fixtures/test');
Then('a named facade import is trusted', ({ state }) => expect(state).toBe('ready'));
Then('a facade require namespace is not', ({ state }) => facade.expect(state).toBe('ready'));
"#;
    fs::write(&path, source).unwrap();
    let file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);

    let extracted = extract_detailed_impl(source, &file, &mut session).unwrap();

    assert_eq!(extracted.definitions.len(), 2);
    assert!(
        extracted.definitions[0].handler.behavior_signature[0].starts_with("assert:expect#toBe:"),
        "{:?}",
        extracted.definitions[0].handler.behavior_signature
    );
    assert!(
        extracted.definitions[1]
            .handler
            .behavior_signature
            .iter()
            .all(|event| !event.starts_with("assert:")),
        "{:?}",
        extracted.definitions[1].handler.behavior_signature
    );
}

/// Aliasing a parameter is a rename, not a resolved constant.
///
/// A parameter's value is only known at call time, so an alias of one carries no fingerprint to
/// substitute. The alias still has to alpha-normalize like any other local, so two handlers that
/// alias the same parameter under different names stay equal while aliasing a different parameter
/// does not.
#[test]
fn constant_aliases_of_parameters_normalize_without_resolving_a_value() {
    let definitions = extract(
        r#"
Given('first', (page, other) => { const alias = page; alias.goto('/'); });
Given('second', (tab, extra) => { const copy = tab; copy.goto('/'); });
Given('third', (page, other) => { const alias = other; alias.goto('/'); });
"#,
        &file(JAVASCRIPT),
    )
    .unwrap();
    assert_eq!(definitions.len(), 3);
    assert_eq!(
        definitions[0].handler.alpha_normalized,
        definitions[1].handler.alpha_normalized
    );
    assert_ne!(
        definitions[0].handler.alpha_normalized,
        definitions[2].handler.alpha_normalized
    );
}

/// A string literal cannot forge sibling AST structure into an equal fingerprint.
///
/// `serialize_ast` frames nodes with `(`, `)`, spaces and `:` and embeds string content raw, so in
/// the abstract the flat serialization is ambiguous. It is safe in practice only because the quote
/// and backslash a forgery would need to reproduce a string wrapper are tokenized as
/// `escape_sequence` nodes rather than fragment text — so a string built to look like two arguments
/// stays distinct from two real arguments. This pins that separation; a tokenizer change that
/// stopped splitting on escapes would collapse the two and this test would fail.
#[test]
fn a_string_literal_does_not_forge_sibling_structure_into_an_equal_fingerprint() {
    let two_args = extract_ts(r#"Given('two args', () => { g("m", "n"); });"#);
    let forged_single = extract_ts(
        r#"Given('forged', () => { g("m \":\") ,:, (string \":\" string_fragment:n"); });"#,
    );
    assert_eq!(two_args.len(), 1);
    assert_eq!(forged_single.len(), 1);
    assert_ne!(
        two_args[0].handler.alpha_normalized,
        forged_single[0].handler.alpha_normalized,
    );
}

/// Assertion-event components escape their delimiters, so a computed key cannot forge a chain.
///
/// A behaviour event frames the assertion chain with `#` and `:`. `encode_event_component` escapes
/// those inside each name, so a computed member whose key *contains* a delimiter cannot be read as
/// the structure that delimiter denotes. `['not.toBe']` is one method named `not.toBe`, distinct
/// from `.not.toBe` (a `not` modifier on method `toBe`); a plain computed key equal to a dotted one
/// stays identical. The escaping path had no coverage before this test.
#[test]
fn assertion_event_components_escape_delimiters_so_computed_keys_do_not_forge_chains() {
    let dotted = extract_ts("Then('h', ({ state }) => expect(state).not.toBe('x'));");
    let computed_same = extract_ts("Then('h', ({ state }) => expect(state)['not'].toBe('x'));");
    let computed_delimited =
        extract_ts("Then('h', ({ state }) => expect(state)['not.toBe']('x'));");
    assert_eq!(
        dotted[0].handler.behavior_signature,
        computed_same[0].handler.behavior_signature,
    );
    assert_ne!(
        dotted[0].handler.behavior_signature,
        computed_delimited[0].handler.behavior_signature,
    );
    assert!(computed_delimited[0].handler.behavior_signature[0].contains("not\\.toBe"));
}

/// Extracts `source` as `steps.ts` in a project holding `files`.
fn extract_in_project(files: &[(&str, &str)], source: &str) -> Extraction {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    for (name, contents) in files {
        fs::write(directory.path().join(name), contents).unwrap();
    }
    let path = directory.path().join("steps.ts");
    fs::write(&path, source).unwrap();
    let source_file = SourceFile {
        path,
        language: TYPESCRIPT,
    };
    let mut session = TypeScriptExtractionSession::for_root(directory.path(), &[], &[]);
    extract_detailed_impl(source, &source_file, &mut session).unwrap()
}

/// A default import and TypeScript's `import x = require()` across module kinds. Import-equals binds
/// `module.exports`, so it registers for a package and a project module alike. A default import never
/// does: no supported package has a default export (each sets `__esModule`), and a project module's
/// `export default` is not modeled. A member call on it must warn rather than register or vanish.
/// Each registering row has a control with the same call and module that must not register.
#[test]
fn default_and_import_equals_bindings_register_only_where_they_bind_the_module() {
    let modules = [
        ("barrel.ts", "export { Given } from '@cucumber/cucumber';\n"),
        (
            "cjs.js",
            "const { Given } = require('@cucumber/cucumber');\nmodule.exports = { Given };\n",
        ),
    ];
    let call = "c.Given('a step', () => work());\n";
    // The expected warning: none, the generic unresolved-registration one, or one naming the module.
    let generic = "look like step registrations";
    for (import, registered, warning) in [
        ("import c from '@cucumber/cucumber';\n", 0, Some(generic)),
        ("import c = require('@cucumber/cucumber');\n", 1, None),
        ("import c = require('./cjs');\n", 1, None),
        ("import c from './barrel';\n", 0, Some(generic)),
        (
            "import c from './missing';\n",
            0,
            Some("module `./missing`"),
        ),
        (
            "import c = require('./missing');\n",
            0,
            Some("module `./missing`"),
        ),
    ] {
        let extracted = extract_in_project(&modules, &format!("{import}{call}"));
        assert_eq!(extracted.definitions.len(), registered, "{import}");
        let messages: Vec<_> = extracted
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        match warning {
            None => assert!(messages.is_empty(), "{import}: {messages:?}"),
            Some(expected) => assert!(
                messages.iter().any(|message| message.contains(expected)),
                "{import}: {messages:?}"
            ),
        }
    }
}

/// Every runtime import form binds its local name, so an imported `Given` is never the ambient
/// global. A type-only import is erased, so the ambient global still applies: that control proves
/// the call itself would register.
#[test]
fn every_runtime_import_form_shadows_the_ambient_registration_global() {
    let modules = [(
        "cjs.js",
        "module.exports = { Given: (text, fn) => text };\n",
    )];
    let call = "Given('a step', () => work());\n";
    for import in [
        "import Given from './cjs';\n",
        "import * as Given from './cjs';\n",
        "import Given = require('./cjs');\n",
        "import { Given } from './cjs';\n",
    ] {
        let extracted = extract_in_project(&modules, &format!("{import}{call}"));
        assert!(extracted.definitions.is_empty(), "{import}");
    }
    for control in ["", "import type Given from './cjs';\n"] {
        let extracted = extract_in_project(&modules, &format!("{control}{call}"));
        assert_eq!(extracted.definitions.len(), 1, "control: {control:?}");
    }
}

/// A registration handed to another function can be called there, in a body the analyzer does not
/// follow, so the call is reported and the corpus marked incomplete. The controls use the same
/// shape without a registration: no registration argument, a local value that merely shares the
/// name (a fixture parameter or block declaration), or the registration call itself.
#[test]
fn passing_a_registration_to_a_function_is_reported() {
    let modules = [(
        "helper.js",
        "module.exports = (register, text, fn) => register(text, fn);\n",
    )];
    let passed = "pass a step registration to a function";
    for (source, reported) in [
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(Given, 'a step', () => work());\n",
            true,
        ),
        (
            "import * as cucumber from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(cucumber.Given, 'a step', () => work());\n",
            true,
        ),
        (
            "import cucumber = require('@cucumber/cucumber');\nimport helper from './helper';\nhelper((cucumber.Given), 'a step', () => work());\n",
            true,
        ),
        // The ambient global counts when nothing binds the name locally.
        (
            "import helper from './helper';\nhelper(Given, 'a step', () => work());\n",
            true,
        ),
        (
            "import helper from './helper';\nhelper('a step', () => work());\n",
            false,
        ),
        // A registration nested in an argument value is passed as surely as a direct one.
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper({ register: Given }, 'a step', () => work());\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper({ Given }, 'a step', () => work());\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper([Given], 'a step', () => work());\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(() => Given, 'a step', () => work());\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(new Wrapper(Given));\n",
            true,
        ),
        // Value-preserving positions carry the registration itself.
        (
            "import { Given, When } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(flag ? Given : When);\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(Given || fallback);\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(function () { if (ready) { return Given; } });\n",
            true,
        ),
        // A return is found through any control flow, and a yield counts as a return.
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(() => { try { return Given; } finally { done(); } });\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(function () { switch (kind) { case 'given': return Given; default: return null; } });\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(() => { for (const item of items) { if (item) { return Given; } } });\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(function* () { yield Given; });\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper({ register() { return Given; } });\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper({ get register() { return Given; } });\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper((setup(), Given));\n",
            true,
        ),
        // Spreading a literal carries its elements; spreading a registration copies its properties.
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(...[Given]);\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper({ ...Given }, [...Given]);\n",
            false,
        ),
        // A compound assignment yields the combined value, not the registration.
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nlet value = '';\nhelper(value += Given);\n",
            false,
        ),
        // A comma expression is its last operand only.
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper((Given, 42));\n",
            false,
        ),
        // A nested function's return is its own, not the outer function's.
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(() => { function inner() { return Given; } return 1; });\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(register = Given);\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(Given.bind(null), 'a step', () => work());\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(Given.toString());\n",
            false,
        ),
        // Consuming positions yield a new value, not the registration.
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(Given.name, typeof Given, Given !== undefined);\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(new Given(), Given ? 1 : 2);\n",
            false,
        ),
        // Controls: a nested object without a registration, and a registration that is called
        // inside a callback (extracted as a definition, not passed).
        (
            "import helper from './helper';\nhelper({ register: other, list: [1] }, 'a step', () => work());\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nimport helper from './helper';\nhelper(() => Given('a step', () => work()));\n",
            false,
        ),
        // A fixture parameter or local declaration that shares the name is a local value. Each
        // imports the real registration too, so only the local binding keeps the call quiet.
        (
            "import { Given } from '@cucumber/cucumber';\nexport const fixtures = { When: [({ Given }, use) => use(Given)] };\n",
            false,
        ),
        (
            "import * as cucumber from '@cucumber/cucumber';\nexport const fixtures = { When: [(cucumber, use) => use(cucumber.Given)] };\n",
            false,
        ),
        (
            "import * as cucumber from '@cucumber/cucumber';\nexport const fixtures = { When: [(cucumber, use) => use((cucumber.Given))] };\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nexport function setup(use) {\n  const Given = make();\n  use(Given);\n}\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nexport function setup(use) {\n  function Given() {}\n  use(Given);\n}\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nexport function setup(use) {\n  class Given {}\n  use(Given);\n}\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\ntry { run(); } catch (Given) { use(Given); }\n",
            false,
        ),
        // A loop declaration binds for its body; a bare loop target assigns the outer name.
        (
            "import { Given } from '@cucumber/cucumber';\nfor (const Given of values) { use(Given); }\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nfor (let Given = first(); Given; Given = next()) { use(Given); }\n",
            false,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nfor (Given of values) { use(Given); }\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nfor (const item of values) { use({ Given }); }\n",
            true,
        ),
        (
            "import { Given } from '@cucumber/cucumber';\nGiven('a step', () => work());\n",
            false,
        ),
    ] {
        let extracted = extract_in_project(&modules, source);
        let messages: Vec<_> = extracted
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert_eq!(
            messages.iter().any(|message| message.contains(passed)),
            reported,
            "{source}: {messages:?}"
        );
    }
}

/// Fingerprints every callable in `source` with and without the module literal cache, asserting
/// equality, and returns how many callables it compared.
fn assert_literal_cache_matches_walk(source: &str, language: SourceLanguage, label: &str) -> usize {
    let mut parser = Parser::new();
    parser
        .set_language(&crate::typescript::grammar(language).unwrap())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let (root, bytes) = (tree.root_node(), source.as_bytes());
    let mut session = TypeScriptExtractionSession::default();
    let file_scopes = FileScopes::new(root, bytes);
    let registrations = detect_registrations(
        root,
        bytes,
        detect_framework(root, bytes, &file_scopes.loader),
        std::path::Path::new("steps.ts"),
        &mut session.resolver,
        &session.configured_registrations,
        &file_scopes,
    )
    .unwrap();
    let assertions =
        AssertionBindings::discover(root, bytes, &registrations, &BTreeSet::new(), &file_scopes);
    let (cached, walked) = (ModuleScope::new(root), ModuleScope::uncached(root));
    let mut compared = 0;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let pair = match node.kind() {
            "method_definition" => Some((
                fingerprint_method_handler(
                    node,
                    bytes,
                    &assertions,
                    &cached,
                    &mut WorkBudget::new(usize::MAX),
                ),
                fingerprint_method_handler(
                    node,
                    bytes,
                    &assertions,
                    &walked,
                    &mut WorkBudget::new(usize::MAX),
                ),
            )),
            "arrow_function"
            | "function_expression"
            | "generator_function"
            | "function_declaration"
            | "generator_function_declaration"
            | "call_expression" => Some((
                Some(fingerprint_handler(
                    node,
                    None,
                    bytes,
                    true,
                    &assertions,
                    &cached,
                    &mut WorkBudget::new(usize::MAX),
                )),
                Some(fingerprint_handler(
                    node,
                    None,
                    bytes,
                    true,
                    &assertions,
                    &walked,
                    &mut WorkBudget::new(usize::MAX),
                )),
            )),
            _ => None, // fail-closed: other kinds are not callables; the comparison floors fail an empty sweep
        };
        if let Some((left, right)) = pair {
            assert_eq!(left, right, "{label}: {}", node_text(node, bytes));
            compared += 1;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    compared
}

/// Cached module literals and aliases give every callable the fingerprint the per-handler walk
/// computes, for each constant shape and binding position below and for every JS/TS fixture.
#[test]
fn module_literal_cache_matches_the_per_handler_walk() {
    // Cached: plain, exported and multi-declarator literal `const`s, and `const` aliases that
    // resolve safely to them. Walked per handler: every other shape. `FORWARD` and `EARLY` name a
    // cached literal declared later, which the walk leaves unresolved; the remaining handlers
    // shadow, capture or alias the cached names. Each alias row states what it pins.
    let matrix = r#"
import { Given } from '@cucumber/cucumber';
import { expect } from '@playwright/test';
enum Color { Red }
const FORWARD = LATER;
const LIT_STRING = 'ready';
const LIT_NUMBER = 7, LIT_TRUE = true, LIT_NULL = null, LIT_UNDEFINED = undefined;
const LIT_FALSE = false;
export const EXPORTED = 'ready';
export const EXPORTED_A = 1, EXPORTED_B = 2;
const LATER = 'ready';
const TEMPLATE = `ready`, NEGATIVE = -1, AS_CONST = 'ready' as const, PARENTHESISED = ('ready');
const OBJECT = { a: LIT_NUMBER }, ARRAY = [LIT_STRING], CALL = make(LIT_STRING);
const ALIAS = LIT_STRING, CHAINED = ALIAS;
const MIXED = 1, MIXED_CALL = make();
const ANNOTATED: string = 'ready';
const /* note */ COMMENTED = 'ready';
let MUTABLE = 'ready';
var LEGACY = 'ready';
export let EXPORTED_MUTABLE = 'ready';
const DUPLICATE = 1;
const DUPLICATE = 2;
function SAME_NAME() {}
const SAME_NAME = 1;
const { DESTRUCTURED } = { DESTRUCTURED: LIT_NUMBER };
// Alias of an alias: cached through two hops with the literal's digest.
const ALIAS_CHAIN = CHAINED;
// Alias to a literal inside a mixed declaration: cached while `MIXED` itself stays walked.
const MIXED_ALIAS = MIXED;
// Alias to a safe literal the cache rejects for its annotation: cached from the walked target.
const ANNOTATED_ALIAS = ANNOTATED;
// Forward alias: the target is declared later, so the walk leaves it unresolved and uncached.
const FORWARD_ALIAS = DECLARED_AFTER;
// Aliases to `let` and `var`: mutable targets are unsafe and stay walked.
const LET_ALIAS = MUTABLE, VAR_ALIAS = LEGACY;
// Aliases to a function, a class, an enum and an import: no binding, unresolved, walked.
const FN_ALIAS = named, CLASS_ALIAS = Steps, ENUM_ALIAS = Color, IMPORT_ALIAS = expect;
// Alias after both duplicate `const`s: resolves to the later one.
const DUPLICATE_ALIAS = DUPLICATE;
// Alias between duplicate `const`s: the later declarator outranks the earlier, unresolved.
const BETWEEN = 1;
const BETWEEN_ALIAS = BETWEEN;
const BETWEEN = 2;
// A `var` redeclared after a handler's read: its root shadow outranks the earlier literal, and
// the alias to it, so neither resolves; the cache must insert the same root shadows.
const ORDERED = 1;
Given('ordered', () => expect(value).toBe(ORDERED));
var ORDERED = 2;
const ORDERED_BASE = 1;
const ORDERED_ALIAS = ORDERED_BASE;
Given('ordered alias', () => expect(value).toBe(ORDERED_ALIAS));
var ORDERED_BASE = 2;
// Alias with a type annotation and alias with a comment in its declaration: walked.
const TYPED_ALIAS: string = LIT_STRING;
const /* note */ COMMENTED_ALIAS = LIT_STRING;
// Exported alias: cached like an exported literal.
export const EXPORTED_ALIAS = LIT_STRING;
// Cached alias read inside an unsafe module value: the value resolves it per handler.
const OBJECT_OF_ALIAS = { a: ALIAS };
// Handler-local `const` and parameter shadowing a cached alias name.
Given('alias local shadow', () => { const ALIAS = 'other'; expect(value).toBe(ALIAS); });
Given('alias parameter shadow', (ALIAS) => expect(ALIAS).toBe(CHAINED));
// Two handlers reading one value through different alias names, as assertion expected values.
Given('same value through alias', () => expect(value).toBe(ALIAS));
Given('same value through chain', () => expect(value).toBe(ALIAS_CHAIN));
// A handler-local name equal to an unsafe alias's unresolved target: the walk serializes the
// target through this handler's alpha map, so that alias must not be cached. The alias is the
// assertion subject: an expected value that is not bound safe marks the assertion unresolved
// before its digest is read, so only the subject position observes it.
Given('unsafe alias target shadow', () => { const LATER = 'x'; expect(FORWARD).toBe('x'); });
// A `let` alias of an unresolved target, read as the subject by a handler shadowing the target:
// a mutable declaration is never cached even when its shape qualifies.
let LET_FORWARD = DECLARED_AFTER;
Given('let alias target shadow', () => { const DECLARED_AFTER = 'x'; expect(LET_FORWARD).toBe('x'); });
Given('alias uses', () => work(ALIAS_CHAIN, MIXED_ALIAS, ANNOTATED_ALIAS, FORWARD_ALIAS,
  LET_ALIAS, VAR_ALIAS, FN_ALIAS, CLASS_ALIAS, ENUM_ALIAS, IMPORT_ALIAS, DUPLICATE_ALIAS,
  BETWEEN_ALIAS, TYPED_ALIAS, COMMENTED_ALIAS, EXPORTED_ALIAS, OBJECT_OF_ALIAS));
// Alias inside a namespace: not module scope, only a shadow.
namespace Aliases { const SPACE_ALIAS = LIT_STRING; Given('space alias', () => expect(value).toBe(SPACE_ALIAS)); }
const helper = () => {
  const LIT_STRING = 'inner';
  const INNER_ALIAS = LIT_NUMBER;
  Given('nested', () => expect(INNER_ALIAS).toBe(LIT_STRING));
};
Given('literals', () => {
  expect(LIT_STRING).toBe(LIT_NUMBER);
  work(LIT_TRUE, LIT_NULL, LIT_UNDEFINED, LIT_FALSE, EXPORTED, EXPORTED_B, LATER);
});
Given('other shapes', () => work(TEMPLATE, NEGATIVE, AS_CONST, PARENTHESISED, OBJECT, ARRAY,
  CALL, ALIAS, CHAINED, FORWARD, MIXED, MIXED_CALL, ANNOTATED, COMMENTED, MUTABLE, LEGACY,
  EXPORTED_MUTABLE, DUPLICATE, SAME_NAME, DESTRUCTURED));
Given('local shadow', () => { const LIT_STRING = 'other'; expect(value).toBe(LIT_STRING); });
Given('parameter shadow', (LIT_NUMBER) => expect(LIT_NUMBER).toBe(LIT_STRING));
Given('shorthand', () => work({ LIT_STRING, EXPORTED }));
Given('later alias', () => { const EARLY = DECLARED_AFTER; expect(EARLY).toBe(DECLARED_AFTER); });
function named(value = LIT_STRING) { expect(value).toBe(LIT_NUMBER); }
Given('named', named);
Given('bound', named.bind(null, LIT_STRING));
for (const LIT_STRING of ['loop']) { Given('loop', () => expect(value).toBe(LIT_STRING)); }
try { run(); } catch (LIT_NUMBER) { Given('catch', () => expect(value).toBe(LIT_NUMBER)); }
namespace Space { export const LIT_STRING = 'space'; Given('space', () => expect(value).toBe(LIT_STRING)); }
class Steps {
  static VALUE = LIT_STRING;
  @Given('decorated') step(input = LIT_TRUE) { expect(input).toBe(ALIAS); }
}
const DECLARED_AFTER = 'late';
"#;
    let compared = assert_literal_cache_matches_walk(matrix, TYPESCRIPT, "matrix");
    assert!(compared >= 85, "matrix compared only {compared} callables");

    let (mut files, mut directories) = (Vec::new(), vec![PathBuf::from("fixtures")]);
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else if let Some(language) = crate::source_adapter::language_for_path(&path)
                .filter(|language| *language != crate::ruby::RUBY)
            {
                files.push((path, language));
            }
        }
    }
    let mut compared = 0;
    for (path, language) in &files {
        let source = String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned();
        let label = path.display().to_string();
        compared += assert_literal_cache_matches_walk(&source, *language, &label);
    }
    assert!(
        files.len() >= 100 && compared >= 1000,
        "{} fixture files, {compared} callables",
        files.len()
    );
}

/// Two handlers that read one literal through different cached alias names fingerprint equal,
/// while a handler reading another value stays distinct.
#[test]
fn cached_aliases_fingerprint_equal_across_names() {
    let source = r#"
import { Given } from '@cucumber/cucumber';
import { expect } from '@playwright/test';
const BASE = 'ready';
const ALIAS = BASE;
const CHAINED = ALIAS;
Given('through alias', () => expect(value).toBe(ALIAS));
Given('through chain', () => expect(value).toBe(CHAINED));
Given('other value', () => expect(value).toBe('other'));
"#;
    let definitions = extract_ts(source);
    assert_eq!(definitions.len(), 3);
    let (alias, chain, other) = (
        &definitions[0].handler,
        &definitions[1].handler,
        &definitions[2].handler,
    );
    assert_eq!(alias.alpha_normalized, chain.alpha_normalized);
    assert_eq!(alias.behavior_signature, chain.behavior_signature);
    assert_ne!(alias.alpha_normalized, other.alpha_normalized);
    assert_ne!(alias.behavior_signature, other.behavior_signature);
}

/// A file of `const BASE = n; const LIMIT = BASE;` pairs leaves nothing to walk per handler,
/// while the same pairs on `let` bases are all walked: the cache is what makes alias files linear.
#[test]
fn module_cache_holds_every_safe_alias_pair() {
    let generate = |keyword: &str| {
        let mut source = String::from("import { Given } from '@cucumber/cucumber';\n");
        for index in 0..300 {
            source.push_str(&format!(
                "{keyword} BASE_{index} = {index};\nconst LIMIT_{index} = BASE_{index};\n"
            ));
        }
        for index in 0..300 {
            source.push_str(&format!(
                "Given('alias step {index}', () => action_{index}(LIMIT_{index}));\n"
            ));
        }
        source
    };
    let counts = |source: &str| {
        let mut parser = Parser::new();
        parser
            .set_language(&crate::typescript::grammar(TYPESCRIPT).unwrap())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        ModuleScope::new(tree.root_node()).cache_counts(source.as_bytes())
    };
    assert_eq!(counts(&generate("const")), (600, 0, 0));
    assert_eq!(counts(&generate("let")), (0, 600, 600));
}

/// Every TypeScript handler representation is a 32-character digest across handler shapes; equal
/// spelling gives equal digests and different spelling does not.
#[test]
fn handler_representations_are_digests_for_every_handler_shape() {
    let definitions = extract_ts(concat!(
        "import { Given } from '@cucumber/cucumber';\n",
        "Given('a', () => {});\n",
        "Given('b', function () { work(); });\n",
        "Given('c', async () => { work(); });\n",
        "Given('d', function () { work(); });\n",
        "Given('e', () => 'caf\u{e9}');\n",
    ));
    assert_eq!(definitions.len(), 5);
    for definition in &definitions {
        let handler = &definition.handler;
        for digest in [
            &handler.exact,
            &handler.normalized,
            &handler.alpha_normalized,
            &handler.structural,
        ] {
            assert_eq!(digest.len(), 32);
            assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
    }
    assert_eq!(definitions[1].handler.exact, definitions[3].handler.exact);
    assert_ne!(definitions[1].handler.exact, definitions[0].handler.exact);
    assert_ne!(definitions[1].handler.exact, definitions[2].handler.exact);
}

/// Each JavaScript/TypeScript language selects a grammar that parses a representative source
/// without syntax errors; another adapter's language or an undeclared one selects none.
#[test]
fn ecmascript_languages_select_their_grammar() {
    for (language, source) in [
        (JAVASCRIPT, "const value = 1;"),
        (TYPESCRIPT, "const value: number = 1;"),
        (TSX, "const value = <div />;"),
    ] {
        let mut parser = Parser::new();
        parser.set_language(&grammar(language).unwrap()).unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(!tree.root_node().has_error(), "{language:?}");
    }
    for language in [crate::ruby::RUBY, SourceLanguage::new("python")] {
        assert!(grammar(language).is_none(), "{language:?}");
    }
}
