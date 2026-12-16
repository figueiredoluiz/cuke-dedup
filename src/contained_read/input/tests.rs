//! Containment-walker candidate classification tests.

use super::*;

/// A missing or unreadable candidate permits fallback; an infrastructure failure stops lookup.
#[test]
fn source_candidate_io_outcomes_preserve_unknowns() {
    for kind in [
        io::ErrorKind::NotFound,
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::NotADirectory,
    ] {
        assert!(
            available::<()>(Err(io::Error::from(kind).into()))
                .unwrap()
                .is_none(),
            "a {kind:?} candidate must miss like an absent file"
        );
    }
    let failure = io::Error::other("descriptor allocation failed");
    assert!(
        available::<()>(Err(failure.into())).is_err(),
        "an unknown I/O failure must stay an error, not a miss"
    );
    // A name the filesystem cannot store misses its candidate like an absent file.
    #[cfg(unix)]
    assert!(
        available::<()>(Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG).into()))
            .unwrap()
            .is_none()
    );
    // A component refusal misses its candidate; other payloads stay failures.
    assert!(available::<()>(Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        UnsupportedComponent
    )
    .into()))
    .unwrap()
    .is_none());
    // An uninspectable reparse point stays unknown: Ruby may still open that candidate.
    assert!(
        available::<()>(Err(io::Error::new(
            io::ErrorKind::InvalidData,
            UnsupportedLink
        )
        .into()))
        .is_err(),
        "an uninspectable reparse point must stay an error, not a miss"
    );
    assert_eq!(available(Ok(Some(7))).unwrap(), Some(7));
}

/// Descriptor exhaustion stops source lookup instead of looking like an absent file.
#[cfg(unix)]
#[test]
fn descriptor_exhaustion_is_a_source_lookup_failure() {
    for errno in [libc::EMFILE, libc::ENFILE] {
        let result = available::<()>(Err(io::Error::from_raw_os_error(errno).into()));
        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(errno)
        );
    }
}

/// Directory leaves, marker strings and alias hop accounting keep their boundary outcomes.
#[test]
fn walker_boundaries_keep_classifications_and_messages() {
    assert_eq!(
        io::Error::new(io::ErrorKind::InvalidInput, UnsupportedComponent).to_string(),
        "unsupported Windows path component"
    );
    assert_eq!(
        io::Error::other(ParentUnavailable).to_string(),
        "a parent directory could not be opened for this lookup"
    );
    assert_eq!(
        io::Error::new(io::ErrorKind::InvalidData, UnsupportedLink).to_string(),
        "unsupported reparse point"
    );
}

/// Alias hop counting counts only symlink hops and refuses over-limit chains.
#[test]
#[cfg(unix)]
fn alias_hops_counts_symlinks_and_refuses_over_limit() {
    let directory = tempfile::tempdir().unwrap();
    let base = crate::contained_read::canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir_all(base.join("a/b")).unwrap();
    std::fs::write(base.join("a/b/marker.rb"), "").unwrap();
    // Dots inside the spelling are walked; only symlinks count as hops.
    let dotted = base.join("a/./b/../b/marker.rb");
    assert_eq!(super::platform::alias_hops(&dotted, 40), Some(0));
    // A forty-one-symlink chain of relative targets exceeds the lookup limit and refuses.
    std::fs::write(base.join("m0.rb"), "").unwrap();
    for index in 1..=41 {
        let hop = base.join(format!("m{index}.rb"));
        std::os::unix::fs::symlink(format!("m{}.rb", index - 1), &hop).unwrap();
    }
    let link = base.join("m41.rb");
    assert_eq!(super::platform::alias_hops(&link, 40), None);
    assert_eq!(super::platform::alias_hops(&link, 50), Some(41));
}

/// Accepts only opened regular leaf handles, preserving independent hard-link spellings.
#[cfg(unix)]
#[test]
fn unix_input_checks_opened_leaf_type() {
    use std::io::Read;

    let fixture = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(fixture.path()).unwrap();
    let path = root.join("feature.txt");
    std::fs::write(&path, "feature input").unwrap();
    assert_eq!(
        InputRoots::new(&root, &[])
            .readable_file(&path)
            .unwrap()
            .as_ref(),
        Some(&path)
    );
    let hard_link = root.join("other.txt");
    std::fs::hard_link(&path, &hard_link).unwrap();
    for path in [&path, &hard_link] {
        let mut input = open_repository_input(&root, None, path).unwrap().unwrap();
        let mut text = String::new();
        input.read_to_string(&mut text).unwrap();
        assert_eq!(text, "feature input");
    }
    let directory = File::open(&root).unwrap();
    let name = path.file_name().unwrap();
    let regular = platform::open_component_using(
        &directory,
        name,
        true,
        || File::open(&path),
        File::metadata,
    );
    assert!(matches!(regular, Ok(Entry::File(_))));
    let result = platform::open_component_using(
        &directory,
        name,
        true,
        || directory.try_clone(),
        File::metadata,
    );
    let Err(error) = result else {
        panic!("directory handle admitted as a regular file");
    };
    assert_eq!(error.to_string(), NOT_REGULAR);
    assert!(available::<()>(Err(error.into())).unwrap().is_none());
    assert_eq!(
        InputRoots::new(&root, &[]).directory_target(&root).unwrap(),
        Some(root)
    );
}

/// An unsuccessful inspection of an already opened leaf stays an operational error.
#[cfg(unix)]
#[test]
fn unix_input_preserves_failed_handle_metadata() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("feature.txt");
    std::fs::write(&path, "feature input").unwrap();
    let directory = File::open(fixture.path()).unwrap();
    let name = path.file_name().unwrap();

    let missing = platform::open_component_using(
        &directory,
        name,
        true,
        || Err(io::Error::from_raw_os_error(libc::ENOENT)),
        |_| panic!("a failed open has no handle to inspect"),
    );
    assert!(available(missing.map(Some).map_err(Into::into))
        .unwrap()
        .is_none());

    for errno in [libc::ENOENT, libc::EACCES] {
        let result = platform::open_component_using(
            &directory,
            name,
            true,
            || File::open(&path),
            |_| Err(io::Error::from_raw_os_error(errno)),
        );
        let propagated = match available(result.map(Some).map_err(Into::into)) {
            Err(error) => error,
            Ok(_) => panic!("opened leaf inspection was treated as a pathname result"),
        };
        let error = propagated.downcast_ref::<io::Error>().unwrap();
        assert_eq!(
            error.kind(),
            io::ErrorKind::Other,
            "an opened leaf needs inspection"
        );
        assert_eq!(
            error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<io::Error>())
                .and_then(io::Error::raw_os_error),
            Some(errno)
        );
    }
}
