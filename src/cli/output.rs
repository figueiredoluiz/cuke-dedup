use super::{
    bail, diagnostic_safe, discovery, io, modes, reporters, AnalyzedCorpus, CheckOptions, Config,
    Context, DiagnosticDetails, Diagnostics, DuplicationThreshold, Instant, IsTerminal, OutputFile,
    Path, PathBuf, PhaseTimings, Result, Severity, Staged, Write,
};

#[cfg(test)]
mod tests;

/// Writes the selected reports with corpus census and, unless `no_metrics`, timing metrics; the
/// run counts as successful for SARIF only with no errors and a complete run.
pub(super) fn write_reports(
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
pub(super) struct EmitSink {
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
    pub(super) fn open(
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
        sink.reject_existing_alias(config, options, earlier)?;
        Ok(sink)
    }

    /// Rejects an output destination that aliases any report, baseline, or earlier emitted file.
    fn reject_existing_alias(
        &self,
        config: &Config,
        options: &CheckOptions,
        earlier: Option<&Self>,
    ) -> Result<()> {
        let file = self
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
                    self.label,
                    self.path.display(),
                    target.display()
                ),
            };
            if same {
                bail!(
                    "{} {} would overwrite {}; choose a different file",
                    self.label,
                    self.path.display(),
                    target.display()
                );
            }
        }
        Ok(())
    }

    /// Streams the records `fill` writes into a staged file beside the destination, which changes
    /// no destination yet.
    pub(super) fn fill(mut self, fill: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<Self> {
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
    pub(super) fn publish(mut self) -> Result<()> {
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
pub(super) fn terminal_color_enabled(
    is_terminal: bool,
    no_color: Option<&std::ffi::OsStr>,
) -> bool {
    is_terminal && !no_color.is_some_and(|value| !value.is_empty())
}

/// Writes `--explain-discovery` output, then warnings and errors, to stderr; writes nothing when
/// none apply.
pub(super) fn write_diagnostics(
    config: &Config,
    options: &CheckOptions,
    files: &discovery::DiscoveredFiles,
    diagnostics: &Diagnostics,
) -> Result<()> {
    if !needs_diagnostics(options, diagnostics) {
        return Ok(());
    }
    let mut stderr = io::stderr().lock();
    write_explanations(&mut stderr, config, options, files)?;
    for warning in diagnostics.warnings.iter() {
        write_diagnostic_line(&mut stderr, format_args!("cuke-dedup: warning: {warning}"))?;
    }
    for error in diagnostics.errors.iter() {
        write_diagnostic_line(&mut stderr, format_args!("cuke-dedup: {error}"))?;
    }
    Ok(())
}

/// Whether there is any requested discovery explanation, warning, or error to print.
fn needs_diagnostics(options: &CheckOptions, diagnostics: &Diagnostics) -> bool {
    options.explain_discovery || !diagnostics.warnings.is_empty() || !diagnostics.errors.is_empty()
}

/// Writes discovery explanations before the warning and error lists.
fn write_explanations(
    stderr: &mut impl Write,
    config: &Config,
    options: &CheckOptions,
    files: &discovery::DiscoveredFiles,
) -> Result<()> {
    if options.explain_discovery {
        for detail in discovery_explanations(config, files).iter() {
            write_diagnostic_line(stderr, format_args!("cuke-dedup: {detail}"))?;
        }
    }
    Ok(())
}

/// Collects a bounded prefix of the effective patterns and discovered file explanations.
pub(super) fn discovery_explanations(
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
pub(super) fn write_diagnostic_line(
    stderr: &mut impl Write,
    line: std::fmt::Arguments<'_>,
) -> io::Result<()> {
    writeln!(stderr, "{}", diagnostic_safe(&line.to_string()))
}

/// 2 when any diagnostic error exists; 1 when an active error finding outside the duplication
/// threshold exists, the threshold fails, or new findings exceed `--fail-on-new`; otherwise 0.
pub(super) fn determine_exit_code(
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
pub(super) fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}
