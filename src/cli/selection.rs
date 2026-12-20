use super::{
    analysis, analyze_corpus, discovery, extract_corpus_checked, gherkin,
    report_unmatched_suppressions, AnalyzedCorpus, BTreeSet, Config, Context, Diagnostics,
    ExtractedCorpus, PairRecords, Path, PathBuf, Result,
};

/// Splits proven scopes before extraction so session state cannot cross suite boundaries.
pub(super) fn extract_selected_corpora_checked(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
) -> Result<Vec<ExtractedCorpus>> {
    use discovery::FeatureOwner;
    let Some(suite) = &files.mixed_suite else {
        return Ok(vec![extract_corpus_checked(
            config,
            files,
            changed_files,
            diagnostics,
            feature_budget,
        )?]);
    };

    let unresolved = report_unresolved_features(config, files, diagnostics);
    let mut extraction_config = config.clone();
    extraction_config.require_definitions = false;
    let mut corpora = Vec::with_capacity(2);
    for owner in [FeatureOwner::Conventional, FeatureOwner::Framework] {
        let scoped = mixed_scoped_files(files, suite, owner);
        let mut extracted = extract_corpus_checked(
            &extraction_config,
            &scoped,
            changed_files,
            diagnostics,
            feature_budget,
        )?;
        finish_mixed_corpus(
            config,
            &scoped,
            owner,
            unresolved,
            diagnostics,
            &mut extracted,
        );
        corpora.push(extracted);
    }
    if config.require_definitions && corpora.iter().all(|corpus| corpus.definitions.is_empty()) {
        diagnostics
            .errors
            .push("definition extraction produced 0 definitions".to_owned());
    }
    Ok(corpora)
}

/// Existing suite-selection controls exercise stable inputs and reject unexpected I/O failure.
#[cfg(test)]
pub(super) fn extract_selected_corpora(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
) -> Vec<ExtractedCorpus> {
    extract_selected_corpora_checked(config, files, changed_files, diagnostics, feature_budget)
        .unwrap()
}

/// Reports unresolved ownership once before either mixed suite is extracted.
fn report_unresolved_features(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
) -> bool {
    let unresolved = files
        .features
        .iter()
        .any(|file| file.owner == discovery::FeatureOwner::Unresolved);
    if unresolved {
        let message = "mixed suites have unresolved feature ownership; those features were omitted and unused-definition and static overlap findings are disabled".to_owned();
        if config.require_features {
            diagnostics.errors.push(message);
        } else {
            diagnostics.warnings.push(message);
        }
    }
    unresolved
}

/// Selects definitions, dependencies, features, and link omissions for one proven suite.
fn mixed_scoped_files(
    files: &discovery::DiscoveredFiles,
    suite: &discovery::MixedSuite,
    owner: discovery::FeatureOwner,
) -> discovery::DiscoveredFiles {
    let conventional = owner == discovery::FeatureOwner::Conventional;
    let definitions: Vec<_> = files
        .definitions
        .iter()
        .filter(|file| (file.language == suite.conventional_language) == conventional)
        .cloned()
        .collect();
    // The discovered language survives canonicalization of a dependency through an alias.
    let in_scope = |path: &Path| {
        definitions
            .binary_search_by(|file| file.path.as_path().cmp(path))
            .is_ok()
    };
    let dependencies = files
        .dependencies
        .iter()
        .filter(|edge| in_scope(&edge.location.path))
        .cloned()
        .collect();
    let dependency_gaps = files
        .dependency_gaps
        .iter()
        .filter(|gap| in_scope(&gap.location.path))
        .cloned()
        .collect();
    discovery::DiscoveredFiles {
        definitions,
        features: files
            .features
            .iter()
            .filter(|file| file.owner == owner)
            .cloned()
            .collect(),
        dependencies,
        dependency_gaps,
        feature_links: files.feature_links.scoped(owner),
        ..discovery::DiscoveredFiles::default()
    }
}

/// Marks a mixed suite incomplete when it has no proven features or ownership is unresolved.
fn finish_mixed_corpus(
    config: &Config,
    scoped: &discovery::DiscoveredFiles,
    owner: discovery::FeatureOwner,
    unresolved: bool,
    diagnostics: &mut Diagnostics,
    extracted: &mut ExtractedCorpus,
) {
    let missing_features = !unresolved && scoped.features.is_empty();
    if missing_features {
        let scope = if owner == discovery::FeatureOwner::Conventional {
            "conventional"
        } else {
            "configured"
        };
        let message = format!("{scope} suite has no discovered feature files; unused-definition findings are disabled for this incomplete corpus");
        if config.require_features {
            diagnostics.errors.push(message);
        } else {
            diagnostics.warnings.push(message);
        }
    }
    extracted.feature_ownership_incomplete = unresolved;
    extracted.incomplete |= unresolved || missing_features;
}

/// Analyzes isolated suites within the run's limits and assembles the usual report inputs.
pub(super) fn analyze_selected_corpora(
    config: &Config,
    extracted: Vec<ExtractedCorpus>,
    diagnostics: &mut Diagnostics,
    mut records: Option<&mut PairRecords>,
    unused_limits: (usize, usize),
) -> Result<AnalyzedCorpus> {
    let mut scoped_config = config.clone();
    scoped_config.mixed_candidate_allowance =
        (extracted.len() > 1).then_some(config.max_candidate_comparisons);
    let mut corpora = extracted.into_iter();
    let first = corpora
        .next()
        .context("analysis requires a selected corpus")?;
    let mut result = analyze_corpus(
        &scoped_config,
        first,
        diagnostics,
        records.as_deref_mut(),
        unused_limits,
    )?;
    for corpus in corpora {
        scoped_config.mixed_candidate_allowance = Some(
            config
                .max_candidate_comparisons
                .saturating_sub(result.census.candidate_comparisons_evaluated),
        );
        if let Some(records) = records.as_deref_mut() {
            records.set_definition_offset(result.result.definitions.len());
        }
        let next = analyze_corpus(
            &scoped_config,
            corpus,
            diagnostics,
            records.as_deref_mut(),
            unused_limits,
        )?;
        merge_analyzed(&mut result, next);
    }
    if scoped_config.mixed_analysis() {
        finish_mixed_analysis(config, &mut result, diagnostics);
    }
    Ok(result)
}

/// Appends one analyzed suite while preserving its counts and incomplete markers.
fn merge_analyzed(result: &mut AnalyzedCorpus, mut next: AnalyzedCorpus) {
    result
        .result
        .definitions
        .append(&mut next.result.definitions);
    result
        .result
        .feature_steps
        .append(&mut next.result.feature_steps);
    result.result.findings.append(&mut next.result.findings);
    result.census.merge(next.census);
    result.definition_files_with_definitions += next.definition_files_with_definitions;
    result.parsed_feature_files += next.parsed_feature_files;
    result.feature_files_without_steps += next.feature_files_without_steps;
    result.corpus_incomplete |= next.corpus_incomplete;
    result.run_incomplete |= next.run_incomplete;
}

/// Orders combined findings and reports suppressions after both scopes were analyzed.
fn finish_mixed_analysis(
    config: &Config,
    result: &mut AnalyzedCorpus,
    diagnostics: &mut Diagnostics,
) {
    result.result.findings.sort_by(|left, right| {
        (
            &left.primary.path,
            left.primary.line,
            left.primary.column,
            left.rule,
        )
            .cmp(&(
                &right.primary.path,
                right.primary.line,
                right.primary.column,
                right.rule,
            ))
    });
    report_unmatched_suppressions(
        config,
        analysis::unmatched_suppressions(config, &result.result.definitions),
        diagnostics,
    );
}
