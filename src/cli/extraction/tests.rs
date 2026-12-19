use super::*;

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
        project.path().join("steps.probe"),
        "Given('known') { work }",
    )
    .unwrap();
    std::fs::write(
        project.path().join("known.feature"),
        "Feature: Known\n  Scenario: Known\n    Given known\n",
    )
    .unwrap();
    let registry =
        source_adapter::AdapterRegistry::new([source_adapter::SourceAdapterRegistration::new(
            ".probe",
            &UNPREPARED,
        )])
        .unwrap();
    let config =
        Config::load_with_adapters(project.path(), ConfigOverrides::default(), registry).unwrap();
    let files = discovery::discover(&config).unwrap();
    assert_eq!(files.definitions.len(), 1);

    let mut diagnostics = Diagnostics::default();
    let mut feature_budget = gherkin::FeatureStepBudget::default();
    let corpus = extract_corpus(
        &config,
        &files,
        &None,
        &mut diagnostics,
        &mut feature_budget,
    );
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
