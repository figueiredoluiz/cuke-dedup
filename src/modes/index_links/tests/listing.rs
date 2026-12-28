use super::super::{visit_index_records, IndexListingLimits};
use std::io::{BufReader, Cursor};

const LIMIT: &str = "Git index listing exceeds its record or byte limit";
const RECORD: &[u8] = b"metadata\tname\t\xff\0";

/// Private historical links preserve Unix links and explicitly materialize Windows placeholders.
#[test]
fn reference_snapshots_preserve_platform_link_materialization() {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(directory.path()).unwrap();
    std::fs::write(root.join("steps.ts"), "target.data").unwrap();
    std::fs::write(root.join("control.ts"), "target.data").unwrap();
    let (source, _) = crate::modes::indexed_link(&root, "steps.ts");
    let output = crate::modes::git_view::checkout_metadata_git(
        source.executable.as_os_str(),
        &root,
        source.scratch.path(),
    )
    .args(["commit", "-qm", "historical link"])
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let index = std::fs::read(root.join(".git/index")).unwrap();
    let config = std::fs::read(root.join(".git/config")).unwrap();
    let (history, scoped) = crate::modes::baseline_snapshot(&root, "HEAD").unwrap();
    let alias = scoped.join("steps.ts");
    assert_eq!(alias.symlink_metadata().unwrap().is_file(), cfg!(windows));
    #[cfg(windows)]
    assert_eq!(std::fs::read(&alias).unwrap(), b"target.data");
    #[cfg(not(windows))]
    assert_eq!(
        std::fs::read_link(&alias).unwrap(),
        std::path::Path::new("target.data")
    );
    let links = super::super::IndexLinks::new(&history).unwrap();
    assert_eq!(links.matches(&alias).unwrap(), cfg!(windows));
    assert!(!links.matches(&scoped.join("control.ts")).unwrap());
    links.finish().unwrap();
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(std::fs::read(root.join(".git/config")).unwrap(), config);
}

/// Examines a listing through the same framed-record visitor used for both Git passes.
fn listing(input: &[u8], records: usize, listing_bytes: u64, record_bytes: u64) -> Listing {
    let mut reader = BufReader::with_capacity(64, Cursor::new(input));
    let mut visited = Vec::new();
    let result = visit_index_records(
        &mut reader,
        IndexListingLimits {
            records,
            listing_bytes,
            record_bytes,
        },
        &mut |header, name| {
            visited.push((header.to_vec(), name.to_vec()));
            Ok(())
        },
    );
    let buffered = reader.buffer().len() as u64;
    Listing {
        result: result.map_err(|error| error.to_string()),
        visited,
        consumed: reader.get_ref().position() - buffered,
        buffered,
    }
}

struct Listing {
    result: Result<bool, String>,
    visited: Vec<(Vec<u8>, Vec<u8>)>,
    consumed: u64,
    buffered: u64,
}

/// Requires EOF or a single overflow byte after the last permitted record.
#[test]
fn index_listing_stops_at_record_count() {
    let record_bytes = RECORD.len() as u64;
    let two_records = [RECORD, RECORD].concat();
    for (input, records, expected, consumed) in [
        (&b""[..], 0, Ok(true), 0),
        (RECORD, 0, Err(LIMIT), 1),
        (RECORD, 1, Ok(false), record_bytes),
        (&two_records[..], 1, Err(LIMIT), record_bytes + 1),
    ] {
        let actual = listing(input, records, 64, record_bytes);
        assert_eq!(
            actual.result.as_ref().copied().map_err(String::as_str),
            expected
        );
        assert_eq!(
            actual.consumed, consumed,
            "{input:?} with {records} records"
        );
        assert_eq!(actual.buffered, input.len() as u64 - consumed);
        let names = if consumed >= record_bytes {
            vec![(b"metadata".to_vec(), b"name\t\xff".to_vec())]
        } else {
            vec![]
        };
        assert_eq!(actual.visited, names);
    }
}

/// Charges the delimiters and disallows partial records at either byte ceiling.
#[test]
fn index_listing_preserves_framing_at_byte_limits() {
    let record_bytes = RECORD.len() as u64;
    let valid = listing(RECORD, 2, record_bytes, record_bytes);
    assert_eq!(valid.result, Ok(false));
    assert_eq!(valid.consumed, record_bytes);
    assert_eq!(
        valid.visited,
        [(b"metadata".to_vec(), b"name\t\xff".to_vec())]
    );

    for (input, total, individual, reason, consumed) in [
        (RECORD, record_bytes - 1, record_bytes, LIMIT, record_bytes),
        (RECORD, 64, record_bytes - 1, LIMIT, record_bytes - 1),
        (
            &RECORD[..RECORD.len() - 1],
            64,
            record_bytes,
            LIMIT,
            record_bytes - 1,
        ),
        (
            &b"missing-tab\0"[..],
            64,
            record_bytes,
            "invalid Git index record",
            12,
        ),
    ] {
        let actual = listing(input, 2, total, individual);
        assert_eq!(
            actual.result.as_ref().copied().map_err(String::as_str),
            Err(reason)
        );
        assert_eq!(actual.consumed, consumed, "{input:?}");
        assert_eq!(actual.visited, []);
    }
}

/// Requires a shared byte allowance across multiple individually admissible records.
#[test]
fn index_listing_shares_the_byte_limit_across_records() {
    let second = &b"metadata\tmore\t\xff\0"[..];
    let input = [RECORD, second].concat();
    let total = input.len() as u64;
    let individual = RECORD.len() as u64;
    let first_record = (b"metadata".to_vec(), b"name\t\xff".to_vec());
    let second_record = (b"metadata".to_vec(), b"more\t\xff".to_vec());

    let valid = listing(&input, 2, total, individual);
    assert_eq!(valid.result, Ok(false));
    assert_eq!(valid.consumed, total);
    assert_eq!(valid.visited, [first_record.clone(), second_record]);

    for budget in [individual, individual + 1, total - 1] {
        let limited = listing(&input, 2, budget, individual);
        assert_eq!(limited.result.as_ref().map_err(String::as_str), Err(LIMIT));
        assert_eq!(limited.consumed, budget + 1, "listing budget {budget}");
        assert_eq!(
            limited.visited.as_slice(),
            std::slice::from_ref(&first_record)
        );
    }
}

/// Unaddressable metadata cannot abort native lookup or weaken protocol and retention limits.
#[test]
fn index_metadata_skips_unaddressable_names_without_weakening_limits() {
    use super::super::{path_from_git_bytes, LinkNames};
    use std::path::Path;
    let header = b"120000 1111111111111111111111111111111111111111 0";
    let mut names = LinkNames::default();
    let mut remaining = 1024;
    names.insert_link(header, b"safe", &mut remaining).unwrap();
    let native_remaining = remaining;
    names
        .insert_blocker(b"unrelated\xff", &mut remaining)
        .unwrap();
    assert_eq!(remaining, native_remaining);
    names
        .insert_link(header, b"unrelated\xff", &mut remaining)
        .unwrap();
    assert_eq!(names.paths.len(), if cfg!(unix) { 2 } else { 1 });
    if cfg!(unix) {
        let raw = path_from_git_bytes(b"unrelated\xff").unwrap();
        assert!(names.paths.get(&raw).unwrap().is_some());
        assert!(remaining < native_remaining);
    } else {
        assert_eq!(remaining, native_remaining);
    }
    assert_eq!(
        names.paths[Path::new("safe")].as_deref(),
        Some("1111111111111111111111111111111111111111")
    );
    names.insert_blocker(b"SAFE", &mut remaining).unwrap();
    assert_eq!(names.paths.get(Path::new("SAFE")), Some(&None));
    let retained = names.paths.len();
    let error = names
        .insert_link(b"120000 invalid 0", b"unrelated\xff", &mut remaining)
        .unwrap_err();
    assert!(
        error.to_string().contains("invalid Git index link ID"),
        "{error}"
    );
    let error = names.insert_link(header, b"other", &mut 0).unwrap_err();
    assert!(error.to_string().contains("byte limit"), "{error}");
    assert_eq!(names.paths.len(), retained);
}

/// Builds a historical scan whose index evidence can afford exactly one selected placeholder.
fn historical_selection_fixture(
    name: &str,
    bytes: usize,
) -> (
    tempfile::TempDir,
    crate::config::Config,
    crate::modes::ChangedGit,
) {
    use crate::config::{CliConfigOverrides, Config, ConfigOverrides};
    use std::sync::Arc;
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir(root.join("features")).unwrap();
    std::fs::create_dir(root.join("e2e")).unwrap();
    std::fs::write(
        root.join("steps.js"),
        "import { Given } from '@cucumber/cucumber'; Given('ready', () => work());",
    )
    .unwrap();
    std::fs::write(root.join("features/steps.rb"), "Given('ruby') { work }\n").unwrap();
    std::fs::write(root.join("e2e/control.feature"), "Feature: Control\n").unwrap();
    std::fs::write(
        root.join("cucumber.json"),
        r#"{"default":{"paths":["e2e/**/*.feature"]}}"#,
    )
    .unwrap();
    std::fs::write(root.join(name), "target.data").unwrap();
    let (git, _) = crate::modes::indexed_link(&root, name);
    let links = super::super::IndexLinks::with_limits(&git, 16 * 1024, bytes).unwrap();
    let config = Config::load_for_cli(
        &root,
        ConfigOverrides::default(),
        CliConfigOverrides::default(),
    )
    .unwrap();
    let mut config = config.with_reference_root(root, true);
    config.index_links = Some(Arc::new(links));
    (directory, config, git)
}

/// Unselected placeholders spend no blob bytes, while every selected consumer still verifies them.
#[test]
fn historical_placeholder_queries_follow_input_selection() {
    for (name, features, definitions, omitted) in [
        ("unused.data", 1, 1, false),
        ("e2e/alias.FEATURE", 1, 1, false),
        ("e2e/control.feature", 0, 1, true),
        ("steps.js", 1, 0, false),
        ("features/alias.feature", 1, 2, true),
    ] {
        for bytes in [0, "target.data".len()] {
            let (_directory, config, _git) = historical_selection_fixture(name, bytes);
            let result = crate::discovery::discover_within_case_policy(
                &config,
                &crate::discovery::DiscoveryBudget::default(),
                true,
                true,
            );
            if name != "unused.data" && bytes == 0 {
                let error = result.unwrap_err();
                assert!(
                    format!("{error:#}").contains("Git link blobs exceed their byte limit"),
                    "{name}: {error:#}"
                );
            } else {
                let files = result.unwrap();
                assert_eq!(files.features.len(), features, "{name}, {bytes}");
                assert_eq!(files.definitions.len(), definitions, "{name}, {bytes}");
                assert_eq!(files.feature_links.incomplete(), omitted, "{name}, {bytes}");
                let links = config.index_links.as_ref().unwrap();
                if name == "unused.data" && bytes == 0 {
                    let error = links.matches(&config.root.join(name)).unwrap_err();
                    assert!(format!("{error:#}").contains("Git link blobs exceed their byte limit"));
                }
                links.finish().unwrap();
            }
        }
    }
}
