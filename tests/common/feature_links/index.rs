use super::{
    changed_report, checked_stderr, fixture, fixture_git_stdout, init_repository, ruby_report_rows,
    run_on, stage_link, summary, symlink, write, write_framework_suite, READY_FEATURE,
};

/// Native case-only renames preserve the placeholder, while distinct spellings stay independent.
#[test]
fn feature_symlinks_comparison_respects_native_placeholder_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "control.feature", READY_FEATURE);
    write(root, "login.feature", READY_FEATURE);
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "login.feature");
    let alternate_exists = root.join("Login.feature").exists();
    std::fs::rename(root.join("login.feature"), root.join("rename-temp")).unwrap();
    std::fs::rename(root.join("rename-temp"), root.join("Login.feature")).unwrap();
    let (report, stderr) = changed_report(root);
    assert_eq!(
        report["summary"]["featureStepsAnalyzed"],
        if alternate_exists { 1 } else { 2 },
        "{stderr}"
    );
    assert_eq!(report["corpus"]["incomplete"], alternate_exists, "{stderr}");
    assert_eq!(
        stderr.contains("including Login.feature"),
        alternate_exists,
        "{stderr}"
    );
    if !alternate_exists {
        std::fs::hard_link(root.join("Login.feature"), root.join("login.feature")).unwrap();
        let (report, stderr) = changed_report(root);
        assert_eq!(report["summary"]["featureStepsAnalyzed"], 2, "{stderr}");
        assert!(stderr.contains("including login.feature"), "{stderr}");
    }
}

/// Live mixed comparison admits a native alias while retaining the contrary no-alias case.
#[test]
fn feature_symlinks_diagnose_mixed_comparisons() {
    let Some(dir) = fixture() else { return };
    let root = dir.path();
    write_framework_suite(root);
    write(root, "features/steps.rb", "Given('ready') { work }");
    write(root, "shared/source", READY_FEATURE);
    write(
        root,
        "cucumber.json",
        r#"{"default":{"paths":["e2e/**/*.feature"]}}"#,
    );
    init_repository(root);
    write(root, "features/new.rb", "Given('ready') { other_work }");
    for alias_present in [false, true] {
        assert_mixed_comparison(root, alias_present);
    }

    // A placeholder alone cannot activate the Ruby suite or transfer its omissions.
    std::fs::remove_file(root.join("features/new.rb")).unwrap();
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "features/steps.rb");
    let (report, stderr) = changed_report(root);
    assert_eq!(report["summary"]["definitionsAnalyzed"], 1, "{stderr}");
    assert_eq!(report["summary"]["featureStepsAnalyzed"], 1, "{stderr}");
    assert_eq!(report["corpus"]["incomplete"], false, "{stderr}");
}

/// Checks final findings, steps and completeness for the native and omitted alias policies.
fn assert_mixed_comparison(root: &std::path::Path, alias_present: bool) {
    if alias_present {
        symlink("../shared/source", root.join("features/alias.feature")).unwrap();
    }
    let run = run_on(
        root,
        &[
            "--changed-since",
            "HEAD",
            "--fail-on-incomplete",
            "--reporters",
            "jsonl",
            "--explain-discovery",
        ],
    );
    let native = alias_present && cfg!(target_os = "linux");
    let stderr = checked_stderr(
        &run,
        if alias_present && !native {
            2
        } else {
            i32::from(native)
        },
    );
    let report = summary(&run.stdout);
    assert_eq!(
        report["summary"]["featureStepsAnalyzed"],
        if native { 2 } else { 1 },
        "{stderr}"
    );
    assert_eq!(
        report["corpus"]["incomplete"],
        alias_present && !native,
        "{stderr}"
    );
    let rows = ruby_report_rows(&run.stdout);
    assert_eq!(
        rows.iter().any(|row| row["rule"] == "duplicate-matcher"),
        alias_present,
        "{stderr} {rows:?}"
    );
    assert!(
        rows.iter().all(|row| row["rule"] != "unused-definition"),
        "{stderr} {rows:?}"
    );
    assert_mixed_diagnostics(&stderr, alias_present, native);
}

/// Distinguishes admitted native aliases from the existing platform omission.
fn assert_mixed_diagnostics(stderr: &str, alias_present: bool, native: bool) {
    if native {
        assert!(
            stderr.contains("feature features/alias.feature"),
            "{stderr}"
        );
    }
    assert_eq!(
        stderr.contains("feature symlink(s) in --changed-since mode"),
        alias_present && !native,
        "{stderr}"
    );
}

/// The index describes the staged kind. Live bytes distinguish a placeholder from a replacement.
#[test]
fn feature_symlinks_check_live_bytes_in_each_index_layout() {
    for layout in ["--no-split-index", "--split-index"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "control.feature", READY_FEATURE);
        let target = "a".repeat(READY_FEATURE.len());
        write(root, "alias.feature", &target);
        init_repository(root);
        fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
        stage_link(root, "alias.feature");
        fixture_git_stdout(root, &["update-index", layout]);
        for (content, omitted) in [
            (target.as_str(), true),
            (READY_FEATURE, false),
            (&format!("{READY_FEATURE}\n"), false),
        ] {
            write(root, "alias.feature", content);
            let (report, stderr) = changed_report(root);
            assert_eq!(
                report["summary"]["featureStepsAnalyzed"],
                if omitted { 1 } else { 2 },
                "{stderr}"
            );
            assert_eq!(report["corpus"]["incomplete"], omitted, "{stderr}");
            assert_eq!(
                stderr.contains("including alias.feature"),
                omitted,
                "{stderr}"
            );
        }
    }
}

/// Only real Ruby sources may supply definitions through suite promotion or dependency loading.
#[test]
fn feature_symlinks_verify_promoted_ruby_sources() {
    for (name, load) in [
        ("project/features/extra.rb", ""),
        ("project/lib/extra.rb", "require_relative '../lib/extra'\n"),
        ("provider/extra.rb", "require 'extra'\n"),
    ] {
        assert_promoted_ruby_source(name, load);
    }
}

/// Builds a source through conventional promotion or an explicit dependency load.
fn assert_promoted_ruby_source(name: &str, load: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let project = root.join("project");
    write(&project, "features/login.feature", READY_FEATURE);
    write(root, name, "Given('ready') { extra }\n");
    let mut args = vec![
        "--changed-since",
        "HEAD",
        "--reporters",
        "jsonl",
        "--fail-on-incomplete",
    ];
    if name.starts_with("provider/") {
        write(
            &project,
            ".cuke-dedup.json",
            r#"{"ruby":{"loadPaths":["../provider"]}}"#,
        );
        args.extend(["--config", ".cuke-dedup.json"]);
    }
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, name);
    write(
        &project,
        "features/steps.rb",
        &format!("{load}Given('ready') {{ work }}\n"),
    );
    for replacement in [false, true] {
        assert_promoted_source_replacement(root, &project, name, load, &args, replacement);
    }
}

/// A materialized source restores definitions while a placeholder keeps its prior gap.
fn assert_promoted_source_replacement(
    root: &std::path::Path,
    project: &std::path::Path,
    name: &str,
    load: &str,
    args: &[&str],
    replacement: bool,
) {
    if replacement {
        write(root, name, "Given('ready') { other }\n");
    }
    let output = run_on(project, args);
    let gap = !replacement && !load.is_empty();
    let stderr = checked_stderr(&output, if gap { 2 } else { i32::from(replacement) });
    let report = summary(&output.stdout);
    assert_eq!(report["corpus"]["incomplete"], gap, "{name}: {stderr}");
    assert_eq!(
        report["summary"]["definitionsAnalyzed"],
        if replacement { 2 } else { 1 },
        "{name}: {stderr}"
    );
    assert_eq!(
        report["summary"]["byRule"]["duplicate-matcher"] == 1,
        replacement,
        "{name}: {stderr}"
    );
}
