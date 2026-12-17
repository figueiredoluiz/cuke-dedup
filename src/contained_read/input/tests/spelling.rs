//! Native source-root spelling controls.

#[cfg(unix)]
use super::super::{
    normalized_prefix_available, platform, spelling_candidate, verified_case_suffix, walk, Access,
    InputRoots,
};
#[cfg(target_os = "macos")]
use super::super::{open_repository_input, OutsideRoots};
use super::super::{same_component_spelling, select_spelling_root};
use std::ffi::OsStr;
#[cfg(unix)]
use std::io;
use std::path::{Path, PathBuf};

/// An existing match in either root takes precedence over every normalized match.
#[test]
fn spelling_root_selection_preserves_existing_match_priority() {
    let project = Path::new("project");
    let library = Path::new("library");
    for (allow, project_match, library_match, expected) in [
        (true, Some(true), Some(false), Some(library)),
        (true, Some(true), Some(true), Some(project)),
        (true, None, Some(true), Some(library)),
        (false, Some(true), None, None),
    ] {
        let matched = select_spelling_root([project, library], allow, |root, normalize| {
            let mode = if root == project {
                project_match
            } else {
                library_match
            };
            Ok((mode == Some(normalize)).then(|| PathBuf::from("steps.rb")))
        })
        .unwrap();
        assert_eq!(matched.map(|(root, _, _)| root), expected);
    }
}

/// Recognizes canonical Unicode candidates while preserving case and unrelated-name controls.
#[test]
fn source_root_candidate_spelling_covers_unicode_composition() {
    for (left, right, case_only, equivalent) in [
        ("project", "PROJECT", true, true),
        ("Café", "Cafe\u{301}", false, true),
        ("SÉTUP", "se\u{301}tup", false, true),
        (
            "\u{03b1}\u{0345}\u{0301}",
            "\u{03b1}\u{0301}\u{0345}",
            false,
            true,
        ),
        ("Café", "Cafe", false, false),
        ("Ａ", "A", false, false),
        ("Café", "Other", false, false),
    ] {
        let left = OsStr::new(left);
        let right = OsStr::new(right);
        assert_eq!(same_component_spelling(left, right, false), case_only);
        assert_eq!(same_component_spelling(left, right, true), equivalent);
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(same_component_spelling(
            OsStr::from_bytes(b"name-\xff"),
            OsStr::from_bytes(b"NAME-\xff"),
            true,
        ));
        assert!(!same_component_spelling(
            OsStr::from_bytes(b"name-\xff"),
            OsStr::from_bytes(b"name-\xfe"),
            true,
        ));
    }
}

/// Canonical candidates need native identity and a prefix without symlink hops.
#[cfg(unix)]
#[test]
fn normalized_root_candidates_require_native_spelling() {
    let (_temp, root, alternate) = unicode_root_fixture();
    let expected = PathBuf::from("steps.rb");
    let source = alternate.join(&expected);
    // A normalization-insensitive volume already resolves the alternate name.
    if alternate.is_dir() {
        assert_eq!(
            verified_case_suffix(&root, &source, true, Access::Source(None)).unwrap(),
            Some(expected)
        );
        return;
    }

    assert_eq!(
        verified_case_suffix(&root, &source, true, Access::Source(None)).unwrap(),
        None,
        "absent"
    );
    std::fs::create_dir(&alternate).unwrap();
    assert_eq!(
        verified_case_suffix(&root, &source, true, Access::Source(None)).unwrap(),
        None,
        "distinct"
    );
    std::fs::remove_dir(&alternate).unwrap();
    std::fs::write(&alternate, b"not a directory").unwrap();
    assert_eq!(
        verified_case_suffix(&root, &source, true, Access::Source(None)).unwrap(),
        None,
        "file"
    );
    std::fs::remove_file(&alternate).unwrap();
    std::os::unix::fs::symlink(&root, &alternate).unwrap();
    assert_eq!(
        verified_case_suffix(&root, &source, true, Access::Source(None)).unwrap(),
        None,
        "alias link"
    );
    assert_eq!(
        verified_case_suffix(&root, &source, false, Access::Source(None)).unwrap(),
        None
    );
    let roots = InputRoots::new(&root, &[]).with_project_alias(&alternate);
    assert_eq!(roots.directory_target(&alternate).unwrap(), Some(root));
}

/// The native fallback keeps exact-prefix and legacy case-variant decisions.
#[cfg(unix)]
#[test]
fn native_root_spelling_keeps_the_existing_case_match() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = parent.join("project");
    let variant = parent.join("PROJECT");
    std::fs::create_dir(&root).unwrap();
    if !variant.is_dir() {
        std::os::unix::fs::symlink(&root, &variant).unwrap();
    }
    let suffix = Path::new("steps.rb");
    assert_eq!(
        verified_case_suffix(&root, &root.join(suffix), false, Access::Source(None)).unwrap(),
        None
    );
    assert_eq!(
        verified_case_suffix(&root, &variant.join(suffix), false, Access::Source(None)).unwrap(),
        Some(suffix.to_path_buf())
    );
}

/// macOS source and directory selection accept a native canonical spelling within the root.
#[cfg(target_os = "macos")]
#[test]
fn macos_normalized_source_root_is_selected_for_ruby_inputs() {
    let (_temp, root, alternate) = unicode_root_fixture();
    let source = root.join("steps.rb");
    std::fs::write(&source, b"steps").unwrap();
    let project = root.with_file_name("project");
    std::fs::create_dir(&project).unwrap();

    let alternate_source = alternate.join("steps.rb");
    let same_dir = alternate.is_dir();
    if !same_dir {
        std::fs::create_dir(&alternate).unwrap();
        std::fs::write(&alternate_source, b"steps").unwrap();
    }
    for roots in [
        InputRoots::new(&root, &[]),
        InputRoots::new(&project, std::slice::from_ref(&root)),
    ] {
        let exact_source = roots.readable_file(&source).unwrap();
        let exact_dir = roots.directory_target(&root).unwrap();
        assert_eq!(exact_source.as_deref(), Some(source.as_path()));
        assert_eq!(exact_dir.as_deref(), Some(root.as_path()));

        if same_dir {
            assert_eq!(
                roots.readable_file(&alternate_source).unwrap(),
                exact_source
            );
            assert_eq!(roots.directory_target(&alternate).unwrap(), exact_dir);
        } else {
            assert!(roots
                .readable_file(&alternate_source)
                .unwrap_err()
                .is::<OutsideRoots>());
            assert!(roots
                .directory_target(&alternate)
                .unwrap_err()
                .is::<OutsideRoots>());
        }
    }
    assert!(open_repository_input(&root, None, &source)
        .unwrap()
        .is_some());
    assert!(open_repository_input(&root, None, &alternate_source)
        .unwrap_err()
        .is::<OutsideRoots>());
}

/// Returns the stored spelling and its canonical equivalent on the fixture's native volume.
#[cfg(unix)]
fn unicode_root_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let composed = parent.join("Café");
    let decomposed = parent.join("Cafe\u{301}");
    std::fs::create_dir(&composed).unwrap();
    let root = std::fs::read_dir(&parent)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let alternate = if root == composed {
        decomposed
    } else {
        composed
    };
    (temp, root, alternate)
}

/// Splitting a normalized spelling retains an explicit final directory requirement.
#[cfg(unix)]
#[test]
fn normalized_spelling_suffix_retains_directory_markers() {
    let root = Path::new("/Café");
    for (request, required) in [
        ("/Cafe\u{301}/steps.rb", false),
        ("/Cafe\u{301}/steps.rb/", true),
        ("/Cafe\u{301}/steps.rb/.", true),
    ] {
        let (_, suffix, normalized) =
            spelling_candidate(root, Path::new(request), true, Access::Source(None)).unwrap();
        assert!(normalized);
        assert_eq!(walk::directory_required(&suffix), required);
    }
}

/// A same-directory candidate cannot use a symlink before its terminal directory.
#[cfg(unix)]
#[test]
fn normalized_prefix_rejects_an_ancestor_symlink() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let direct = parent.join("direct");
    let alias = parent.join("alias");
    let root = direct.join("nested");
    std::fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(&direct, &alias).unwrap();
    let alias_root = alias.join("nested");
    assert!(!platform::same_directory_without_links(&root, Path::new("relative")).unwrap());
    assert!(crate::contained_read::same_directory(&root, &alias_root).unwrap());
    assert!(
        !normalized_prefix_available(platform::same_directory_without_links(&root, &alias_root))
            .unwrap()
    );
    assert!(
        normalized_prefix_available(platform::same_directory_without_links(&root, &root)).unwrap()
    );
}

/// Known native misses and link refusals differ from operational lookup failures.
#[cfg(unix)]
#[test]
fn normalized_prefix_propagates_operational_failures() {
    for errno in [libc::ENOENT, libc::EACCES, libc::ENOTDIR, libc::ELOOP] {
        assert!(!normalized_prefix_available(Err(io::Error::from_raw_os_error(errno))).unwrap());
    }
    for errno in [libc::EIO, libc::EMFILE] {
        let error =
            normalized_prefix_available(Err(io::Error::from_raw_os_error(errno))).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().raw_os_error(),
            Some(errno)
        );
    }
}

/// macOS directory lookup returns the stored entry for its selected native spelling.
#[cfg(target_os = "macos")]
#[test]
fn directory_target_returns_the_stored_spelling() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let composed = root.join("Résumé");
    let decomposed = root.join("Re\u{301}sume\u{301}");
    std::fs::create_dir(&composed).unwrap();
    let stored = std::fs::read_dir(&root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let alternate = if stored == composed {
        decomposed
    } else {
        composed
    };
    let alternate_target = if alternate.is_dir() {
        &stored
    } else {
        std::fs::create_dir(&alternate).unwrap();
        &alternate
    };
    let link = root.join("linked");
    let link_target = if alternate_target == &stored {
        &alternate
    } else {
        &stored
    };
    std::os::unix::fs::symlink(link_target.file_name().unwrap(), &link).unwrap();
    let ordinary = root.join("ordinary");
    std::fs::write(&ordinary, b"regular input").unwrap();

    let roots = InputRoots::new(&root, &[]);
    for (request, expected) in [
        (&stored, &stored),
        (&alternate, alternate_target),
        (&link, &stored),
    ] {
        assert_eq!(
            roots.directory_target(request).unwrap().as_ref(),
            Some(expected)
        );
    }
    assert_eq!(roots.directory_target(&ordinary).unwrap(), None);
}

/// Windows directory targets report the recorded case and distinguish separate siblings.
#[cfg(windows)]
#[test]
fn windows_directory_targets_report_recorded_spelling() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    std::fs::create_dir(root.join("Stored")).unwrap();
    let stored = std::fs::read_dir(&root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let alternate = root.join("stored");
    let expected = if alternate.is_dir() {
        &stored
    } else {
        std::fs::create_dir(&alternate).unwrap();
        &alternate
    };
    let sibling = root.join("Other");
    std::fs::create_dir(&sibling).unwrap();
    let roots = super::super::InputRoots::new(&root, &[]);
    for (request, expected) in [
        (&stored, &stored),
        (&alternate, expected),
        (&sibling, &sibling),
    ] {
        assert_eq!(
            roots.directory_target(request).unwrap().as_ref(),
            Some(expected)
        );
    }
    let ordinary = root.join("ordinary.rb");
    std::fs::write(&ordinary, b"regular input").unwrap();
    assert_eq!(roots.directory_target(&ordinary).unwrap(), None);
    assert_eq!(roots.directory_target(&root.join("missing")).unwrap(), None);
    let alias = root.join("alias");
    match std::os::windows::fs::symlink_dir(alternate.file_name().unwrap(), &alias) {
        Ok(()) => assert_eq!(
            roots.directory_target(&alias).unwrap().as_ref(),
            Some(expected)
        ),
        Err(error) if error.raw_os_error() == Some(1314) => {
            eprintln!("Windows symbolic-link privilege unavailable");
        }
        Err(error) => panic!("could not create directory link fixture: {error}"),
    }
}

/// The runner can reuse an enumerated path for a separate package directory lookup.
#[cfg(windows)]
#[test]
fn windows_directory_targets_reopen_enumerated_descendants() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    let requested = root.join("vendor/gems");
    let mut stored = root.join("vendor/Gems");
    std::fs::create_dir_all(&stored).unwrap();
    if !requested.is_dir() {
        stored = requested.clone();
    }
    let child = stored.join("package/cucumber");
    std::fs::create_dir_all(&child).unwrap();
    let roots = super::super::InputRoots::new(&root, &[]);
    let target = roots.directory_target(&requested).unwrap().unwrap();
    assert_eq!(target, stored);
    let package = std::fs::read_dir(target).unwrap().next().unwrap().unwrap();
    assert_eq!(
        roots
            .directory_target(&package.path().join("cucumber"))
            .unwrap(),
        Some(child)
    );
}

/// A plain root keeps its usable alias when the native name requires verbatim lookup.
#[cfg(windows)]
#[test]
fn windows_directory_targets_keep_usable_aliases_for_verbatim_descendants() {
    use super::super::{platform, Access, InputRoots, OutsideRoots};
    use crate::config::normalize_platform_path;

    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path().canonicalize().unwrap();
    let extended_root = fixture.join("suite");
    std::fs::create_dir(&extended_root).unwrap();
    let root = normalize_platform_path(extended_root.clone());
    assert_ne!(root, extended_root);
    let roots = InputRoots::new(&root, &[]);
    let walked = root.join("walked-alias");
    std::fs::create_dir(&walked).unwrap();
    let target = |path: &Path| {
        let directory = platform::open_root(path, Access::Directory { list: false }).unwrap();
        roots.windows_directory_target((directory, walked.clone()))
    };
    let ordinary = root.join("Stored");
    std::fs::create_dir(&ordinary).unwrap();
    assert_eq!(target(&ordinary).unwrap(), ordinary);
    for name in ["Stored ", "Stored."] {
        let directory = extended_root.join(name);
        std::fs::create_dir(&directory).unwrap();
        assert_eq!(
            roots.windows_directory_output(&directory, &walked).unwrap(),
            walked
        );
        assert!(target(&directory).unwrap_err().is::<OutsideRoots>());
    }
    let outside = fixture.join("suite-sibling").join("Stored ");
    std::fs::create_dir_all(&outside).unwrap();
    assert!(target(&outside).unwrap_err().is::<OutsideRoots>());
}

/// Root admission alone cannot make a verbatim name usable by the next contained lookup.
#[cfg(windows)]
#[test]
fn windows_directory_targets_check_reusable_components_under_verbatim_roots() {
    let root = Path::new(r"\\?\C:\checkout.");
    let roots = super::super::InputRoots::new(root, &[]);
    let walked = root.join(r"vendor\gems");
    let ordinary = root.join(r"Vendor\Gems");
    assert_eq!(
        roots.windows_directory_output(&ordinary, &walked).unwrap(),
        ordinary
    );
    for name in ["AUX.directory", "name:stream", "name.", "name "] {
        let native = root.join(name).join("package");
        assert_eq!(
            roots.windows_directory_output(&native, &walked).unwrap(),
            walked,
            "{name}"
        );
    }
}

/// A denied native name query keeps the walked spelling while other errors stay visible.
#[cfg(windows)]
#[test]
fn windows_directory_spelling_fallback_is_permission_only() {
    use super::super::platform::directory_spelling;
    use std::io::{Error, ErrorKind};

    let walked = PathBuf::from(r"C:\root\walked");
    let native = PathBuf::from(r"C:\root\Walked");
    assert_eq!(
        directory_spelling(Ok(native.clone()), &walked).unwrap(),
        native
    );
    let denied = Err(Error::from(ErrorKind::PermissionDenied));
    assert_eq!(directory_spelling(denied, &walked).unwrap(), walked);
    for kind in [ErrorKind::NotFound, ErrorKind::InvalidData] {
        let result = directory_spelling(Err(Error::from(kind)), &walked);
        assert_eq!(result.unwrap_err().kind(), kind);
    }
}

/// Absolute and relative links preserve the native spelling and the directory-only constraint.
#[cfg(target_os = "macos")]
#[test]
fn macos_normalized_link_targets_keep_native_spelling_and_directory_markers() {
    let (_temp, root, alternate) = unicode_root_fixture();
    if !alternate.is_dir() {
        return; // This native volume keeps the two root names distinct.
    }
    let composed = root.join("stéps.rb");
    let decomposed = root.join("ste\u{301}ps.rb");
    std::fs::write(&composed, b"steps").unwrap();
    let stored = std::fs::read_dir(&root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let variant = if stored == composed {
        decomposed
    } else {
        composed
    };
    let leaf = variant.file_name().unwrap();
    let absolute = alternate.join(leaf);
    let relative = Path::new("..")
        .join(alternate.file_name().unwrap())
        .join(leaf);
    let roots = InputRoots::new(&root, &[]);
    for (index, target) in [absolute, relative].into_iter().enumerate() {
        let valid = root.join(format!("source-{index}.rb"));
        let directory_only = root.join(format!("directory-{index}.rb"));
        std::os::unix::fs::symlink(&target, &valid).unwrap();
        std::os::unix::fs::symlink(target.join("."), &directory_only).unwrap();
        assert_eq!(
            roots.readable_file(&valid).unwrap().as_deref(),
            Some(stored.as_path())
        );
        assert_eq!(roots.readable_file(&directory_only).unwrap(), None);
    }
}
