//! Command-line parsing and analysis orchestration.

use crate::analysis;
use crate::analysis::pair_records::PairRecords;
use crate::config::{CliConfigOverrides, Config, ConfigOverrides, ReporterKind};
use crate::discovery;
use crate::display_text::{diagnostic_safe, DiagnosticDetails};
use crate::model::{DuplicationThreshold, Rule, Severity};
use crate::output_file::{OutputFile, Staged};
use crate::resource_limits::{sample_text, MAX_REPORT_FIELD_BYTES};
use crate::source_adapter::ExtractionDiagnosticLevel;
use crate::{gherkin, modes, reporters, source_adapter};
use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Parser)]
#[command(
    name = "cuke-dedup",
    version,
    about = "Detect duplicate and reusable Cucumber step definitions",
    after_help = "Examples:\n  cuke-dedup .\n  cuke-dedup check .\n  cuke-dedup . --reporters terminal,json,html\n  cuke-dedup . --reporters jsonl"
)]
struct Cli {
    /// Directory to analyze when no explicit command is used.
    #[arg(value_name = "PATH", default_value = ".")]
    path: PathBuf,

    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    options: CheckOptions,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Analyze a repository for duplicate and reusable step definitions.
    Check {
        /// Directory to analyze.
        #[arg(value_name = "PATH")]
        path: PathBuf,
    },
}

#[derive(Debug, Clone, Args, Default)]
struct CheckOptions {
    /// Explicit CukeDedup JSON configuration file.
    #[arg(long, short = 'c', global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Reporters to run (terminal, json, jsonl, html, sarif).
    #[arg(long, global = true, value_delimiter = ',')]
    reporters: Option<Vec<ReporterKind>>,

    /// Directory in which file-based reports are written.
    #[arg(long, global = true, value_name = "DIR")]
    output: Option<PathBuf>,

    /// Maximum percentage of definitions allowed in active duplication errors.
    #[arg(
        long,
        global = true,
        value_name = "PERCENT",
        allow_hyphen_values = true
    )]
    threshold: Option<f64>,

    /// Fail with exit code 2 when no feature files are discovered.
    #[arg(long, global = true)]
    require_features: bool,

    /// Fail with exit code 2 when the corpus or comparison set is incomplete.
    #[arg(long, global = true)]
    fail_on_incomplete: bool,

    /// Fail with exit code 2 when a selected feature symlink resolves outside the repository.
    #[arg(long, global = true, conflicts_with_all = ["changed_since", "baseline_from_ref"])]
    fail_on_external_feature_symlinks: bool,

    /// Fail with exit code 2 when a discovered source file cannot be parsed. By default an
    /// unparseable file still contributes its error-recovered definitions, and the run is reported
    /// as incomplete rather than aborted.
    #[arg(long, global = true)]
    fail_on_unparseable: bool,

    /// Fail with exit code 2 when no step definitions are extracted.
    #[arg(long, global = true)]
    require_definitions: bool,

    /// Maximum candidate comparisons across the run, up to the hard safety ceiling.
    /// In mixed runs, the configured suite uses the remaining budget after the conventional suite.
    #[arg(long, global = true, value_name = "COUNT", value_parser = parse_positive_usize)]
    max_candidate_comparisons: Option<usize>,

    /// Maximum structural proposals per handler class, up to the hard safety ceiling.
    #[arg(long, global = true, value_name = "COUNT", value_parser = parse_positive_usize)]
    max_structural_class_comparisons: Option<usize>,

    /// Glob patterns selecting step-definition source files.
    #[arg(long, global = true, value_delimiter = ',')]
    definitions: Option<Vec<String>>,

    /// Glob patterns selecting Gherkin feature files.
    #[arg(long, global = true, value_delimiter = ',')]
    features: Option<Vec<String>>,

    /// Print the effective feature source and every discovered input.
    #[arg(long, global = true)]
    explain_discovery: bool,

    /// Print the merged effective configuration as JSON and exit.
    #[arg(long, global = true)]
    print_config: bool,

    /// Omit runtime timing metrics from machine reports for reproducible output.
    #[arg(long, global = true)]
    no_metrics: bool,

    /// Write one JSON line of comparison fingerprints per analyzed definition to FILE.
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        conflicts_with = "print_config"
    )]
    emit_fingerprints: Option<PathBuf>,

    /// Write one JSON line of verification evidence per evaluated definition pair to FILE.
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        conflicts_with = "print_config"
    )]
    emit_pairs: Option<PathBuf>,

    /// Glob patterns excluded from discovery.
    #[arg(long, global = true, value_delimiter = ',')]
    exclude: Option<Vec<String>>,

    /// Disable built-in exclusions.
    #[arg(long, global = true, help = exclusions_help())]
    no_default_excludes: bool,

    /// Descend into dot-directories such as .steps.
    #[arg(long, global = true)]
    include_hidden: bool,

    /// Override a rule severity, for example duplicate-matcher=warning.
    #[arg(long = "rule", global = true, value_name = "RULE=SEVERITY", value_parser = parse_rule_override)]
    rules: Vec<(Rule, Severity)>,

    /// Report only findings involving files changed since this Git revision.
    #[arg(long, global = true, value_name = "GIT_REF")]
    changed_since: Option<String>,

    /// Suppress findings already present in a versioned semantic baseline.
    #[arg(
        long,
        global = true,
        value_name = "BASELINE.json",
        group = "baseline_source"
    )]
    baseline: Option<PathBuf>,

    /// Compare with a fetched Git revision using the current analysis configuration.
    #[arg(long, global = true, value_name = "GIT_REF", group = "baseline_source",
        conflicts_with_all = ["baseline", "update_baseline"])]
    baseline_from_ref: Option<String>,

    /// Rewrite the configured baseline from the current complete analysis.
    #[arg(
        long,
        global = true,
        requires = "baseline",
        conflicts_with = "changed_since"
    )]
    update_baseline: bool,

    /// Fail when more than COUNT findings are new relative to the baseline.
    #[arg(
        long,
        global = true,
        value_name = "COUNT",
        num_args = 0..=1,
        default_missing_value = "0",
        requires = "baseline_source",
        conflicts_with = "update_baseline"
    )]
    fail_on_new: Option<usize>,
}

struct Invocation {
    config: Config,
    options: CheckOptions,
}

#[derive(Default)]
struct Diagnostics {
    warnings: DiagnosticDetails,
    errors: DiagnosticDetails,
}

struct ExtractedCorpus {
    parameter_types: Vec<source_adapter::SourceParameterType>,
    indirect_usage: source_adapter::IndirectStepUsage,
    definitions: Vec<crate::model::StepDefinition>,
    feature_steps: Vec<crate::model::FeatureStep>,
    excluded_sources: Vec<(PathBuf, source_adapter::SourceExclusion)>,
    definition_domain: Option<&'static source_adapter::DomainSpec>,
    selected_feature_files: usize,
    definition_files_with_definitions: usize,
    parsed_feature_files: usize,
    feature_files_without_steps: usize,
    feature_ownership_incomplete: bool,
    feature_links_omitted: bool,
    incomplete: bool,
}

struct AnalyzedCorpus {
    result: crate::model::AnalysisResult,
    census: analysis::AnalysisCensus,
    definition_files_with_definitions: usize,
    parsed_feature_files: usize,
    feature_files_without_steps: usize,
    corpus_incomplete: bool,
    run_incomplete: bool,
    mixed: bool,
}

struct PhaseTimings {
    discovery_ms: f64,
    parsing_ms: f64,
    analysis_ms: f64,
}

/// Formats a fatal error chain as one `error:` line, escaping characters that could rewrite the
/// terminal or start a CI workflow command.
pub fn fatal_error_line(error: &anyhow::Error) -> String {
    let message = format!("{error:#}");
    format!(
        "error: {}",
        diagnostic_safe(&sample_text(&message, MAX_REPORT_FIELD_BYTES))
    )
}

/// Parses the process arguments, runs the configured analysis, and returns its exit code.
pub fn run_cli() -> Result<i32> {
    execute(Cli::parse())
}

/// The `--no-default-excludes` help, naming the exclusions of the built-in adapters.
fn exclusions_help() -> String {
    let excluded = crate::config::excluded_directories(source_adapter::AdapterRegistry::builtin());
    format!(
        "Disable built-in exclusions such as {}",
        join_names(&excluded)
    )
}

/// `names` as prose: `a`, `a and b`, `a, b and c`.
fn join_names(names: &[&str]) -> String {
    match names {
        [leading @ .., last] if !leading.is_empty() => {
            format!("{} and {last}", leading.join(", "))
        }
        _ => names.concat(),
    }
}

/// Runs discovery, extraction, analysis, finding modes and baseline, writes reports and stderr
/// diagnostics, then returns the exit code; `--print-config` prints the config and returns 0.
fn execute(cli: Cli) -> Result<i32> {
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
    // Reference comparisons keep the same discovery policy on both trees, even
    // when a changed-path filter also applies.
    let reference = options.baseline_from_ref.is_some();
    let mut comparison = None;
    let changed_files = if let Some(base) = options.changed_since.as_deref() {
        let git = modes::ChangedGit::new(&config.root)?;
        let paths = git.changed_files(&config.root, base)?;
        if !reference {
            config.index_links = Some(std::sync::Arc::new(modes::IndexLinks::new(&git)?));
            comparison = Some(git);
        }
        Some(paths)
    } else {
        None
    };
    let config = &invocation.config;
    let discovery_started = Instant::now();
    let discovery_budget = discovery::DiscoveryBudget::default();
    let files = if reference {
        discovery::discover_regular_files(config, &discovery_budget)?
    } else {
        discovery::discover_within(config, &discovery_budget)?
    };
    let discovery_ms = elapsed_ms(discovery_started);

    let parsing_started = Instant::now();
    let mut diagnostics = discovery_diagnostics(config, &files, &changed_files);
    report_feature_links(&files, options, &mut diagnostics);
    let mut feature_budget = gherkin::FeatureStepBudget::default();
    let extracted = extract_selected_corpora(
        config,
        &files,
        &changed_files,
        &mut diagnostics,
        &mut feature_budget,
    );
    if let Some(links) = &config.index_links {
        links.finish()?;
    }
    drop(comparison);
    let parsing_ms = elapsed_ms(parsing_started);
    let analysis_started = Instant::now();
    let mut pair_records = PairRecords::default();
    let mut analyzed = analyze_selected_corpora(
        config,
        extracted,
        &mut diagnostics,
        options.emit_pairs.is_some().then_some(&mut pair_records),
        analysis::UNUSED_FINDING_LIMITS,
    )?;
    let analysis_ms = elapsed_ms(analysis_started);
    if let Some(changed) = &changed_files {
        modes::retain_changed_findings(&mut analyzed.result.findings, changed);
    }
    // Validated and serialized before the baseline is rewritten, so a rejected destination or a
    // failed serialization changes no file.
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
                    &pair_records,
                    &config.root,
                    out,
                )
            })
        })
        .transpose()?;
    let report_files = reporters::ReportFiles::bind_baseline(config, options.baseline.as_deref())?;
    let baseline_outcome = apply_baseline_mode(
        config,
        options,
        &mut analyzed,
        &mut diagnostics,
        &mut feature_budget,
        &discovery_budget,
    )?;
    if let Some(sink) = fingerprints {
        sink.publish()?;
    }
    if let Some(sink) = pairs {
        sink.publish()?;
    }
    write_reports(
        config,
        &files,
        &analyzed,
        &diagnostics,
        PhaseTimings {
            discovery_ms,
            parsing_ms,
            analysis_ms,
        },
        report_files,
    )?;
    write_diagnostics(config, options, &files, &diagnostics)?;
    determine_exit_code(
        config,
        options,
        &analyzed.result,
        baseline_outcome,
        &diagnostics,
    )
}

/// Selects the root from `check <PATH>` or the bare path and loads the config with CLI overrides;
/// a non-default path before `check` is an error. Boolean flags override only when set.
fn resolve_invocation(cli: Cli) -> Result<Invocation> {
    if cli.command.is_some() && cli.path.as_path() != Path::new(".") {
        bail!("do not place a path before `check`; use `cuke-dedup check <PATH>`");
    }
    let root = match cli.command {
        Some(Command::Check { path }) => path,
        None => cli.path,
    };
    let options = cli.options.clone();
    let config = Config::load_for_cli(
        &root,
        ConfigOverrides {
            config_file: cli.options.config,
            definitions: cli.options.definitions,
            features: cli.options.features,
            exclude: cli.options.exclude,
            exclude_defaults: cli.options.no_default_excludes.then_some(false),
            include_hidden: cli.options.include_hidden.then_some(true),
            reporters: cli.options.reporters,
            output: cli.options.output,
            threshold: cli.options.threshold,
            require_features: cli.options.require_features.then_some(true),
            no_metrics: cli.options.no_metrics.then_some(true),
            rules: cli.options.rules.into_iter().collect::<BTreeMap<_, _>>(),
        },
        CliConfigOverrides {
            require_definitions: cli.options.require_definitions.then_some(true),
            fail_on_incomplete: cli.options.fail_on_incomplete.then_some(true),
            fail_on_unparseable: cli.options.fail_on_unparseable.then_some(true),
            max_candidate_comparisons: cli.options.max_candidate_comparisons,
            max_structural_class_comparisons: cli.options.max_structural_class_comparisons,
        },
    )?;
    Ok(Invocation { config, options })
}

/// Seeds diagnostics with config warnings and discovery errors, then warns on unmatched patterns,
/// skipped opt-in sources (when definition globs are set or nothing else was found), automatic
/// discovery finding no sources, and an empty changed set. No feature files is an error under
/// `require_features`, a warning when definitions exist, and silent otherwise.
fn discovery_diagnostics(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
) -> Diagnostics {
    let mut diagnostics = Diagnostics::default();
    diagnostics
        .warnings
        .extend(config.config_warnings.iter().cloned());
    diagnostics.errors.extend(files.errors.iter().cloned());
    for pattern in &files.unmatched_feature_patterns {
        diagnostics.warnings.push(format!(
            "feature pattern `{pattern}` from {} matched no files",
            config.feature_pattern_origin
        ));
    }
    for pattern in &files.unmatched_definition_patterns {
        diagnostics
            .warnings
            .push(format!("definition pattern `{pattern}` matched no files"));
    }
    if !files.skipped_definitions.is_empty()
        && (!config.definitions.is_empty() || files.definitions.is_empty())
    {
        diagnostics.warnings.push(skipped_definitions_warning(
            config.adapters(),
            &files.skipped_definitions,
        ));
    }
    if files.definitions.is_empty() && config.definitions.is_empty() {
        diagnostics
            .warnings
            .push("automatic discovery found no supported step-definition source files".to_owned());
    }
    if files.features.is_empty() {
        let message = format!(
            "no feature files matched patterns from {}; unused-definition findings are disabled for this incomplete corpus",
            config.feature_pattern_origin
        );
        if config.require_features {
            diagnostics.errors.push(message);
        } else if !files.definitions.is_empty() {
            diagnostics.warnings.push(message);
        }
    }
    if changed_files.as_ref().is_some_and(BTreeSet::is_empty) {
        diagnostics.warnings.push(
            "--changed-since found no tracked or untracked files; no findings will be reported"
                .to_owned(),
        );
    }
    diagnostics
}

/// Describes selected link omissions with a bounded sample for each reason.
fn report_feature_links(
    files: &discovery::DiscoveredFiles,
    options: &CheckOptions,
    diagnostics: &mut Diagnostics,
) {
    for (links, description, strict) in [
        (
            files.feature_links.external(),
            "external feature symlink(s) outside the repository",
            options.fail_on_external_feature_symlinks,
        ),
        (
            files.feature_links.unresolved(),
            if options.changed_since.is_some() {
                "feature symlink(s) in --changed-since mode"
            } else {
                "feature symlink(s) without a readable regular-file target"
            },
            false,
        ),
    ] {
        if let Some((count, first)) = links {
            let path = first
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            let message = format!("skipped {count} {description} (including {path})");
            if strict {
                diagnostics.errors.push(message);
            } else {
                diagnostics.warnings.push(message);
            }
        }
    }
}

/// Warning naming the count, adapters and suffixes of opt-in sources that were not analyzed.
fn skipped_definitions_warning(
    adapters: &source_adapter::AdapterRegistry,
    skipped: &[source_adapter::SourceFile],
) -> String {
    let registrations: Vec<_> = adapters
        .registrations()
        .iter()
        .filter(|entry| {
            skipped
                .iter()
                .any(|file| entry.adapter.language() == file.language)
        })
        .collect();
    let adapters: BTreeSet<_> = registrations
        .iter()
        .map(|entry| entry.adapter.name())
        .collect();
    let suffixes: Vec<_> = registrations
        .iter()
        .map(|entry| format!("`{}`", entry.suffix))
        .collect();
    format!(
        "{} {} source file(s) were not analyzed: opt-in languages need a definition pattern that names their suffix ({}), such as `features/**/*{}`",
        skipped.len(),
        adapters.into_iter().collect::<Vec<_>>().join(", "),
        suffixes.join(", "),
        registrations.first().map_or("", |entry| entry.suffix),
    )
}

/// Splits proven scopes before extraction so session state cannot cross suite boundaries.
fn extract_selected_corpora(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
) -> Vec<ExtractedCorpus> {
    use discovery::FeatureOwner;
    let Some(suite) = &files.mixed_suite else {
        return vec![extract_corpus(
            config,
            files,
            changed_files,
            diagnostics,
            feature_budget,
        )];
    };

    let unresolved = files
        .features
        .iter()
        .any(|file| file.owner == FeatureOwner::Unresolved);
    if unresolved {
        let message = "mixed suites have unresolved feature ownership; those features were omitted and unused-definition and static overlap findings are disabled".to_owned();
        if config.require_features {
            diagnostics.errors.push(message);
        } else {
            diagnostics.warnings.push(message);
        }
    }
    let mut extraction_config = config.clone();
    extraction_config.require_definitions = false;
    let mut corpora = Vec::with_capacity(2);
    for owner in [FeatureOwner::Conventional, FeatureOwner::Framework] {
        let conventional = owner == FeatureOwner::Conventional;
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
        let scoped = discovery::DiscoveredFiles {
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
        };
        let mut extracted = extract_corpus(
            &extraction_config,
            &scoped,
            changed_files,
            diagnostics,
            feature_budget,
        );
        let missing_features = !unresolved && scoped.features.is_empty();
        if missing_features {
            let scope = if conventional {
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
        corpora.push(extracted);
    }
    if config.require_definitions && corpora.iter().all(|corpus| corpus.definitions.is_empty()) {
        diagnostics
            .errors
            .push("definition extraction produced 0 definitions".to_owned());
    }
    corpora
}

/// Analyzes isolated suites within the run's limits and assembles the usual report inputs.
fn analyze_selected_corpora(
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
        let mut next = analyze_corpus(
            &scoped_config,
            corpus,
            diagnostics,
            records.as_deref_mut(),
            unused_limits,
        )?;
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
    if scoped_config.mixed_analysis() {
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
    Ok(result)
}

/// Extracts definitions, then feature steps, into a corpus.
fn extract_corpus(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
) -> ExtractedCorpus {
    let mut corpus = ExtractedCorpus {
        parameter_types: Vec::new(),
        indirect_usage: source_adapter::IndirectStepUsage::default(),
        definitions: Vec::new(),
        feature_steps: Vec::new(),
        excluded_sources: Vec::new(),
        definition_domain: files
            .definitions
            .first()
            .and_then(|file| config.adapters().comparison_domain(file.language)),
        selected_feature_files: files.features.len(),
        definition_files_with_definitions: 0,
        parsed_feature_files: 0,
        feature_files_without_steps: 0,
        feature_ownership_incomplete: false,
        feature_links_omitted: files.feature_links.incomplete(),
        incomplete: files.feature_links.incomplete(),
    };
    extract_definitions(config, files, changed_files, diagnostics, &mut corpus);
    extract_feature_steps(config, files, diagnostics, &mut corpus, feature_budget);
    corpus
}

/// The adapter of a discovered source: discovery selects only languages an adapter of `config`
/// declares.
fn discovered_adapter(
    config: &Config,
    file: &source_adapter::SourceFile,
) -> &'static dyn source_adapter::SourceAdapter {
    config
        .adapters()
        .adapter_for_language(file.language)
        .expect("discovery selects only registered languages")
}

/// Extracts definitions through one shared session that carries discovered edges and gaps.
fn extract_definitions(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
    diagnostics: &mut Diagnostics,
    corpus: &mut ExtractedCorpus,
) {
    if let Some(first) = files.definitions.first() {
        let domain =
            |file: &source_adapter::SourceFile| config.adapters().comparison_domain(file.language);
        let first_domain = domain(first);
        if files
            .definitions
            .iter()
            .any(|file| domain(file) != first_domain)
        {
            corpus.incomplete = true;
            let names = config
                .adapters()
                .domain_names(files.definitions.iter().map(|file| file.language));
            diagnostics.errors.push(format!(
                "{} sources require separate analysis runs with explicit definition and feature roots",
                join_names(&names)
            ));
            return;
        }
    }
    let mut extraction_session = source_adapter::SourceExtractionSession::for_config(config)
        .with_dependencies(&files.dependencies)
        .with_dependency_gaps(&files.dependency_gaps);
    let mut prepared = BTreeSet::new();
    for file in &files.definitions {
        let adapter = discovered_adapter(config, file);
        if prepared.insert(adapter.name()) {
            if let Err(error) = adapter.prepare_session(&files.definitions, &mut extraction_session)
            {
                corpus.incomplete = true;
                diagnostics
                    .errors
                    .push(format!("failed to prepare source evidence: {error:#}"));
                return;
            }
        }
    }
    for file in &files.definitions {
        // Generated bundles, compressed payloads and binary blobs reach here whenever they carry
        // a source extension. They cannot contain an authored definition, so they are excluded
        // before parsing rather than analyzed and discarded.
        let adapter = discovered_adapter(config, file);
        if let Some(excluded) = adapter.inspect_source(file, &config.registrations) {
            // Every one of these signals is a heuristic over file content, not a proof: a NUL
            // byte or an archive header can appear inside an authored comment or string, and
            // minified geometry cannot be told apart from one very long authored line. So the
            // analyzed corpus no longer represents everything discovered, and
            // `--fail-on-incomplete` must fail closed rather than let a duplicate pass the gate.
            corpus.incomplete = true;
            corpus.excluded_sources.push((file.path.clone(), excluded));
            continue;
        }
        match adapter
            .extract_file_with_session(file, &mut extraction_session)
            .with_context(|| format!("failed to analyze {}", file.path.display()))
        {
            Ok(extracted) => {
                if adapter.supports_indirect_usage() {
                    corpus.indirect_usage.extend(extracted.indirect_usage);
                    corpus.incomplete |= corpus.indirect_usage.unknown;
                }
                // An extractor that leaves a declaration unattributed is worded as its adapter.
                let domain = adapter.analysis_policy().domain();
                corpus.parameter_types.extend(
                    extracted
                        .parameter_types
                        .into_iter()
                        .map(|declaration| declaration.defaulting_domain(domain)),
                );
                if !extracted.definitions.is_empty() {
                    corpus.definition_files_with_definitions += 1;
                }
                corpus.definitions.extend(extracted.definitions);
                collect_extraction_diagnostics(
                    config,
                    file,
                    changed_files,
                    extracted.diagnostics,
                    diagnostics,
                    &mut corpus.incomplete,
                );
            }
            // Every discovered source contributes to cross-file definition comparisons, even
            // when changed mode later filters findings. Skipping an unreadable source could turn
            // an incomplete run into a false pass.
            Err(error) => {
                if adapter.supports_indirect_usage() {
                    corpus.indirect_usage.unknown = true;
                    corpus.incomplete = true;
                }
                diagnostics.errors.push(format!("{error:#}"));
            }
        }
    }
    let finalization = extraction_session.finalize(&files.definitions, &mut corpus.definitions);
    collect_finalization(finalization, corpus, diagnostics);
    corpus.definitions.sort_by(|left, right| {
        left.location
            .path
            .cmp(&right.location.path)
            .then(left.location.line.cmp(&right.location.line))
            .then(left.location.column.cmp(&right.location.column))
    });
    report_excluded_sources(config, &corpus.excluded_sources, diagnostics);
    if corpus.definitions.is_empty() {
        let message = if files.definitions.is_empty() {
            "no step definitions were extracted because no definition source files were discovered"
                .to_owned()
        } else {
            format!(
                "definition extraction produced 0 definitions from {} discovered definition source file(s)",
                files.definitions.len()
            )
        };
        if config.require_definitions {
            diagnostics.errors.push(message);
        } else if !files.definitions.is_empty() {
            diagnostics.warnings.push(message);
        }
    }
}

/// Applies the session finalization: uncertainties mark the corpus incomplete, become warnings and
/// recount files with definitions; an error clears every definition, marks the corpus incomplete
/// and is recorded as an error.
fn collect_finalization(
    finalization: Result<source_adapter::SourceFinalization>,
    corpus: &mut ExtractedCorpus,
    diagnostics: &mut Diagnostics,
) {
    match finalization {
        Ok(finalization) => {
            if !finalization.uncertainties.is_empty() {
                corpus.incomplete = true;
                diagnostics.warnings.extend(
                    finalization
                        .uncertainties
                        .into_iter()
                        .map(|item| item.message),
                );
                corpus.definition_files_with_definitions = corpus
                    .definitions
                    .iter()
                    .map(|definition| &definition.location.path)
                    .collect::<BTreeSet<_>>()
                    .len();
            }
        }
        Err(error) => {
            corpus.incomplete = true;
            corpus.definitions.clear();
            corpus.definition_files_with_definitions = 0;
            diagnostics
                .errors
                .push(format!("failed to finalize source evidence: {error:#}"));
        }
    }
}

/// Maximum excluded paths named individually before the warning summarizes the remainder.
const MAX_LISTED_EXCLUDED_SOURCES: usize = 10;

/// Records excluded sources as a warning so an exclusion is never silent.
///
/// The exclusion is a heuristic over file content, so a reader has to be able to see which files
/// it removed and why. It stays a warning rather than an error because generated output in a
/// repository is ordinary and must not fail an otherwise clean run.
fn report_excluded_sources(
    config: &Config,
    excluded: &[(PathBuf, source_adapter::SourceExclusion)],
    diagnostics: &mut Diagnostics,
) {
    if excluded.is_empty() {
        return;
    }
    let listed = excluded
        .iter()
        .take(MAX_LISTED_EXCLUDED_SOURCES)
        .map(|(path, reason)| {
            let relative = path
                .strip_prefix(&config.root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            format!("{relative} ({})", reason.as_str())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let remainder = excluded.len().saturating_sub(MAX_LISTED_EXCLUDED_SOURCES);
    let suffix = if remainder == 0 {
        String::new()
    } else {
        format!(", and {remainder} more")
    };
    diagnostics.warnings.push(format!(
        "excluded {} discovered definition source file(s) as generated or non-source content: {listed}{suffix}",
        excluded.len()
    ));
}

/// Routes one file's extraction diagnostics. Completeness kinds mark the corpus incomplete;
/// error-level diagnostics are errors; unparseable warnings become errors under
/// `fail_on_unparseable`; other warnings from unchanged files in changed mode are dropped unless
/// they affect completeness.
fn collect_extraction_diagnostics(
    config: &Config,
    file: &source_adapter::SourceFile,
    changed_files: &Option<BTreeSet<PathBuf>>,
    extracted: Vec<source_adapter::ExtractionDiagnostic>,
    diagnostics: &mut Diagnostics,
    corpus_incomplete: &mut bool,
) {
    let changed_or_full_run = changed_files
        .as_ref()
        .is_none_or(|changed| changed.contains(&file.path));
    for diagnostic in extracted {
        let message = format!(
            "{}: {}",
            diagnostic.location.display(&config.root),
            diagnostic.message
        );
        let completeness = source_adapter::is_completeness_diagnostic(&diagnostic);
        let unparseable = source_adapter::is_unparseable_diagnostic(&diagnostic);
        // An unresolved registration import — or a file that could not be parsed — hides every
        // definition it would have introduced, so the corpus is incomplete regardless of which
        // files changed.
        *corpus_incomplete |= completeness;
        match diagnostic.level {
            // An unparseable file is tolerated by default: its error-recovered definitions still
            // contribute and the corpus is marked incomplete above. `--fail-on-unparseable`
            // restores the hard stop without also failing on other kinds of incompleteness.
            ExtractionDiagnosticLevel::Warning if unparseable && config.fail_on_unparseable => {
                diagnostics.errors.push(message);
            }
            ExtractionDiagnosticLevel::Warning if changed_or_full_run || completeness => {
                diagnostics.warnings.push(message);
            }
            ExtractionDiagnosticLevel::Warning => {}
            // Extraction errors can mean definitions were omitted. They remain fatal for
            // unchanged files because those definitions still participate in changed-file pairs.
            ExtractionDiagnosticLevel::Error => diagnostics.errors.push(message),
        }
    }
}

/// Parses each feature file; a parse failure is an error and marks the corpus incomplete, as does
/// a Gherkin Markdown file with no steps (a warning). Unparsed files add an error under
/// `require_features`, else a warning when definitions exist. Steps are sorted by location.
fn extract_feature_steps(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
    corpus: &mut ExtractedCorpus,
    budget: &mut gherkin::FeatureStepBudget,
) {
    for file in &files.features {
        let steps = if file.symlink {
            use crate::contained_read::{Contained, LINK_REMEDY};
            let root = files.feature_links.read_root(&config.root);
            Contained::new(root, LINK_REMEDY)
                .read_utf8(
                    &file.path,
                    "feature file",
                    crate::resource_limits::MAX_PROJECT_INPUT_BYTES,
                )
                .and_then(|source| {
                    gherkin::extract_with_budget(&source, &file.path, file.format, budget)
                })
        } else {
            gherkin::extract_file_with_budget(&file.path, file.format, budget)
        };
        match steps {
            Ok(extracted) => {
                corpus.parsed_feature_files += 1;
                if extracted.is_empty()
                    && file.format == crate::gherkin::FeatureFormat::GherkinMarkdown
                {
                    corpus.feature_files_without_steps += 1;
                    corpus.incomplete = true;
                    let display = file
                        .path
                        .strip_prefix(&config.root)
                        .unwrap_or(&file.path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    diagnostics.warnings.push(format!(
                        "Gherkin Markdown file {display} parsed successfully but produced 0 feature steps; unused-definition findings are disabled for this incomplete corpus"
                    ));
                } else {
                    corpus.feature_steps.extend(extracted);
                }
            }
            // Changed definitions still depend on the full feature corpus for usage and ambiguity.
            Err(error) => {
                corpus.incomplete = true;
                diagnostics.errors.push(format!("{error:#}"));
            }
        }
    }
    if !files.features.is_empty() && corpus.parsed_feature_files < files.features.len() {
        let message = if corpus.parsed_feature_files == 0 {
            "no discovered feature file was parsed successfully; unused-definition findings are disabled for this incomplete corpus".to_owned()
        } else {
            format!(
                "{} discovered feature file(s) could not be parsed; unused-definition findings are disabled for this incomplete corpus",
                files.features.len() - corpus.parsed_feature_files
            )
        };
        if config.require_features {
            diagnostics.errors.push(message);
        } else if !files.definitions.is_empty() {
            diagnostics.warnings.push(message);
        }
    }
    corpus.feature_steps.sort_by(|left, right| {
        left.location
            .path
            .cmp(&right.location.path)
            .then(left.location.line.cmp(&right.location.line))
            .then(left.location.column.cmp(&right.location.column))
    });
}

/// Merges parameter-type declarations with configured patterns (their diagnostics mark the corpus
/// incomplete), analyzes the corpus and warns on unmatched suppressions. Under
/// `fail_on_incomplete`, analysis gaps and an incomplete corpus are errors; otherwise analysis
/// gaps are warnings. Analysis failures are returned.
fn analyze_corpus(
    config: &Config,
    extracted: ExtractedCorpus,
    diagnostics: &mut Diagnostics,
    records: Option<&mut PairRecords>,
    unused_limits: (usize, usize),
) -> Result<AnalyzedCorpus> {
    let ExtractedCorpus {
        parameter_types,
        indirect_usage,
        definitions,
        feature_steps,
        // Reported during extraction; analysis works only from what survived exclusion.
        excluded_sources: _,
        definition_domain: _,
        selected_feature_files,
        definition_files_with_definitions,
        parsed_feature_files,
        feature_files_without_steps,
        feature_ownership_incomplete,
        feature_links_omitted,
        incomplete: mut corpus_incomplete,
    } = extracted;
    let mut effective_config = config.clone();
    let (patterns, type_diagnostics) =
        analysis::merge_parameter_types(parameter_types, &config.parameter_types);
    effective_config.parameter_types = patterns;
    if feature_ownership_incomplete || feature_links_omitted {
        // Omitted steps can exercise an overlap, but cannot invalidate a proven ambiguity.
        effective_config
            .rules
            .insert(Rule::OverlappingMatcher, Severity::Off);
    }
    corpus_incomplete |= !type_diagnostics.is_empty();
    diagnostics.warnings.extend(type_diagnostics);
    let config = &effective_config;
    // A missing or unreadable feature corpus cannot establish that a definition is unused.
    // A Markdown conversion can parse successfully while losing every step.
    let evaluate_unused = !feature_ownership_incomplete
        && !feature_links_omitted
        && selected_feature_files > 0
        && parsed_feature_files == selected_feature_files
        && feature_files_without_steps == 0;
    let analyzed = analysis::analyze_for_cli(
        &indirect_usage,
        definitions,
        feature_steps,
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
    let run_incomplete = corpus_incomplete || !analysis.incomplete.is_empty();
    if config.fail_on_incomplete {
        diagnostics.errors.extend(analysis.incomplete);
        if corpus_incomplete {
            diagnostics.errors.push(
                "input extraction did not fully represent every discovered definition or feature file, so the analyzed corpus is incomplete".to_owned(),
            );
        }
    } else {
        diagnostics.warnings.extend(analysis.incomplete);
    }
    Ok(AnalyzedCorpus {
        result: analysis.result,
        census,
        definition_files_with_definitions,
        parsed_feature_files,
        feature_files_without_steps,
        corpus_incomplete,
        run_incomplete,
        mixed: config.mixed_analysis(),
    })
}

/// Reports suppressions that select no definition in the complete set of analyzed scopes.
fn report_unmatched_suppressions(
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
fn reference_skips_current_suite(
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
fn validate_mixed_reference_scopes(
    revision: &str,
    conventional_domain: Option<&source_adapter::DomainSpec>,
    corpora: &[ExtractedCorpus],
    current_definitions: &[crate::model::StepDefinition],
) -> Result<()> {
    for corpus in corpora {
        let Some(domain) = corpus.definition_domain else {
            continue;
        };
        let suite = if conventional_domain == Some(domain) {
            "conventional"
        } else {
            "configured"
        };
        if corpus.selected_feature_files == 0
            && !corpus.definitions.is_empty()
            && !corpus.feature_ownership_incomplete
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
    }
    Ok(())
}

/// Subtracts the findings of a baseline (a Git revision or a baseline file) from the current run.
fn apply_baseline_mode(
    config: &Config,
    options: &CheckOptions,
    analyzed: &mut AnalyzedCorpus,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
    discovery_budget: &discovery::DiscoveryBudget,
) -> Result<Option<modes::BaselineOutcome>> {
    let result = &mut analyzed.result;
    if let Some(revision) = &options.baseline_from_ref {
        let (_snapshot, root) = modes::baseline_snapshot(&config.root, revision)?;
        // Freeze the current policy instead of loading historical rule/config overrides. The
        // baseline revision inherits the run's own strictness rather than being forced strict: an
        // incomplete history (a vendored bundle excluded, an unparseable file, a bounded analysis)
        // still yields a sound subtraction for the findings it did extract, so it is tolerated by
        // default and reported. `--fail-on-incomplete` flows through `base_config` to surface that
        // incompleteness as an error and reject the baseline.
        let base_config = config.with_reference_root(root);
        let files = discovery::discover_regular_files(&base_config, discovery_budget)?;
        if reference_skips_current_suite(config, &base_config, &files, &result.definitions) {
            bail!(
                "baseline revision `{revision}` is incomplete: the reference skipped the conventional source suite. Select it explicitly with --definitions"
            );
        }
        let mut base_diagnostics = discovery_diagnostics(&base_config, &files, &None);
        let extracted = extract_selected_corpora(
            &base_config,
            &files,
            &None,
            &mut base_diagnostics,
            feature_budget,
        );
        if let Some(suite) = &files.mixed_suite {
            validate_mixed_reference_scopes(
                revision,
                base_config
                    .adapters()
                    .comparison_domain(suite.conventional_language),
                &extracted,
                &result.definitions,
            )?;
        }
        let base = analyze_selected_corpora(
            &base_config,
            extracted,
            &mut base_diagnostics,
            None,
            analysis::UNUSED_FINDING_LIMITS,
        )?;
        // A baseline that produced a hard error, or that has definitions but no features to anchor
        // usage, cannot be subtracted at all — those always bail. A baseline that kept no
        // definitions while the current tree has some cannot match any finding, so every current
        // finding would appear new; that bails too, whatever emptied it. When both are empty there
        // is nothing to compare and nothing can appear new, so the run follows the plain-run
        // policy. Soft incompleteness only bails under `--fail-on-incomplete`, which routes through
        // `base_diagnostics.errors` above.
        if !files.definitions.is_empty()
            && base.result.definitions.is_empty()
            && !result.definitions.is_empty()
        {
            bail!(
                "baseline revision `{revision}` is incomplete: it kept no step definitions while the current tree has {}, so no finding could be matched against it: {}",
                result.definitions.len(),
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
        if base.run_incomplete {
            diagnostics.warnings.push(format!(
                "baseline revision `{revision}` is incomplete, so a finding it did not extract may appear as new; pass --fail-on-incomplete to reject an incomplete baseline"
            ));
        }
        let domains = (analyzed.mixed || base.mixed).then(|| {
            (
                modes::BaselineDomains::new(&result.definitions),
                modes::BaselineDomains::new(&base.result.definitions),
            )
        });
        return modes::apply_reference_baseline(
            &mut result.findings,
            &base.result.findings,
            revision,
            domains.as_ref().map(|(live, reference)| (live, reference)),
        )
        .map(Some);
    }
    let Some(path) = &options.baseline else {
        return Ok(None);
    };
    let path = if path.is_absolute() {
        path.clone()
    } else {
        config.root.join(path)
    };
    if options.update_baseline && (analyzed.run_incomplete || !diagnostics.errors.is_empty()) {
        diagnostics.warnings.push(format!(
            "baseline {} was not updated because analysis is incomplete",
            path.display()
        ));
        return Ok(None);
    }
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

/// Writes the selected reports with corpus census and, unless `no_metrics`, timing metrics; the
/// run counts as successful for SARIF only with no errors and a complete run.
fn write_reports(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    analyzed: &AnalyzedCorpus,
    diagnostics: &Diagnostics,
    timings: PhaseTimings,
    report_files: reporters::ReportFiles,
) -> Result<()> {
    let corpus = reporters::CorpusCensus {
        definition_files: files.definitions.len(),
        definition_files_with_definitions: analyzed.definition_files_with_definitions,
        definitions_extracted: analyzed.result.definitions.len(),
        feature_files: files.features.len(),
        feature_files_parsed: analyzed.parsed_feature_files,
        feature_files_without_steps: analyzed.feature_files_without_steps,
        incomplete: analyzed.corpus_incomplete,
    };
    let metrics = reporters::ExecutionMetrics::new(
        files.definitions.len(),
        files.features.len(),
        timings.discovery_ms,
        timings.parsing_ms,
        timings.analysis_ms,
    );
    let report_metadata = reporters::CliReportMetadata {
        corpus: &corpus,
        analysis: &analyzed.census,
        // SARIF consumers treat a successful invocation as proof the tool covered its input.
        execution_successful: diagnostics.errors.is_empty() && !analyzed.run_incomplete,
    };
    let terminal_color = terminal_color_enabled(
        io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").as_deref(),
    );
    let mut stdout = io::stdout().lock();
    reporters::write_cli_reports(
        &analyzed.result,
        config,
        (!config.no_metrics).then_some(&metrics),
        &report_metadata,
        &mut stdout,
        terminal_color,
        report_files,
    )?;
    Ok(())
}

/// Validated `--emit-fingerprints` or `--emit-pairs` destination, published like a report: no link
/// in its path, an absent file reserved empty until the staged records replace it.
struct EmitSink {
    path: PathBuf,
    /// Names the destination in errors.
    label: &'static str,
    output: Option<OutputFile>,
    staged: Option<Staged>,
}

impl EmitSink {
    /// Binds `path`, resolved against the root, without changing an existing file. Fails on a link,
    /// a non-regular file and any file this run writes (each report, `earlier`) or reads back later
    /// (the `--baseline` file).
    fn open(
        config: &Config,
        options: &CheckOptions,
        path: &Path,
        label: &'static str,
        earlier: Option<&Self>,
    ) -> Result<Self> {
        let path = config.root.join(path);
        let output = OutputFile::reserve(&path)
            .with_context(|| format!("failed to write {label} {}", path.display()))?;
        let sink = Self {
            path,
            label,
            output: Some(output),
            staged: None,
        };
        let file = sink
            .output
            .as_ref()
            .and_then(OutputFile::previous)
            .expect("a reserved destination holds its file");
        let written = reporters::REPORT_FILE_NAMES
            .iter()
            .map(|name| config.output_path(name))
            .chain(options.baseline.iter().map(|path| config.root.join(path)))
            .chain(earlier.map(|sink| sink.path.clone()));
        // The destination exists now, so `..`, case-insensitive, normalized and hard-link spellings of
        // a report or baseline not yet written resolve to it by identity.
        for target in written {
            let same = match crate::contained_read::same_file_as(file, &target) {
                Ok(same) => same,
                // An absent target, or one under a file (ENOTDIR), has nothing to overwrite.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    false
                }
                // fail-closed: a target whose identity cannot be read may be this very file.
                Err(error) => bail!(
                    "cannot verify that {} {} is not {}: {error}",
                    sink.label,
                    sink.path.display(),
                    target.display()
                ),
            };
            if same {
                bail!(
                    "{} {} would overwrite {}; choose a different file",
                    sink.label,
                    sink.path.display(),
                    target.display()
                );
            }
        }
        Ok(sink)
    }

    /// Streams the records `fill` writes into a staged file beside the destination, which changes
    /// no destination yet.
    fn fill(mut self, fill: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<Self> {
        let output = self
            .output
            .take()
            .expect("an open sink holds its destination");
        let staged = output
            .stage(fill)
            .with_context(|| format!("failed to write {} {}", self.label, self.path.display()))?;
        self.staged = Some(staged);
        Ok(self)
    }

    /// Replaces the destination's entry with the staged records.
    fn publish(mut self) -> Result<()> {
        let staged = self
            .staged
            .take()
            .expect("a filled sink holds its staged records");
        staged
            .commit()
            .with_context(|| format!("failed to write {} {}", self.label, self.path.display()))
    }
}

/// Whether terminal output uses color: stdout is a TTY and `NO_COLOR` is unset or empty.
fn terminal_color_enabled(is_terminal: bool, no_color: Option<&std::ffi::OsStr>) -> bool {
    is_terminal && !no_color.is_some_and(|value| !value.is_empty())
}

/// Writes `--explain-discovery` output, then warnings and errors, to stderr; writes nothing when
/// none apply.
fn write_diagnostics(
    config: &Config,
    options: &CheckOptions,
    files: &discovery::DiscoveredFiles,
    diagnostics: &Diagnostics,
) -> Result<()> {
    if !options.explain_discovery
        && diagnostics.warnings.is_empty()
        && diagnostics.errors.is_empty()
    {
        return Ok(());
    }
    let mut stderr = io::stderr().lock();
    if options.explain_discovery {
        for detail in discovery_explanations(config, files).iter() {
            write_diagnostic_line(&mut stderr, format_args!("cuke-dedup: {detail}"))?;
        }
    }
    for warning in diagnostics.warnings.iter() {
        write_diagnostic_line(&mut stderr, format_args!("cuke-dedup: warning: {warning}"))?;
    }
    for error in diagnostics.errors.iter() {
        write_diagnostic_line(&mut stderr, format_args!("cuke-dedup: {error}"))?;
    }
    Ok(())
}

/// Collects a bounded prefix of the effective patterns and discovered file explanations.
fn discovery_explanations(
    config: &Config,
    files: &discovery::DiscoveredFiles,
) -> DiagnosticDetails {
    let mut details = DiagnosticDetails::default();
    details.push(format!(
        "feature patterns: {} ({})",
        config.features.join(", "),
        config.feature_pattern_origin
    ));
    let features = files.features.iter().map(|file| {
        let relative = file.path.strip_prefix(&config.root).unwrap_or(&file.path);
        let ownership = match (&files.mixed_suite, file.owner) {
            (_, discovery::FeatureOwner::Unresolved) => " (unresolved suite ownership)",
            (Some(_), discovery::FeatureOwner::Conventional) => " (conventional suite)",
            (Some(_), discovery::FeatureOwner::Framework) => " (configured suite)",
            (None, _) => "",
        };
        format!(
            "feature {} [{}] via {}{ownership}",
            relative.display(),
            file.format.as_str(),
            file.pattern
        )
    });
    let definitions = files.definitions.iter().map(|file| {
        let relative = file.path.strip_prefix(&config.root).unwrap_or(&file.path);
        format!("definition {}", relative.display())
    });
    details.extend(features.chain(definitions));
    details
}

/// Writes one stderr line with repository-derived text escaped, so it stays on that line.
fn write_diagnostic_line(stderr: &mut impl Write, line: std::fmt::Arguments<'_>) -> io::Result<()> {
    writeln!(stderr, "{}", diagnostic_safe(&line.to_string()))
}

/// 2 when any diagnostic error exists; 1 when an active error finding outside the duplication
/// threshold exists, the threshold fails, or new findings exceed `--fail-on-new`; otherwise 0.
fn determine_exit_code(
    config: &Config,
    options: &CheckOptions,
    result: &crate::model::AnalysisResult,
    baseline: Option<modes::BaselineOutcome>,
    diagnostics: &Diagnostics,
) -> Result<i32> {
    if !diagnostics.errors.is_empty() {
        return Ok(2);
    }
    let duplication = DuplicationThreshold::from_result(result, config.threshold);
    let has_non_duplication_errors = result.findings.iter().any(|finding| {
        finding.is_active()
            && finding.severity == Severity::Error
            && !finding.rule.contributes_to_duplication_threshold()
    });
    let new_findings_exceeded = options
        .fail_on_new
        .is_some_and(|limit| baseline.is_some_and(|outcome| outcome.new_findings > limit));
    Ok(i32::from(
        has_non_duplication_errors || !duplication.passed || new_findings_exceeded,
    ))
}

/// Milliseconds elapsed since `started`, with fractional precision.
fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

/// Parses `RULE=SEVERITY` at the first `=`; a missing `=`, unknown rule or unknown severity fails.
fn parse_rule_override(value: &str) -> std::result::Result<(Rule, Severity), String> {
    let (rule, severity) = value
        .split_once('=')
        .ok_or_else(|| "expected RULE=SEVERITY".to_owned())?;
    Ok((rule.parse()?, severity.parse()?))
}

/// Parses an integer greater than zero; zero, negative and non-numeric input are rejected.
fn parse_positive_usize(value: &str) -> std::result::Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| "expected an integer greater than zero".to_owned())
}

#[cfg(test)]
mod tests;
