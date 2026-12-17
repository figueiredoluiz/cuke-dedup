use super::super::{platform, verified_root_spelling, Access, InputRoots, OutsideRoots};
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
    let file = expected.join("helper.rb");
    fs::write(&file, b"# runner helper").unwrap();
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
    let source = roots.readable_file(&file);
    acl(["/remove:d", "*S-1-1-0"]);

    assert_eq!(listing.unwrap_err().kind(), ErrorKind::PermissionDenied);
    assert_eq!(resolved.unwrap(), Some(expected.clone()));
    assert_eq!(reopened.unwrap(), Some(expected));
    assert_eq!(source.unwrap(), Some(file));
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
    let directory = roots
        .directory_target(&requested.join("features"))
        .unwrap()
        .unwrap();
    assert_eq!(directory, expected);
    assert!(roots
        .directory_target(&unrelated)
        .unwrap_err()
        .is::<OutsideRoots>());

    let source = directory.join("helper.rb");
    let link = directory.join("linked.rb");
    fs::write(&source, b"# runner helper").unwrap();
    assert_eq!(roots.readable_file(&source).unwrap(), Some(source.clone()));
    match std::os::windows::fs::symlink_file("helper.rb", &link) {
        Ok(()) => assert_eq!(roots.readable_file(&link).unwrap(), Some(source)),
        Err(error) if error.raw_os_error() == Some(1314) => {
            eprintln!("Windows symbolic-link privilege unavailable");
        }
        Err(error) => panic!("could not create source link fixture: {error}"),
    }
}

/// A failed directory proof reports the error, while a different identity remains a mismatch.
#[test]
fn windows_alternate_root_preserves_proof_errors() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("Root");
    let distinct = temp.path().join("Distinct");
    let nondirectory = temp.path().join("File");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&distinct).unwrap();
    fs::write(&nondirectory, b"").unwrap();
    // A metadata-only open may bypass the restriction, so inject the native open failures.
    for code in [5, 32, 33] {
        let native = std::io::Error::from_raw_os_error(code);
        let error = platform::checked_directory(Err(native)).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(code));
    }
    for access in [Access::Directory { list: false }, Access::Source(None)] {
        assert!(!verified_root_spelling(&root, &distinct, false, access).unwrap());
        let error = verified_root_spelling(&root, &nondirectory, false, access).unwrap_err();
        assert_eq!(root_proof_cause(&error), ErrorKind::InvalidData);
    }
}

/// A missing proof root cannot turn a real source or directory into a candidate miss.
#[test]
fn windows_root_proof_failure_does_not_skip_the_candidate() {
    let temp = tempfile::tempdir().unwrap();
    let parent = crate::config::canonical_platform_path(temp.path()).unwrap();
    // These names have the same Rust uppercase spelling, but Windows cannot match the expansion.
    let missing_root = parent.join("Straße");
    let existing_root = parent.join("STRASSE");
    let candidate = existing_root.join("helper.rb");
    fs::create_dir(&existing_root).unwrap();
    fs::write(&candidate, b"# runner helper").unwrap();
    assert_eq!(
        fs::metadata(&missing_root).unwrap_err().kind(),
        ErrorKind::NotFound
    );

    let roots = InputRoots::new(&missing_root, &[]);
    for lookup in [
        roots.readable_file(&candidate),
        roots.directory_target(&existing_root),
    ] {
        assert_eq!(root_proof_cause(&lookup.unwrap_err()), ErrorKind::NotFound);
    }
    let exact_roots = InputRoots::new(&existing_root, &[]);
    assert_eq!(
        exact_roots.readable_file(&candidate).unwrap(),
        Some(candidate)
    );
    assert_eq!(
        exact_roots
            .readable_file(&existing_root.join("absent.rb"))
            .unwrap(),
        None
    );
}

/// Extracts the native I/O cause from the error that crosses the reader boundary.
fn root_proof_cause(error: &anyhow::Error) -> ErrorKind {
    let proof = error.downcast_ref::<std::io::Error>().unwrap();
    assert_eq!(proof.kind(), ErrorKind::Other);
    proof
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<std::io::Error>())
        .unwrap()
        .kind()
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
