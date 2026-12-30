use super::*;
use serde_json::Value as JsonValue;
use std::fs;

/// Checks framework directories expand to the appropriate native feature extensions.
#[test]
fn maps_framework_directories_to_their_native_defaults() {
    let root = tempfile::tempdir().unwrap();
    let mut warnings = Vec::new();
    assert_eq!(
        framework_pattern(
            root.path(),
            "features",
            "{feature,feature.md}",
            &mut warnings
        ),
        Some("features/**/*.{feature,feature.md}".to_owned())
    );
    assert_eq!(
        framework_pattern(root.path(), "specs", "feature", &mut warnings),
        Some("specs/**/*.feature".to_owned())
    );
    assert_eq!(
        framework_pattern(root.path(), "./", "feature", &mut warnings),
        Some("**/*.feature".to_owned())
    );
}

/// Checks path normalization handles root directories, line suffixes, Windows separators, and unsupported negation.
#[test]
fn framework_pattern_normalization_is_explicit() {
    let root = tempfile::tempdir().unwrap();
    let mut warnings = Vec::new();
    for (input, expected) in [
        ("", None),
        ("././", Some("**/*.{feature,feature.md}")),
        (
            "./features/login.feature:42",
            Some("features/login.feature"),
        ),
        ("features/**/*.feature", Some("features/**/*.feature")),
        (
            "windows\\features",
            Some("windows/features/**/*.{feature,feature.md}"),
        ),
        ("!generated/**", None),
    ] {
        assert_eq!(
            framework_pattern(root.path(), input, "{feature,feature.md}", &mut warnings).as_deref(),
            expected,
            "{input}"
        );
    }
    assert_eq!(warnings.len(), 1);
    assert_eq!(directory_pattern(".", "feature"), "**/*.feature");
    assert!(is_glob("features/{a,b}.feature"));
    assert!(!has_extension("features"));
    assert!(has_extension("features/a.feature"));
}

/// Checks an existing path is a file or a directory as it is on disk, whatever its extension, and
/// a missing one is a directory only when it ends in `/` or has no extension. Each row runs
/// against a root holding the path and an empty root.
#[test]
fn configured_paths_follow_the_disk_before_the_extension() {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(directory.path()).unwrap();
    fs::create_dir_all(root.join("specs.v2")).unwrap();
    fs::create_dir_all(root.join("named.feature")).unwrap();
    fs::write(root.join("specs.v2/login.feature"), "").unwrap();
    fs::write(root.join("specs.v2/smoke"), "").unwrap();
    let expand = |value: &str, root: &Path| {
        framework_pattern(root, value, "{feature,feature.md}", &mut Vec::new())
    };
    let absent = root.join("absent");
    for (input, present, missing) in [
        ("specs.v2", "specs.v2/**/*.{feature,feature.md}", "specs.v2"),
        (
            "named.feature",
            "named.feature/**/*.{feature,feature.md}",
            "named.feature",
        ),
        (
            "specs.v2/smoke",
            "specs.v2/smoke",
            "specs.v2/smoke/**/*.{feature,feature.md}",
        ),
        (
            "./specs.v2/",
            "specs.v2/**/*.{feature,feature.md}",
            "specs.v2/**/*.{feature,feature.md}",
        ),
        (
            "specs.v2/login.feature:3:5",
            "specs.v2/login.feature",
            "specs.v2/login.feature",
        ),
    ] {
        assert_eq!(expand(input, &root).as_deref(), Some(present), "{input}");
        assert_eq!(expand(input, &absent).as_deref(), Some(missing), "{input}");
    }
}

/// Detects the configured features through the structured Cucumber reader.
fn selected_paths(root: &Path, values: &[&str]) -> FrameworkFeatures {
    let config = serde_json::json!({"default": {"paths": values}});
    fs::write(root.join("cucumber.json"), config.to_string()).unwrap();
    let descriptor = FrameworkDescriptor::new("Cucumber", |input| cucumber_discovery(input, &[]));
    detect([&descriptor], &DiscoveryInput::new(root, None))
        .unwrap()
        .unwrap()
}

/// Only relative selections inside the project can take their type from disk.
#[test]
fn framework_literals_classify_outside_paths_by_spelling() {
    let outer = tempfile::tempdir().unwrap();
    let base = crate::config::canonical_platform_path(outer.path()).unwrap();
    let root = base.join("project");
    fs::create_dir_all(root.join("local.feature")).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("local"), "").unwrap();
    fs::write(root.join("control.feature"), "").unwrap();
    assert!(selected_paths(&root, &["control.feature"]).proves_ownership);
    for name in ["suite.feature", "smoke"] {
        let target = base.join(name);
        let absolute = target.to_str().unwrap().replace('\\', "/");
        for path in [absolute, format!("../{name}"), format!("sub/../../{name}")] {
            let pattern = if name == "smoke" {
                format!("{path}/**/*.{{feature,feature.md}}")
            } else {
                path.clone()
            };
            for state in ["missing", "file", "directory"] {
                if state == "file" {
                    fs::write(&target, "").unwrap();
                } else if state == "directory" {
                    fs::remove_file(&target).unwrap();
                    fs::create_dir(&target).unwrap();
                }
                let input = format!("{path}:3:5");
                let found = selected_paths(&root, &[&input, "local.feature", "local"]);
                assert_eq!(
                    found.patterns,
                    [
                        pattern.as_str(),
                        "local.feature/**/*.{feature,feature.md}",
                        "local"
                    ],
                    "{state} {path}"
                );
                assert!(
                    !selected_paths(&root, &[&path]).proves_ownership,
                    "{state} {path}"
                );
                assert!(found.warnings.is_empty());
                assert_eq!(
                    framework_pattern(&root, &input, CUCUMBER_EXTENSIONS, &mut Vec::new())
                        .as_deref(),
                    Some(pattern.as_str()),
                    "{state} {path}"
                );
            }
            fs::remove_dir(target.as_path()).unwrap();
        }
    }
}

/// Neither a direct link nor a linked parent can derive selection or ownership from outside.
#[cfg(unix)]
#[test]
fn framework_literals_keep_links_in_scope() {
    use std::os::unix::fs::symlink;
    let outer = tempfile::tempdir().unwrap();
    let base = crate::config::canonical_platform_path(outer.path()).unwrap();
    let root = base.join("project");
    fs::create_dir_all(root.join("local.feature")).unwrap();
    fs::write(root.join("local"), "").unwrap();
    symlink(&base, root.join("parent")).unwrap();
    symlink(base.join("suite.feature"), root.join("link.feature")).unwrap();
    symlink("local.feature", root.join("inside.feature")).unwrap();
    symlink("local", root.join("inside")).unwrap();
    let paths = ["parent/suite.feature", "link.feature"];
    for state in ["missing", "present"] {
        if state == "present" {
            fs::create_dir(base.join("suite.feature")).unwrap();
            fs::write(base.join("smoke"), "").unwrap();
        }
        let found = selected_paths(&root, &paths);
        assert_eq!(found.patterns, paths);
        for path in paths {
            assert!(
                !selected_paths(&root, &[path]).proves_ownership,
                "{state} {path}"
            );
        }
        assert!(found.warnings.is_empty());
        let found = selected_paths(&root, &["parent/smoke", "inside.feature", "inside"]);
        assert_eq!(
            found.patterns,
            [
                "parent/smoke/**/*.{feature,feature.md}",
                "inside.feature/**/*.{feature,feature.md}",
                "inside"
            ]
        );
    }
}

/// Feature selection needs the target type even if its contents are unreadable.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn framework_literals_keep_unreadable_file_aliases() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(dir.path()).unwrap();
    let file = root.join("smoke");
    fs::write(&file, "").unwrap();
    symlink("smoke", root.join("inside")).unwrap();
    for mode in [0o600, 0o000] {
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let found = selected_paths(&root, &["inside", "smoke", "missing"]);
        assert_eq!(
            found.patterns,
            ["inside", "smoke", "missing/**/*.{feature,feature.md}"]
        );
        assert!(found.warnings.is_empty(), "{:?}", found.warnings);
    }
    // A denied ancestor supplies no evidence about its child.
    let hidden = root.join("hidden");
    fs::create_dir(&hidden).unwrap();
    fs::write(hidden.join("child"), "").unwrap();
    fs::write(hidden.join("hidden.feature"), "").unwrap();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = fs::metadata(hidden.join("child")).is_err();
    let found = selected_paths(&root, &["hidden/child"]);
    let owns = ownership_path(&root, "hidden/hidden.feature");
    let dotted = selected_paths(&root, &["hidden/hidden.feature"]);
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
    if denied {
        assert!(!owns);
        assert!(!dotted.proves_ownership);
        assert_eq!(dotted.warnings.len(), 1);
        assert_eq!(found.patterns, ["hidden/child/**/*.{feature,feature.md}"]);
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("hidden/child"));
    }
    assert!(selected_paths(&root, &["hidden/hidden.feature"]).proves_ownership);
    assert_eq!(
        selected_paths(&root, &["hidden/child"]).patterns,
        ["hidden/child"]
    );
    let suite = root.join("suite.feature");
    fs::create_dir(&suite).unwrap();
    fs::set_permissions(&suite, fs::Permissions::from_mode(0o000)).unwrap();
    let found = selected_paths(&root, &["suite.feature"]);
    fs::set_permissions(&suite, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!found.proves_ownership);
    if found.warnings.is_empty() {
        assert_eq!(found.patterns, ["suite.feature/**/*.{feature,feature.md}"]);
    } else {
        assert!(found.warnings[0].contains("suite.feature"));
        assert_eq!(found.patterns, ["suite.feature"]);
    }
}

/// Checks JSON and YAML path extraction distinguishes missing values, literal strings, and mixed dynamic lists.
#[test]
fn structured_config_values_distinguish_missing_dynamic_and_strings() {
    assert_eq!(json_strings(None), LiteralProperty::Missing);
    assert_eq!(
        json_strings(Some(&JsonValue::String("a".to_owned()))),
        LiteralProperty::Strings(vec!["a".to_owned()])
    );
    assert_eq!(
        json_strings(Some(&serde_json::json!(["a", "b"]))),
        LiteralProperty::Strings(vec!["a".to_owned(), "b".to_owned()])
    );
    assert_eq!(
        json_strings(Some(&serde_json::json!(["a", 1]))),
        LiteralProperty::Dynamic
    );
    assert_eq!(
        cucumber_json_paths(r#"{"paths":"root.feature"}"#)
            .unwrap()
            .0,
        LiteralProperty::Strings(vec!["root.feature".to_owned()])
    );
    assert_eq!(
        cucumber_yaml_paths("paths: dynamic").unwrap().0,
        LiteralProperty::Strings(vec!["dynamic".to_owned()])
    );
    assert_eq!(
        cucumber_yaml_paths("paths: [one, 2]").unwrap().0,
        LiteralProperty::Dynamic
    );
    assert_eq!(
        cucumber_yaml_paths("default: {}").unwrap().0,
        LiteralProperty::Missing
    );
}

/// Checks a Ruby project's cucumber.yml is discovered with no scripted reader registered, while a
/// scripted cucumber.js is found only through the adapter's reader. Paths come back as written;
/// `detect` normalizes them.
#[test]
fn structured_cucumber_discovery_needs_no_script_reader() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("cucumber.yml"),
        "default:\n  paths: [features/ruby]\n",
    )
    .unwrap();
    let bare = DiscoveryInput {
        root: directory.path(),
        package: None,
    };
    let found = cucumber_discovery(&bare, &[]).unwrap().unwrap();
    assert_eq!(found.patterns, ["features/ruby"]);
    assert_eq!(found.source, directory.path().join("cucumber.yml"));

    fs::remove_file(directory.path().join("cucumber.yml")).unwrap();
    fs::write(
        directory.path().join("cucumber.js"),
        "module.exports = { paths: ['js'] };",
    )
    .unwrap();
    assert!(cucumber_discovery(&bare, &[]).unwrap().is_none());
    let stub = ScriptConfigReader {
        extensions: &["js"],
        read_property: |_, _, _| Ok(LiteralProperty::Strings(vec!["js".to_owned()])),
    };
    assert_eq!(
        cucumber_discovery(&bare, &[stub])
            .unwrap()
            .unwrap()
            .patterns,
        ["js"]
    );
}

/// Checks a verbatim descriptor only drops a leading `./`, where a normalizing descriptor with the
/// same discovery expands the existing directory.
#[test]
fn verbatim_descriptors_only_drop_the_dot_slash_prefix() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("specs")).unwrap();
    let discover: FeatureDiscovery = |input| {
        Ok(Some(DiscoveredFeatures::new(
            vec!["./specs".to_owned()],
            input.root.to_path_buf(),
        )))
    };
    let input = DiscoveryInput::new(root.path(), None);
    let patterns =
        |descriptor: FrameworkDescriptor| detect([&descriptor], &input).unwrap().unwrap().patterns;
    assert_eq!(
        patterns(FrameworkDescriptor::verbatim("Verbatim", discover)),
        ["specs"]
    );
    assert_eq!(
        patterns(FrameworkDescriptor::new("Normalized", discover)),
        ["specs/**/*.{feature,feature.md}"]
    );
}
