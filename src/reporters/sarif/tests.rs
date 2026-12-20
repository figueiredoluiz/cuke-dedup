use super::*;

/// The result builder maps every severity; final reports exclude inactive notes.
#[test]
fn sarif_result_levels_preserve_active_filtering() {
    let root = Path::new("/repo");
    for (severity, level, retained) in [
        (Severity::Error, "error", 1),
        (Severity::Warning, "warning", 1),
        (Severity::Off, "note", 0),
    ] {
        let mut analysis = super::super::tests::result(root);
        analysis.findings[0].severity = severity;
        assert_eq!(sarif_finding(&analysis.findings[0], root)["level"], level);
        let context = ReportContext::new(&analysis, root, 100.0);
        let report: serde_json::Value =
            serde_json::from_str(&render_sarif(&context).unwrap()).unwrap();
        assert_eq!(
            report["runs"][0]["results"].as_array().unwrap().len(),
            retained
        );
    }
}

/// CLI metadata must survive the SARIF envelope and keep result selection intact.
#[test]
fn sarif_cli_metadata_preserves_censuses_and_results() {
    let root = Path::new("/repo");
    let analysis = super::super::tests::result(root);
    let context = ReportContext::new(&analysis, root, 100.0);
    let corpus = crate::reporters::CorpusCensus {
        definition_files: 1,
        definition_files_with_definitions: 1,
        definitions_extracted: 1,
        feature_files: 0,
        feature_files_parsed: 0,
        feature_files_without_steps: 0,
        incomplete: true,
    };
    let census = crate::analysis::AnalysisCensus {
        truncated: true,
        ..crate::analysis::AnalysisCensus::default()
    };
    let metadata = CliReportMetadata {
        corpus: &corpus,
        analysis: &census,
        execution_successful: false,
    };
    let without: serde_json::Value =
        serde_json::from_str(&render_sarif(&context).unwrap()).unwrap();
    let with: serde_json::Value = serde_json::from_str(
        &render_sarif_context_with_metadata(&context, Some(&metadata)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        without["runs"][0]["invocations"][0]["executionSuccessful"],
        true
    );
    assert!(without["runs"][0]["invocations"][0]["properties"]
        .get("corpus")
        .is_none());
    let invocation = &with["runs"][0]["invocations"][0];
    assert_eq!(invocation["executionSuccessful"], false);
    assert_eq!(
        invocation["properties"]["corpus"],
        serde_json::to_value(corpus).unwrap()
    );
    assert_eq!(
        invocation["properties"]["analysis"],
        serde_json::to_value(census).unwrap()
    );
    assert_eq!(with["runs"][0]["results"], without["runs"][0]["results"]);
}

mod uri;
