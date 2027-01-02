use super::*;

/// Keeps caller-built findings while discarding definitions that carry frontend policy values.
fn dispatch_result(root: &Path) -> AnalysisResult {
    AnalysisResult {
        definitions: Vec::new(),
        ..result(root)
    }
}

/// Each file reporter publishes its own renderer's exact bytes and announces its destination.
#[test]
fn file_dispatch_preserves_renderer_bytes_and_announcements() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = Config::load(directory.path(), ConfigOverrides::default()).unwrap();
    let analysis = dispatch_result(&config.root);
    let context = ReportContext::new(&analysis, &config.root, 100.0);
    for (kind, name, expected) in [
        (
            ReporterKind::Json,
            "cuke-dedup.json",
            render_json(&context).unwrap(),
        ),
        (
            ReporterKind::Html,
            "cuke-dedup.html",
            render_html(&context).unwrap(),
        ),
        (
            ReporterKind::Sarif,
            "cuke-dedup.sarif",
            render_sarif(&context).unwrap(),
        ),
    ] {
        config.reporters = vec![kind];
        let mut output = Vec::new();
        let paths = write_reports(&context, &config, &mut output).unwrap();
        let path = config.output_path(name);
        assert_eq!(paths, vec![path.clone()]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(
            String::from_utf8(output).unwrap(),
            format!(
                "Reports written to:\n  {}\n",
                path.to_string_lossy().replace('\\', "/")
            )
        );
    }
}

struct BrokenOutput;

impl std::io::Write for BrokenOutput {
    /// Supplies a distinctive stream error so an unrelated failure cannot satisfy the test.
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "deliberate report output failure",
        ))
    }

    /// This fixture has no buffered data to flush.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A failed stdout reporter preserves earlier files and prevents later reporter execution.
#[test]
fn stream_failure_preserves_prior_files_and_skips_later_reports() {
    for (before, stream, prior_name, after, later_name) in [
        (
            ReporterKind::Json,
            ReporterKind::Terminal,
            "cuke-dedup.json",
            ReporterKind::Html,
            "cuke-dedup.html",
        ),
        (
            ReporterKind::Html,
            ReporterKind::Jsonl,
            "cuke-dedup.html",
            ReporterKind::Sarif,
            "cuke-dedup.sarif",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut config = Config::load(directory.path(), ConfigOverrides::default()).unwrap();
        config.reporters = vec![before, stream, after];
        let analysis = dispatch_result(&config.root);
        let context = ReportContext::new(&analysis, &config.root, 100.0);
        let error = write_reports(&context, &config, &mut BrokenOutput).unwrap_err();
        let cause = error.downcast_ref::<std::io::Error>().unwrap();
        assert_eq!(cause.kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(cause.to_string(), "deliberate report output failure");
        assert!(config.output_path(prior_name).is_file());
        assert!(!config.output_path(later_name).exists());
    }
}

/// A non-file destination is preserved and its error stops subsequent stdout reporting.
#[test]
fn file_open_failure_names_the_destination_and_stops_dispatch() {
    for (kind, name) in [
        (ReporterKind::Json, "cuke-dedup.json"),
        (ReporterKind::Html, "cuke-dedup.html"),
        (ReporterKind::Sarif, "cuke-dedup.sarif"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut config = Config::load(directory.path(), ConfigOverrides::default()).unwrap();
        config.reporters = vec![kind, ReporterKind::Terminal];
        let analysis = dispatch_result(&config.root);
        let context = ReportContext::new(&analysis, &config.root, 100.0);
        let path = config.output_path(name);
        std::fs::create_dir_all(&path).unwrap();
        let mut output = Vec::new();
        let error = write_reports(&context, &config, &mut output).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("cannot open output file {}", path.display())
        );
        assert!(path.is_dir());
        assert!(output.is_empty());
    }
}

/// A bound directory that disappears must fail with the original format-specific context.
#[cfg(unix)]
#[test]
fn bound_file_failure_preserves_format_context_without_reopening_the_path() {
    for (kind, name, format_name) in [
        (ReporterKind::Json, "cuke-dedup.json", "JSON"),
        (ReporterKind::Html, "cuke-dedup.html", "HTML"),
        (ReporterKind::Sarif, "cuke-dedup.sarif", "SARIF"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut config = Config::load(
            directory.path(),
            ConfigOverrides {
                output: Some(PathBuf::from("reports")),
                ..ConfigOverrides::default()
            },
        )
        .unwrap();
        config.reporters = vec![kind];
        let analysis = dispatch_result(&config.root);
        let context = ReportContext::new(&analysis, &config.root, 100.0);
        let path = config.output_path(name);
        let bound = OutputFile::open(&path, false).unwrap();
        let parent = path.parent().unwrap();
        std::fs::remove_dir(parent).unwrap();
        let files = ReportFiles(std::collections::BTreeMap::from([(name, bound)]));
        let mut output = Vec::new();
        let error =
            write_reports_context(&context, &config, None, &mut output, false, files).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("failed to write {format_name} report {}", path.display())
        );
        assert!(!parent.exists());
        assert!(output.is_empty());
    }
}
