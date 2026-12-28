use super::{
    analysis, analyze_selected_corpora, apply_baseline_mode, determine_exit_code, discovery,
    discovery_diagnostics, elapsed_ms, extract_selected_corpora_checked, gherkin, modes,
    report_feature_links, reporters, resolve_invocation, write_diagnostics, write_reports,
    AnalyzedCorpus, BTreeSet, CheckOptions, Cli, Config, Context, Diagnostics, EmitSink,
    ExtractedCorpus, Instant, PairRecords, PathBuf, PhaseTimings, Result,
};

/// Discovered inputs and diagnostics after link observations are complete.
struct SelectedInput {
    files: discovery::DiscoveredFiles,
    diagnostics: Diagnostics,
    feature_budget: gherkin::FeatureStepBudget,
    extracted: Vec<ExtractedCorpus>,
    discovery_budget: discovery::DiscoveryBudget,
    discovery_ms: f64,
    parsing_ms: f64,
}

/// Optional output files staged before the baseline may be rewritten.
struct StagedEmissions {
    fingerprints: Option<EmitSink>,
    pairs: Option<EmitSink>,
}

/// Keeps the private Git reader alive until changed-path projection and extraction finish.
struct Comparison {
    #[cfg(target_os = "linux")]
    git: modes::ChangedGit,
    #[cfg(not(target_os = "linux"))]
    _git: modes::ChangedGit,
    #[cfg(target_os = "linux")]
    oid: String,
}

/// Runs discovery, extraction, analysis, finding modes and baseline, writes reports and stderr
/// diagnostics, then returns the exit code; `--print-config` prints the config and returns 0.
pub(super) fn execute(cli: Cli) -> Result<i32> {
    let mut invocation = resolve_invocation(cli)?;
    let config = &mut invocation.config;
    let options = &invocation.options;
    if options.print_config {
        println!(
            "{}",
            serde_json::to_string_pretty(&*config)
                .context("failed to serialize effective configuration")?
        );
        return Ok(0);
    }
    let (reference, mut changed_files, comparison) = prepare_comparison(config, options)?;
    let config = &invocation.config;
    let mut selected =
        discover_selected(config, options, reference, &mut changed_files, comparison)?;
    let (mut analyzed, pair_records, analysis_ms) =
        analyze_run(config, options, &mut selected, &changed_files)?;
    finish_run(
        config,
        options,
        &mut selected,
        &mut analyzed,
        &pair_records,
        analysis_ms,
    )
}

/// Applies baseline policy, publishes staged outputs, and returns the final CLI exit code.
fn finish_run(
    config: &Config,
    options: &CheckOptions,
    selected: &mut SelectedInput,
    analyzed: &mut AnalyzedCorpus,
    pair_records: &PairRecords,
    analysis_ms: f64,
) -> Result<i32> {
    // Validated and serialized before the baseline is rewritten, so a rejected destination or a
    // failed serialization changes no file.
    let emissions = stage_emissions(config, options, analyzed, pair_records)?;
    let report_files = reporters::ReportFiles::bind_baseline(config, options.baseline.as_deref())?;
    let baseline_outcome = apply_baseline_mode(
        config,
        options,
        analyzed,
        &mut selected.diagnostics,
        &mut selected.feature_budget,
        &selected.discovery_budget,
    )?;
    emissions.publish()?;
    write_reports(
        config,
        &selected.files,
        analyzed,
        &selected.diagnostics,
        PhaseTimings {
            discovery_ms: selected.discovery_ms,
            parsing_ms: selected.parsing_ms,
            analysis_ms,
        },
        report_files,
    )?;
    write_diagnostics(config, options, &selected.files, &selected.diagnostics)?;
    determine_exit_code(
        config,
        options,
        &analyzed.result,
        baseline_outcome,
        &selected.diagnostics,
    )
}

/// Analyzes the selected corpora, then projects findings onto changed paths.
fn analyze_run(
    config: &Config,
    options: &CheckOptions,
    selected: &mut SelectedInput,
    changed_files: &Option<BTreeSet<PathBuf>>,
) -> Result<(AnalyzedCorpus, PairRecords, f64)> {
    let analysis_started = Instant::now();
    let mut pair_records = PairRecords::default();
    let mut analyzed = analyze_selected_corpora(
        config,
        std::mem::take(&mut selected.extracted),
        &mut selected.diagnostics,
        options.emit_pairs.is_some().then_some(&mut pair_records),
        analysis::UNUSED_FINDING_LIMITS,
    )?;
    let analysis_ms = elapsed_ms(analysis_started);
    if let Some(changed) = changed_files {
        modes::retain_changed_findings(&mut analyzed.result.findings, changed);
    }
    Ok((analyzed, pair_records, analysis_ms))
}

/// Pins the live changed paths and keeps their Git reader alive through extraction.
fn prepare_comparison(
    config: &mut Config,
    options: &CheckOptions,
) -> Result<(bool, Option<BTreeSet<PathBuf>>, Option<Comparison>)> {
    // Reference comparisons keep the same discovery policy on both trees, even
    // when a changed-path filter also applies.
    let reference = options.baseline_from_ref.is_some();
    let mut comparison = None;
    let changed_files = if let Some(base) = options.changed_since.as_deref() {
        let git = modes::ChangedGit::new(&config.root)?;
        #[cfg(target_os = "linux")]
        let oid = git.comparison_base(&config.root, base)?;
        #[cfg(target_os = "linux")]
        let paths = git.changed_files_at(&config.root, &oid)?;
        #[cfg(not(target_os = "linux"))]
        let paths = git.changed_files(&config.root, base)?;
        if !reference {
            config.index_links = Some(std::sync::Arc::new(modes::IndexLinks::new(&git)?));
            comparison = Some(Comparison {
                #[cfg(target_os = "linux")]
                git,
                #[cfg(not(target_os = "linux"))]
                _git: git,
                #[cfg(target_os = "linux")]
                oid,
            });
        }
        Some(paths)
    } else {
        None
    };
    Ok((reference, changed_files, comparison))
}

/// Discovers and extracts selected inputs before releasing the comparison reader.
fn discover_selected(
    config: &Config,
    options: &CheckOptions,
    reference: bool,
    changed_files: &mut Option<BTreeSet<PathBuf>>,
    comparison: Option<Comparison>,
) -> Result<SelectedInput> {
    let discovery_started = Instant::now();
    let discovery_budget = discovery::DiscoveryBudget::default();
    let files = if reference {
        discovery::discover_regular_files(config, &discovery_budget)?
    } else {
        discovery::discover_within(config, &discovery_budget)?
    };
    let discovery_ms = elapsed_ms(discovery_started);

    let parsing_started = Instant::now();
    project_comparison(
        config,
        &files,
        changed_files,
        comparison.as_ref(),
        reference,
    )?;
    let mut diagnostics = discovery_diagnostics(config, &files, changed_files);
    report_feature_links(&files, options, &mut diagnostics);
    let mut feature_budget = gherkin::FeatureStepBudget::default();
    let extracted = extract_selected_corpora_checked(
        config,
        &files,
        changed_files,
        &mut diagnostics,
        &mut feature_budget,
    )?;
    if let Some(links) = &config.index_links {
        links.finish()?;
    }
    drop(comparison);
    Ok(SelectedInput {
        files,
        diagnostics,
        feature_budget,
        extracted,
        discovery_budget,
        discovery_ms,
        parsing_ms: elapsed_ms(parsing_started),
    })
}

/// Projects ordinary selected paths before extraction, retaining reference comparison policy.
fn project_comparison(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &mut Option<BTreeSet<PathBuf>>,
    comparison: Option<&Comparison>,
    reference: bool,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    project_feature_links(files, changed_files, comparison)?;
    #[cfg(not(target_os = "linux"))]
    let _ = comparison;
    if !reference {
        if let Some(changed) = changed_files {
            return modes::project_native_changes(
                &config.root,
                files
                    .features
                    .iter()
                    .map(|file| file.path.as_path())
                    .chain(files.definitions.iter().map(|file| file.path.as_path())),
                changed,
            );
        }
    }
    Ok(())
}

/// Applies the pinned Git query before extraction can emit any result.
#[cfg(target_os = "linux")]
fn project_feature_links(
    files: &discovery::DiscoveredFiles,
    changed_files: &mut Option<BTreeSet<PathBuf>>,
    comparison: Option<&Comparison>,
) -> Result<()> {
    if let (Some(comparison), Some(paths)) = (comparison, changed_files.as_mut()) {
        files
            .feature_links
            .project_changed(&comparison.git, &comparison.oid, paths)?;
    }
    Ok(())
}

/// Validates and serializes optional fingerprint and pair outputs before baseline mutation.
fn stage_emissions(
    config: &Config,
    options: &CheckOptions,
    analyzed: &AnalyzedCorpus,
    pair_records: &PairRecords,
) -> Result<StagedEmissions> {
    let fingerprints = options
        .emit_fingerprints
        .as_deref()
        .map(|path| {
            EmitSink::open(config, options, path, "fingerprint file", None)?.fill(|out| {
                analysis::fingerprints::write_fingerprints(
                    &analyzed.result.definitions,
                    &config.root,
                    out,
                )
            })
        })
        .transpose()?;
    let pairs = options
        .emit_pairs
        .as_deref()
        .map(|path| {
            EmitSink::open(config, options, path, "pair file", fingerprints.as_ref())?.fill(|out| {
                analysis::pair_records::write_pairs(
                    &analyzed.result.definitions,
                    pair_records,
                    &config.root,
                    out,
                )
            })
        })
        .transpose()?;
    Ok(StagedEmissions {
        fingerprints,
        pairs,
    })
}

impl StagedEmissions {
    /// Publishes fingerprints before pairs, after baseline handling succeeded.
    fn publish(self) -> Result<()> {
        if let Some(sink) = self.fingerprints {
            sink.publish()?;
        }
        if let Some(sink) = self.pairs {
            sink.publish()?;
        }
        Ok(())
    }
}
