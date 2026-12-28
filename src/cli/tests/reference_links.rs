use super::*;

/// Creates mixed suites beside an indexed alias and independent real features.
fn ruby_case_alias_fixture(alias: &str) -> (tempfile::TempDir, Config, modes::ChangedGit) {
    let directory = tempfile::tempdir().unwrap();
    for (name, source) in [
        ("e2e/control.feature", "Feature: JS\n  Scenario: One\n    Given ready\n"),
        ("features/ruby.feature", "Feature: Ruby\n  Scenario: One\n    Given ruby\n"),
        ("features/steps.rb", "Given('ruby') { work }\n"),
        ("steps.js", "import { Given } from '@cucumber/cucumber';\nGiven('ready', () => first());\nGiven('ready', () => second());\nGiven('orphan', () => work());\n"),
        (alias, "target.data"),
        ("cucumber.json", r#"{"default":{"paths":["e2e/**/*.feature","FEATURES/aliases/**/*.feature"]}}"#),
    ] {
        let path = directory.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    let config = Config::load_for_cli(
        directory.path(),
        ConfigOverrides::default(),
        CliConfigOverrides::default(),
    )
    .unwrap();
    assert!(config
        .features
        .iter()
        .any(|path| path == "FEATURES/aliases/**/*.feature"));
    let (git, _) = modes::indexed_link(&config.root, alias);
    let links = modes::IndexLinks::new(&git).unwrap();
    let mut config = config.with_reference_root(config.root.clone(), true);
    config.index_links = Some(std::sync::Arc::new(links));
    (directory, config, git)
}

/// Ownership-only case aliases preserve real findings and strictness for both index byte outcomes.
#[test]
fn historical_case_alias_ownership_preserves_final_findings() {
    for alias in ["e2e/alias.FEATURE", "features/aliases/alias.feature"] {
        let (_directory, mut config, _git) = ruby_case_alias_fixture(alias);
        for replacement in [false, true] {
            std::fs::write(
                config.root.join(alias),
                if replacement {
                    "Feature: x\n"
                } else {
                    "target.data"
                },
            )
            .unwrap();
            for case_aliases in [false, true] {
                for strict in [false, true] {
                    config.fail_on_incomplete = strict;
                    let files = discovery::discover_within_case_policy(
                        &config,
                        &discovery::DiscoveryBudget::default(),
                        case_aliases,
                        true,
                    )
                    .unwrap();
                    let omitted = !replacement && alias.starts_with("features/");
                    assert_historical_case_alias_outcome(&config, &files, case_aliases, omitted);
                }
            }
        }
        config.index_links.as_ref().unwrap().finish().unwrap();
    }
}

/// Runs the real mixed extraction and final analyzer instead of checking only internal owners.
fn assert_historical_case_alias_outcome(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    uncertain: bool,
    omitted: bool,
) {
    let (analyzed, diagnostics) = analyze_ruby_alias_files(config, files);
    assert_eq!(analyzed.result.definitions.len(), 4);
    assert_eq!(
        analyzed.result.feature_steps.len(),
        if uncertain { 0 } else { 2 }
    );
    assert_eq!(analyzed.run_incomplete, uncertain || omitted);
    assert_eq!(
        diagnostics.errors.iter().next().is_some(),
        (uncertain || omitted) && config.fail_on_incomplete
    );
    let findings = analyzed
        .result
        .findings
        .iter()
        .filter(|finding| finding.is_active())
        .collect::<Vec<_>>();
    assert!(findings
        .iter()
        .any(|finding| finding.rule == Rule::DuplicateMatcher));
    assert_eq!(
        findings
            .iter()
            .any(|finding| finding.rule == Rule::UnusedDefinition
                && finding.primary.path.ends_with("steps.js")
                && finding.primary.line == 4),
        !uncertain
    );
}

/// Extracts and analyzes both real suites using the discovered ownership and omission evidence.
fn analyze_ruby_alias_files(
    config: &Config,
    files: &discovery::DiscoveredFiles,
) -> (AnalyzedCorpus, Diagnostics) {
    let mut diagnostics = Diagnostics::default();
    let corpora = extract_selected_corpora(
        config,
        files,
        &None,
        &mut diagnostics,
        &mut gherkin::FeatureStepBudget::default(),
    );
    let analyzed = analyze_selected_corpora(
        config,
        corpora,
        &mut diagnostics,
        None,
        analysis::UNUSED_FINDING_LIMITS,
    )
    .unwrap();
    (analyzed, diagnostics)
}

/// Discovers a fixture under the actual platform case-policy switch before final analysis.
fn ruby_alias_corpus(config: &Config, case_aliases: bool) -> AnalyzedCorpus {
    let files = discovery::discover_within_case_policy(
        config,
        &discovery::DiscoveryBudget::default(),
        case_aliases,
        true,
    )
    .unwrap();
    analyze_ruby_alias_files(config, &files).0
}

/// Portable indexed placeholders cannot make a newly unused definition look historically unused.
#[test]
fn historical_placeholder_case_aliases_cannot_suppress_new_findings() {
    ruby_baseline_case_alias(false);
}

/// Native historical aliases have the same uncertain ownership as portable indexed placeholders.
#[cfg(unix)]
#[test]
fn historical_native_case_aliases_cannot_suppress_new_findings() {
    ruby_baseline_case_alias(true);
}

/// Removes each historical alias and checks actual subtraction beside a new duplicate control.
fn ruby_baseline_case_alias(native: bool) {
    for alias in ["e2e/alias.FEATURE", "features/aliases/alias.feature"] {
        for case_aliases in [false, true] {
            let (_directory, config, _git) = ruby_case_alias_fixture(alias);
            let path = config.root.join(alias);
            std::fs::write(
                path.parent().unwrap().join("target.data"),
                "Feature: Old usage\n  Scenario: One\n    Given orphan\n",
            )
            .unwrap();
            #[cfg(unix)]
            if native {
                std::fs::remove_file(&path).unwrap();
                std::os::unix::fs::symlink("target.data", &path).unwrap();
            }
            #[cfg(not(unix))]
            assert!(!native);
            let historical = ruby_alias_corpus(&config, case_aliases);
            std::fs::remove_file(path).unwrap();
            let source = std::fs::read_to_string(config.root.join("steps.js")).unwrap();
            std::fs::write(
                config.root.join("steps.js"),
                format!(
                    "{source}Given('fresh', () => third());\nGiven('fresh', () => fourth());\n"
                ),
            )
            .unwrap();
            let mut current = ruby_alias_corpus(&config, case_aliases);
            let live = modes::BaselineDomains::new(&current.result.definitions);
            let baseline = modes::BaselineDomains::new(&historical.result.definitions);
            modes::apply_reference_baseline(
                &mut current.result.findings,
                &historical.result.findings,
                "HEAD",
                Some((&live, &baseline)),
            )
            .unwrap();
            assert_ruby_subtraction(&current.result.findings, case_aliases);
            config.index_links.as_ref().unwrap().finish().unwrap();
        }
    }
}

/// A new duplicate survives, a known duplicate subtracts, and the orphan needs proven old usage.
fn assert_ruby_subtraction(findings: &[crate::model::Finding], case_aliases: bool) {
    assert!(findings.iter().any(|finding| finding.is_active()
        && finding.rule == Rule::DuplicateMatcher
        && finding.primary.line == 5));
    assert!(findings.iter().any(|finding| !finding.is_active()
        && finding.rule == Rule::DuplicateMatcher
        && finding.primary.line == 2));
    assert_eq!(
        findings.iter().any(|finding| finding.is_active()
            && finding.rule == Rule::UnusedDefinition
            && finding.primary.line == 4),
        case_aliases,
        "case_aliases={case_aliases}"
    );
}
