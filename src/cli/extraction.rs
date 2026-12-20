use super::{
    discovery, gherkin, join_names, source_adapter, BTreeSet, Config, Context, Diagnostics,
    ExtractedCorpus, ExtractionDiagnosticLevel, PathBuf, Result,
};
use crate::model::SourceLocation;
use std::cmp::Ordering;

#[cfg(test)]
mod tests;

/// Extracts definitions, then feature steps, into a corpus.
pub(super) fn extract_corpus_checked(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
) -> Result<ExtractedCorpus> {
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
    extract_feature_steps(config, files, diagnostics, &mut corpus, feature_budget)?;
    Ok(corpus)
}

/// Existing extraction controls use a stable route, so any comparison error is a test failure.
#[cfg(test)]
pub(super) fn extract_corpus(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
    diagnostics: &mut Diagnostics,
    feature_budget: &mut gherkin::FeatureStepBudget,
) -> ExtractedCorpus {
    extract_corpus_checked(config, files, changed_files, diagnostics, feature_budget).unwrap()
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
    if reject_mixed_domain(config, files, diagnostics, corpus) {
        return;
    }
    let mut extraction_session = source_adapter::SourceExtractionSession::for_config(config)
        .with_dependencies(&files.dependencies)
        .with_dependency_gaps(&files.dependency_gaps);
    if !prepare_sources(config, files, diagnostics, corpus, &mut extraction_session) {
        return;
    }
    for file in &files.definitions {
        extract_source_file(
            config,
            file,
            changed_files,
            &mut extraction_session,
            diagnostics,
            corpus,
        );
    }
    let finalization = extraction_session.finalize(&files.definitions, &mut corpus.definitions);
    collect_finalization(finalization, corpus, diagnostics);
    corpus
        .definitions
        .sort_by(|left, right| compare_locations(&left.location, &right.location));
    report_excluded_sources(config, &corpus.excluded_sources, diagnostics);
    report_empty_definitions(config, files, corpus, diagnostics);
}

/// Refuses a source set whose adapters cannot share one comparison domain.
fn reject_mixed_domain(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
    corpus: &mut ExtractedCorpus,
) -> bool {
    let Some(first) = files.definitions.first() else {
        return false;
    };
    let domain =
        |file: &source_adapter::SourceFile| config.adapters().comparison_domain(file.language);
    let first_domain = domain(first);
    if files
        .definitions
        .iter()
        .all(|file| domain(file) == first_domain)
    {
        return false;
    }
    corpus.incomplete = true;
    let names = config
        .adapters()
        .domain_names(files.definitions.iter().map(|file| file.language));
    diagnostics.errors.push(format!(
        "{} sources require separate analysis runs with explicit definition and feature roots",
        join_names(&names)
    ));
    true
}

/// Prepares each selected adapter once before any source extraction begins.
fn prepare_sources(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
    corpus: &mut ExtractedCorpus,
    session: &mut source_adapter::SourceExtractionSession,
) -> bool {
    let mut prepared = BTreeSet::new();
    for file in &files.definitions {
        let adapter = discovered_adapter(config, file);
        if prepared.insert(adapter.name()) {
            if let Err(error) = adapter.prepare_session(&files.definitions, session) {
                corpus.incomplete = true;
                diagnostics
                    .errors
                    .push(format!("failed to prepare source evidence: {error:#}"));
                return false;
            }
        }
    }
    true
}

/// Inspects and extracts one source, retaining errors even outside a changed-path filter.
fn extract_source_file(
    config: &Config,
    file: &source_adapter::SourceFile,
    changed_files: &Option<BTreeSet<PathBuf>>,
    session: &mut source_adapter::SourceExtractionSession,
    diagnostics: &mut Diagnostics,
    corpus: &mut ExtractedCorpus,
) {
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
        return;
    }
    match adapter
        .extract_file_with_session(file, session)
        .with_context(|| format!("failed to analyze {}", file.path.display()))
    {
        Ok(extracted) => collect_extracted_file(
            config,
            file,
            changed_files,
            adapter,
            extracted,
            diagnostics,
            corpus,
        ),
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

/// Merges one adapter's definitions, parameter declarations, and completeness diagnostics.
fn collect_extracted_file(
    config: &Config,
    file: &source_adapter::SourceFile,
    changed_files: &Option<BTreeSet<PathBuf>>,
    adapter: &dyn source_adapter::SourceAdapter,
    extracted: source_adapter::Extraction,
    diagnostics: &mut Diagnostics,
    corpus: &mut ExtractedCorpus,
) {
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

/// Reports a missing definition corpus under the configured required-input policy.
fn report_empty_definitions(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    corpus: &ExtractedCorpus,
    diagnostics: &mut Diagnostics,
) {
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
pub(super) fn collect_finalization(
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
pub(super) fn collect_extraction_diagnostics(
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
        match diagnostic_route(
            config,
            diagnostic.level,
            unparseable,
            changed_or_full_run,
            completeness,
        ) {
            DiagnosticRoute::Error => diagnostics.errors.push(message),
            DiagnosticRoute::Warning => diagnostics.warnings.push(message),
            DiagnosticRoute::Omit => {}
        }
    }
}

/// Whether one extraction diagnostic is an error, warning, or changed-file omission.
enum DiagnosticRoute {
    Error,
    Warning,
    Omit,
}

/// Keeps parse failures strict only when requested and always retains completeness warnings.
fn diagnostic_route(
    config: &Config,
    level: ExtractionDiagnosticLevel,
    unparseable: bool,
    changed_or_full_run: bool,
    completeness: bool,
) -> DiagnosticRoute {
    match level {
        // An unparseable file is tolerated by default: its error-recovered definitions still
        // contribute and the corpus is marked incomplete above. `--fail-on-unparseable`
        // restores the hard stop without also failing on other kinds of incompleteness.
        ExtractionDiagnosticLevel::Warning if unparseable && config.fail_on_unparseable => {
            DiagnosticRoute::Error
        }
        ExtractionDiagnosticLevel::Warning if changed_or_full_run || completeness => {
            DiagnosticRoute::Warning
        }
        ExtractionDiagnosticLevel::Warning => DiagnosticRoute::Omit,
        // Extraction errors can mean definitions were omitted. They remain fatal for
        // unchanged files because those definitions still participate in changed-file pairs.
        ExtractionDiagnosticLevel::Error => DiagnosticRoute::Error,
    }
}

/// Parses each feature file; a parse failure marks the corpus incomplete, while a changed
/// comparison chain aborts extraction before a partial report. Steps are sorted by location.
fn extract_feature_steps(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
    corpus: &mut ExtractedCorpus,
    budget: &mut gherkin::FeatureStepBudget,
) -> Result<()> {
    for file in &files.features {
        let comparison_source = comparison_feature_source(config, files, file)?;
        let steps = parse_feature_steps(config, files, file, budget, comparison_source.as_deref());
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
    report_unparsed_feature_files(config, files, corpus, diagnostics);
    corpus
        .feature_steps
        .sort_by(|left, right| compare_locations(&left.location, &right.location));
    Ok(())
}

/// Treats a failed post-discovery comparison read as fatal on the live Linux path.
fn comparison_feature_source(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    file: &discovery::FeatureFile,
) -> Result<Option<String>> {
    #[cfg(target_os = "linux")]
    if file.symlink {
        return files
            .feature_links
            .read_comparison_source(&config.root, &file.path);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (config, files, file);
    Ok(None)
}

/// Keeps definition and feature-step locations in the same stable report order.
fn compare_locations(left: &SourceLocation, right: &SourceLocation) -> Ordering {
    left.path
        .cmp(&right.path)
        .then(left.line.cmp(&right.line))
        .then(left.column.cmp(&right.column))
}

/// Reads a native or contained linked feature and extracts its steps under the shared budget.
fn parse_feature_steps(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    file: &discovery::FeatureFile,
    budget: &mut gherkin::FeatureStepBudget,
    comparison_source: Option<&str>,
) -> Result<Vec<crate::model::FeatureStep>> {
    if let Some(source) = comparison_source {
        gherkin::extract_with_budget(source, &file.path, file.format, budget)
    } else if file.symlink {
        read_feature_link_source(config, files, &file.path).and_then(|source| {
            gherkin::extract_with_budget(&source, &file.path, file.format, budget)
        })
    } else {
        gherkin::extract_file_with_budget(&file.path, file.format, budget)
    }
}

/// Reads an admitted link under the ordinary contained-input policy.
fn read_feature_link_source(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    path: &std::path::Path,
) -> Result<String> {
    use crate::contained_read::{Contained, LINK_REMEDY};
    Contained::new(files.feature_links.read_root(&config.root), LINK_REMEDY).read_utf8(
        path,
        "feature file",
        crate::resource_limits::MAX_PROJECT_INPUT_BYTES,
    )
}

/// Reports discovered features that could not be parsed under the required-input policy.
fn report_unparsed_feature_files(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    corpus: &ExtractedCorpus,
    diagnostics: &mut Diagnostics,
) {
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
}
