use super::{
    checked_stderr, fixture, fixture_git_stdout, init_repository, ruby_report_rows, run_on,
    stage_link, summary, symlink, write, write_framework_suite, READY_FEATURE,
};

/// Strict feature validation applies to the proven conventional suite independently.
#[test]
fn feature_symlinks_require_features_in_each_mixed_suite() {
    let Some(dir) = fixture() else { return };
    let root = dir.path();
    write_framework_suite(root);
    write(
        root,
        "features/steps.rb",
        "Given('ready') { work }\nGiven('ready') { other }\n",
    );
    write(root, "target.txt", READY_FEATURE);
    let alias = root.join("features/ruby.feature");
    for (target, explicitly_selected, expected_status, expected_steps, expected_diagnostic) in [
        (
            "../missing",
            true,
            2,
            1,
            Some("conventional suite has no discovered feature files"),
        ),
        ("../target.txt", false, 1, 2, None),
        (
            "../target.txt",
            true,
            2,
            1,
            Some("unresolved feature ownership"),
        ),
    ] {
        assert_required_mixed_feature(
            root,
            &alias,
            target,
            explicitly_selected,
            expected_status,
            expected_steps,
            expected_diagnostic,
        );
    }
}

/// Checks each resolved or omitted conventional feature beside a complete framework suite.
fn assert_required_mixed_feature(
    root: &std::path::Path,
    alias: &std::path::Path,
    target: &str,
    explicitly_selected: bool,
    expected_status: i32,
    expected_steps: i32,
    expected_diagnostic: Option<&str>,
) {
    let mut paths = vec!["e2e/**/*.feature"];
    if explicitly_selected {
        paths.push("features/ruby.feature");
    }
    let config = serde_json::json!({"default":{"paths":paths}});
    write(root, "cucumber.json", &config.to_string());
    symlink(target, alias).unwrap();
    let output = run_on(root, &["--require-features", "--reporters", "jsonl"]);
    let stderr = checked_stderr(&output, expected_status);
    for message in [
        "conventional suite has no discovered feature files",
        "unresolved feature ownership",
    ] {
        assert_eq!(
            stderr.contains(message),
            expected_diagnostic == Some(message),
            "{stderr}"
        );
    }
    let report = summary(&output.stdout);
    assert_eq!(report["summary"]["featureStepsAnalyzed"], expected_steps);
    assert_eq!(report["summary"]["definitionsAnalyzed"], 3);
    assert_eq!(report["corpus"]["incomplete"], expected_status == 2);
    let findings = ruby_report_rows(&output.stdout);
    assert!(
        findings
            .iter()
            .any(|row| row["rule"] == "duplicate-matcher"),
        "{findings:?}"
    );
    std::fs::remove_file(alias).unwrap();
}

/// A selected conventional path keeps its definition-only evidence after its target is omitted.
#[test]
fn feature_symlinks_selected_omissions_preserve_definition_findings() {
    for mixed in [false, true] {
        let Some(dir) = fixture() else { return };
        let root = dir.path();
        configure_selected_omission(root, mixed);
        let result = run_on(root, &["--reporters", "jsonl"]);
        let stderr = checked_stderr(&result, 1);
        let report = summary(&result.stdout);
        assert_eq!(
            report["summary"]["definitionsAnalyzed"],
            if mixed { 4 } else { 3 },
            "{stderr}"
        );
        assert_eq!(
            report["summary"]["featureStepsAnalyzed"],
            u8::from(mixed),
            "{stderr}"
        );
        assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
        let findings = ruby_report_rows(&result.stdout);
        assert!(
            findings
                .iter()
                .any(|row| row["rule"] == "duplicate-matcher"),
            "{findings:?}"
        );
        assert!(
            findings
                .iter()
                .all(|row| row["rule"] != "unused-definition"),
            "{findings:?}"
        );
    }
}

/// Sets the same omitted Ruby feature in standalone and mixed suite configurations.
fn configure_selected_omission(root: &std::path::Path, mixed: bool) {
    write(
        root,
        "features/steps.rb",
        "Given('ruby') { work }\nGiven('ruby') { other }\nGiven('unused') { work }\n",
    );
    symlink("missing", root.join("features/login.feature")).unwrap();
    if mixed {
        write(root, "e2e/control.feature", READY_FEATURE);
        write(
            root,
            "steps.js",
            "import { Given } from '@cucumber/cucumber'; Given('ready', () => work());",
        );
    }
    let configured = if mixed {
        vec!["e2e/**/*.feature", "features/login.feature"]
    } else {
        vec!["features/login.feature"]
    };
    write(
        root,
        "cucumber.json",
        &serde_json::json!({"default":{"paths":configured}}).to_string(),
    );
}

/// Baselines retain current selection while changed mode preserves its native link policy.
#[test]
fn feature_symlinks_preserve_git_comparison_discovery() {
    let Some(dir) = fixture() else { return };
    let root = dir.path();
    write(root, "control.feature", READY_FEATURE);
    write(root, "linked-target.txt", READY_FEATURE);
    write(root, "placeholder.feature", READY_FEATURE);
    init_repository(root);
    symlink("linked-target.txt", root.join("native.feature")).unwrap();
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    stage_link(root, "placeholder.feature");
    let index = std::fs::read(root.join(".git/index")).unwrap();
    for mut args in [
        vec!["--changed-since", "HEAD"],
        vec!["--baseline-from-ref", "HEAD"],
        vec!["--changed-since", "HEAD", "--baseline-from-ref", "HEAD"],
    ] {
        assert_git_comparison_mode(root, &index, &mut args);
    }
    for mode in ["--changed-since", "--baseline-from-ref"] {
        let result = run_on(root, &[mode, "HEAD", "--fail-on-external-feature-symlinks"]);
        let stderr = checked_stderr(&result, 2);
        assert!(
            stderr.contains("--fail-on-external-feature-symlinks"),
            "{stderr}"
        );
    }
}

/// Keeps native live selection independent of adding a historical baseline.
fn assert_git_comparison_mode(root: &std::path::Path, index: &[u8], args: &mut Vec<&str>) {
    let changed = args.contains(&"--changed-since");
    args.extend([
        "--reporters",
        "jsonl",
        "--explain-discovery",
        "--no-metrics",
    ]);
    let result = run_on(root, args);
    let stderr = checked_stderr(&result, 0);
    let report = summary(&result.stdout);
    let native_compared = changed && cfg!(target_os = "linux");
    assert_eq!(
        stderr.contains("feature placeholder.feature"),
        !changed,
        "{stderr}"
    );
    assert_eq!(
        stderr.contains("skipped 2 feature symlink(s)"),
        changed && !native_compared,
        "{stderr}"
    );
    assert_eq!(
        stderr.contains("skipped 1 feature symlink(s)"),
        native_compared,
        "{stderr}"
    );
    assert_eq!(
        stderr.contains("feature native.feature"),
        !changed || native_compared,
        "{stderr}"
    );
    assert_eq!(
        report["summary"]["featureStepsAnalyzed"],
        if !changed {
            3
        } else if native_compared {
            2
        } else {
            1
        },
        "{stderr}"
    );
    assert_eq!(report["corpus"]["incomplete"], changed, "{stderr}");
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
}

/// Git comparison only verifies a placeholder when discovery actually selects its path.
#[cfg(unix)]
#[test]
fn feature_symlinks_compare_only_selected_placeholders() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    if !prepare_selected_placeholders(root) {
        return;
    }
    let args = [
        "--changed-since",
        "HEAD",
        "--reporters",
        "jsonl",
        "--features",
    ];
    let ignored = run_on(
        root,
        &[&args[..], &["*.feature", "--exclude", "checked.feature"]].concat(),
    );
    let stderr = checked_stderr(&ignored, 0);
    let report = summary(&ignored.stdout);
    assert_eq!(report["summary"]["featureStepsAnalyzed"], 1, "{stderr}");
    assert_eq!(report["corpus"]["incomplete"], false, "{stderr}");
    let selected = run_on(root, &[&args[..], &["*.feature"]].concat());
    let stderr = checked_stderr(&selected, 2);
    assert!(
        stderr.contains("Git index link") && stderr.contains("checked.feature"),
        "{stderr}"
    );
}

/// Creates denied indexed placeholders, or skips when the fixture has privileged reads.
#[cfg(unix)]
fn prepare_selected_placeholders(root: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    write(root, "control.feature", READY_FEATURE);
    write(root, ".ignore", "ignored.feature\n");
    let paths = [
        "shortcut.txt",
        "ignored.feature",
        "checked.feature",
        "skipped.rb",
    ];
    for name in paths {
        write(root, name, "some target");
    }
    init_repository(root);
    fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
    for name in paths {
        stage_link(root, name);
        std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o0)).unwrap();
    }
    let privilege_probe = std::fs::File::open(root.join("checked.feature"));
    if privilege_probe.is_ok() {
        eprintln!("Fixture filesystem grants privileged reads");
        return false;
    }
    assert_eq!(
        privilege_probe.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    true
}

/// Reuses the nested Ruby controls from the root integration evidence target.
pub(super) fn ruby_comparison_contracts() {
    feature_symlinks_require_features_in_each_mixed_suite();
    feature_symlinks_selected_omissions_preserve_definition_findings();
    feature_symlinks_preserve_git_comparison_discovery();
}
