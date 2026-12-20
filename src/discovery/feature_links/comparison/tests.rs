use super::{classify_opened_feature, trace_target, ComparedInput, FeatureTrace};
use crate::config::{canonical_platform_path, Config, ConfigOverrides};
use crate::discovery::feature_links::{FeatureLinks, LinkOmission};
use crate::discovery::{DiscoveryBudget, FeatureFile, FeatureOwner};
use crate::gherkin::FeatureFormat;
use crate::modes::{ChangedGit, IndexLinks};
use crate::resource_limits::MAX_CHANGED_PATH_BYTES;
use crate::tests::fixture_git;
use std::fs;
use std::io;
use std::os::unix::fs::{symlink, MetadataExt};
use std::sync::{Arc, OnceLock};

/// Owns one complete Git fixture while a projection/read sequence runs.
struct ProjectionFixture {
    _directory: tempfile::TempDir,
    root: std::path::PathBuf,
    target: std::path::PathBuf,
    alias: std::path::PathBuf,
    git: ChangedGit,
    oid: String,
    links: FeatureLinks,
}

/// Creates a linked feature committed at its original content.
fn projection_fixture() -> ProjectionFixture {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let target = root.join("target.data");
    let alias = root.join("alias.feature");
    fs::write(&target, "Feature: Before\n").unwrap();
    symlink("target.data", &alias).unwrap();
    let config = comparison_config(&root);
    fixture_git::commit_all(&root);
    let git = ChangedGit::new(&root).unwrap();
    let oid = git.comparison_base(&root, "HEAD").unwrap();
    let feature = FeatureFile {
        path: alias.clone(),
        format: FeatureFormat::Gherkin,
        pattern: "*.feature".to_owned(),
        owner: FeatureOwner::Conventional,
        symlink: true,
    };
    let mut links = FeatureLinks::default();
    assert!(links
        .admit_comparison(&config, &DiscoveryBudget::default(), &feature)
        .unwrap());
    ProjectionFixture {
        _directory: directory,
        root,
        target,
        alias,
        git,
        oid,
        links,
    }
}

/// An in-place target edit after Git projection must not silently replace extracted source.
#[test]
fn comparison_projection_and_source_observe_the_same_bytes() {
    for sequence in ["unchanged", "before-projection", "after-projection"] {
        let fixture = projection_fixture();
        let identity = fs::metadata(&fixture.target).unwrap();
        if sequence == "before-projection" {
            fs::write(&fixture.target, "Feature: After\n").unwrap();
        }
        let mut changed = Default::default();
        fixture
            .links
            .project_changed(&fixture.git, &fixture.oid, &mut changed)
            .unwrap();
        if sequence == "unchanged" {
            fixture
                .links
                .project_changed(&fixture.git, &fixture.oid, &mut changed)
                .unwrap();
        }
        if sequence == "after-projection" {
            fs::write(&fixture.target, "Feature: After\n").unwrap();
        }
        let after = fs::metadata(&fixture.target).unwrap();
        assert_eq!((identity.dev(), identity.ino()), (after.dev(), after.ino()));
        let extracted = fixture
            .links
            .read_comparison_source(&fixture.root, &fixture.alias);
        match sequence {
            "unchanged" => {
                assert!(changed.is_empty());
                assert_eq!(extracted.unwrap().as_deref(), Some("Feature: Before\n"));
            }
            "before-projection" => {
                assert!(changed.contains(&fixture.alias));
                assert_eq!(extracted.unwrap().as_deref(), Some("Feature: After\n"));
            }
            "after-projection" => {
                assert!(changed.is_empty());
                assert!(fixture
                    .links
                    .project_changed(&fixture.git, &fixture.oid, &mut changed)
                    .is_err());
                assert!(extracted
                    .unwrap_err()
                    .to_string()
                    .contains("changed after projection"));
            }
            _ => unreachable!(),
        }
    }
}

/// Retained snapshots cannot grow beyond the admitted source allowance.
#[test]
fn comparison_source_snapshots_obey_aggregate_limit() {
    let fixture = projection_fixture();
    let source_len = "Feature: Before\n".len();
    let error = fixture
        .links
        .snapshot_sources(&fixture.root, source_len - 1)
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("snapshots exceed the byte limit"));
    fixture
        .links
        .snapshot_sources(&fixture.root, source_len)
        .unwrap();
    assert_eq!(
        fixture
            .links
            .read_comparison_source(&fixture.root, &fixture.alias)
            .unwrap()
            .as_deref(),
        Some("Feature: Before\n")
    );
}

/// Reopening must reject a changed route even when the replacement has valid feature text.
#[test]
fn comparison_read_requires_the_discovered_chain() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let first = root.join("first.feature");
    let second = root.join("second.feature");
    let alias = root.join("alias.feature");
    fs::write(&first, "Feature: First\n").unwrap();
    fs::write(&second, "Feature: Second\n").unwrap();
    symlink("first.feature", &alias).unwrap();
    let metadata = fs::metadata(&first).unwrap();
    let snapshot = Arc::new(OnceLock::new());
    snapshot.set("Feature: First\n".to_owned()).unwrap();
    let trace = FeatureTrace {
        inputs: vec![
            ComparedInput {
                path: alias.clone(),
                directory: false,
            },
            ComparedInput {
                path: first.clone(),
                directory: false,
            },
        ],
        identity: (metadata.dev(), metadata.ino()),
        _pin: Arc::new(fs::File::open(&first).unwrap()),
        snapshot,
    };
    let mut links = FeatureLinks {
        repository: Some(root.to_owned()),
        ..FeatureLinks::default()
    };
    links.comparisons.insert(alias.clone(), trace);
    assert_eq!(
        links
            .read_comparison_source(root, &alias)
            .unwrap()
            .as_deref(),
        Some("Feature: First\n")
    );

    fs::remove_file(&alias).unwrap();
    symlink("second.feature", &alias).unwrap();
    let error = links.read_comparison_source(root, &alias).unwrap_err();
    assert!(error.to_string().contains("changed after discovery"));

    fs::remove_file(&alias).unwrap();
    symlink("first.feature", &alias).unwrap();
    fs::remove_file(&first).unwrap();
    fs::write(&first, "Feature: Replacement\n").unwrap();
    let error = links.read_comparison_source(root, &alias).unwrap_err();
    assert!(error.to_string().contains("changed after discovery"));
}

/// One valid opened chain succeeds, while individual and cumulative byte allowances fail closed.
#[test]
fn comparison_chain_bytes_are_charged_before_admission() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    fs::write(root.join("target.feature"), "Feature: Target\n").unwrap();
    let alias = root.join("alias.feature");
    symlink("target.feature", &alias).unwrap();
    let config = comparison_config(&root);
    let budget = DiscoveryBudget::default();
    let feature = FeatureFile {
        path: alias.clone(),
        format: FeatureFormat::Gherkin,
        pattern: "*.feature".to_owned(),
        owner: FeatureOwner::Conventional,
        symlink: true,
    };
    let index = config.index_links.as_ref().unwrap();
    let admitted = match trace_target(index, &budget, &alias, MAX_CHANGED_PATH_BYTES).unwrap() {
        Ok(target) => target,
        Err(_) => panic!("a valid native feature link must be admitted"),
    };
    assert_eq!(admitted.trace.inputs.len(), 2);
    let error = trace_target(index, &budget, &alias, 1)
        .err()
        .expect("a one-byte chain allowance must fail");
    assert!(
        error.to_string().contains("one feature symlink chain"),
        "{error}"
    );
    let mut links = FeatureLinks::default();
    assert!(links.admit_comparison(&config, &budget, &feature).unwrap());
    assert_eq!(links, links.clone());
    let mut different = links.clone();
    different.comparisons.get_mut(&alias).unwrap().identity.1 += 1;
    assert_ne!(links, different);
    links.comparison_bytes = MAX_CHANGED_PATH_BYTES;
    let error = links
        .admit_comparison(&config, &budget, &feature)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("selected feature symlink inputs"),
        "{error}"
    );
}

/// Opens private Git evidence for the native comparison fixture.
fn comparison_config(root: &std::path::Path) -> Config {
    fixture_git::run(root, &["init", "--quiet", "--template="]);
    let git = ChangedGit::new(root).unwrap();
    let mut config = Config::load(root, ConfigOverrides::default()).unwrap();
    config.index_links = Some(Arc::new(IndexLinks::new(&git).unwrap()));
    config
}

/// Missing routes remain omissions; descriptor exhaustion must abort comparison.
#[test]
fn comparison_open_resource_errors_are_fatal() {
    let missing =
        classify_opened_feature(Err(io::Error::from(io::ErrorKind::NotFound).into())).unwrap();
    assert!(matches!(missing, Err(LinkOmission::Unresolved)));
    for code in [libc::EMFILE, libc::ENFILE] {
        let exhausted = classify_opened_feature(Err(io::Error::from_raw_os_error(code).into()));
        assert!(exhausted.is_err(), "descriptor error {code} must abort");
    }
}
