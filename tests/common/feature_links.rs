use super::{fixture_git_stdout, init_repository, ruby_report_rows, run_on, write};
use serde_json::Value;
#[cfg(unix)]
use std::os::unix::fs::{symlink as file_link, symlink as symlink_dir};
#[cfg(windows)]
use std::os::windows::fs::{symlink_dir, symlink_file as file_link};

const READY_FEATURE: &str = "Feature: Good\n  Scenario: One\n    Given ready\n";

#[path = "feature_links/comparison.rs"]
mod comparison;
#[path = "feature_links/index.rs"]
mod index;
#[path = "feature_links/registration.rs"]
mod registration;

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
    let root = selected_feature_fixture(&dir);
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

/// Supplies valid chained features alongside excluded and non-feature links.
fn selected_feature_fixture(dir: &tempfile::TempDir) -> std::path::PathBuf {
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
    root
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
        assert_external_link_report(&root, count, example);
    }
}

/// Checks the same bounded omission under permissive and strict reporting.
fn assert_external_link_report(root: &std::path::Path, count: usize, example: &str) {
    for (strict, status) in [(false, 0), (true, 2)] {
        let mut args = vec!["--reporters", "jsonl"];
        if strict {
            args.push("--fail-on-external-feature-symlinks");
        }
        let output = run_on(root, &args);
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

/// Runs a changed-file comparison and returns its summary and diagnostics.
fn changed_report(root: &std::path::Path) -> (Value, String) {
    let result = run_on(root, &["--changed-since", "HEAD", "--reporters", "jsonl"]);
    (summary(&result.stdout), checked_stderr(&result, 0))
}

/// Runs the shared Ruby link contracts from a directly addressable integration test.
pub(super) fn ruby_feature_link_contracts() {
    feature_symlinks_use_the_repository_boundary_for_nested_suites();
    feature_symlinks_rejected_suite_discards_only_provisional_omissions();
    feature_symlinks_preserve_mixed_suite_selection();
    feature_symlinks_standalone_routing_uses_surviving_features();
    comparison::ruby_comparison_contracts();
    index::ruby_index_contracts();
}
