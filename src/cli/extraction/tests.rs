use super::*;
use crate::analysis;
use crate::cli::analyze_selected_corpora;
use crate::config::ConfigOverrides;
use crate::model::Rule;
use anyhow::bail;

/// An adapter that refuses preparation; extraction must never ask it for definitions.
struct Unprepared;

impl source_adapter::SourceAdapter for Unprepared {
    /// Names the synthetic adapter.
    fn name(&self) -> &'static str {
        "unprepared"
    }

    /// Identifies the synthetic source language.
    fn language(&self) -> source_adapter::SourceLanguage {
        source_adapter::SourceLanguage::new("unprepared")
    }

    /// Refuses extraction if preparation did not stop the run.
    fn extract(
        &self,
        _: &str,
        _: &source_adapter::SourceFile,
    ) -> Result<source_adapter::Extraction> {
        // unreachable: this synthetic adapter always refuses preparation before extraction.
        unreachable!("preparation failure must stop extraction")
    }

    /// Uses the existing Ruby comparison policy for the synthetic source.
    fn analysis_policy(&self) -> source_adapter::AnalysisPolicy {
        crate::ruby::semantics::policy()
    }

    /// Simulates a source-evidence preparation failure.
    fn prepare_session(
        &self,
        _: &[source_adapter::SourceFile],
        _: &mut source_adapter::SourceExtractionSession,
    ) -> Result<()> {
        bail!("synthetic provider failure")
    }
}

static UNPREPARED: Unprepared = Unprepared;

/// A failed preparation remains visible and cannot produce trusted findings.
#[test]
fn preparation_failure_stops_extraction_and_keeps_corpus_incomplete() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("steps.rb"),
        "Given('known') { first() }\nGiven('known') { second() }\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join("known.feature"),
        "Feature: Known\n  Scenario: Known\n    Given known\n",
    )
    .unwrap();
    failed_preparation_keeps_corpus_incomplete(project.path());
    successful_preparation_reports_duplicate_matcher(project.path());
}

/// Selects the same Ruby source for both preparation outcomes.
fn selected_ruby_source() -> ConfigOverrides {
    ConfigOverrides {
        definitions: Some(vec!["steps.rb".to_owned()]),
        ..ConfigOverrides::default()
    }
}

/// A refused preparation stops before extraction or finding analysis.
fn failed_preparation_keeps_corpus_incomplete(root: &std::path::Path) {
    let registry =
        source_adapter::AdapterRegistry::new([source_adapter::SourceAdapterRegistration::new(
            ".rb",
            &UNPREPARED,
        )])
        .unwrap();
    let config = Config::load_with_adapters(root, selected_ruby_source(), registry).unwrap();
    let files = discovery::discover(&config).unwrap();
    assert_eq!(files.definitions.len(), 1);

    let (corpus, mut diagnostics) = extracted_test_corpus(&config, &files);
    assert!(corpus.incomplete);
    assert!(corpus.definitions.is_empty());
    assert!(diagnostics
        .errors
        .iter()
        .any(|message| message == "failed to prepare source evidence: synthetic provider failure"));

    let analyzed = analyze_selected_corpora(
        &config,
        vec![corpus],
        &mut diagnostics,
        None,
        analysis::UNUSED_FINDING_LIMITS,
    )
    .unwrap();
    assert!(analyzed.run_incomplete);
    assert!(analyzed.result.findings.is_empty());
}

/// Successful built-in Ruby preparation exposes the duplicate matcher in that same source.
fn successful_preparation_reports_duplicate_matcher(root: &std::path::Path) {
    let config = Config::load(root, selected_ruby_source()).unwrap();
    let files = discovery::discover(&config).unwrap();
    let (corpus, mut diagnostics) = extracted_test_corpus(&config, &files);
    assert!(!corpus.incomplete);
    assert_eq!(corpus.definitions.len(), 2);
    let analyzed = analyze_selected_corpora(
        &config,
        vec![corpus],
        &mut diagnostics,
        None,
        analysis::UNUSED_FINDING_LIMITS,
    )
    .unwrap();
    assert!(!analyzed.run_incomplete);
    assert!(analyzed
        .result
        .findings
        .iter()
        .any(|finding| finding.rule == Rule::DuplicateMatcher));
}

/// Runs the same extraction path for the failing and successful preparation controls.
fn extracted_test_corpus(
    config: &Config,
    files: &discovery::DiscoveredFiles,
) -> (ExtractedCorpus, Diagnostics) {
    let mut diagnostics = Diagnostics::default();
    let mut feature_budget = gherkin::FeatureStepBudget::default();
    let corpus = extract_corpus(config, files, &None, &mut diagnostics, &mut feature_budget);
    (corpus, diagnostics)
}

/// A changed native chain must stop extraction before a recoverable partial corpus exists.
#[cfg(target_os = "linux")]
#[test]
fn changed_comparison_chain_stops_before_partial_extraction() {
    use std::os::unix::fs::symlink;
    let (directory, _git, config, files) = comparison_fixture();
    let root = directory.path();
    let alias = root.join("alias.feature");
    assert!(files.features.iter().any(|file| file.path == alias));
    assert!(files
        .feature_links
        .read_comparison_source(root, &alias)
        .unwrap()
        .is_some());

    let mut positive_diagnostics = Diagnostics::default();
    let positive = extract_corpus_checked(
        &config,
        &files,
        &None,
        &mut positive_diagnostics,
        &mut gherkin::FeatureStepBudget::default(),
    )
    .unwrap();
    assert_eq!(positive.feature_steps.len(), 1);
    assert!(positive_diagnostics.errors.is_empty());

    std::fs::remove_file(&alias).unwrap();
    symlink("second.data", &alias).unwrap();
    assert_comparison_failure(&config, &files);
    std::fs::remove_file(&alias).unwrap();
    assert_comparison_failure(&config, &files);
}

/// Neither retargeting nor removal may become a recoverable feature diagnostic.
#[cfg(target_os = "linux")]
fn assert_comparison_failure(config: &Config, files: &discovery::DiscoveredFiles) {
    let mut diagnostics = Diagnostics::default();
    let outcome = extract_corpus_checked(
        config,
        files,
        &None,
        &mut diagnostics,
        &mut gherkin::FeatureStepBudget::default(),
    );
    let error = match outcome {
        Ok(_) => panic!("changed comparison chain must abort extraction"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("changed after discovery"));
    assert!(diagnostics.errors.is_empty());
}

/// Builds a native comparison alias with a second valid target for retargeting.
#[cfg(target_os = "linux")]
fn comparison_fixture() -> (
    tempfile::TempDir,
    crate::modes::ChangedGit,
    Config,
    discovery::DiscoveredFiles,
) {
    use crate::modes::{ChangedGit, IndexLinks};
    use std::os::unix::fs::symlink;
    use std::process::Command;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::write(
        root.join("first.data"),
        "Feature: First\n  Scenario: One\n    Given ready\n",
    )
    .unwrap();
    std::fs::write(
        root.join("second.data"),
        "Feature: Second\n  Scenario: Two\n    Given ready\n",
    )
    .unwrap();
    symlink("first.data", root.join("alias.feature")).unwrap();
    let output = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("test PATH"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["init", "-q"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut config = Config::load(root, ConfigOverrides::default()).unwrap();
    let git = ChangedGit::new(root).unwrap();
    config.index_links = Some(std::sync::Arc::new(IndexLinks::new(&git).unwrap()));
    let files =
        discovery::discover_within(&config, &discovery::DiscoveryBudget::default()).unwrap();
    (directory, git, config, files)
}
