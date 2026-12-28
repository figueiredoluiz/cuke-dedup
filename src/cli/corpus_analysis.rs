use super::{
    analysis, bail, discovery, source_adapter, AnalyzedCorpus, Config, Diagnostics,
    ExtractedCorpus, PairRecords, Result, Rule, Severity,
};

/// Merges parameter-type declarations with configured patterns (their diagnostics mark the corpus
/// incomplete), analyzes the corpus and warns on unmatched suppressions. Under
/// `fail_on_incomplete`, analysis gaps and an incomplete corpus are errors; otherwise analysis
/// gaps are warnings. Analysis failures are returned.
pub(super) fn analyze_corpus(
    config: &Config,
    extracted: ExtractedCorpus,
    diagnostics: &mut Diagnostics,
    records: Option<&mut PairRecords>,
    unused_limits: (usize, usize),
) -> Result<AnalyzedCorpus> {
    let evaluate_unused = unused_scope_complete(&extracted);
    let mut corpus_incomplete = extracted.incomplete;
    let effective_config = prepare_effective_config(
        config,
        extracted.parameter_types,
        extracted.feature_ownership_incomplete || extracted.feature_links_omitted,
        &mut corpus_incomplete,
        diagnostics,
    );
    let config = &effective_config;
    let analyzed = analysis::analyze_for_cli(
        &extracted.indirect_usage,
        extracted.definitions,
        extracted.feature_steps,
        config,
        records,
        evaluate_unused.then(|| {
            (
                config.analysis_allowance(unused_limits.0),
                config.analysis_allowance(unused_limits.1),
            )
        }),
    );
    let (analysis, census, unmatched_suppressions) = analyzed?;
    report_unmatched_suppressions(config, unmatched_suppressions, diagnostics);

    // Bounded work that could not finish makes findings a subset of a complete run, but every
    // reported finding remains valid. `--fail-on-incomplete` restores strict CI gating.
    let run_incomplete =
        report_analysis_completeness(config, analysis.incomplete, corpus_incomplete, diagnostics);
    Ok(AnalyzedCorpus {
        result: analysis.result,
        census,
        definition_files_with_definitions: extracted.definition_files_with_definitions,
        parsed_feature_files: extracted.parsed_feature_files,
        feature_files_without_steps: extracted.feature_files_without_steps,
        corpus_incomplete,
        run_incomplete,
        mixed: config.mixed_analysis(),
    })
}

/// Complete feature evidence is required before classifying definitions as unused.
fn unused_scope_complete(extracted: &ExtractedCorpus) -> bool {
    // A missing or unreadable feature corpus cannot establish that a definition is unused.
    // A Markdown conversion can parse successfully while losing every step.
    !extracted.feature_ownership_incomplete
        && !extracted.feature_links_omitted
        && extracted.selected_feature_files > 0
        && extracted.parsed_feature_files == extracted.selected_feature_files
        && extracted.feature_files_without_steps == 0
}

/// Merges parameter types and disables overlap trust when feature evidence was omitted.
fn prepare_effective_config(
    config: &Config,
    parameter_types: Vec<source_adapter::SourceParameterType>,
    omitted_features: bool,
    corpus_incomplete: &mut bool,
    diagnostics: &mut Diagnostics,
) -> Config {
    let mut effective_config = config.clone();
    let (patterns, type_diagnostics) =
        analysis::merge_parameter_types(parameter_types, &config.parameter_types);
    effective_config.parameter_types = patterns;
    if omitted_features {
        // Omitted steps can exercise an overlap, but cannot invalidate a proven ambiguity.
        effective_config
            .rules
            .insert(Rule::OverlappingMatcher, Severity::Off);
    }
    *corpus_incomplete |= !type_diagnostics.is_empty();
    diagnostics.warnings.extend(type_diagnostics);
    effective_config
}

/// Routes incomplete analysis as errors or warnings under the configured strictness.
fn report_analysis_completeness(
    config: &Config,
    incomplete: Vec<String>,
    corpus_incomplete: bool,
    diagnostics: &mut Diagnostics,
) -> bool {
    let run_incomplete = corpus_incomplete || !incomplete.is_empty();
    if config.fail_on_incomplete {
        diagnostics.errors.extend(incomplete);
        if corpus_incomplete {
            diagnostics.errors.push(
                "input extraction did not fully represent every discovered definition or feature file, so the analyzed corpus is incomplete".to_owned(),
            );
        }
    } else {
        diagnostics.warnings.extend(incomplete);
    }
    run_incomplete
}

/// Reports suppressions that select no definition in the complete set of analyzed scopes.
pub(super) fn report_unmatched_suppressions(
    config: &Config,
    unmatched_suppressions: analysis::UnmatchedSuppressionOutcome,
    diagnostics: &mut Diagnostics,
) {
    for index in unmatched_suppressions.indices {
        let suppression = &config.suppressions[index];
        diagnostics.warnings.push(format!(
            "suppression {} for {} matched no step definitions",
            index + 1,
            suppression.rule
        ));
    }
    if unmatched_suppressions.truncated {
        diagnostics.warnings.push(
            "unmatched suppression validation stopped after its safety limit; analysis findings are unaffected"
                .to_owned(),
        );
    }
}

/// Checks whether automatic selection omitted a historical suite represented in the current run.
pub(super) fn reference_skips_current_suite(
    current: &Config,
    reference: &Config,
    files: &discovery::DiscoveredFiles,
    definitions: &[crate::model::StepDefinition],
) -> bool {
    current.definitions.is_empty()
        && !files.skipped_definitions.is_empty()
        && current.adapters().registrations().iter().any(|entry| {
            let Some(directory) = entry.adapter.conventional_suite_root(&current.root) else {
                return false;
            };
            let language = entry.adapter.language();
            discovery::conventional_directory(
                &reference.root,
                directory,
                files
                    .skipped_definitions
                    .iter()
                    .filter(|file| file.language == language)
                    .map(|file| file.path.as_path()),
            )
            .is_some()
                && !files
                    .definitions
                    .iter()
                    .any(|file| file.language == language)
                && definitions.iter().any(|definition| {
                    current
                        .adapters()
                        .language_for_path(&definition.location.path)
                        == Some(language)
                })
        })
}

/// Rejects a mixed reference when one source scope lacks the evidence required for subtraction.
pub(super) fn validate_mixed_reference_scopes(
    revision: &str,
    conventional_domain: Option<&source_adapter::DomainSpec>,
    corpora: &[ExtractedCorpus],
    current_definitions: &[crate::model::StepDefinition],
) -> Result<()> {
    for corpus in corpora {
        let Some(domain) = corpus.definition_domain else {
            continue;
        };
        validate_reference_corpus(
            revision,
            conventional_domain,
            corpus,
            domain,
            current_definitions,
        )?;
    }
    Ok(())
}

/// Rejects one reference scope that lost feature or definition evidence.
fn validate_reference_corpus(
    revision: &str,
    conventional_domain: Option<&source_adapter::DomainSpec>,
    corpus: &ExtractedCorpus,
    domain: &source_adapter::DomainSpec,
    current_definitions: &[crate::model::StepDefinition],
) -> Result<()> {
    let suite = if conventional_domain == Some(domain) {
        "conventional"
    } else {
        "configured"
    };
    if corpus.selected_feature_files == 0
        && !corpus.definitions.is_empty()
        && !corpus.feature_ownership_incomplete
        && !corpus.feature_links_omitted
    {
        bail!(
            "baseline revision `{revision}` is incomplete: the {suite} suite has no discovered feature files"
        );
    }
    if corpus.definitions.is_empty()
        && current_definitions
            .iter()
            .any(|definition| definition.analysis_profile().domain == domain)
    {
        bail!(
            "baseline revision `{revision}` is incomplete: the {suite} suite kept no step definitions while the current suite has some"
        );
    }
    Ok(())
}
