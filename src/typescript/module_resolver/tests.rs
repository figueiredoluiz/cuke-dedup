use super::*;

mod properties;
use crate::typescript::frameworks::{
    CUCUMBER_JS, CYPRESS_CUCUMBER, JEST_CUCUMBER, PLAYWRIGHT_BDD, VITEST_CUCUMBER,
};
use std::fs;

impl RegistrationResolver {
    /// Resolves an ESM request for the existing graph fixtures.
    fn registration_exports(
        &mut self,
        importer: &Path,
        specifier: &str,
    ) -> Result<RegistrationOutcome> {
        self.registration_exports_for(importer, specifier, ModuleMode::Import)
    }
}

/// Evaluates an ESM edge at the depth specified by the fixture.
fn resolve_exports(
    importer: &Path,
    specifier: &str,
    boundary: &Path,
    project: &mut ProjectResolution,
    state: &mut ResolutionState,
    depth: usize,
) -> Result<(
    Option<crate::source_adapter::SourceLanguage>,
    ResolvedExports,
)> {
    resolve_edge(
        importer,
        specifier,
        ModuleMode::Import,
        boundary,
        project,
        state,
        depth,
    )
}

/// Verify relative resolution infers extensions and indexes while rejecting paths outside the analysis boundary.
#[test]
fn project_resolution_supports_relative_modules_and_rejects_escapes() {
    let directory = tempfile::tempdir().unwrap();
    let boundary = directory.path().canonicalize().unwrap();
    let importer = directory.path().join("nested/steps.ts");
    fs::create_dir(directory.path().join("nested")).unwrap();
    fs::create_dir(directory.path().join("support")).unwrap();
    fs::write(&importer, "").unwrap();
    fs::write(directory.path().join("direct.ts"), "").unwrap();
    fs::write(directory.path().join("support/index.ts"), "").unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("escaped.ts"), "").unwrap();
    let mut project = ProjectResolution::for_root(directory.path());

    let cases = [
        ("extension inference", "../direct", Some("direct.ts")),
        ("explicit extension", "../direct.ts", Some("direct.ts")),
        ("directory index", "../support", Some("support/index.ts")),
        ("bare package", "@example/support", None),
        ("missing relative", "../missing", None),
    ];
    for (name, specifier, expected_suffix) in cases {
        let resolved = project.resolve(&importer, specifier, &boundary).unwrap();
        assert_eq!(
            resolved.as_ref().map(|path| {
                path.strip_prefix(&boundary)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            }),
            expected_suffix.map(str::to_owned),
            "{name}"
        );
    }

    let escape = format!(
        "../../{}/escaped",
        outside.path().file_name().unwrap().to_string_lossy()
    );
    let error = project.resolve(&importer, &escape, &boundary).unwrap_err();
    assert!(error
        .to_string()
        .contains("outside package or analysis root"));
}

/// Sets up the canonical project boundary and fresh state for an export graph fixture.
fn export_graph_session(root: &Path) -> (PathBuf, ProjectResolution, ResolutionState) {
    let boundary = root.canonicalize().unwrap();
    let project = ProjectResolution::for_root(root);
    (boundary, project, ResolutionState::default())
}

/// Verify diamond re-export graphs resolve registrations once per module at each visited depth.
#[test]
fn branching_diamond_reexports_are_memoized_by_path_and_remaining_depth() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.ts");
    fs::write(&importer, "").unwrap();
    fs::write(
        directory.path().join("root.ts"),
        "export * from './a0';\nexport * from './b0';\n",
    )
    .unwrap();

    let layers = 10;
    for layer in 0..layers {
        let contents = if layer + 1 == layers {
            "export * from '@cucumber/cucumber';\n".to_owned()
        } else {
            format!(
                "export * from './a{}';\nexport * from './b{}';\n",
                layer + 1,
                layer + 1
            )
        };
        fs::write(directory.path().join(format!("a{layer}.ts")), &contents).unwrap();
        fs::write(directory.path().join(format!("b{layer}.ts")), &contents).unwrap();
    }

    let (boundary, mut project, mut state) = export_graph_session(directory.path());
    let (language, resolved) =
        resolve_exports(&importer, "./root", &boundary, &mut project, &mut state, 0).unwrap();

    assert_eq!(language, Some(super::super::TYPESCRIPT));

    assert_eq!(
        resolved
            .exports
            .unwrap()
            .get("Given")
            .map(|export| export.canonical.as_str()),
        Some("Given")
    );
    assert_eq!(state.modules.len(), 1 + layers * 2);
    assert_eq!(state.resolutions_started.spent(), 1 + layers * 2);

    // A previous frontier visit to this root must not disable sharing across the diamond.
    let mut state = ResolutionState::default();
    resolve_exports(
        &importer,
        "./root",
        &boundary,
        &mut project,
        &mut state,
        MAX_REEXPORT_DEPTH,
    )
    .unwrap();
    let (_, partial) = resolve_exports(
        &importer,
        "./root",
        &boundary,
        &mut project,
        &mut state,
        MAX_REEXPORT_DEPTH - layers,
    )
    .unwrap();
    assert!(partial.depth_cutoff.is_some());
    assert_eq!(state.resolutions_started.spent(), 1 + (layers - 1) * 2);
}

/// Verify importing the same module from separate files reuses cached parsing and export resolution.
#[test]
fn resolver_reuses_cached_modules_across_importing_files() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    fs::create_dir(directory.path().join("first")).unwrap();
    fs::create_dir(directory.path().join("second")).unwrap();
    let first = directory.path().join("first/steps.ts");
    let second = directory.path().join("second/steps.ts");
    fs::write(&first, "").unwrap();
    fs::write(&second, "").unwrap();
    fs::write(
        directory.path().join("support.ts"),
        "export { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();

    let mut resolver = RegistrationResolver::for_root(directory.path());
    let _ = resolver.registration_exports(&first, "../support");
    let modules_after_first = resolver.state.modules.len();
    let resolutions_after_first = resolver.state.resolutions_started.spent();
    let _ = resolver.registration_exports(&second, "../support");

    assert_eq!(resolver.state.modules.len(), modules_after_first);
    assert_eq!(
        resolver.state.resolutions_started.spent(),
        resolutions_after_first
    );
}

/// Verify an explicit analysis root permits registration re-exports across nested package boundaries.
#[test]
fn configured_analysis_root_allows_cross_package_reexports() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("packages/app")).unwrap();
    fs::write(directory.path().join("packages/app/package.json"), "{}").unwrap();
    let importer = directory.path().join("packages/app/steps.ts");
    fs::write(&importer, "").unwrap();
    fs::write(
        directory.path().join("support.ts"),
        "export { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();

    let mut resolver = RegistrationResolver::for_root(directory.path());
    let exports = resolver
        .registration_exports(&importer, "../../support")
        .unwrap()
        .resolution
        .unwrap();

    assert_eq!(
        exports
            .exports
            .get("Given")
            .map(|export| export.canonical.as_str()),
        Some("Given")
    );
    assert_eq!(exports.framework, CUCUMBER_JS);
}

/// Verify shared modules retain distinct cached depth states within the resolution-state budget.
#[test]
fn depth_diverse_graphs_cache_each_module_depth_within_the_state_budget() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.ts");
    fs::write(&importer, "").unwrap();
    fs::write(
        directory.path().join("shared.ts"),
        "export { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("root.ts"),
        "export * from './shared';\nexport * from './chain0';\n",
    )
    .unwrap();
    let chain_depth = 8;
    for depth in 0..chain_depth {
        let next = if depth + 1 == chain_depth {
            String::new()
        } else {
            format!("export * from './chain{}';\n", depth + 1)
        };
        fs::write(
            directory.path().join(format!("chain{depth}.ts")),
            format!("export * from './shared';\n{next}"),
        )
        .unwrap();
    }

    let mut resolver = RegistrationResolver::for_root(directory.path());
    let exports = resolver
        .registration_exports(&importer, "./root")
        .unwrap()
        .resolution
        .unwrap();
    let shared = directory.path().join("shared.ts").canonicalize().unwrap();
    let shared_states = resolver
        .state
        .exports
        .keys()
        .filter(|(path, _)| path == &shared)
        .count();

    assert_eq!(
        exports
            .exports
            .get("Given")
            .map(|export| export.canonical.as_str()),
        Some("Given")
    );
    assert_eq!(exports.framework, CUCUMBER_JS);
    assert_eq!(shared_states, chain_depth + 1);
    assert!(resolver.state.resolutions_started.fits(1));
}

/// Both partial-export reasons and the known registration survive a repeated lookup at the cutoff.
#[test]
fn cached_partial_exports_preserve_depth_and_commonjs_reasons() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(root.join("barrel.ts"), "export { Given } from '@cucumber/cucumber'; export * from './next'; exports.extra = factory();").unwrap();
    fs::write(
        root.join("next.ts"),
        "export { When } from '@cucumber/cucumber';",
    )
    .unwrap();
    let mut project = ProjectResolution::for_root(root);
    let mut state = ResolutionState::default();
    for _ in 0..2 {
        let (_, resolved) = resolve_exports(
            &root.join("steps.ts"),
            "./barrel",
            root,
            &mut project,
            &mut state,
            MAX_REEXPORT_DEPTH - 1,
        )
        .unwrap();
        let reason = resolved.reason().unwrap();
        assert!(reason.contains("CommonJS"));
        assert!(reason.contains("re-export depth limit"));
        let exports = resolved.exports.unwrap();
        assert!(exports.contains_key("Given"));
        assert!(!exports.contains_key("When"));
        assert_eq!(state.resolutions_started.spent(), 1);
    }
}

/// A shared barrel's last edge is cyclic for one root and exceeds the depth limit for the other.
#[test]
fn shared_cutoff_diagnostics_follow_the_current_ancestry() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for entry in ["cycle", "chain"] {
        fs::write(root.join(format!("{entry}.ts")), "export * from './p1';").unwrap();
    }
    for index in 1..15 {
        fs::write(
            root.join(format!("p{index}.ts")),
            format!("export * from './p{}';", index + 1),
        )
        .unwrap();
    }
    fs::write(
        root.join("p15.ts"),
        "export { Given } from '@cucumber/cucumber'; export * from './cycle';",
    )
    .unwrap();
    for order in [["./chain", "./cycle"], ["./cycle", "./chain"]] {
        let mut resolver = RegistrationResolver::for_root(root);
        for entry in order {
            let outcome = resolver
                .registration_exports(&root.join("steps.ts"), entry)
                .unwrap();
            assert_eq!(
                outcome.reason.is_some(),
                entry == "./chain",
                "{order:?} {entry}"
            );
            assert!(outcome.resolution.unwrap().exports.contains_key("Given"));
        }
    }
}

/// An independently proven cutoff still cannot replay an alias through an active interior module.
#[test]
fn cached_cutoff_keeps_an_active_sibling_out_of_registration_aliases() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for prefix in ["direct", "cycle"] {
        for i in 0..14 {
            let next = if i == 13 {
                "barrel".to_owned()
            } else {
                format!("{prefix}{}", i + 1)
            };
            let mut source = format!("export * from './{next}';");
            if prefix == "cycle" && i == 0 {
                source.push_str("export { Given } from '@cucumber/cucumber';");
            }
            fs::write(root.join(format!("{prefix}{i}.ts")), source).unwrap();
        }
    }
    fs::write(
        root.join("barrel.ts"),
        "export * from './side'; export { Given as ViaCycle } from './cycle0';",
    )
    .unwrap();
    fs::write(root.join("side.ts"), "export * from './leaf';").unwrap();
    fs::write(
        root.join("leaf.ts"),
        "export { When } from '@cucumber/cucumber';",
    )
    .unwrap();
    let mut resolver = RegistrationResolver::for_root(root);
    for entry in ["./direct0", "./cycle0"] {
        let outcome = resolver
            .registration_exports(&root.join("steps.ts"), entry)
            .unwrap();
        assert!(outcome.reason.is_some());
        let exports = outcome.resolution.unwrap().exports;
        assert_eq!(exports.contains_key("ViaCycle"), entry == "./direct0");
        assert_eq!(exports.contains_key("Given"), entry == "./cycle0");
    }
}

/// Cyclic aliases respect explicit ESM bindings and the order of CommonJS copies.
#[test]
fn cyclic_aliases_preserve_explicit_export_precedence() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for (name, source) in [
        (
            "known.cjs",
            "exports.Alias = require('@cucumber/cucumber').Given;",
        ),
        (
            "first.cjs",
            "exports.Alias = require('./settled.cjs').Alias;",
        ),
        (
            "last.cjs",
            "exports.Alias = require('./pending.cjs').Alias;",
        ),
        (
            "settled.cjs",
            "Object.assign(module.exports, require('./first.cjs'), require('./known.cjs'));",
        ),
        (
            "pending.cjs",
            "Object.assign(module.exports, require('./known.cjs'), require('./last.cjs'));",
        ),
        ("helper.cjs", "function help() {} exports.Alias = help;"),
        ("back.cjs", "exports.Alias = require('./combined.cjs').Alias;"),
        ("combined.cjs", "exports.Seed = require('@cucumber/cucumber').Given; Object.assign(module.exports, require('./helper.cjs'), require('./back.cjs'));"),
        ("outer.ts", "export { Alias, Seed } from './combined.cjs';"),
        ("return.cjs", "exports.Alias = require('./restored.cjs').Alias;"),
        ("restored.cjs", "exports.Seed = require('@cucumber/cucumber').Given; Object.assign(module.exports, require('./return.cjs'), require('./helper.cjs'));"),
        ("helper-last.ts", "export { Alias, Seed } from './restored.cjs';"),
        ("package.json", "{}"),
        (
            "a.ts",
            "export { Given } from '@cucumber/cucumber'; export { Given as Alias } from './b';",
        ),
        ("b.ts", "export * from './a';"),
        (
            "fallback.ts",
            "export { When as Alias } from '@cucumber/cucumber';",
        ),
        (
            "stars.ts",
            "export * from './a'; export * from './fallback';",
        ),
        (
            "explicit.ts",
            "export * from './a'; export { Alias } from './fallback';",
        ),
        ("known.ts", "export { Given as Alias } from './a';"),
    ] {
        fs::write(root.join(name), source).unwrap();
    }
    let mut resolver = RegistrationResolver::for_root(root);
    for (entry, expected, partial) in [
        ("./settled.cjs", Some("Given"), false),
        ("./pending.cjs", None, true),
        ("./outer", None, true),
        ("./helper-last", None, false),
        ("./stars", None, true),
        ("./known", Some("Given"), false),
        ("./explicit", Some("When"), false),
        ("./a", None, true),
    ] {
        let outcome = resolver
            .registration_exports(&root.join("steps.ts"), entry)
            .unwrap();
        assert_eq!(outcome.reason.is_some(), partial, "{entry}");
        let exports = outcome.resolution.unwrap().exports;
        assert_eq!(
            exports
                .get("Alias")
                .map(|binding| binding.canonical.as_str()),
            expected,
            "{entry}"
        );
    }
}

/// Verify resolving one side of a cycle does not suppress exports when resolving the other side later.
#[test]
fn cycles_do_not_poison_context_dependent_export_results() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.ts");
    fs::write(&importer, "").unwrap();
    fs::write(
        directory.path().join("a.ts"),
        "export * from './b';\nexport { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();
    fs::write(directory.path().join("b.ts"), "export * from './a';\n").unwrap();

    let (boundary, mut project, mut state) = export_graph_session(directory.path());
    let (_, from_a) =
        resolve_exports(&importer, "./a", &boundary, &mut project, &mut state, 0).unwrap();
    let (_, from_b) =
        resolve_exports(&importer, "./b", &boundary, &mut project, &mut state, 0).unwrap();

    assert_eq!(
        from_a
            .exports
            .unwrap()
            .get("Given")
            .map(|export| export.canonical.as_str()),
        Some("Given")
    );
    assert_eq!(
        from_b
            .exports
            .unwrap()
            .get("Given")
            .map(|export| export.canonical.as_str()),
        Some("Given")
    );
}

/// Verify module-count, aggregate-byte, and resolution-state limits reject excess work at their exact boundaries without charging or latching a refusal.
#[test]
fn aggregate_module_graph_limits_fail_closed() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.ts");
    let module = directory.path().join("module.ts");
    let module_source = "export { Given } from '@cucumber/cucumber';\n";
    fs::write(&importer, "").unwrap();
    fs::write(&module, module_source).unwrap();

    let mut module_count_state = ResolutionState::default();
    for index in 0..MAX_REGISTRATION_MODULES {
        module_count_state
            .modules
            .insert(PathBuf::from(format!("cached-{index}")), None);
    }
    let error = load_module(&module, &mut module_count_state).unwrap_err();
    assert!(error.to_string().contains("module resolution limit"));

    // One byte short of room: the module is refused, charging neither bytes nor the final slot.
    let small = directory.path().join("small.ts");
    let small_source = "export {};\n";
    fs::write(&small, small_source).unwrap();
    let mut byte_state = ResolutionState::default();
    for index in 0..MAX_REGISTRATION_MODULES - 1 {
        byte_state
            .modules
            .insert(PathBuf::from(format!("retained-{index}")), None);
    }
    byte_state
        .module_bytes
        .charge(MAX_REGISTRATION_MODULE_BYTES - module_source.len() + 1);
    let error = load_module(&module, &mut byte_state).unwrap_err();
    assert!(error.to_string().contains(&format!(
        "{MAX_REGISTRATION_MODULE_BYTES}-byte aggregate resolution limit"
    )));
    assert_eq!(byte_state.modules.len(), MAX_REGISTRATION_MODULES - 1);
    assert!(byte_state.refused_module_bytes.contains(&module));
    assert_eq!(
        load_module(&module, &mut byte_state)
            .unwrap_err()
            .to_string(),
        error.to_string()
    );
    assert!(load_module(&small, &mut byte_state).unwrap().is_some());
    let error = load_module(&importer, &mut byte_state).unwrap_err();
    assert!(error.to_string().contains("module resolution limit"));

    let mut full_refusal_cache = ResolutionState {
        refused_module_bytes: (0..MAX_REGISTRATION_MODULES)
            .map(|index| PathBuf::from(format!("refused-{index}")))
            .collect(),
        module_bytes: WorkBudget::new(module_source.len() - 1),
        ..ResolutionState::default()
    };
    let error = load_module(&module, &mut full_refusal_cache).unwrap_err();
    assert!(error.is::<ModuleByteLimit>());
    assert_eq!(
        full_refusal_cache.refused_module_bytes.len(),
        MAX_REGISTRATION_MODULES
    );
    assert!(load_module(&small, &mut full_refusal_cache)
        .unwrap()
        .is_some());

    let invalid = directory.path().join("invalid.ts");
    fs::write(&invalid, [b'x', 0xff]).unwrap();
    let mut below_file = ResolutionState {
        module_bytes: WorkBudget::new(1),
        ..ResolutionState::default()
    };
    let error = load_module(&invalid, &mut below_file).unwrap_err();
    assert!(error.is::<ModuleByteLimit>());
    let mut fits_file = ResolutionState {
        module_bytes: WorkBudget::new(2),
        ..ResolutionState::default()
    };
    let error = load_module(&invalid, &mut fits_file).unwrap_err();
    assert!(error.to_string().contains("not valid UTF-8"));

    let oversized = directory.path().join("oversized.ts");
    fs::File::create(&oversized)
        .unwrap()
        .set_len(MAX_PROJECT_INPUT_BYTES + 1)
        .unwrap();
    let mut per_file_error = None;
    for remaining in [MAX_PROJECT_INPUT_BYTES as usize, small_source.len()] {
        let mut state = ResolutionState {
            module_bytes: WorkBudget::new(remaining),
            modules: (0..MAX_REGISTRATION_MODULES - 1)
                .map(|index| (PathBuf::from(format!("inspected-{index}")), None))
                .collect(),
            ..ResolutionState::default()
        };
        let error = load_module(&oversized, &mut state).unwrap_err();
        assert!(error.is::<InputLimitExceeded>());
        let message = error.to_string();
        assert_eq!(
            per_file_error.get_or_insert_with(|| message.clone()),
            &message
        );
        assert_eq!(state.module_bytes.spent(), 0);
        assert!(state.failed_modules.contains_key(&oversized));
        let error = load_module(&small, &mut state).unwrap_err();
        assert!(error.to_string().contains("module resolution limit"));
    }

    let mut exact_byte_state = ResolutionState::default();
    exact_byte_state
        .module_bytes
        .charge(MAX_REGISTRATION_MODULE_BYTES - module_source.len());
    assert!(load_module(&module, &mut exact_byte_state)
        .unwrap()
        .is_some());
    assert_eq!(
        exact_byte_state.module_bytes.spent(),
        MAX_REGISTRATION_MODULE_BYTES
    );

    // The last state below the limit is admitted; the state at the limit is refused.
    let (boundary, mut project, mut resolution_state) = export_graph_session(directory.path());
    resolution_state
        .resolutions_started
        .charge(MAX_REGISTRATION_RESOLUTION_STATES - 1);
    assert!(resolve_exports(
        &importer,
        "./module",
        &boundary,
        &mut project,
        &mut resolution_state,
        0,
    )
    .is_ok());
    assert_eq!(
        resolution_state.resolutions_started.spent(),
        MAX_REGISTRATION_RESOLUTION_STATES
    );
    resolution_state.exports.clear();
    let error = resolve_exports(
        &importer,
        "./module",
        &boundary,
        &mut project,
        &mut resolution_state,
        0,
    )
    .unwrap_err();
    assert!(error.to_string().contains(&format!(
        "{MAX_REGISTRATION_RESOLUTION_STATES}-state resolution limit"
    )));
}

/// Verify malformed barrels return an explanatory unresolved outcome instead of recovered registrations or a fatal error.
#[test]
fn malformed_reexport_modules_cannot_supply_recovered_registrations() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.ts");
    fs::write(&importer, "").unwrap();
    fs::write(
        directory.path().join("broken.ts"),
        "export { Given } from '@cucumber/cucumber';\nconst broken = ;\n",
    )
    .unwrap();

    let mut resolver = RegistrationResolver::for_root(directory.path());
    let outcome = resolver
        .registration_exports(&importer, "./broken")
        .expect("a malformed barrel is not an operational failure");

    // A malformed barrel yields no registrations and an explainable reason, never an error
    // that would abort analysis of the importing file.
    assert!(outcome.resolution.is_none());
    let reason = outcome.reason.expect("static resolution reason");
    assert!(reason.contains("syntax errors"), "{reason}");
    assert!(reason.contains("refusing recovered exports"), "{reason}");
}

/// Verify plain star exports retain registrations while namespace and type-only exports do not flatten them.
#[test]
fn namespace_star_exports_are_not_flattened_into_direct_registrations() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.ts");
    fs::write(&importer, "").unwrap();
    fs::write(
        directory.path().join("support.ts"),
        "export { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("plain.ts"),
        "export /* comment */ * from './support';\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("namespace.ts"),
        "export /* comment */ * as cucumber from './support';\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("types.ts"),
        "export { type Config } from 'playwright-bdd';\n",
    )
    .unwrap();

    let mut resolver = RegistrationResolver::for_root(directory.path());
    let plain = resolver
        .registration_exports(&importer, "./plain")
        .unwrap()
        .resolution
        .unwrap();
    assert_eq!(
        plain
            .exports
            .get("Given")
            .map(|export| export.canonical.as_str()),
        Some("Given")
    );

    let namespace = resolver
        .registration_exports(&importer, "./namespace")
        .unwrap()
        .resolution
        .unwrap();
    assert!(namespace.exports.is_empty());
    assert_eq!(namespace.framework, Framework::UNKNOWN);

    let types = resolver
        .registration_exports(&importer, "./types")
        .unwrap()
        .resolution
        .unwrap();
    assert!(types.exports.is_empty());
    assert_eq!(types.framework, Framework::UNKNOWN);
}

/// Pins that a module whose path carries no supported grammar — a `.d.ts` declaration file is the
/// realistic case — contributes no registration exports instead of being parsed with some default
/// grammar. Declaration files describe types only, so treating their `export` lines as runtime
/// re-exports would invent registrations the compiled program never has.
#[test]
fn modules_without_a_supported_grammar_contribute_no_exports() {
    let directory = tempfile::tempdir().unwrap();
    let declarations = directory.path().join("support.d.ts");
    fs::write(
        &declarations,
        "export { Given } from '@cucumber/cucumber';\n",
    )
    .unwrap();
    let (boundary, mut project, mut state) = export_graph_session(directory.path());

    let resolved =
        resolve_active_exports(&declarations, &boundary, &mut project, &mut state, 0).unwrap();

    assert!(resolved.exports.is_none());
    assert_eq!(resolved.framework, Framework::UNKNOWN);
    assert!(resolved.cacheable);
    // The refusal is remembered, so a second importer does not re-read the same file.
    assert_eq!(
        state.modules.get(&declarations).map(Option::is_none),
        Some(true)
    );
}

/// A non-ECMAScript import target is not parsed with another grammar: it resolves to nothing and
/// reports no reason, so completeness is unchanged. The `.ts` rows are the opposite-answer
/// controls: a valid module resolves, and a malformed one still reports its syntax errors. The ESM
/// body fails a Ruby parse (it used to surface as a "syntax errors" reason) and the Ruby body
/// parses cleanly (it used to resolve to an empty module with a path).
#[test]
fn non_ecmascript_import_targets_resolve_to_nothing_without_a_reason() {
    let esm = "export { Given } from '@cucumber/cucumber';\n";
    let ruby = "# steps\nGiven(/a/) { }\n";
    // (file, body, resolves to a module, reports a reason)
    for (name, body, resolves, reports) in [
        ("support.ts", esm, true, false),
        ("support.ts", "const broken = ;\n", false, true),
        ("support.rb", esm, false, false),
        ("support.rb", ruby, false, false),
        ("support.json", esm, false, false),
        ("support.css", esm, false, false),
        ("support.feature", esm, false, false),
        ("support.d.ts", esm, false, false),
    ] {
        let outcome = resolve_barrel(&[(name, body)], &format!("./{name}"));
        assert_eq!(outcome.resolution.is_some(), resolves, "{name}");
        assert_eq!(
            outcome.reason.is_some(),
            reports,
            "{name}: {:?}",
            outcome.reason
        );
    }
    // A barrel re-exporting a Ruby file keeps its other re-exports and stays complete.
    let outcome = resolve_barrel(
        &[
            (
                "barrel.ts",
                "export * from './support.rb';\nexport { When } from '@cucumber/cucumber';\n",
            ),
            ("support.rb", esm),
        ],
        "./barrel",
    );
    assert!(outcome.reason.is_none(), "{:?}", outcome.reason);
    assert_eq!(
        exported_names(&outcome),
        [("When".to_owned(), "When".to_owned())]
    );
}

/// Pins the boundary chosen for an importer that no package manifest encloses: its own directory.
/// The boundary is what every relative specifier is checked against, so falling back to something
/// wider would let a loose step file reach modules outside the tree it lives in.
#[test]
fn project_boundary_falls_back_to_the_importer_directory_without_a_manifest() {
    let directory = tempfile::tempdir().unwrap();
    let canonical = directory.path().canonicalize().unwrap();
    assert!(
        !canonical
            .ancestors()
            .any(|ancestor| ancestor.join("package.json").is_file()),
        "the temporary directory unexpectedly sits inside a package"
    );

    assert_eq!(
        ProjectResolution::default()
            .boundary_for(&canonical.join("steps.ts"))
            .unwrap(),
        Some(canonical)
    );
}

/// Pins which local bindings of a re-exporting barrel are recognized as registrations, across the
/// ESM, `import =`, CommonJS and `createBdd` binding forms it may mix. Only the four bindings that
/// provably name a framework registration may be re-exported as one: everything else here is a
/// destructure the analyzer cannot follow — a nested pattern, a rest element, a dynamic `require`
/// argument, a plain value, an unknown name, or a declaration with no initializer at all — and
/// attributing a registration to any of them would invent step definitions in every file that
/// imports this barrel.
#[test]
fn barrel_bindings_only_re_export_provable_registrations() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.ts");
    fs::write(&importer, "").unwrap();
    fs::write(
        directory.path().join("barrel.ts"),
        r#"import { createBdd } from 'playwright-bdd';
import check = require('expect');
import { Given as GivenEsm, World } from '@cucumber/cucumber';
const { Given: CjsGiven, World: CjsWorld, ...rest } = require('@cucumber/cucumber');
const { Then: { deepCjs } } = require('@cucumber/cucumber');
const { When: CjsWhen } = (require)('@cucumber/cucumber');
const { fromDynamic } = require(dynamicName);
const { fromPlainValue } = notACall;
let placeholder;
const { Given: BddGiven, Then: { deepBdd }, missing, ...others } = createBdd();
function nestedScope() {
  const { innerBinding } = someObject;
  return innerBinding;
}
export { GivenEsm, World, CjsGiven, CjsWorld, rest, deepCjs, CjsWhen, fromDynamic,
  fromPlainValue, placeholder, BddGiven, deepBdd, missing, others, nestedScope, check };
"#,
    )
    .unwrap();

    let mut resolver = RegistrationResolver::for_root(directory.path());
    let resolution = resolver
        .registration_exports(&importer, "./barrel")
        .unwrap()
        .resolution
        .unwrap();

    assert_eq!(
        resolution
            .exports
            .iter()
            .map(|(name, export)| (name.as_str(), export.canonical.as_str()))
            .collect::<Vec<_>>(),
        [
            ("BddGiven", "Given"),
            ("CjsGiven", "Given"),
            ("CjsWhen", "When"),
            ("GivenEsm", "Given"),
        ]
    );
    assert_eq!(resolution.framework, PLAYWRIGHT_BDD);
}

/// Resolve `specifier` from a temp root holding the given `(filename, contents)` files.
fn resolve_barrel(files: &[(&str, &str)], specifier: &str) -> RegistrationOutcome {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("package.json"), "{}").unwrap();
    let importer = directory.path().join("steps.js");
    fs::write(&importer, "").unwrap();
    for (name, contents) in files {
        fs::write(directory.path().join(name), contents).unwrap();
    }
    let mut resolver = RegistrationResolver::for_root(directory.path());
    resolver.registration_exports(&importer, specifier).unwrap()
}

/// Collect resolved export names and their canonical registrations for assertions.
fn exported_names(outcome: &RegistrationOutcome) -> Vec<(String, String)> {
    outcome
        .resolution
        .as_ref()
        .unwrap()
        .exports
        .iter()
        .map(|(name, export)| (name.clone(), export.canonical.clone()))
        .collect()
}

const NATIVE_DEFAULT_VALUES: &[(&str, bool)] = &[
    ("export default () => {};", true),
    ("export default function() {}", true),
    ("export default function named() {}", true),
    ("export default function* named() {}", true),
    ("export default class {}", true),
    ("export default class Named {}", true),
    ("export default abstract class Named {}", true),
    ("const value = 1; export default value;", true),
    ("export default interface Named {}", false),
    ("interface Named {} export default Named;", false),
    ("declare const value: unknown; export default value;", false),
    ("export const value = 1;", false),
    ("const value = 1; export = value;", false),
];

const DEFAULT_VALUE_WRAPPERS: &[&str] = &[
    "(value)",
    "((value))",
    "value as unknown",
    "value satisfies unknown",
    "value!",
    "<unknown>value",
    "value<unknown>",
    "((value as unknown)!)",
];

/// Default-value presence does not turn an inert value or an erased declaration into a registration.
#[test]
fn native_default_presence_requires_a_runtime_value() {
    let wrapped = DEFAULT_VALUE_WRAPPERS.iter().flat_map(|value| {
        [
            (format!("const value = 1; export default {value};"), true),
            (
                format!("interface value {{}} export default {value};"),
                false,
            ),
        ]
    });
    let plain = NATIVE_DEFAULT_VALUES
        .iter()
        .map(|&(body, present)| (body.to_owned(), present));
    for (body, present) in plain.chain(wrapped) {
        let source = format!("export {{ Given }} from '@cucumber/cucumber';\n{body}");
        let outcome = resolve_barrel(&[("barrel.ts", &source)], "./barrel");
        assert_eq!(
            outcome.runtime_names.contains("default"),
            present,
            "{body}: {outcome:?}"
        );
        assert_eq!(
            exported_names(&outcome),
            [("Given".to_owned(), "Given".to_owned())],
            "{body}"
        );
        assert_eq!(outcome.reason, None, "{body}");
    }
}

/// Named forwarding keeps only unresolved star causes and excludes star-only defaults.
#[test]
fn named_forwarding_tracks_multiple_missing_stars_until_runtime_is_proven() {
    let cases = [
        ("both missing", None, None, vec!["./a", "./z"], false, false),
        (
            "one missing",
            Some("export const unrelated = 1;"),
            None,
            vec!["./z"],
            false,
            false,
        ),
        (
            "registration available",
            Some("export const unrelated = 1;"),
            Some("export { Given as unresolved } from '@cucumber/cucumber';"),
            vec![],
            true,
            true,
        ),
        (
            "inert runtime available",
            Some("export const unrelated = 1;"),
            Some("export const unresolved = () => {};"),
            vec![],
            true,
            false,
        ),
    ];
    for (label, a, z, targets, has_runtime, has_registration) in cases {
        let mut files = vec![
            (
                "barrel.ts",
                "export { Given as known } from '@cucumber/cucumber';\nexport { unresolved as suite, default as defaultSuite } from './middle';",
            ),
            (
                "middle.ts",
                "export * from './z';\nexport * from './a';\nexport * from './a';",
            ),
        ];
        if let Some(source) = a {
            files.push(("a.ts", source));
        }
        if let Some(source) = z {
            files.push(("z.ts", source));
        }
        let outcome = resolve_barrel(&files, "./barrel.ts");
        let mut expected_exports = vec![("known".to_owned(), "Given".to_owned())];
        if has_registration {
            expected_exports.push(("suite".to_owned(), "Given".to_owned()));
        }
        assert_eq!(exported_names(&outcome), expected_exports, "{label}");
        assert!(outcome.runtime_names.contains("known"), "{label}");
        assert_eq!(
            outcome.runtime_names.contains("suite"),
            has_runtime,
            "{label}"
        );
        assert!(!outcome.runtime_names.contains("defaultSuite"), "{label}");
        let expected_targets = if targets.is_empty() {
            BTreeMap::new()
        } else {
            BTreeMap::from([(
                "suite".to_owned(),
                targets.into_iter().map(str::to_owned).collect(),
            )])
        };
        assert_eq!(outcome.missing_named_targets, expected_targets, "{label}");
        assert!(outcome.missing_star_targets.is_empty(), "{label}");
        assert_eq!(outcome.reason, None, "{label}");
    }
}

/// `module.exports = { X }`, `{ X: local }`, and `exports.X = local` each re-export a registration.
#[test]
fn commonjs_module_exports_barrels_resolve_every_modeled_form() {
    let cucumber = "const { Given } = require('@cucumber/cucumber');\n";
    let cases: &[(&str, &str)] = &[
        ("object", "module.exports = { Given };"),
        ("pair", "module.exports = { Given: Given };"),
        ("member", "exports.Given = Given;"),
    ];
    for (label, exports) in cases {
        let outcome = resolve_barrel(
            &[("barrel.js", &format!("{cucumber}{exports}"))],
            "./barrel",
        );
        assert_eq!(
            exported_names(&outcome),
            [("Given".to_owned(), "Given".to_owned())],
            "{label}"
        );
        assert_eq!(outcome.reason, None, "{label}");
    }
}

/// `module.exports = require('./inner')`, its spread, and `Object.assign` star re-export a local
/// CJS barrel, which also pins that CJS re-exports chain through the resolver's recursion.
#[test]
fn commonjs_star_re_export_forms_follow_a_local_barrel() {
    let inner = (
        "inner.js",
        "const { When } = require('@cucumber/cucumber');\nmodule.exports = { When };",
    );
    let cases: &[(&str, &str)] = &[
        ("require", "module.exports = require('./inner');"),
        ("spread", "module.exports = { ...require('./inner') };"),
        (
            "object-assign",
            "Object.assign(module.exports, require('./inner'));",
        ),
    ];
    for (label, barrel) in cases {
        let outcome = resolve_barrel(&[("barrel.js", barrel), inner], "./barrel");
        assert_eq!(
            exported_names(&outcome),
            [("When".to_owned(), "When".to_owned())],
            "{label}"
        );
        assert_eq!(outcome.reason, None, "{label}");
    }
}

/// Modeled CommonJS copies use source order when two suppliers export the same name.
#[test]
fn commonjs_copy_forms_keep_the_later_binding() {
    let first = (
        "first.js",
        "const { Given } = require('@cucumber/cucumber'); exports.step = Given;",
    );
    let second = (
        "second.js",
        "const { When } = require('@cucumber/cucumber'); exports.step = When;",
    );
    for (label, forward, reverse) in [
        (
            "require",
            "module.exports = require('./first'); module.exports = require('./second');",
            "module.exports = require('./second'); module.exports = require('./first');",
        ),
        (
            "spread",
            "module.exports = { ...require('./first'), ...require('./second') };",
            "module.exports = { ...require('./second'), ...require('./first') };",
        ),
        (
            "assign",
            "Object.assign(module.exports, require('./first'), require('./second'));",
            "Object.assign(module.exports, require('./second'), require('./first'));",
        ),
    ] {
        for (source, expected) in [(forward, "When"), (reverse, "Given")] {
            let outcome = resolve_barrel(&[("barrel.js", source), first, second], "./barrel");
            assert_eq!(
                exported_names(&outcome),
                [("step".to_owned(), expected.to_owned())],
                "{label}"
            );
            assert_eq!(outcome.reason, None, "{label}");
        }
    }
}

/// An ambiguous ESM star name is absent from the copied namespace in either source order.
#[test]
fn commonjs_copy_skips_ambiguous_esm_names() {
    let known = (
        "known.cjs",
        "const { When } = require('@cucumber/cucumber'); exports.suite = When;",
    );
    let inert = ("inert.mjs", "export const suite = () => {};");
    let registration = (
        "given.mjs",
        "export { Given as suite } from '@cucumber/cucumber';",
    );
    let copied = resolve_barrel(
        &[
            registration,
            (
                "barrel.cjs",
                "Object.assign(module.exports, require('./given.mjs'));",
            ),
        ],
        "./barrel.cjs",
    );
    assert_eq!(
        exported_names(&copied),
        [("suite".to_owned(), "Given".to_owned())]
    );
    assert_eq!(copied.reason, None);
    for (first, second) in [("inert", "given"), ("given", "inert")] {
        let ambiguous = (
            "ambiguous.mjs",
            format!("export * from './{first}.mjs';\nexport * from './{second}.mjs';"),
        );
        for (label, barrel) in [
            ("ambiguous first", "Object.assign(module.exports, require('./ambiguous.mjs'), require('./known.cjs'));"),
            ("ambiguous last", "Object.assign(module.exports, require('./known.cjs'), require('./ambiguous.mjs'));"),
        ] {
            let outcome = resolve_barrel(
                &[known, inert, registration, (ambiguous.0, &ambiguous.1), ("barrel.cjs", barrel)],
                "./barrel.cjs",
            );
            assert_eq!(
                exported_names(&outcome),
                [("suite".to_owned(), "When".to_owned())],
                "{label}, inner={first}: {outcome:?}"
            );
            assert_eq!(outcome.reason, None, "{label}, inner={first}");
        }
    }
}

/// A spread re-export merged with a named export keeps both.
#[test]
fn commonjs_spread_barrel_merges_a_re_export_with_a_named_export() {
    let inner = (
        "inner.js",
        "const { When } = require('@cucumber/cucumber');\nmodule.exports = { When };",
    );
    let barrel = (
        "barrel.js",
        "const { Given } = require('@cucumber/cucumber');\nmodule.exports = { ...require('./inner'), Given };",
    );
    let outcome = resolve_barrel(&[barrel, inner], "./barrel");
    assert_eq!(
        exported_names(&outcome),
        [
            ("Given".to_owned(), "Given".to_owned()),
            ("When".to_owned(), "When".to_owned())
        ],
    );
    assert_eq!(outcome.reason, None);
}

/// An unmodeled `module.exports` form fails closed with a reason; a genuinely empty module stays
/// quiet — the opposite-answer control proving the reason means "unmodeled", not "no exports".
#[test]
fn an_unmodeled_commonjs_export_form_marks_the_module_incomplete() {
    let unmodeled = resolve_barrel(
        &[("barrel.js", "module.exports = makeSteps();")],
        "./barrel",
    );
    assert!(exported_names(&unmodeled).is_empty());
    assert!(
        unmodeled.reason.is_some(),
        "unmodeled form must record a reason"
    );

    let empty = resolve_barrel(&[("barrel.js", "const unrelated = 1;")], "./barrel");
    assert!(exported_names(&empty).is_empty());
    assert_eq!(
        empty.reason, None,
        "a genuinely empty module must stay quiet"
    );
}

/// `exports.x = require('./inner').x` re-exports one member; `exports.x = require('./inner')`
/// assigns the whole module object to a name the analyzer cannot introspect, so it fails closed.
#[test]
fn commonjs_named_exports_resolve_member_re_exports_and_flag_whole_module_assignment() {
    let inner = (
        "inner.js",
        "const { Then } = require('@cucumber/cucumber');\nmodule.exports = { Then };",
    );
    let member = resolve_barrel(
        &[
            ("barrel.js", "exports.Then = require('./inner').Then;"),
            inner,
        ],
        "./barrel",
    );
    assert_eq!(
        exported_names(&member),
        [("Then".to_owned(), "Then".to_owned())]
    );
    assert_eq!(member.reason, None);

    let whole = resolve_barrel(
        &[("barrel.js", "exports.api = require('./inner');"), inner],
        "./barrel",
    );
    assert!(exported_names(&whole).is_empty());
    assert!(whole.reason.is_some());
}

/// Every `module.exports` shape the analyzer cannot introspect marks the module incomplete, while
/// an assignment that is not an export and an unrelated call export nothing and stay quiet.
#[test]
fn commonjs_unmodeled_export_shapes_flag_incomplete_and_non_exports_stay_quiet() {
    for barrel in [
        "module.exports = { Given: makeGiven() };",
        "module.exports = { [key]: Given };",
        "module.exports = { register(text, fn) { Given(text, fn); } };",
        "module.exports = { ...other };",
        "Object.assign(module.exports, other);",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert!(outcome.reason.is_some(), "{barrel}");
    }

    for barrel in [
        "other.field = Given;",
        "doSomething();",
        "Object.assign(target, source);",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert_eq!(outcome.reason, None, "{barrel}");
    }
}

/// A string-literal object key is a valid export name, resolved exactly as a bare identifier key.
#[test]
fn commonjs_object_export_resolves_a_string_literal_key() {
    let barrel = concat!(
        "const { Given } = require('@cucumber/cucumber');\n",
        "module.exports = { \"Given\": Given };"
    );
    let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
    assert_eq!(
        exported_names(&outcome),
        [("Given".to_owned(), "Given".to_owned())]
    );
    assert_eq!(outcome.reason, None);
}

/// Degenerate and malformed export shapes never panic: an empty `Object.assign`, a nested-member
/// assignment target, and syntactically broken export forms all export nothing.
#[test]
fn commonjs_degenerate_and_malformed_export_shapes_are_handled() {
    for barrel in [
        "Object.assign();",
        "a.b.c = Given;",
        "module.exports = ;",
        "module.exports = { Given: };",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
        let surfaced = outcome
            .resolution
            .as_ref()
            .is_some_and(|resolution| !resolution.exports.is_empty());
        assert!(!surfaced, "{barrel}");
    }
}

/// A star re-export of a module that does not resolve contributes nothing and does not panic.
#[test]
fn commonjs_star_re_export_of_a_missing_module_resolves_to_nothing() {
    let outcome = resolve_barrel(
        &[("barrel.js", "module.exports = require('./missing');")],
        "./barrel",
    );
    let surfaced = outcome
        .resolution
        .as_ref()
        .is_some_and(|resolution| !resolution.exports.is_empty());
    assert!(!surfaced);
}

/// `module.exports.Given = Given` names a single export off the module object and resolves.
#[test]
fn commonjs_nested_module_exports_member_resolves_a_named_export() {
    let barrel = concat!(
        "const { Given } = require('@cucumber/cucumber');\n",
        "module.exports.Given = Given;"
    );
    let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
    assert_eq!(
        exported_names(&outcome),
        [("Given".to_owned(), "Given".to_owned())]
    );
    assert_eq!(outcome.reason, None);
}

/// A named export whose value is a call or namespace member can hide a registration, so it fails
/// closed; an inert literal value exports nothing and stays quiet.
#[test]
fn commonjs_opaque_named_export_values_fail_closed_but_inert_values_stay_quiet() {
    for barrel in [
        "exports.Given = makeGiven();",
        "exports.Given = cucumber.Given;",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert!(outcome.reason.is_some(), "{barrel}");
    }

    let inert = resolve_barrel(&[("barrel.js", "exports.version = 5;")], "./barrel");
    assert!(exported_names(&inert).is_empty());
    assert_eq!(inert.reason, None);
}

/// A `module.exports` assignment or `Object.assign` nested in a function that may never run is not
/// a module export: only a statement of the program body is.
#[test]
fn commonjs_exports_inside_a_function_are_not_module_exports() {
    for barrel in [
        "const { Given } = require('@cucumber/cucumber');\nfunction setup() { module.exports = { Given }; }",
        "const { Given } = require('@cucumber/cucumber');\nfunction setup() { Object.assign(module.exports, { Given }); }",
        "const { Given } = require('@cucumber/cucumber');\nclass C { m() { module.exports = { Given }; } }",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert_eq!(outcome.reason, None, "{barrel}");
    }
}

/// A `module.exports`/`Object.assign` export under module-level control flow cannot be resolved,
/// but it touches the exports object, so it fails closed rather than passing as clean. A top-level
/// conditional that assigns something else, and an assignment inside a function, stay quiet.
#[test]
fn commonjs_conditional_module_level_exports_fail_closed() {
    let prelude = "const { Given } = require('@cucumber/cucumber');\n";
    for barrel in [
        "if (enabled) { module.exports = { Given }; }",
        "for (;;) { Object.assign(module.exports, { Given }); }",
        "try { module.exports = { Given }; } catch (e) {}",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", &format!("{prelude}{barrel}"))], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert!(outcome.reason.is_some(), "{barrel}");
    }

    for barrel in [
        "if (x) { other = 1; }",
        "function setup() { module.exports = { Given }; }",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", &format!("{prelude}{barrel}"))], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert_eq!(outcome.reason, None, "{barrel}");
    }
}

/// Function-value invocation affects completeness only when an export mutation may be conditional.
#[test]
fn conditional_function_value_calls_preserve_export_diagnostics() {
    for (call, incomplete) in [
        ("if (flag) mutate(exports);", true),
        ("if (flag) (function () { mutate(exports); })();", true),
        (
            "if (flag) (function () { mutate(exports); }).call(null);",
            true,
        ),
        (
            "if (flag) (function () { mutate(exports); }).apply(null, []);",
            true,
        ),
        ("(function () { mutate(exports); }).call(null);", false),
        ("(function () { mutate(exports); }).apply(null, []);", false),
        (
            "if (flag) (function () { mutate(exports); }).bind(null);",
            false,
        ),
        (
            "if (flag) (function () { mutate(other); }).call(null);",
            false,
        ),
        ("function later() { mutate(exports); }", false),
    ] {
        let source = format!("export {{ Given }} from '@cucumber/cucumber'; {call}");
        let outcome = resolve_barrel(&[("barrel.js", &source)], "./barrel");
        assert!(
            outcome
                .resolution
                .as_ref()
                .is_some_and(|resolved| resolved.exports.contains_key("Given")),
            "{call}"
        );
        assert_eq!(outcome.reason.is_some(), incomplete, "{call}");
    }
}

/// A bracket-notation export target on `exports`/`module.exports` — static or dynamic key — names
/// something the analyzer does not model, so it fails closed instead of being dropped silently.
#[test]
fn commonjs_bracket_notation_exports_fail_closed() {
    let prelude = "const { Given } = require('@cucumber/cucumber');\n";
    for barrel in [
        "exports['Given'] = Given;",
        "module.exports['Given'] = Given;",
        "exports[name] = Given;",
    ] {
        let outcome = resolve_barrel(&[("barrel.js", &format!("{prelude}{barrel}"))], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert!(outcome.reason.is_some(), "{barrel}");
    }
}

/// Which `module.exports`/`exports.x` values must fail closed. A value is quiet only when it provably
/// cannot carry a registration; each quiet row has an incomplete control that differs in the one
/// property that decides it. The observable is the incompleteness reason: `None` means the module
/// is treated as fully modeled, so a wrong "quiet" would hide a registration without a warning.
#[test]
fn commonjs_export_values_are_quiet_only_when_provably_inert() {
    let quiet = [
        // Value kind: a function, arrow, class, or literal that never names a registration.
        "module.exports = async function act(value) { return value; };",
        "module.exports = (a) => a + 1;",
        // A bracket key is evidence only when it can name a registration.
        "module.exports = (list, index) => list[index] + list['size'];",
        // Calling through a string key that is not a registration is not evidence either.
        "module.exports = (api, t) => api['run'](t);",
        // Calling a function received as a parameter stays inert here: tainting every callback
        // would flag ordinary helpers such as `items.map(fn)`. A registration passed in
        // (`helper(Given, …)`) is reported at the call site instead; see
        // `passing_a_registration_to_a_function_is_reported`.
        "module.exports = (register, t, f) => register(t, f);",
        "module.exports = class Page { open() { return 1; } };",
        "module.exports = 'text';",
        "module.exports = [{ matcher: 'a', code: 'b' }, 2];",
        "module.exports = { name: 'x', run() { return 1; }, nested: { list: [1] } };",
        // Builtin modules cannot register, so referring to one keeps a function inert.
        "const path = require('path');\nmodule.exports = function base(f) { return path.basename(f); };",
        "const fs = require('node:fs');\nmodule.exports = () => fs.existsSync('x');",
        // A comment inside an object literal is not a property.
        "module.exports = {\n  // helpers\n  run() { return 1; },\n};",
        // Identifier export: resolved through a single top-level declaration.
        "function helper() { return 1; }\nmodule.exports = helper;",
        // Calling or constructing a declared name cannot change it.
        "function helper() { return 1; }\nhelper();\nmodule.exports = helper;",
        "class Store { get() { return 1; } }\nnew Store();\nmodule.exports = Store;",
        "class Store { get() { return 1; } }\nmodule.exports = Store;",
        "const settings = { retries: 2 };\nmodule.exports = settings;",
        "const settings = ({ retries: 2 });\nmodule.exports = (settings);",
        // Reading a property into another name is a read, not a write into the object.
        "const settings = { retries: 2 };\nlet copy;\ncopy = settings.retries;\nmodule.exports = settings;",
        // A registration name the module declares itself is that local value, not the global.
        "const Given = {};\nGiven.gateway = function gateway() { return 1; };\nmodule.exports = Given;",
        // ...so a function that refers to it stays inert. Here the taint check alone decides.
        "const Given = { base: 1 };\nmodule.exports = function run() { return Given.base; };",
        // Named exports and `Object.assign` arguments follow the same rule.
        "exports.run = function run() { return 1; };",
        "exports.config = { retries: 2 };",
        "Object.assign(module.exports, { run() { return 1; } });",
    ];
    for barrel in quiet {
        let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
        assert!(exported_names(&outcome).is_empty(), "{barrel}");
        assert_eq!(outcome.reason, None, "must be quiet: {barrel}");
    }

    let incomplete = [
        // Taint through the body: a registration global, a registration member, a local
        // registration binding, a non-builtin or dynamic module, or a tainted top-level name.
        "module.exports = function steps() { Given('a', () => {}); };",
        "module.exports = (bdd) => bdd.Given('a', () => {});",
        "module.exports = (bdd) => bdd['Given']('a', () => {});",
        // A legacy octal escape (`\107` is `G`) is not decoded, so the key must still count.
        "module.exports = (bdd) => bdd['\\107iven']('a', () => {});",
        "module.exports = (bdd) => bdd[`Given`]('a', () => {});",
        // A member chosen at runtime and called may be a registration.
        "module.exports = (bdd, name, t, f) => bdd[name](t, f);",
        "module.exports = (bdd, name, t, f) => (bdd[name])(t, f);",
        "const { Given } = require('@cucumber/cucumber');\nmodule.exports = () => Given('a', () => {});",
        "const lib = require('./lib');\nmodule.exports = function run() { return lib.x; };",
        "module.exports = function load(name) { return require(name); };",
        "module.exports = () => import('./steps');",
        "const register = (text, fn) => Given(text, fn);\nmodule.exports = () => register('a', () => {});",
        "module.exports = class Steps { static Given = Given; };",
        // A renamed import binds only its alias, so the global `Given` stays a registration. A
        // builtin source is what makes this discriminating: a non-builtin import taints every name
        // it binds either way.
        "import { Given as G } from 'util';\nmodule.exports = () => Given('a', () => {});",
        "module.exports = { step: (text, fn) => Given(text, fn) };",
        // A later assignment carries taint as a declaration does, wherever it runs and whatever
        // it assigns to.
        "let register;\nregister = Given;\nmodule.exports = { step: (t, f) => register(t, f) };",
        "let register;\nfunction init() { register = Given; }\nmodule.exports = (t, f) => register(t, f);",
        "register = Given;\nmodule.exports = (t, f) => register(t, f);",
        "let register;\n({ Given: register } = require('@cucumber/cucumber'));\nmodule.exports = (t, f) => register(t, f);",
        "let register = noop;\nregister ||= Given;\nmodule.exports = (t, f) => register(t, f);",
        "const cache = {};\ncache.lib = require('./steps');\nmodule.exports = (t, f) => cache.lib.register(t, f);",
        // Unmodeled value kinds.
        "module.exports = new Logger();",
        "module.exports = makeSteps();",
        // A comment inside parentheses is not the value; the call is.
        "module.exports = (/* wrapped */ makeSteps());",
        // A default value is not a binding: `Given` stays the global, so the wrapper is tainted.
        "const { register = Given } = {};\nmodule.exports = (t, f) => Given(t, f);",
        "module.exports = flag ? a : b;",
        "module.exports = { nested: { Given } };",
        // Identifier export whose binding is not a single static value.
        "let settings = { retries: 2 };\nmodule.exports = settings;",
        "var settings = { retries: 2 };\nmodule.exports = settings;",
        "const settings = { a: 1 };\nconst settings = { b: 2 };\nmodule.exports = settings;",
        "const { settings } = require('./config');\nmodule.exports = settings;",
        "module.exports = undeclared;",
        "const settings = makeSettings();\nmodule.exports = settings;",
        "function helper() { return Given; }\nmodule.exports = helper;",
        // Mutation after declaration.
        "const api = {};\napi.Given = Given;\nmodule.exports = api;",
        "const api = {};\napi['Given'] = Given;\nmodule.exports = api;",
        // A write through a member chain changes the root: an importer can call `api.nested.step`.
        "const api = { nested: {} };\napi.nested.step = Given;\nmodule.exports = api;",
        // Passing a nested object to an unmodeled call lets that call attach a registration.
        "const api = { nested: {} };\nif (api.nested && typeof api === 'object') { log(api.nested); }\nmodule.exports = api;",
        // Parentheses around the member change nothing: these are still a write and a method call.
        "const api = {};\n(api.Given) = Given;\nmodule.exports = api;",
        "const api = {};\n(api.register)(Given);\nmodule.exports = api;",
        "const api = {};\nattach(api);\nmodule.exports = api;",
        "const api = {};\napi.register(Given);\nmodule.exports = api;",
        "function helper() {}\nhelper = other;\nmodule.exports = helper;",
        // Escape: once the value reaches another binding or a call, it can be written through
        // from there, however it got there.
        "const api = {};\nattach({ api });\nmodule.exports = api;",
        "const api = {};\nattach([api]);\nmodule.exports = api;",
        "const api = {};\nregistry.api = api;\nmodule.exports = api;",
        "const api = {};\nfunction expose() { return api; }\nmodule.exports = api;",
        "const settings = { retries: 2 };\nconst alias = settings;\nmodule.exports = alias;",
        // Named exports and `Object.assign` arguments that are not inert.
        "exports.api = { Given };",
        "exports.logger = new Logger();",
        "Object.assign(module.exports, { step: (t, f) => Given(t, f) });",
    ];
    for barrel in incomplete {
        let outcome = resolve_barrel(&[("barrel.js", barrel)], "./barrel");
        assert!(outcome.reason.is_some(), "must fail closed: {barrel}");
    }
}

/// An identifier export follows a `const` to its value: an object literal exports its registrations
/// and a `require` re-exports the module, exactly as the direct forms do.
#[test]
fn commonjs_identifier_exports_follow_a_const_to_its_value() {
    let registration = "const { Given } = require('@cucumber/cucumber');\n";
    let object = resolve_barrel(
        &[(
            "barrel.js",
            &format!("{registration}const api = {{ Given }};\nmodule.exports = api;"),
        )],
        "./barrel",
    );
    assert_eq!(
        exported_names(&object),
        [("Given".to_owned(), "Given".to_owned())]
    );
    assert_eq!(object.reason, None);

    let module = resolve_barrel(
        &[
            (
                "barrel.js",
                "const inner = require('./inner');\nmodule.exports = inner;",
            ),
            (
                "inner.js",
                &format!("{registration}module.exports = {{ Given }};"),
            ),
        ],
        "./barrel",
    );
    assert_eq!(
        exported_names(&module),
        [("Given".to_owned(), "Given".to_owned())]
    );
    assert_eq!(module.reason, None);

    // A comment inside an exporting object is not a property. The object is not inert (it exports
    // a registration), so this reaches the property loop rather than being classified whole.
    let commented = resolve_barrel(
        &[(
            "barrel.js",
            &format!("{registration}module.exports = {{\n  // steps\n  Given,\n}};"),
        )],
        "./barrel",
    );
    assert_eq!(
        exported_names(&commented),
        [("Given".to_owned(), "Given".to_owned())]
    );
    assert_eq!(commented.reason, None);
}

/// Merging two pieces of framework evidence keeps the one earlier in the fixed precedence
/// Playwright-BDD, Cypress Cucumber, Cucumber.js, Jest-Cucumber, vitest-cucumber-plugin, in either
/// argument order; unknown and another adapter's framework never win and merge to unknown alone.
#[test]
fn framework_evidence_merges_by_contract_precedence() {
    let precedence = [
        PLAYWRIGHT_BDD,
        CYPRESS_CUCUMBER,
        CUCUMBER_JS,
        JEST_CUCUMBER,
        VITEST_CUCUMBER,
    ];
    let foreign = crate::ruby::CUCUMBER_RUBY;
    let inputs = precedence
        .iter()
        .copied()
        .chain([Framework::UNKNOWN, foreign]);
    for current in inputs.clone() {
        for evidence in inputs.clone() {
            let expected = precedence
                .iter()
                .copied()
                .find(|framework| *framework == current || *framework == evidence)
                .unwrap_or(Framework::UNKNOWN);
            assert_eq!(
                merge_framework(current, evidence),
                expected,
                "{current:?} + {evidence:?}"
            );
        }
    }
}

/// Counts each cached result against the module limit and replays its original outcome.
#[test]
fn cached_module_outcomes_share_the_count_limit() {
    let directory = tempfile::tempdir().unwrap();
    let valid = directory.path().join("valid.ts");
    let broken = directory.path().join("broken.ts");
    let other = directory.path().join("other.ts");
    fs::write(&valid, "export { Given } from '@cucumber/cucumber';").unwrap();
    fs::write(&broken, "export { Given from '@cucumber/cucumber';").unwrap();
    fs::write(&other, "export { When } from '@cucumber/cucumber';").unwrap();

    let mut state = ResolutionState::default();
    for index in 0..MAX_REGISTRATION_MODULES - 2 {
        state
            .modules
            .insert(PathBuf::from(format!("cached-{index}")), None);
    }
    let first = load_module(&valid, &mut state).unwrap().unwrap();
    let first_failure = format!("{:#}", load_module(&broken, &mut state).unwrap_err());
    assert!(first_failure.contains("syntax errors"), "{first_failure}");
    let inspected_bytes = state.module_bytes.spent();

    let refusal = load_module(&other, &mut state).unwrap_err();
    assert!(
        format!("{refusal:#}").contains("module resolution limit"),
        "{refusal:#}"
    );
    assert_eq!(load_module(&valid, &mut state).unwrap().unwrap().0, first.0);
    assert_eq!(
        format!("{:#}", load_module(&broken, &mut state).unwrap_err()),
        first_failure
    );
    assert_eq!(state.module_bytes.spent(), inspected_bytes);
}
