use super::*;
use crate::config::{CliConfigOverrides, ConfigOverrides};
use crate::source_adapter::SourceFile;
use crate::typescript::JAVASCRIPT;

/// Creates a conventional feature directory under the resolved analysis root.
fn conventional_fixture() -> (tempfile::TempDir, Config, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load_for_cli(
        directory.path(),
        ConfigOverrides::default(),
        CliConfigOverrides::default(),
    )
    .unwrap();
    let root = config.root.join("features");
    std::fs::create_dir(&root).unwrap();
    (directory, config, root)
}

/// Each configured link spends source bytes once even if provisional mixed routing is rejected.
#[cfg(unix)]
#[test]
fn mixed_selection_rejection_charges_configured_links_once() {
    use crate::discovery::{select_feature_suites, BYTES};
    use std::os::unix::fs::symlink;

    let source = b"Feature: Ready";
    let ruby = b"Given('ready') { work }";
    for keep_fallback in [false, true] {
        let (_directory, config, root) = conventional_fixture();
        let configured = config.root.join("configured.feature");
        let provisional = root.join("provisional.feature");
        let provisional_target = root.join("provisional.txt");
        let ruby_path = root.join("steps.rb");
        std::fs::write(config.root.join("configured.txt"), source).unwrap();
        std::fs::write(&ruby_path, ruby).unwrap();
        symlink("configured.txt", &configured).unwrap();
        symlink("provisional.txt", &provisional).unwrap();
        let exact_bytes = source.len() + usize::from(keep_fallback) * (source.len() + ruby.len());

        for allowed_bytes in [exact_bytes, exact_bytes - 1] {
            std::fs::write(&provisional_target, source).unwrap();
            let mut files = DiscoveredFiles {
                features: vec![FeatureFile {
                    path: configured.clone(),
                    format: FeatureFormat::Gherkin,
                    pattern: "configured.feature".to_owned(),
                    owner: FeatureOwner::Framework,
                    symlink: true,
                }],
                definitions: vec![SourceFile {
                    path: config.root.join("steps.js"),
                    language: JAVASCRIPT,
                }],
                skipped_definitions: vec![SourceFile {
                    path: ruby_path.clone(),
                    language: crate::ruby::RUBY,
                }],
                ..Default::default()
            };
            let mut candidate = ConventionalCandidate::new(&config).unwrap();
            candidate.observe_directory(&root);
            candidate
                .observe_link(&config, &provisional, &mut files.feature_links)
                .unwrap();
            assert!(matches!(
                candidate.additional_features.as_slice(),
                [PendingFeature { path, symlink: true, case_alias: false }] if path == &provisional
            ));
            if !keep_fallback {
                std::fs::remove_file(&provisional_target).unwrap();
            }

            let budget = DiscoveryBudget::with_limits([10, 10, allowed_bytes, 10]);
            let result = select_feature_suites(&config, &budget, &mut files, Some(candidate));
            if allowed_bytes == exact_bytes {
                result.unwrap();
                assert_eq!(budget.spent()[BYTES], exact_bytes);
                assert_eq!(budget.spent()[FILES], usize::from(keep_fallback));
                assert_eq!(files.mixed_suite.is_some(), keep_fallback);
                assert_eq!(files.definitions.len(), 1 + usize::from(keep_fallback));
                assert_eq!(files.features.len(), 1 + usize::from(keep_fallback));
                let first = files.features.first().unwrap();
                assert_eq!(first.path, configured);
                assert_eq!(first.owner != FeatureOwner::Framework, keep_fallback);
                assert!(!files.feature_links.incomplete());
            } else {
                let message = result.unwrap_err().to_string();
                assert!(message.contains("selected source bytes"), "{message}");
            }
        }
    }
}

/// Keeps an unobserved root inactive and refuses excess conventional features before publishing.
#[test]
fn mixed_selection_checks_observed_root_and_retained_path_limit() {
    let (_directory, config, root) = conventional_fixture();
    let definitions = vec![SourceFile {
        path: config.root.join("steps.js"),
        language: JAVASCRIPT,
    }];
    let skipped_definitions = vec![SourceFile {
        path: root.join("steps.rb"),
        language: crate::ruby::RUBY,
    }];
    let mut files = DiscoveredFiles {
        definitions,
        skipped_definitions,
        ..Default::default()
    };
    let original = files.clone();
    let budget = DiscoveryBudget::default();
    let mut unseen = ConventionalCandidate::new(&config).unwrap();
    unseen.observe_directory(Path::new(""));
    assert!(!unseen.observe_feature(&root.join("steps.feature"), false));
    unseen.select(&config, &budget, &mut files).unwrap();
    assert_eq!(files, original);

    let mut observed = ConventionalCandidate::new(&config).unwrap();
    observed.observe_directory(&root);
    observed
        .additional_features
        .resize_with(MAX_DISCOVERY_SELECTED_FILES - 1, PendingFeature::default);
    assert!(observed.observe_feature(&root.join("last.feature"), false));
    assert_eq!(
        observed.additional_features.len(),
        MAX_DISCOVERY_SELECTED_FILES
    );
    assert!(!observed.omitted_features);
    assert!(observed.observe_feature(&root.join("overflow.feature"), false));
    assert_eq!(
        observed.additional_features.len(),
        MAX_DISCOVERY_SELECTED_FILES
    );
    let error = observed
        .select(&config, &budget, &mut files)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("selected files in the conventional feature tree"),
        "{error}"
    );
    assert_eq!(files, original);
}

/// Existing conventional or mixed definitions cannot be reassigned by another suite selection.
#[test]
fn mixed_selection_rejects_preselected_conventional_domains() {
    for already_mixed in [false, true] {
        let (_directory, config, root) = conventional_fixture();
        let mut candidate = ConventionalCandidate::new(&config).unwrap();
        candidate.observe_directory(&root);
        assert!(candidate.observe_feature(&root.join("candidate.feature"), false));
        let conventional = candidate.language;
        let adapters = config.adapters();
        let framework = adapters
            .registrations()
            .iter()
            .find(|entry| {
                adapters.comparison_domain(entry.adapter.language())
                    != adapters.comparison_domain(conventional)
            })
            .unwrap()
            .adapter
            .language();
        let languages = if already_mixed {
            vec![framework, conventional]
        } else {
            vec![conventional]
        };
        let mut files = DiscoveredFiles {
            definitions: languages
                .into_iter()
                .enumerate()
                .map(|(index, language)| SourceFile {
                    path: config.root.join(format!("selected-{index}")),
                    language,
                })
                .collect(),
            skipped_definitions: vec![SourceFile {
                path: root.join("skipped.source"),
                language: conventional,
            }],
            ..Default::default()
        };
        let original = files.clone();
        let budget = DiscoveryBudget::default();
        assert!(!candidate.select(&config, &budget, &mut files).unwrap());
        assert_eq!(files, original);
        assert_eq!(budget.spent(), [0; 4]);
    }
}

/// Eligible framework and conventional sources retain the conventional feature during selection.
#[test]
fn mixed_selection_accepts_eligible_conventional_domain() {
    let (_directory, config, root) = conventional_fixture();
    let feature = root.join("candidate.feature");
    std::fs::write(&feature, "Feature: Candidate").unwrap();
    let steps = root.join("steps.rb");
    std::fs::write(&steps, "Given('ready') { work }").unwrap();
    let mut candidate = ConventionalCandidate::new(&config).unwrap();
    candidate.observe_directory(&root);
    assert!(candidate.observe_feature(&feature, false));
    let mut files = DiscoveredFiles {
        definitions: vec![SourceFile {
            path: config.root.join("steps.js"),
            language: JAVASCRIPT,
        }],
        skipped_definitions: vec![SourceFile {
            path: steps,
            language: crate::ruby::RUBY,
        }],
        ..Default::default()
    };
    assert!(candidate
        .select(&config, &DiscoveryBudget::default(), &mut files)
        .unwrap());
    assert!(files.mixed_suite.is_some());
    assert!(files
        .features
        .iter()
        .any(|selected| selected.path == feature));
    assert_eq!(files.definitions.len(), 2);
}

/// A runner case alias withdraws proof only where that platform's glob can match the alias.
#[test]
fn mixed_selection_case_aliases_are_unresolved() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for (name, content) in [
        ("features/ruby.feature", "Feature: Ruby"),
        ("features/steps.rb", "Given('a step') { work }"),
        ("e2e/js.feature", "Feature: JS"),
        ("e2e/steps.js", "Given('a step', () => work());"),
        (
            "cucumber.json",
            r#"{"default":{"paths":["e2e/**/*.feature","FEATURES/**/*.feature"]}}"#,
        ),
    ] {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let mut config = Config::load_for_cli(
        root,
        ConfigOverrides::default(),
        CliConfigOverrides::default(),
    )
    .unwrap();
    let owners = |config: &Config, check_case_aliases| {
        let files = super::super::discover_within_case_policy(
            config,
            &DiscoveryBudget::default(),
            check_case_aliases,
            true,
        )
        .unwrap();
        assert!(files.mixed_suite.is_some());
        files
            .features
            .iter()
            .map(|file| file.owner)
            .collect::<Vec<_>>()
    };
    let separate = [FeatureOwner::Framework, FeatureOwner::Conventional];
    let unresolved = [FeatureOwner::Unresolved, FeatureOwner::Unresolved];
    assert_eq!(owners(&config, false), separate);
    assert_eq!(owners(&config, true), unresolved);

    let name = "features/ruby.feature";
    let (git, _) = crate::modes::indexed_link(&config.root, name);
    let links = crate::modes::IndexLinks::new(&git).unwrap();
    config.index_links = Some(std::sync::Arc::new(links));
    assert_eq!(owners(&config, true), [FeatureOwner::Framework]);
    std::fs::write(root.join(name), "Feature: Real").unwrap();
    assert_eq!(owners(&config, false), separate);
    assert_eq!(owners(&config, true), unresolved);
    config.index_links.as_ref().unwrap().finish().unwrap();
}

/// Folded ownership needs a readable target. Provisional aliases spend the selected budget only on admission.
#[cfg(unix)]
#[test]
fn mixed_selection_requires_usable_links_for_ownership_and_budget() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for (name, text) in [
        ("features/steps.rb", "Given('ruby') { work }"),
        ("e2e/js.feature", "Feature: JS"),
        ("steps.js", "Given('js', () => work());"),
        ("target.txt", "Feature: target"),
        (
            "cucumber.json",
            r#"{"default":{"paths":["e2e/**/*.feature"]}}"#,
        ),
    ] {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let config = Config::load_for_cli(
        root,
        ConfigOverrides::default(),
        CliConfigOverrides::default(),
    )
    .unwrap();
    for i in 0..8 {
        symlink("missing", root.join(format!("features/absent-{i}.feature"))).unwrap();
    }
    let alias = root.join("features/usable.feature");
    let folded = root.join("e2e/folded.FEATURE");
    let target = root.join("target.txt");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o0)).unwrap();
    let denied = std::fs::File::open(&target).is_err();
    symlink("../target.txt", &folded).unwrap();

    let budget = DiscoveryBudget::with_limits([100, 3, 4096, 512]);
    let files = super::super::discover_within_case_policy(&config, &budget, true, true).unwrap();
    assert!(files.mixed_suite.is_none());
    assert_eq!(files.features.len(), 1);
    assert_eq!(budget.spent()[FILES], 3);

    symlink("../target.txt", &alias).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    let budget = DiscoveryBudget::with_limits([100, 3, 4096, 512]);
    let overflow = super::super::discover_within_case_policy(&config, &budget, true, true);
    assert!(overflow.unwrap_err().to_string().contains("selected files"));
    let budget = DiscoveryBudget::with_limits([100, 4, 4096, 512]);
    let files = super::super::discover_within_case_policy(&config, &budget, true, true).unwrap();
    assert!(files.mixed_suite.is_some());
    assert!(files
        .features
        .iter()
        .all(|f| f.owner == FeatureOwner::Unresolved));
    assert_eq!(budget.spent()[FILES], 4);

    if denied {
        std::fs::remove_file(&folded).unwrap();
        std::fs::write(root.join("denied.txt"), "Feature: denied").unwrap();
        std::fs::set_permissions(
            root.join("denied.txt"),
            std::fs::Permissions::from_mode(0o0),
        )
        .unwrap();
        symlink("../denied.txt", &folded).unwrap();
        let files = super::super::discover_within_case_policy(
            &config,
            &DiscoveryBudget::default(),
            true,
            true,
        )
        .unwrap();
        assert_eq!(
            files.features.iter().map(|f| f.owner).collect::<Vec<_>>(),
            [FeatureOwner::Framework, FeatureOwner::Conventional],
        );
    }
}
