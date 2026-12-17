use super::super::{platform, InputRoots, OutsideRoots};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

/// Proves the case-only root check still works when only named access is available.
#[test]
fn windows_directory_spelling_verifies_unlistable_renamed_roots() {
    let temp = tempfile::tempdir().unwrap();
    let parent = crate::config::canonical_platform_path(temp.path()).unwrap();
    let requested = parent.join("checkout");
    let stored = parent.join("Checkout");
    let intermediate = parent.join("intermediate");
    fs::create_dir_all(requested.join("features")).unwrap();
    fs::rename(&requested, &intermediate).unwrap();
    fs::rename(&intermediate, &stored).unwrap();
    if !case_alias_exists(&requested) {
        return;
    }

    let roots = InputRoots::new(&requested, &[]);
    let expected = stored.join("features");
    assert_eq!(
        roots.directory_target(&requested.join("features")).unwrap(),
        Some(expected.clone())
    );
    let acl = |args: [&str; 2]| {
        assert!(std::process::Command::new("icacls.exe")
            .arg(&stored)
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    acl(["/deny", "*S-1-1-0:(RD)"]);
    let listing = fs::read_dir(&stored);
    let resolved = roots.directory_target(&requested.join("features"));
    let reopened = roots.directory_target(&expected);
    acl(["/remove:d", "*S-1-1-0"]);

    assert_eq!(listing.unwrap_err().kind(), ErrorKind::PermissionDenied);
    assert_eq!(resolved.unwrap(), Some(expected.clone()));
    assert_eq!(reopened.unwrap(), Some(expected));
}

/// Proves two actual directory spellings can select one reusable vendor package path.
#[test]
fn windows_directory_spelling_reuses_a_verified_fallback_alias() {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("checkout.");
    let stored = root.join("Gems.");
    let alias = root.join("gems.");
    fs::create_dir_all(stored.join("package").join("cucumber")).unwrap();
    if !case_alias_exists(&alias) {
        return;
    }
    assert_eq!(fs::canonicalize(&alias).unwrap(), stored);
    let roots = InputRoots::new(&root, &[]);
    let returned = roots.directory_target(&alias).unwrap().unwrap();
    assert_eq!(returned, alias);
    let package = fs::read_dir(returned).unwrap().next().unwrap().unwrap();
    assert_eq!(
        roots
            .directory_target(&package.path().join("cucumber"))
            .unwrap(),
        Some(alias.join("package").join("cucumber"))
    );
}

/// Full identities distinguish volumes and high bits and refuse unavailable IDs.
#[test]
fn windows_directory_identity_compares_full_ids() {
    let first = (91, (1_u128 << 80) | 42);
    for (candidate, expected) in [
        (first, true),
        ((91, (2_u128 << 80) | 42), false),
        ((92, first.1), false),
    ] {
        assert_eq!(
            platform::same_directory_ids(first, candidate).unwrap(),
            expected
        );
    }
    for id in [0, u128::MAX] {
        let missing = (91, id);
        for (left, right) in [(first, missing), (missing, first), (missing, missing)] {
            let error = platform::same_directory_ids(left, right).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Unsupported);
        }
    }
}

/// Case folding keeps a non-Unicode root alias distinct from an unrelated sibling.
#[test]
fn windows_directory_spelling_preserves_unpaired_units_in_root_aliases() {
    let temp = tempfile::tempdir().unwrap();
    let parent = crate::config::canonical_platform_path(temp.path()).unwrap();
    let stored = parent.join(OsString::from_wide(&[0x00c4, 0xd800]));
    let requested = parent.join(OsString::from_wide(&[0x00e4, 0xd800]));
    let sibling = parent.join(OsString::from_wide(&[0x00c4, 0xd801]));
    let expected = stored.join("features");
    let unrelated = sibling.join("features");
    fs::create_dir_all(&expected).unwrap();
    fs::create_dir_all(&unrelated).unwrap();
    if !case_alias_exists(&requested) {
        return;
    }
    let roots = InputRoots::new(&requested, &[]);
    assert_eq!(
        roots.directory_target(&requested.join("features")).unwrap(),
        Some(expected)
    );
    assert!(roots
        .directory_target(&unrelated)
        .unwrap_err()
        .is::<OutsideRoots>());
}

/// Skips case-alias outcomes only when the native filesystem reports no matching name.
fn case_alias_exists(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(info) => info.is_dir(),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("Windows fixture volume does not resolve the case alias");
            false
        }
        Err(error) => panic!("could not inspect fixture alias: {error}"),
    }
}
