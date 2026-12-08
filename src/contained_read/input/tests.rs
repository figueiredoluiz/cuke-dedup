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
    #[cfg(unix)]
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
    assert_eq!(available(Ok(Some(7))).unwrap(), Some(7));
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
