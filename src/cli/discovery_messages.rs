use super::{discovery, source_adapter, BTreeSet, CheckOptions, Config, Diagnostics, PathBuf};

/// Seeds diagnostics with config warnings and discovery errors, then warns on unmatched patterns,
/// skipped opt-in sources (when definition globs are set or nothing else was found), automatic
/// discovery finding no sources, and an empty changed set. No feature files is an error under
/// `require_features`, a warning when definitions exist, and silent otherwise.
pub(super) fn discovery_diagnostics(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    changed_files: &Option<BTreeSet<PathBuf>>,
) -> Diagnostics {
    let mut diagnostics = Diagnostics::default();
    diagnostics
        .warnings
        .extend(config.config_warnings.iter().cloned());
    diagnostics.errors.extend(files.errors.iter().cloned());
    report_unmatched_patterns(config, files, &mut diagnostics);
    report_missing_sources(config, files, &mut diagnostics);
    if changed_files.as_ref().is_some_and(BTreeSet::is_empty) {
        diagnostics.warnings.push(
            "--changed-since found no tracked or untracked files; no findings will be reported"
                .to_owned(),
        );
    }
    diagnostics
}

/// Reports explicit discovery patterns that matched no input.
fn report_unmatched_patterns(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
) {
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
}

/// Reports skipped optional sources and required or absent discovered inputs.
fn report_missing_sources(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
) {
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
    report_missing_features(config, files, diagnostics);
}

/// Reports an absent feature corpus using the configured required-input policy.
fn report_missing_features(
    config: &Config,
    files: &discovery::DiscoveredFiles,
    diagnostics: &mut Diagnostics,
) {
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
}

/// Describes selected link omissions with a bounded sample for each reason.
pub(super) fn report_feature_links(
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
