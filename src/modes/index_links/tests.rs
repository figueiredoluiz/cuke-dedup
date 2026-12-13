use super::*;
use crate::config::canonical_platform_path;
use std::fs;

/// Compare two native spellings of one directory, then replace the indexed entry during analysis.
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
    let error = check(&"x".repeat(4096), 1).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::InvalidFilename
    );
}

/// A listing that looks plausible up to a malformed record must never authorize a partial result.
#[test]
fn reject_invalid_link_listings_and_short_batch_records() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = canonical_platform_path(directory.path()).unwrap();
    fs::write(root.join("a"), "abc").unwrap();
    let (mut view, oid) = crate::modes::indexed_link(&root, "a");
    let tool = root.join("fixture-git");
    view.executable.clone_from(&tool);
    let listing = format!("120000 {oid} 0\\ta\\000");
    let configure = |list: &str, batch: &str| {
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
        fs::write(&tool, script).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    };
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
        configure(record, "exit 1");
        let error = IndexLinks::new(&view).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
    let pair = format!("printf '{listing}100644 {oid} 0\\tA\\000'");
    configure(&pair, "exit 1");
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
        configure(&format!("printf '{listing}'"), batch);
        let links = IndexLinks::new(&view).unwrap();
        let error = links.matches(&root.join("a")).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
}
