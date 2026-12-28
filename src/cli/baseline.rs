use super::{
    analysis, analyze_selected_corpora, bail, discovery, discovery_diagnostics,
    extract_selected_corpora_checked, gherkin, modes, reference_skips_current_suite,
    validate_mixed_reference_scopes, AnalyzedCorpus, CheckOptions, Config, Diagnostics, Path,
    PathBuf, Result,
};

/// Historical inputs and their analysis under the current run's selection policy.
struct ReferenceRun {
    files: discovery::DiscoveredFiles,
    analyzed: AnalyzedCorpus,
    diagnostics: Diagnostics,
}

/// Keeps checkout and private index evidence alive until historical extraction finishes.
struct ReferenceInput {
    config: Config,
    links: std::sync::Arc<modes::IndexLinks>,
    _git: modes::ChangedGit,
}

impl ReferenceInput {
    /// Builds historical input with the current policy and its already selected suite boundary.
    fn new(config: &Config, revision: &str, mixed: bool) -> Result<Self> {
        let (git, root) = modes::baseline_snapshot(&config.root, revision)?;
        let links = std::sync::Arc::new(modes::IndexLinks::new(&git)?);
        let mut reference = config.with_reference_root(root, mixed);
        reference.index_links = Some(std::sync::Arc::clone(&links));
        Ok(Self {
            config: reference,
            links,
            _git: git,
        })
    }
}

/// Subtracts the findings of a baseline (a Git revision or a baseline file) from the current run.
pub(super) fn apply_baseline_mode(
    config: &Config,
    options: &CheckOptions,
    analyzed: &mut AnalyzedCorpus,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
    discovery_budget: &discovery::DiscoveryBudget,
) -> Result<Option<modes::BaselineOutcome>> {
    if let Some(revision) = &options.baseline_from_ref {
        return apply_reference_mode(
            config,
            revision,
            analyzed,
            diagnostics,
            feature_budget,
            discovery_budget,
        )
        .map(Some);
    }
    let Some(path) = &options.baseline else {
        return Ok(None);
    };
    apply_file_mode(config, options, path, analyzed, diagnostics)
}

/// Keeps the historical snapshot alive while validating and subtracting its findings.
fn apply_reference_mode(
    config: &Config,
    revision: &str,
    analyzed: &mut AnalyzedCorpus,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
    discovery_budget: &discovery::DiscoveryBudget,
) -> Result<modes::BaselineOutcome> {
    // Freeze the current policy instead of loading historical rule/config overrides. The
    // baseline revision inherits the run's own strictness rather than being forced strict: an
    // incomplete history still yields a sound subtraction for the findings it did extract.
    let input = ReferenceInput::new(config, revision, analyzed.mixed)?;
    let reference = analyze_reference(
        config,
        &input.config,
        revision,
        &analyzed.result.definitions,
        feature_budget,
        discovery_budget,
    )?;
    input.links.finish()?;
    validate_reference_run(revision, &analyzed.result.definitions, &reference)?;
    report_reference_evidence(revision, analyzed, &reference.analyzed, diagnostics);
    let result = &mut analyzed.result;
    let domains = (analyzed.mixed || reference.analyzed.mixed).then(|| {
        (
            modes::BaselineDomains::new(&result.definitions),
            modes::BaselineDomains::new(&reference.analyzed.result.definitions),
        )
    });
    modes::apply_reference_baseline(
        &mut result.findings,
        &reference.analyzed.result.findings,
        revision,
        domains.as_ref().map(|(live, reference)| (live, reference)),
    )
}

/// Explains accepted empty or partial history without changing its extraction policy.
fn report_reference_evidence(
    revision: &str,
    current: &AnalyzedCorpus,
    reference: &AnalyzedCorpus,
    diagnostics: &mut Diagnostics,
) {
    if reference.result.definitions.is_empty() && !current.result.definitions.is_empty() {
        diagnostics.warnings.push(format!(
            "baseline revision `{revision}` contributed no step definitions, so all current findings may appear as new"
        ));
    }
    if reference.run_incomplete {
        diagnostics.warnings.push(format!(
            "baseline revision `{revision}` is incomplete, so a finding it did not extract may appear as new; pass --fail-on-incomplete to reject an incomplete baseline"
        ));
    }
}

/// Discovers and analyzes a reference using the current selection and strictness policy.
fn analyze_reference(
    current: &Config,
    reference: &Config,
    revision: &str,
    current_definitions: &[crate::model::StepDefinition],
    feature_budget: &mut gherkin::FeatureStepBudget,
    discovery_budget: &discovery::DiscoveryBudget,
) -> Result<ReferenceRun> {
    let files = discovery::discover_within(reference, discovery_budget)?;
    if reference_skips_current_suite(current, reference, &files, current_definitions) {
        bail!(
            "baseline revision `{revision}` is incomplete: the reference skipped the conventional source suite. Select it explicitly with --definitions"
        );
    }
    let mut diagnostics = discovery_diagnostics(reference, &files, &None);
    let extracted = extract_selected_corpora_checked(
        reference,
        &files,
        &None,
        &mut diagnostics,
        feature_budget,
    )?;
    if let Some(suite) = &files.mixed_suite {
        validate_mixed_reference_scopes(
            revision,
            reference
                .adapters()
                .comparison_domain(suite.conventional_language),
            &extracted,
            current_definitions,
        )?;
    }
    let analyzed = analyze_selected_corpora(
        reference,
        extracted,
        &mut diagnostics,
        None,
        analysis::UNUSED_FINDING_LIMITS,
    )?;
    Ok(ReferenceRun {
        files,
        analyzed,
        diagnostics,
    })
}

/// Rejects reference evidence that cannot support a meaningful subtraction.
fn validate_reference_run(
    revision: &str,
    current_definitions: &[crate::model::StepDefinition],
    reference: &ReferenceRun,
) -> Result<()> {
    let files = &reference.files;
    let base = &reference.analyzed;
    let base_diagnostics = &reference.diagnostics;
    // A hard error or definitions without features cannot be subtracted. A reference that kept no
    // definitions while the current tree has some cannot match any finding either.
    if !files.definitions.is_empty()
        && base.result.definitions.is_empty()
        && !current_definitions.is_empty()
    {
        bail!(
            "baseline revision `{revision}` is incomplete: it kept no step definitions while the current tree has {}, so no finding could be matched against it: {}",
            current_definitions.len(),
            base_diagnostics
                .errors
                .iter()
                .chain(base_diagnostics.warnings.iter())
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    if !base_diagnostics.errors.is_empty()
        || (files.features.is_empty() && !base.result.definitions.is_empty())
    {
        bail!(
            "baseline revision `{revision}` is incomplete: {}",
            base_diagnostics
                .errors
                .iter()
                .chain(base_diagnostics.warnings.iter())
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    Ok(())
}

/// Applies or updates a baseline file after checking the current corpus's completeness.
fn apply_file_mode(
    config: &Config,
    options: &CheckOptions,
    path: &Path,
    analyzed: &mut AnalyzedCorpus,
    diagnostics: &mut Diagnostics,
) -> Result<Option<modes::BaselineOutcome>> {
    let path = baseline_path(config, path);
    if options.update_baseline && (analyzed.run_incomplete || !diagnostics.errors.is_empty()) {
        diagnostics.warnings.push(format!(
            "baseline {} was not updated because analysis is incomplete",
            path.display()
        ));
        return Ok(None);
    }
    let result = &mut analyzed.result;
    let domains = analyzed
        .mixed
        .then(|| modes::BaselineDomains::new(&result.definitions));
    let outcome = if options.update_baseline {
        modes::update_baseline_with_domains(&mut result.findings, &path, domains.as_ref())?
    } else {
        modes::apply_baseline_with_domains(&mut result.findings, &path, domains.as_ref())?
    };
    if options.update_baseline {
        diagnostics.warnings.push(format!(
            "updated baseline {}: {} added, {} removed, {} total",
            path.display(),
            outcome.added,
            outcome.removed,
            outcome.suppressed
        ));
    }
    Ok(Some(outcome))
}

/// Resolves a configured baseline path against the analysis root when it is relative.
fn baseline_path(config: &Config, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        config.root.join(path)
    }
}

#[cfg(test)]
mod tests;
