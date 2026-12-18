//! Native case-alias proof controls.

use super::*;

/// The native fallback keeps exact-prefix and legacy case-variant decisions.
#[cfg(unix)]
#[test]
fn native_root_spelling_keeps_the_existing_case_match() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = parent.join("project");
    let variant = parent.join("PROJECT");
    std::fs::create_dir(&root).unwrap();
    let links = usize::from(!variant.is_dir());
    if !variant.is_dir() {
        std::os::unix::fs::symlink(&root, &variant).unwrap();
    }
    let suffix = Path::new("steps.rb");
    assert_eq!(
        verified_case_suffix(&root, &root.join(suffix), false, Access::Source(None), None).unwrap(),
        None
    );
    assert_eq!(
        verified_case_suffix(
            &root,
            &variant.join(suffix),
            false,
            Access::Source(None),
            None
        )
        .unwrap(),
        Some((suffix.to_path_buf(), 0))
    );
    assert_eq!(
        verified_case_suffix(
            &root,
            &variant.join(suffix),
            false,
            Access::Source(None),
            Some(links)
        )
        .unwrap(),
        Some((suffix.to_path_buf(), links))
    );
    if links > 0 {
        assert!(verified_case_suffix(
            &root,
            &variant.join(suffix),
            false,
            Access::Source(None),
            Some(0)
        )
        .unwrap_err()
        .is::<super::super::LinkLimitExceeded>());
    }
}

/// An exact root remains outside native-alias fallback even with a rebase allowance.
#[cfg(unix)]
#[test]
fn exact_root_spelling_does_not_gain_alias_trust() {
    let root = Path::new("/project");
    assert_eq!(
        verified_case_suffix(
            root,
            &root.join("steps.rb"),
            false,
            Access::Source(None),
            Some(0)
        )
        .unwrap(),
        None
    );
}

/// Bounded native proof checks the reached directory without searching its final component.
#[cfg(unix)]
#[test]
fn native_alias_proof_charges_links_and_keeps_terminal_metadata_access() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = parent.join("root");
    let other = parent.join("other");
    let alias = parent.join("linked-root");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert_eq!(
        platform::bounded_same_directory(&root, &alias, 1).unwrap(),
        Some(1)
    );
    assert!(platform::bounded_same_directory(&root, &alias, 0)
        .unwrap_err()
        .is::<super::super::LinkLimitExceeded>());
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&other, &alias).unwrap();
    assert_eq!(
        platform::bounded_same_directory(&root, &alias, 1).unwrap(),
        None
    );
    std::fs::remove_file(&alias).unwrap();
    std::fs::write(&alias, b"regular file").unwrap();
    let error = platform::bounded_same_directory(&root, &alias, 1).unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        Some(std::io::ErrorKind::NotADirectory)
    );
    assert_eq!(bounded_case_hops(&root, &alias, 1).unwrap(), None);
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let original = std::fs::metadata(&root).unwrap().permissions();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
    let result = platform::bounded_same_directory(&root, &alias, 1);
    std::fs::set_permissions(&root, original).unwrap();
    assert_eq!(result.unwrap(), Some(1));
}
