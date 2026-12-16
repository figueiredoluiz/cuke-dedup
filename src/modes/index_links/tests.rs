#[cfg(target_os = "linux")]
use super::native_entry::{names_still_match, same_hard_link_entry};
#[cfg(unix)]
use super::*;
#[cfg(unix)]
use crate::config::canonical_platform_path;
#[cfg(unix)]
use std::fs;

mod listing;

/// Compare two native spellings of one directory, then replace the indexed entry during analysis.
#[cfg(unix)]
#[test]
fn folded_lookup_checks_live_files_before_accepting_aliases() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let path = root.join("steps/a");
    fs::create_dir(root.join("steps")).unwrap();
    fs::write(&path, "target").unwrap();
    let (view, _) = crate::modes::indexed_link(&root, "steps/a");
    let mut links = IndexLinks::new(&view).unwrap();
    assert!(!links.matches(&root.with_file_name("outside")).unwrap());
    if !root.join("STEPS").exists() {
        symlink("steps", root.join("STEPS")).unwrap();
    }
    let alias = root.join("STEPS/a");
    assert!(links.matches(&alias).unwrap());
    fs::write(&path, "change").unwrap();
    assert!(!links.matches(&alias).unwrap());
    // Two matching index entries must not resolve by iteration order.
    let key = fold(Path::new("steps/a"));
    links.folded.get_mut(&key).unwrap().push("steps/a".into());
    let error = links.matches(&alias).unwrap_err();
    assert!(error.to_string().contains("ambiguous Git index link"));
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let error = links.matches(&path).unwrap_err();
    assert!(format!("{error:#}").contains("candidate changed during discovery"));
    links.finish().unwrap();
}

/// Keeps prior key equivalences and preserves component boundaries after folding.
#[test]
fn folded_keys_preserve_existing_component_equivalences() {
    use super::native_entry::fold;
    use std::path::Path;

    for (left, right, equivalent) in [
        ("FEATURES/LOGIN.feature", "features/login.feature", true),
        ("caf\u{e9}.feature", "cafe\u{301}.feature", true),
        ("I.feature", "ı.feature", true),
        ("gross.feature", "groß.feature", true),
        ("groẞ.feature", "gross.feature", true),
        ("gro/ß.feature", "gros/s.feature", false),
        ("groẞ.feature", "grow.feature", false),
    ] {
        assert_eq!(
            fold(Path::new(left)) == fold(Path::new(right)),
            equivalent,
            "{left:?} and {right:?}"
        );
    }
}

/// Groups Unicode spellings as candidates and lets the filesystem decide entry identity.
#[cfg(unix)]
#[test]
fn folded_lookup_groups_unicode_without_granting_native_identity() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    let name = "groß.feature";
    let indexed = root.join(name);
    let alternate = root.join("groẞ.feature");
    fs::write(&indexed, "target").unwrap();
    let same_entry = alternate.exists();
    let (view, _) = crate::modes::indexed_link(&root, name);
    if !same_entry {
        // Leave the distinct sibling untracked so this exercises alternate identity.
        fs::write(&alternate, "target").unwrap();
    }
    let links = IndexLinks::new(&view).unwrap();
    assert!(
        links.contains(&alternate),
        "the uppercase sharp S must be considered"
    );
    assert_eq!(links.matches(&alternate).unwrap(), same_entry);
    assert!(links.matches(&indexed).unwrap());
    assert!(!links.contains(&root.join("other.feature")));
    links.finish().unwrap();
}

/// Skips an unaddressable wider spelling while keeping existing errors for legacy candidates.
#[cfg(target_os = "linux")]
#[test]
fn unaddressable_wider_index_spellings_are_misses() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    fs::write(root.join("control.feature"), "target").unwrap();
    let (mut view, oid) = crate::modes::indexed_link(&root, "control.feature");
    let tool = root.join("fixture-git");
    view.executable.clone_from(&tool);

    let counts: Vec<_> = (1..=4096).collect();
    for (live, indexed, legacy) in [("ß", "ẞ", false), ("i", "ı", true)] {
        let first_invalid = counts.partition_point(|&count| {
            let name = format!("{}.feature", indexed.repeat(count));
            !native_filename_is_unaddressable(&root.join(name))
        });
        let count = counts[first_invalid];
        let live = root.join(format!("{}.feature", live.repeat(count)));
        let indexed = format!("{}.feature", indexed.repeat(count));
        if native_filename_is_unaddressable(&live) {
            eprintln!("the test filesystem has no filename width difference for this pair");
            continue;
        }
        fs::write(&live, "target").unwrap();
        let list = format!("printf '120000 {oid} 0\\t{indexed}\\000'");
        configure_fixture_git(&tool, &list, "exit 1");
        let links = IndexLinks::new(&view).unwrap();
        assert!(links.contains(&live));
        let result = links.matches(&live);
        if legacy {
            let error = result.unwrap_err();
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::InvalidFilename
            );
        } else {
            assert!(!result.unwrap());
        }
        links.finish().unwrap();
    }
}

/// Uses the test volume's own filename limit to distinguish missing and invalid paths.
#[cfg(target_os = "linux")]
fn native_filename_is_unaddressable(path: &Path) -> bool {
    match path.symlink_metadata().unwrap_err().kind() {
        std::io::ErrorKind::InvalidFilename => true,
        std::io::ErrorKind::NotFound => false,
        error => panic!("cannot determine the native filename limit: {error:?}"),
    }
}

/// Rejects a non-native Windows component in a wider candidate before probing the filesystem.
#[cfg(windows)]
#[test]
fn wider_index_spellings_skip_non_native_windows_components() {
    use super::{same_entry, WorkBudget};
    use std::path::Path;

    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(directory.path()).unwrap();
    let native = root.canonicalize().unwrap();
    let check = |indexed, selected| {
        same_entry(
            &root,
            Path::new(indexed),
            &native.join(selected),
            &mut WorkBudget::new(1),
        )
    };

    std::fs::write(root.join("control.feature"), "target").unwrap();
    assert!(check("control.feature", "control.feature").unwrap());
    assert!(!check(r"groẞ.\barrel.ts", r"groß.\barrel.ts").unwrap());
    let legacy = check(r"GROẞ.\barrel.ts", r"groẞ.\barrel.ts").unwrap_err();
    assert!(legacy.to_string().contains("cannot verify Git index alias"));
}

/// Distinguish a unique entry from a second directory entry, a redirected parent and an exhausted lookup.
#[cfg(target_os = "linux")]
#[test]
fn folded_lookup_checks_native_entry_identity() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let file = root.join("a");
    fs::write(&file, "one").unwrap();
    use std::os::unix::ffi::OsStrExt;
    let raw = |bytes: &'static [u8]| Path::new(std::ffi::OsStr::from_bytes(bytes));
    assert_eq!(fold(raw(b"a\xff")), raw(b"A\xff"));
    let check =
        |name: &str, work| same_entry(root, Path::new(name), &file, &mut WorkBudget::new(work));
    assert!(check("a", 1).unwrap());
    assert!(check("a", 0)
        .unwrap_err()
        .to_string()
        .contains("alias lookup exceeds"));
    fs::write(root.join("other"), "one").unwrap();
    assert!(!check("other", 1).unwrap());
    symlink("a", root.join("link")).unwrap();
    assert!(!check("link", 1).unwrap());
    fs::create_dir(root.join("sub")).unwrap();
    fs::hard_link(&file, root.join("sub/a")).unwrap();
    assert!(!check("sub/a", 2).unwrap());
    assert!(check("a", 1).unwrap());
}

/// A wider spelling candidate cannot reuse the Linux proof for existing hard-link groups.
#[cfg(target_os = "linux")]
#[test]
fn expanded_spelling_candidates_withhold_linux_hard_link_proof() {
    use std::os::unix::ffi::OsStrExt;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let indexed = Path::new("gross.feature");
    let path = root.join(indexed);
    fs::write(&path, "target").unwrap();
    fs::hard_link(&path, root.join("anchor")).unwrap();
    for name in ["groß.feature", "groẞ.feature"] {
        let alias = root.join(name);
        if !alias.exists() {
            fs::hard_link(&path, &alias).unwrap();
        }
    }

    let check = |name| same_entry(root, indexed, &root.join(name), &mut WorkBudget::new(1));
    assert!(!check("groẞ.feature").unwrap());
    let exhausted = check("groß.feature").unwrap_err();
    assert!(exhausted.to_string().contains("alias lookup exceeds"));
    assert!(check("gross.feature").unwrap());

    let raw = Path::new(std::ffi::OsStr::from_bytes(b"raw-\xff"));
    let raw_path = root.join(raw);
    fs::hard_link(&path, &raw_path).unwrap();
    assert!(same_entry(root, raw, &raw_path, &mut WorkBudget::new(1)).unwrap());
}

/// A matching inode still needs an unambiguous directory entry and a readable parent.
#[cfg(target_os = "linux")]
#[test]
fn hard_link_entry_lookup_checks_names_and_parent_errors() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let selected = root.join("selected");
    let indexed = root.join("indexed");
    fs::write(&selected, "target").unwrap();
    fs::hard_link(&selected, &indexed).unwrap();
    let expected = fs::symlink_metadata(&selected).unwrap();
    let check =
        |path, limit| same_hard_link_entry(path, &selected, &expected, &mut WorkBudget::new(limit));
    assert!(!check(&indexed, 2).unwrap());
    assert!(check(&selected, 0).unwrap());
    let exhausted = check(&indexed, 0).unwrap_err();
    assert!(exhausted.to_string().contains("alias lookup exceeds"));

    let absent = root.join("absent");
    for limit in [1, 2] {
        assert!(check(&absent, limit)
            .unwrap_err()
            .to_string()
            .contains("alias lookup exceeds"));
    }
    assert!(!check(&absent, 3).unwrap());

    fs::remove_file(&indexed).unwrap();
    assert!(
        !check(&indexed, 10).unwrap(),
        "a removed name has no live entry"
    );

    let missing = root.join("removed-parent/indexed");
    let error = check(&missing, 10).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
}

/// Requires each live spelling to retain the initially observed plain inode.
#[cfg(target_os = "linux")]
#[test]
fn hard_link_rechecks_require_the_expected_live_inode() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let selected = directory.path().join("selected");
    let alias = directory.path().join("alias");
    fs::write(&selected, "target").unwrap();
    fs::hard_link(&selected, &alias).unwrap();
    let expected = fs::symlink_metadata(&selected).unwrap();
    let check =
        |left, right, limit| names_still_match(left, right, &expected, &mut WorkBudget::new(limit));
    assert!(check(&selected, &alias, 2).unwrap());
    let exhausted = check(&selected, &alias, 1).unwrap_err();
    assert!(exhausted.to_string().contains("alias lookup exceeds"));

    fs::remove_file(&alias).unwrap();
    for (left, right) in [(&selected, &alias), (&alias, &selected)] {
        assert!(!check(left, right, 2).unwrap());
    }
    fs::write(&alias, "target").unwrap();
    assert!(!check(&selected, &alias, 2).unwrap());
    fs::remove_file(&alias).unwrap();
    symlink(&selected, &alias).unwrap();
    assert!(!check(&selected, &alias, 2).unwrap());
}

/// A listing that looks plausible up to a malformed record must never authorize a partial result.
#[cfg(unix)]
#[test]
fn reject_invalid_link_listings_and_short_batch_records() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    fs::write(root.join("a"), "abc").unwrap();
    let (mut view, oid) = crate::modes::indexed_link(&root, "a");
    let tool = root.join("fixture-git");
    view.executable.clone_from(&tool);
    let listing = format!("120000 {oid} 0\\ta\\000");
    for (record, reason) in [
        ("exit 128", "failed to list Git index links"),
        ("printf truncated", "listing exceeds"),
        (
            "printf '120000 bad 0\\ta\\000'",
            "invalid Git index link ID",
        ),
        (
            &format!("printf '120000 {oid} 0\\t../a\\000'"),
            "invalid relative Git index link",
        ),
    ] {
        configure_fixture_git(&tool, record, "exit 1");
        let error = IndexLinks::new(&view).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
    let pair = format!("printf '{listing}100644 {oid} 0\\tA\\000'");
    configure_fixture_git(&tool, &pair, "exit 1");
    let bytes = format!("120000 {oid} 0\ta\0").len();
    let small = IndexLinks::with_limits(&view, bytes, 3).unwrap_err();
    assert!(small.to_string().contains("aliases exceed"), "{small}");
    let links = IndexLinks::with_limits(&view, bytes + 2, 3).unwrap();
    assert!(!links.contains(&root.join("A")));
    assert!(links.contains(&root.join("a")));
    for (batch, reason) in [
        ("printf '%s blob bad\\n' \"$object\"", "invalid digit"),
        (
            "printf '%s blob 3\\nabc!' \"$object\"",
            "invalid Git blob framing",
        ),
    ] {
        configure_fixture_git(&tool, &format!("printf '{listing}'"), batch);
        let links = IndexLinks::new(&view).unwrap();
        let error = links.matches(&root.join("a")).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
}

/// Provides controlled Git listings and blob replies through a local executable fixture.
#[cfg(unix)]
fn configure_fixture_git(tool: &Path, list: &str, batch: &str) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        r#"#!/bin/sh
case "$*" in
  *" config "*) echo false ;;
  *" ls-files "*) {list} ;;
  *" cat-file "*) read -r object; {batch} ;;
  *) exit 1 ;;
esac
"#
    );
    fs::write(tool, script).unwrap();
    fs::set_permissions(tool, fs::Permissions::from_mode(0o700)).unwrap();
}
