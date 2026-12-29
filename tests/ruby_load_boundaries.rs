use assert_cmd::Command;
use serde_json::Value;
use std::{fs, path::Path};

#[path = "common/fixture_git.rs"]
mod fixture_git;
use fixture_git::run as ruby_git;

const INDEPENDENT: &str = "Given('same step') { first() }\nGiven('same step') { second() }\n";
const LOCAL: &str =
    "Given('local step') { local_first() }\nGiven('local step') { local_second() }\n";
const DEPENDENCY: &str =
    "Given('helper step') { helper_first() }\nGiven('helper step') { helper_second() }\n";

/// Required Ruby loads remain effectful in entry files and providers, with or without registrations.
#[test]
fn ruby_required_load_links_preserve_completeness_and_findings() {
    for provider in [false, true] {
        for registrations in [false, true] {
            let direct = if provider {
                "provider.rb:2:1"
            } else {
                "entry.rb:2:1"
            };
            for (load, required, site) in [
                ("", false, direct),
                ("require_relative 'skipped'", true, direct),
                ("require './skipped'", true, direct),
                ("require_relative 'middle'", true, "middle.rb:1:1"),
            ] {
                let dir = ruby_link_fixture();
                for materialized in [false, true] {
                    let root = dir.path();
                    fs::write(
                        root.join("skipped.rb"),
                        if materialized {
                            "# ordinary Ruby helper\n"
                        } else {
                            "target.rb"
                        },
                    )
                    .unwrap();
                    ruby_write_entry(root, load, provider, registrations);
                    let incomplete = required && !materialized;
                    ruby_assert_outcome(
                        root,
                        incomplete,
                        registrations,
                        false,
                        ("Git link placeholder", site),
                    );
                }
            }
        }
    }
}

/// Dependency input refusal cannot hide independent findings or depend on registration presence or order.
#[test]
fn ruby_required_load_refusal_preserves_independent_and_local_findings() {
    for refused in [false, true] {
        for required in [false, true] {
            for (before, after, registrations) in
                [("", "", false), (LOCAL, "", true), ("", LOCAL, true)]
            {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                fs::write(root.join("independent.rb"), INDEPENDENT).unwrap();
                let bytes = 8 * 1024 * 1024 + usize::from(refused);
                let helper = format!("{DEPENDENCY}{}", "#".repeat(bytes - DEPENDENCY.len()));
                assert_eq!(helper.len(), bytes);
                fs::write(root.join("helper.rb"), helper).unwrap();
                let load = if required {
                    "require_relative 'helper'"
                } else {
                    "# no load"
                };
                fs::write(
                    root.join("entry.rb"),
                    format!("# required-load boundary\n{before}{load}\n{after}"),
                )
                .unwrap();
                ruby_assert_outcome(
                    root,
                    refused && required,
                    registrations,
                    required && !refused,
                    ("input limit", "helper.rb"),
                );
            }
        }
    }
}

/// Linux and macOS dependency reads retain their native failure cause and independent findings.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn ruby_callback_free_required_load_read_errors_remain_visible() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("independent.rb"), INDEPENDENT).unwrap();
    fs::write(
        root.join("entry.rb"),
        "# callback-free load\nrequire_relative 'helper'\n",
    )
    .unwrap();
    let helper = root.join("helper.rb");
    fs::write(&helper, "# ordinary helper\n").unwrap();
    ruby_assert_outcome(root, false, false, false, ("failed to read", "helper.rb"));
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = fs::read(&helper).is_err();
    let output = ruby_command(root).output();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o644)).unwrap();
    let output = output.unwrap();
    if denied {
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        let (cause, site) = if cfg!(target_os = "linux") {
            ("failed to read", "helper.rb")
        } else {
            ("dependency is unresolved", "entry.rb:2:1")
        };
        assert!(stderr.contains(cause), "{stderr}");
        assert!(stderr.contains(site), "{stderr}");
        if cfg!(target_os = "macos") {
            ruby_assert_report(
                root,
                &ruby_rows(&output.stdout),
                true,
                false,
                false,
                &stderr,
            );
        }
    }
    ruby_assert_outcome(root, false, false, false, ("failed to read", "helper.rb"));
}

/// Builds a link-placeholder index without requiring native symlink creation privileges.
fn ruby_link_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (path, source) in [
        ("entry.rb", "# entry\n"),
        ("independent.rb", "# independent\n"),
        ("skipped.rb", "target.rb"),
        ("target.rb", "# ordinary Ruby helper\n"),
        ("middle.rb", "require_relative 'skipped'\n"),
        ("provider.rb", "# provider\n"),
    ] {
        fs::write(root.join(path), source).unwrap();
    }
    ruby_git(root, &["init", "-q"]);
    ruby_git(root, &["config", "core.symlinks", "false"]);
    ruby_git(root, &["add", "."]);
    let oid = String::from_utf8(ruby_git(
        root,
        &["hash-object", "--no-filters", "-w", "skipped.rb"],
    ))
    .unwrap();
    ruby_git(
        root,
        &[
            "update-index",
            "--cacheinfo",
            &format!("120000,{},skipped.rb", oid.trim()),
        ],
    );
    ruby_git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "initial",
        ],
    );
    fs::write(root.join("independent.rb"), INDEPENDENT).unwrap();
    dir
}

/// Places the required effect directly in the entry or behind a required provider.
fn ruby_write_entry(root: &Path, load: &str, provider: bool, registrations: bool) {
    let source = if provider {
        fs::write(
            root.join("provider.rb"),
            format!("# provider load\n{load}\n"),
        )
        .unwrap();
        "require_relative 'provider'"
    } else {
        load
    };
    let local = if registrations { LOCAL } else { "" };
    fs::write(
        root.join("entry.rb"),
        format!("# entry load\n{source}\n{local}"),
    )
    .unwrap();
}

/// Selects only the two entry sources; dependencies must be admitted by their loads.
fn ruby_command(root: &Path) -> Command {
    let mut command = Command::cargo_bin("cuke-dedup").unwrap();
    command.current_dir(root).args([
        ".",
        "--definitions",
        "entry.rb",
        "--definitions",
        "independent.rb",
        "--reporters",
        "jsonl",
        "--no-metrics",
        "--fail-on-incomplete",
    ]);
    if root.join(".git").exists() {
        command.args(["--changed-since", "HEAD"]);
    }
    command
}

/// Checks the strict outcome and exact finding ownership, rejecting suppression and extra findings.
fn ruby_assert_outcome(
    root: &Path,
    incomplete: bool,
    local: bool,
    dependency: bool,
    cause: (&str, &str),
) {
    let output = ruby_command(root).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        output.status.code(),
        Some(if incomplete { 2 } else { 1 }),
        "{stderr}"
    );
    ruby_assert_report(
        root,
        &ruby_rows(&output.stdout),
        incomplete,
        local,
        dependency,
        &stderr,
    );
    if incomplete {
        assert!(stderr.contains(cause.1), "{stderr}");
    }
    assert_eq!(stderr.contains(cause.0), incomplete, "{stderr}");
}

/// Parses the actual JSONL output without discarding finding or summary records.
fn ruby_rows(stdout: &[u8]) -> Vec<Value> {
    std::str::from_utf8(stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Asserts completeness, extraction counts and exact independent, local and admitted-helper findings.
fn ruby_assert_report(
    root: &Path,
    rows: &[Value],
    incomplete: bool,
    local: bool,
    dependency: bool,
    stderr: &str,
) {
    let summary = rows.last().unwrap();
    assert_eq!(summary["corpus"]["incomplete"], incomplete, "{stderr}");
    assert_eq!(
        summary["summary"]["definitionsAnalyzed"],
        2 + 2 * usize::from(local) + 2 * usize::from(dependency),
        "{stderr}"
    );
    ruby_assert_findings(root, rows, local, dependency, stderr);
}

/// Requires each finding to belong to its expected independent, local or admitted-helper pair.
fn ruby_assert_findings(root: &Path, rows: &[Value], local: bool, dependency: bool, stderr: &str) {
    assert!(rows
        .iter()
        .filter(|row| row["type"] == "finding")
        .all(|row| row["active"] == true));
    let mut findings: Vec<_> = rows
        .iter()
        .filter(|row| row["type"] == "finding")
        .map(|row| {
            (
                row["rule"].as_str().unwrap(),
                row["primary"]["path"].as_str().unwrap(),
                row["primary"]["line"].as_u64().unwrap(),
            )
        })
        .collect();
    findings.sort_unstable();
    let mut expected = vec![("duplicate-matcher", "independent.rb", 1)];
    if local {
        let source = fs::read_to_string(root.join("entry.rb")).unwrap();
        let line = source
            .lines()
            .position(|line| line.starts_with("Given("))
            .unwrap() as u64
            + 1;
        expected.push(("duplicate-matcher", "entry.rb", line));
    }
    if dependency {
        expected.push(("duplicate-matcher", "helper.rb", 1));
    }
    expected.sort_unstable();
    assert_eq!(findings, expected, "{stderr}");
}
