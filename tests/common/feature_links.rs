use super::{fixture_git_stdout, init_repository, ruby_report_rows, run_on, write};
use serde_json::Value;
#[cfg(unix)]
use std::os::unix::fs::{symlink as file_link, symlink as symlink_dir};
#[cfg(windows)]
use std::os::windows::fs::{symlink_dir, symlink_file as file_link};

const READY_FEATURE: &str = "Feature: Good\n  Scenario: One\n    Given ready\n";

/// CreateSymbolicLinkW stores the target as supplied. Assemble its native separators before creation.
fn symlink(
    target: impl AsRef<std::path::Path>,
    link: impl AsRef<std::path::Path>,
) -> std::io::Result<()> {
    let target: std::path::PathBuf = target.as_ref().components().collect();
    file_link(target, link)
}

/// Windows requires Developer Mode or the symbolic-link privilege to construct these fixtures.
fn fixture() -> Option<tempfile::TempDir> {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    {
        let probe = directory.path().join("privilege-probe");
        match symlink("absent", &probe) {
            Ok(()) => std::fs::remove_file(probe).unwrap(),
            Err(error) if error.raw_os_error() == Some(1314) => {
                eprintln!("Windows symbolic-link privilege unavailable");
                return None;
            }
            Err(error) => panic!("could not create symlink fixture: {error}"),
        }
    }
    Some(directory)
}

/// Reads the final JSONL record from the CLI.
fn summary(stdout: &[u8]) -> Value {
    let last = std::str::from_utf8(stdout).unwrap().lines().last().unwrap();
    serde_json::from_str(last).unwrap()
}

/// Checks the CLI exit code and returns diagnostics with portable path separators.
fn checked_stderr(output: &std::process::Output, expected: i32) -> String {
    let text = std::str::from_utf8(&output.stderr)
        .unwrap()
        .replace(std::path::MAIN_SEPARATOR, "/");
    assert_eq!(output.status.code(), Some(expected), "{text}");
    text
}

/// Reads chains of selected files and keeps logical aliases through discovery.
#[test]
fn feature_symlinks_select_only_feature_file_entries() {
    let Some(dir) = fixture() else { return };
    let root = dir.path().join("project");
    write(
        &root,
        "shared/source.txt",
        "Feature: Login\n  Scenario: Session\n    Given a user\n",
    );
    write(&root, "features/steps.rb", "Given('a user') { work }\n");
    write(&root, ".ignore", "ignored.feature\n");
    symlink("../shared/source.txt", root.join("features/inside")).unwrap();
    symlink("inside", root.join("features/login.feature")).unwrap();
    write(
        &root,
        "shared/markdown.txt",
        "# Feature: Markup\n\n## Scenario: Test\n\n- Given a user\n",
    );
    symlink(
        "../shared/markdown.txt",
        root.join("features/notes.feature.md"),
    )
    .unwrap();
    write(&root, "features/control.feature", READY_FEATURE);
    write(
        &root,
        "features/steps.rb",
        "Given('a user') { render_user }\nGiven('ready') { raise unless ready? }\n",
    );
    assert_eq!(
        std::fs::read(root.join("features/login.feature")).unwrap(),
        std::fs::read(root.join("shared/source.txt")).unwrap()
    );
    write(dir.path(), "external", "outside");
    for name in ["features/ignored.feature", "features/unrelated.txt"] {
        symlink(dir.path().join("external"), root.join(name)).unwrap();
    }
    symlink_dir(
        std::path::Path::new("..").join("shared"),
        root.join("features/linked-directory"),
    )
    .unwrap();
    for (extra, expected) in [(vec![], 3), (vec!["--features", "features/*.feature"], 2)] {
        let mut args = vec!["--reporters", "jsonl", "--explain-discovery"];
        args.extend(extra);
        let output = run_on(&root, &args);
        let stderr = checked_stderr(&output, 0);
        let report: Value = summary(&output.stdout);
        assert_eq!(
            report["summary"]["featureStepsAnalyzed"], expected,
            "{stderr}"
        );
        assert_eq!(report["corpus"]["incomplete"], false, "{stderr}");
        assert!(stderr.contains("features/login.feature"), "{stderr}");
        assert!(!stderr.contains("external feature symlink"), "{stderr}");
    }
}

/// Many outside targets produce one actionable diagnostic while ordinary features keep their steps.
#[test]
fn feature_symlinks_aggregate_external_links_and_promote_only_on_request() {
    let Some(dir) = fixture() else { return };
    let root = dir.path().join("project");
    write(
        &root,
        "features/ok.feature",
        "Feature: Login\n  Scenario: Session\n    Given a user\n",
    );
    write(&root, "features/steps.rb", "Given('a user') { work }\n");
    write(
        dir.path(),
        "project-other/private",
        "invalid external content",
    );
    let outside = dir.path().join("project-other");
    write(&outside, "hidden.feature", READY_FEATURE);
    symlink_dir(&outside, root.join("features/dir.feature")).unwrap();
    for (count, example) in [(1, "features/dir.feature"), (13, "features/0.feature")] {
        if count > 1 {
            for i in 0..12 {
                symlink(
                    "../../project-other/private",
                    root.join(format!("features/{i}.feature")),
                )
                .unwrap();
            }
        }
        for (strict, status) in [(false, 0), (true, 2)] {
            let mut args = vec!["--reporters", "jsonl"];
            if strict {
                args.push("--fail-on-external-feature-symlinks");
            }
            let output = run_on(&root, &args);
            let stderr = checked_stderr(&output, status);
            let lines: Vec<_> = stderr
                .lines()
                .filter(|line| line.contains("external feature symlink"))
                .collect();
            assert_eq!(lines.len(), 1, "{stderr}");
            assert_eq!(lines[0].contains("warning:"), !strict, "{stderr}");
            assert!(
                lines[0].contains(&format!("skipped {count} external feature symlink"))
                    && lines[0].contains(example),
                "{stderr}"
            );
            let report: Value = summary(&output.stdout);
            assert_eq!(report["summary"]["featureStepsAnalyzed"], 1);
            assert_eq!(report["corpus"]["incomplete"], true);
        }
    }
}

/// An external link triggers strict mode only under the literal spelling selected on this volume.
/// A suite can share feature files with sibling directories in its verified Git checkout.
#[test]
fn feature_symlinks_use_the_repository_boundary_for_nested_suites() {
    let Some(dir) = fixture() else { return };
    let repo = dir.path().join("repo");
    let suite = repo.join("suite");
    write(
        &repo,
        "shared/login",
        "Feature: Login\n  Scenario: User\n    Given a user\n",
    );
    write(&suite, "features/steps.rb", "Given('a user') { work }\n");
    symlink("../../shared/login", suite.join("features/login.feature")).unwrap();
    init_repository(&repo);
    let output = run_on(
        &suite,
        &[
            "--reporters",
            "jsonl",
            "--fail-on-external-feature-symlinks",
        ],
    );
    let stderr = checked_stderr(&output, 0);
    assert_eq!(
        summary(&output.stdout)["summary"]["featureStepsAnalyzed"],
        1,
        "{stderr}"
    );
    assert!(!stderr.contains("external feature symlink"), "{stderr}");
}

/// Unresolvable links mark the corpus incomplete independently of the external-only flag.
#[test]
fn feature_symlinks_distinguish_unresolved_from_external_targets() {
    let Some(dir) = fixture() else { return };
    let root = dir.path();
    write(
        root,
        "regular.feature",
        "Feature: Login\n  Scenario: User\n    Given a user\n",
    );
    symlink("absent", root.join("broken.feature")).unwrap();
    symlink("cycle.feature", root.join("cycle.feature")).unwrap();
    for (flag, status) in [
        ("--fail-on-external-feature-symlinks", 0),
        ("--fail-on-incomplete", 2),
    ] {
        let output = run_on(root, &["--reporters", "jsonl", flag]);
        let stderr = checked_stderr(&output, status);
        assert!(
            stderr.contains("skipped 2 feature symlink(s) without a readable")
                && stderr.contains("broken.feature"),
            "{stderr}"
        );
        assert_eq!(
            summary(&output.stdout)["summary"]["featureStepsAnalyzed"],
            1
        );
        assert_eq!(summary(&output.stdout)["corpus"]["incomplete"], true);
    }
}

/// Mixed suites keep independent unused-definition evidence when a conventional link is skipped.
#[test]
fn feature_symlinks_rejected_suite_discards_only_provisional_omissions() {
    let Some(dir) = fixture() else { return };
    let root = dir.path().join("repo");
    write(&root, "e2e/good.feature", READY_FEATURE);
    write(
        &root,
        "steps.js",
        "import { Given } from '@cucumber/cucumber'; Given('ready', () => work());",
    );
    write(&root, "features/steps.rb", "Given('ruby') { work }");
    write(dir.path(), "external", READY_FEATURE);
    symlink("../../external", root.join("features/login.feature")).unwrap();
    // pattern-ok: checked_stderr validates each exit code and the success row checks report completeness.
    for (paths, expected) in [
        (vec!["e2e/**/*.feature"], 0),
        (vec!["e2e/**/*.feature", "features/login.feature"], 2),
    ] {
        let config = serde_json::json!({"default":{"paths":paths}});
        write(&root, "cucumber.json", &config.to_string());
        let result = run_on(
            &root,
            &[
                "--fail-on-external-feature-symlinks",
                "--reporters",
                "jsonl",
            ],
        );
        let diagnostics = checked_stderr(&result, expected);
        assert_eq!(
            diagnostics.contains("external feature symlink"),
            expected == 2,
            "{diagnostics}"
        );
        if expected == 0 {
            assert_eq!(summary(&result.stdout)["corpus"]["incomplete"], false);
        }
    }
}

/// Linked conventional steps count only in the Ruby corpus. A missing conventional alias cannot establish that corpus.
#[test]
fn feature_symlinks_preserve_mixed_suite_selection() {
    let Some(dir) = fixture() else { return };
    let root = dir.path();
    write(root, "e2e/control.feature", READY_FEATURE);
    write(
        root,
        "steps.js",
        "import { Given } from '@cucumber/cucumber'; Given('ready', () => work()); Given('ruby', () => other());",
    );
    write(root, "features/steps.rb", "Given('ruby') { work }\n");
    write(
        root,
        "shared/input",
        "Feature: Ruby\n  Scenario: Only\n    Given ruby\n",
    );
    write(
        root,
        "cucumber.json",
        r#"{"default":{"paths":["e2e/**/*.feature"]}}"#,
    );
    for (target, expected_steps, expected_definitions) in
        [("../missing", 1, 2), ("../shared/input", 2, 3)]
    {
        let alias = root.join("features/alias.feature");
        symlink(target, &alias).unwrap();
        let output = run_on(root, &["--fail-on-incomplete", "--reporters", "jsonl"]);
        let stderr = checked_stderr(&output, 0);
        let report = summary(&output.stdout);
        assert_eq!(
            report["summary"]["featureStepsAnalyzed"], expected_steps,
            "{stderr}"
        );
        assert_eq!(
            report["summary"]["definitionsAnalyzed"], expected_definitions,
            "{stderr}"
        );
        assert_eq!(report["corpus"]["incomplete"], false, "{stderr}");
        let findings = ruby_report_rows(&output.stdout);
        assert!(
            findings
                .iter()
                .any(|row| row["rule"] == "unused-definition"),
            "{findings:?}"
        );
        std::fs::remove_file(alias).unwrap();
    }
}

/// A selected omitted alias keeps the file baseline at its previous contents.
#[test]
fn feature_symlinks_incomplete_preserves_file_baseline() {
    let Some(dir) = fixture() else { return };
    let root = dir.path();
    write(root, "control.feature", READY_FEATURE);
    symlink("missing", root.join("alias.feature")).unwrap();
    let baseline = root.join("baseline.json");
    std::fs::write(&baseline, "keep this baseline").unwrap();
    let output = run_on(
        root,
        &[
            "--reporters",
            "jsonl",
            "--baseline",
            "baseline.json",
            "--update-baseline",
        ],
    );
    let stderr = checked_stderr(&output, 0);
    assert!(
        stderr.contains("was not updated because analysis is incomplete"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(baseline).unwrap(),
        "keep this baseline"
    );
}

/// Only usable outside features veto standalone Ruby selection. A selected omission inside
/// the suite can retain definition-only findings when no usable feature remains.
#[test]
fn feature_symlinks_standalone_routing_uses_surviving_features() {
    for (inside, outside_usable, expected_steps, expected_definitions) in [
        (Some(true), false, 1, 2),
        (Some(true), true, 2, 0),
        (Some(false), false, 0, 2),
        (None, false, 0, 0),
    ] {
        let Some(dir) = fixture() else { return };
        let root = dir.path();
        write(
            root,
            "features/step_definitions/steps.rb",
            "Given('ready') { work }\nGiven('ready') { other }\n",
        );
        if let Some(usable) = inside {
            let path = "features/control.feature";
            if usable {
                write(root, path, READY_FEATURE);
            } else {
                symlink("missing", root.join(path)).unwrap();
            }
        }
        if outside_usable {
            write(root, "aaa.feature", READY_FEATURE);
        } else {
            symlink("missing", root.join("aaa.feature")).unwrap();
        }
        let output = run_on(root, &["--reporters", "jsonl"]);
        let stderr = checked_stderr(&output, i32::from(expected_definitions != 0));
        let report = summary(&output.stdout);
        assert_eq!(report["summary"]["featureStepsAnalyzed"], expected_steps);
        assert_eq!(
            report["summary"]["definitionsAnalyzed"],
            expected_definitions
        );
        assert_eq!(report["corpus"]["incomplete"], !outside_usable);
        assert_eq!(stderr.contains("aaa.feature"), !outside_usable, "{stderr}");
        let findings = ruby_report_rows(&output.stdout);
        assert_eq!(
            findings
                .iter()
                .any(|row| row["rule"] == "duplicate-matcher"),
            expected_definitions != 0,
            "{findings:?}"
        );
    }
}

/// Provides a complete framework suite alongside the conventional Ruby fixtures.
fn write_framework_suite(root: &std::path::Path) {
    write(root, "e2e/control.feature", READY_FEATURE);
    write(
        root,
        "steps.js",
        "import { Given } from '@cucumber/cucumber'; Given('ready', () => work());",
    );
}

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
        let mut paths = vec!["e2e/**/*.feature"];
        if explicitly_selected {
            paths.push("features/ruby.feature");
        }
        let config = serde_json::json!({"default":{"paths":paths}});
        write(root, "cucumber.json", &config.to_string());
        symlink(target, &alias).unwrap();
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
        std::fs::remove_file(&alias).unwrap();
    }
}

/// A selected conventional path keeps its definition-only evidence after its target is omitted.
#[test]
fn feature_symlinks_selected_omissions_preserve_definition_findings() {
    for mixed in [false, true] {
        let Some(dir) = fixture() else { return };
        let root = dir.path();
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

/// Changed scans omit native links and exact placeholders. Reference scans retain their prior inputs.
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
    for (mut args, changed) in [
        (vec!["--changed-since", "HEAD"], true),
        (vec!["--baseline-from-ref", "HEAD"], false),
        (
            vec!["--changed-since", "HEAD", "--baseline-from-ref", "HEAD"],
            false,
        ),
    ] {
        args.extend([
            "--reporters",
            "jsonl",
            "--explain-discovery",
            "--no-metrics",
        ]);
        let result = run_on(root, &args);
        let stderr = checked_stderr(&result, 0);
        let report = summary(&result.stdout);
        assert_eq!(
            stderr.contains("feature placeholder.feature"),
            !changed,
            "{stderr}"
        );
        assert_eq!(
            stderr.contains("skipped 2 feature symlink(s)"),
            changed,
            "{stderr}"
        );
        assert!(!stderr.contains("feature native.feature"), "{stderr}");
        assert_eq!(
            report["summary"]["featureStepsAnalyzed"],
            if changed { 1 } else { 2 },
            "{stderr}"
        );
        assert_eq!(report["corpus"]["incomplete"], changed, "{stderr}");
        assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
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

/// Stages a regular fixture file's current bytes as a link without changing the live file.
fn stage_link(root: &std::path::Path, name: &str) {
    let oid = fixture_git_stdout(root, &["hash-object", "--no-filters", "-w", name]);
    let oid = std::str::from_utf8(&oid).unwrap().trim();
    fixture_git_stdout(
        root,
        &[
            "update-index",
            "--cacheinfo",
            &format!("120000,{oid},{name}"),
        ],
    );
}

/// Git comparison only verifies a placeholder when discovery actually selects its path.
#[cfg(unix)]
#[test]
fn feature_symlinks_compare_only_selected_placeholders() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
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
        return;
    }
    assert_eq!(
        privilege_probe.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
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

/// Runs a changed-file comparison and returns its summary and diagnostics.
fn changed_report(root: &std::path::Path) -> (Value, String) {
    let result = run_on(root, &["--changed-since", "HEAD", "--reporters", "jsonl"]);
    (summary(&result.stdout), checked_stderr(&result, 0))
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

/// Git comparisons retain the omission of a mixed suite's only selected feature alias.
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
    for (alias_present, expected) in [(false, 0), (true, 2)] {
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
            ],
        );
        let stderr = checked_stderr(&run, expected);
        let report = summary(&run.stdout);
        assert_eq!(report["summary"]["featureStepsAnalyzed"], 1, "{stderr}");
        assert_eq!(report["corpus"]["incomplete"], alias_present, "{stderr}");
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
        assert_eq!(
            stderr.contains("feature symlink(s) in --changed-since mode"),
            alias_present,
            "{stderr}"
        );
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
            if replacement {
                write(root, name, "Given('ready') { other }\n");
            }
            let output = run_on(&project, &args);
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
    }
}

/// An import or re-export cannot restore authority from a skipped link placeholder.
#[test]
fn feature_symlinks_verify_registration_imports() {
    let indirect = "export { Given } from './barrel';\n";
    let sibling = "export { When } from '@cucumber/cucumber';\n";
    for (import, forward, name) in [
        ("./barrel", String::new(), "Given"),
        ("./forward", indirect.to_owned(), "Given"),
        ("./forward", format!("{indirect}{sibling}"), "When"),
        ("./forward", format!("{sibling}{indirect}"), "When"),
        (
            "./forward",
            format!("{indirect}export {{ defineFeature }} from 'jest-cucumber';\n"),
            "defineFeature",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "login.feature", READY_FEATURE);
        let module = "export { Given } from '@cucumber/cucumber';\n";
        write(root, "barrel.ts", module);
        write(root, "forward.ts", &forward);
        init_repository(root);
        fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
        stage_link(root, "barrel.ts");
        let inline = name == "defineFeature";
        if inline {
            write(root, "steps.ts", "import { defineFeature } from 'jest-cucumber';\nfunction local(require) { require('./forward'); }\n");
            let (_, stderr) = changed_report(root);
            assert!(!stderr.contains("Git link placeholder"), "{stderr}");
            write(root, "steps.ts", "import { loadFeature } from 'jest-cucumber';\nimport { Given } from './forward';\nrequire('./forward');\n");
            let (report, stderr) = changed_report(root);
            assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
            assert_eq!(
                stderr.matches("Git link placeholder").count(),
                1,
                "{stderr}"
            );
        }
        let source = if inline {
            "import { loadFeature } from 'jest-cucumber';\nrequire('./forward').defineFeature(feature, test => test('one', ({ given }) => { given('ready', () => work()); }));\n".to_owned()
        } else {
            format!("import {{ {name} }} from '{import}';\n{name}('ready', () => alpha());\n{name}('ready', () => beta());\n")
        };
        write(root, "steps.ts", &source);
        for replacement in [false, true] {
            if replacement {
                write(root, "barrel.ts", &module.replace("'", "\""));
            }
            let output = run_on(
                root,
                &[
                    "--changed-since",
                    "HEAD",
                    "--reporters",
                    "jsonl",
                    "--fail-on-incomplete",
                ],
            );
            let code = if replacement { i32::from(!inline) } else { 2 };
            let stderr = checked_stderr(&output, code);
            let report = summary(&output.stdout);
            if inline {
                assert_eq!(report["summary"]["definitionsAnalyzed"], 1, "{stderr}");
                assert_eq!(
                    stderr.matches("Git link placeholder").count(),
                    usize::from(!replacement),
                    "{stderr}"
                );
            }
            assert_eq!(
                report["corpus"]["incomplete"], !replacement,
                "{import}: {stderr}"
            );
            if inline {
                continue;
            }
            let resolved = replacement || name == "When";
            assert_eq!(
                report["summary"]["definitionsAnalyzed"],
                if resolved { 2 } else { 0 },
                "{import}: {stderr}"
            );
            assert_eq!(
                report["summary"]["byRule"]["duplicate-matcher"] == 1,
                resolved,
                "{import}: {stderr}"
            );
        }
    }
}

/// Inline-only CommonJS callbacks depend on the actual exports of their local module.
#[test]
fn inline_jest_callbacks_follow_live_registration_exports() {
    let suite = r#"
        require('./forward').suite(require('./forward').loadFeature('login.feature'), test =>
            test('one', steps => {
                steps.given('first', () => { start(); finish(); });
                steps.given('second', () => { start(); finish(); });
            })
        );
    "#;
    for extension in ["js", "ts"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let barrel = format!("barrel.{extension}");
        let steps = format!("steps.{extension}");
        let exports = "export { defineFeature as suite, loadFeature } from 'jest-cucumber';";
        write(root, "login.feature", READY_FEATURE);
        write(root, &barrel, exports);
        write(
            root,
            &format!("forward.{extension}"),
            "export * from './barrel';",
        );
        init_repository(root);
        fixture_git_stdout(root, &["config", "core.symlinks", "false"]);
        stage_link(root, &barrel);
        let check = |source: &str, changed: bool, definitions: usize, omitted: bool| {
            write(root, &steps, source);
            let mut args = vec!["--reporters", "jsonl", "--fail-on-incomplete"];
            if changed {
                args.extend(["--changed-since", "HEAD"]);
            }
            let result = run_on(root, &args);
            let expected = if omitted {
                2
            } else {
                i32::from(definitions == 2)
            };
            let stderr = checked_stderr(&result, expected);
            let report = summary(&result.stdout);
            assert_eq!(
                report["corpus"]["incomplete"], omitted,
                "{source}: {stderr}"
            );
            assert_eq!(
                stderr.matches("Git link placeholder").count(),
                usize::from(omitted),
                "{stderr}"
            );
            let counts = &report["summary"];
            assert_eq!(
                counts["definitionsAnalyzed"], definitions,
                "{source}: {stderr}"
            );
            assert_eq!(
                counts["byRule"]["duplicate-handler"] == 1,
                definitions == 2,
                "{counts}"
            );
        };
        let shadowed = format!("function local(require) {{ {suite} }}");
        check(&shadowed, true, 0, false);
        check(&format!("require = fake; {suite}"), true, 0, false);
        check("require('./forward');", true, 0, false);
        check(suite, false, 2, false);
        check(suite, true, 0, true);
        check("if (require('./forward').enabled) log();", true, 0, false);
        write(root, &barrel, &exports.replace("'", "\""));
        check(suite, true, 2, false);
        check("let step = Given; step('ready', () => work()); require('./forward').loadFeature('login.feature');", true, 1, false);
        for mutation in [
            "require('./forward').suite = () => {};",
            "delete require('././forward')['suite'];",
            "const alias = require('./forward'); alias.suite = fake;",
            "unknown(require('./forward'));",
            "({ value: require('./forward').suite } = source);",
        ] {
            write(root, &steps, &format!("{mutation} {suite}"));
            let (report, stderr) = changed_report(root);
            assert_eq!(
                report["summary"]["definitionsAnalyzed"], 0,
                "{mutation}: {stderr}"
            );
            assert_eq!(report["corpus"]["incomplete"], true, "{mutation}: {stderr}");
        }
        let direct = suite.replace("./forward", "./barrel");
        check(
            &format!("let jc = require('./barrel'); jc = {{}}; {direct}"),
            true,
            2,
            false,
        );
        check(
            &format!("let fn = require('./barrel').suite; fn = fake; {direct}"),
            true,
            2,
            false,
        );
        let forward = format!("forward.{extension}");
        let replace = format!("require('./forward').suite = fake; {direct}");
        write(root, &forward, "module.exports = require('./barrel');");
        write(root, &steps, &replace);
        let (report, stderr) = changed_report(root);
        assert_eq!(report["summary"]["definitionsAnalyzed"], 0, "{stderr}");
        assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
        write(
            root,
            &forward,
            "module.exports = { ...require('./barrel') };",
        );
        check(&replace, true, 2, false);
        write(root, &forward, "module.exports = require('jest-cucumber');");
        let package = suite
            .replace("./forward", "jest-cucumber")
            .replace(".suite", ".defineFeature");
        write(
            root,
            &steps,
            &format!("require('./forward').defineFeature = fake; {package}"),
        );
        let (report, stderr) = changed_report(root);
        assert_eq!(report["summary"]["definitionsAnalyzed"], 0, "{stderr}");
        assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
        write(root, &forward, "module.exports = require('jest-cucumber'); module.exports = { ...require('jest-cucumber') };");
        check(
            &format!("require('./forward').defineFeature = fake; {package}"),
            true,
            2,
            false,
        );
        write(root, "empty.json", "{}");
        write(root, &forward, "module.exports = require('./empty.json'); Object.assign(module.exports, require('jest-cucumber'));");
        // The wrapper passes a framework namespace to Object.assign. Its own
        // diagnostic must not suppress the consumer's two proven registrations.
        write(root, &steps, &suite.replace(".suite", ".defineFeature"));
        let output = run_on(root, &["--reporters", "jsonl", "--fail-on-incomplete"]);
        let stderr = checked_stderr(&output, 2);
        assert!(
            stderr.contains(&forward) && !stderr.contains(&steps),
            "{stderr}"
        );
        let report = summary(&output.stdout);
        assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
        assert_eq!(report["summary"]["definitionsAnalyzed"], 2, "{stderr}");
        assert_eq!(
            report["summary"]["byRule"]["duplicate-handler"], 1,
            "{stderr}"
        );
        write(root, &forward, "export * from './barrel';");
        check(&suite.replace(".suite", "['suite']"), true, 2, false);
        check(&format!("const options = {{}}; {suite}"), true, 2, false);
        write(
            root,
            &barrel,
            &format!("{exports} export {{ Given as plugin }} from 'vitest-cucumber-plugin';"),
        );
        check(suite, true, 2, false);
        write(
            root,
            &steps,
            "require('./forward').plugin('other', () => work());",
        );
        let (report, stderr) = changed_report(root);
        assert_eq!(report["summary"]["definitionsAnalyzed"], 0, "{stderr}");
        assert_eq!(report["corpus"]["incomplete"], true, "{stderr}");
        check(&shadowed, true, 0, false);
        write(
            root,
            &barrel,
            "export const suite = fake, loadFeature = fake;",
        );
        check(suite, true, 0, false);
    }
}
