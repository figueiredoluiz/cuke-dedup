use super::{
    changed_report, checked_stderr, fixture, fixture_git_stdout, init_repository, ruby_report_rows,
    run_on, stage_link, summary, symlink, write, write_framework_suite, READY_FEATURE,
};

/// Empty historical inputs explain new findings without weakening existing extraction refusals.
#[test]
fn reference_empty_definition_history_reports_its_effect() {
    for history in [
        "placeholder",
        "absent",
        "empty",
        "materialized",
        "both-empty",
    ] {
        let directory = empty_definition_history(history);
        let root = directory.path();
        let plain = run_on(root, &["--reporters", "jsonl"]);
        checked_stderr(&plain, i32::from(history != "both-empty"));
        assert_eq!(
            summary(&plain.stdout)["summary"]["definitionsAnalyzed"],
            if history == "both-empty" { 0 } else { 2 }
        );
        for strict in [false, true] {
            assert_empty_definition_reference(root, history, strict);
        }
    }
}

/// Stages a portable index placeholder or ordinary source before adding current duplicates.
fn empty_definition_history(history: &str) -> tempfile::TempDir {
    const STEPS: &str = "Given('ready', () => first());\nGiven('ready', () => second());\n";
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write(root, "control.feature", READY_FEATURE);
    let old_source = match history {
        "placeholder" => Some("target.data"),
        "empty" => Some("// ordinary helper without definitions\n"),
        "materialized" => Some(STEPS),
        _ => None,
    };
    if let Some(source) = old_source {
        write(root, "steps.ts", source);
    }
    init_repository(root);
    if history == "placeholder" {
        fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
        stage_link(root, "steps.ts");
        fixture_git_stdout(root, &["commit", "-qm", "historical link"]);
    }
    if history != "both-empty" {
        write(root, "steps.ts", STEPS);
    }
    directory
}

/// Checks final active findings and diagnostics in ordinary and strict reference modes.
fn assert_empty_definition_reference(root: &std::path::Path, history: &str, strict: bool) {
    let mut args = vec!["--baseline-from-ref", "HEAD", "--reporters", "jsonl"];
    if strict {
        args.push("--fail-on-incomplete");
    }
    let new = !matches!(history, "materialized" | "both-empty");
    let status = if history == "empty" {
        2
    } else {
        i32::from(new)
    };
    let output = run_on(root, &args);
    let stderr = checked_stderr(&output, status);
    if history == "empty" {
        assert!(stderr.contains("kept no step definitions"), "{stderr}");
        return;
    }
    let rows = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<serde_json::Value>()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter()
            .any(|row| row["rule"] == "duplicate-matcher" && row["active"] == true),
        new
    );
    assert_eq!(
        stderr.contains("contributed no step definitions"),
        matches!(history, "placeholder" | "absent"),
        "{history}, strict={strict}: {stderr}"
    );
}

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

/// Only required loads of skipped links affect completeness; selection alone does not.
#[test]
fn feature_symlinks_verify_promoted_ruby_sources() {
    for native in [false, true] {
        for (name, load) in [
            ("project/features/extra.rb", ""),
            ("project/lib/extra.rb", "require_relative '../lib/extra'\n"),
            ("provider/extra.rb", "require 'extra'\n"),
        ] {
            for selection in ["promoted", "explicit", "ignored", "unselected"] {
                if load.is_empty() || matches!(selection, "promoted" | "explicit") {
                    assert_promoted_ruby_source(name, load, native, selection);
                }
            }
        }
    }
}

/// Builds native and indexed sources through promotion, selection or a required dependency.
fn assert_promoted_ruby_source(name: &str, load: &str, native: bool, selection: &str) {
    let dir = if native {
        let Some(dir) = fixture() else { return };
        dir
    } else {
        tempfile::tempdir().unwrap()
    };
    let root = dir.path();
    let project = root.join("project");
    write(&project, "features/login.feature", READY_FEATURE);
    write(root, name, "Given('ready') { extra }\n");
    let args = promoted_source_args(&project, name, selection);
    if native {
        write(root, "shared-source.txt", "Given('ready') { extra }\n");
        std::fs::remove_file(root.join(name)).unwrap();
        symlink(root.join("shared-source.txt"), root.join(name)).unwrap();
    }
    init_repository(root);
    if !native {
        fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
        stage_link(root, name);
    }
    write(
        &project,
        "features/steps.rb",
        &format!("{load}Given('ready') {{ work }}\n"),
    );
    for replacement in [false, true] {
        assert_promoted_source_replacement(
            root,
            &project,
            name,
            load,
            &args,
            replacement,
            !matches!(selection, "ignored" | "unselected"),
        );
    }
}

/// Keeps explicit, ignored and dependency-only sources distinct from default promotion.
fn promoted_source_args(
    project: &std::path::Path,
    name: &str,
    selection: &str,
) -> Vec<&'static str> {
    let mut args = vec![
        "--changed-since",
        "HEAD",
        "--reporters",
        "jsonl",
        "--fail-on-incomplete",
    ];
    match selection {
        "explicit" => args.extend(["--definitions", "features/**/*.rb"]),
        "unselected" => args.extend(["--definitions", "features/steps.rb"]),
        "ignored" => write(project, ".ignore", "extra.rb\n"),
        "promoted" => {}
        _ => panic!("unsupported fixture selection: {selection}"),
    }
    if name.starts_with("provider/") {
        write(
            project,
            ".cuke-dedup.json",
            r#"{"ruby":{"loadPaths":["../provider"]}}"#,
        );
        args.extend(["--config", ".cuke-dedup.json"]);
    }
    args
}

/// A materialized eligible source restores definitions while a required omitted load stays incomplete.
fn assert_promoted_source_replacement(
    root: &std::path::Path,
    project: &std::path::Path,
    name: &str,
    load: &str,
    args: &[&str],
    replacement: bool,
    selected: bool,
) {
    if replacement {
        if root.join(name).is_symlink() {
            std::fs::remove_file(root.join(name)).unwrap();
        }
        write(root, name, "Given('ready') { other }\n");
    }
    let output = run_on(project, args);
    let gap = !replacement && !load.is_empty();
    let finding = replacement && selected;
    let stderr = checked_stderr(&output, if gap { 2 } else { i32::from(finding) });
    let report = summary(&output.stdout);
    assert_eq!(report["corpus"]["incomplete"], gap, "{name}: {stderr}");
    assert_eq!(
        report["summary"]["definitionsAnalyzed"],
        if finding { 2 } else { 1 },
        "{name}: {stderr}"
    );
    assert_eq!(
        report["summary"]["byRule"]["duplicate-matcher"] == 1,
        finding,
        "{name}: {stderr}"
    );
}

/// Reuses the nested Ruby controls from the root integration evidence target.
pub(super) fn ruby_index_contracts() {
    feature_symlinks_diagnose_mixed_comparisons();
    feature_symlinks_verify_promoted_ruby_sources();
}
