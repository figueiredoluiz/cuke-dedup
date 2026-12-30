//! Containment-walker candidate classification tests.

use super::*;

#[cfg(unix)]
mod alias_proof;
#[cfg(target_os = "linux")]
mod observation;
#[cfg(unix)]
mod rebases;
mod spelling;
#[cfg(windows)]
mod windows_spelling;

/// The unlinked reader accepts only child names under its selected directory.
#[test]
fn unlinked_file_requires_named_children() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("parent");
    std::fs::create_dir(&parent).unwrap();
    std::fs::write(temp.path().join("outside"), "outside").unwrap();
    std::fs::write(parent.join("inside"), "inside").unwrap();
    for path in [
        Path::new(""),
        Path::new("../outside"),
        &temp.path().join("outside"),
    ] {
        assert!(
            open_unlinked_file(&parent, path).unwrap().is_none(),
            "{path:?}"
        );
    }
    let file = open_unlinked_file(&parent, Path::new("inside"))
        .unwrap()
        .unwrap();
    assert_eq!(std::io::read_to_string(file).unwrap(), "inside");
}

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

/// Verification failures after opening a directory leave inventory unknown.
#[test]
fn directory_verification_errors_do_not_hide_opened_directories() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    let roots = InputRoots::new(&root, &[]);
    assert_eq!(
        roots
            .directory_target_using(&root, |(_, target)| Ok(target))
            .unwrap(),
        Some(root.clone())
    );
    assert_eq!(
        roots
            .directory_target_using(&root.join("missing"), |_| {
                panic!("a missing directory must not be verified")
            })
            .unwrap(),
        None
    );
    for kind in [
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::NotFound,
        io::ErrorKind::Other,
    ] {
        let error = roots
            .directory_target_using(&root, |_| Err(io::Error::from(kind).into()))
            .expect_err("verification failure after an open must stay an error");
        assert_eq!(error.downcast_ref::<io::Error>().unwrap().kind(), kind);
    }
    let refused = roots
        .directory_target_using(&root, |_| Err(OutsideRoots.into()))
        .unwrap_err();
    assert!(refused.is::<OutsideRoots>());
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

/// Creates a relative link chain followed by the supplied final redirect.
#[cfg(unix)]
fn redirect_chain(root: &Path, prefix: &str, hops: usize, destination: &Path) -> PathBuf {
    let mut next = destination.to_owned();
    for index in 1..=hops {
        let name = PathBuf::from(format!("{prefix}-{index}"));
        std::os::unix::fs::symlink(&next, root.join(&name)).unwrap();
        next = name;
    }
    root.join(next)
}

/// Keeps the caller's hop-limit outcome ahead of resolving an excess absolute redirect.
#[cfg(unix)]
#[test]
fn exhausted_links_stop_before_absolute_rebase() {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    let root = base.join("checkout");
    std::fs::create_dir_all(root.join("kept")).unwrap();
    let source = root.join("kept/helper.rb");
    std::fs::write(&source, "# helper").unwrap();
    let outside = base.join("other");
    std::fs::create_dir(&outside).unwrap();
    let limit = Access::Source(None).link_limit();
    let exact = redirect_chain(&root, "exact", limit, &root.join("kept"));
    let too_long = redirect_chain(&root, "over", limit + 1, &outside);
    let refused = redirect_chain(&root, "refused", 1, &outside);
    let roots = InputRoots::new(&root, &[]);
    assert_eq!(
        roots.readable_file(&exact.join("helper.rb")).unwrap(),
        Some(source)
    );
    assert_eq!(
        roots.directory_target(&exact).unwrap(),
        Some(root.join("kept"))
    );
    assert_eq!(
        roots.readable_file(&too_long.join("helper.rb")).unwrap(),
        None
    );
    assert_eq!(roots.directory_target(&too_long).unwrap(), None);
    assert!(roots
        .directory_target(&refused)
        .unwrap_err()
        .is::<OutsideRoots>());

    let git_over = redirect_chain(&root, "git", Access::Git.link_limit() + 1, &outside);
    let error = open_repository_input(&root, None, &git_over).unwrap_err();
    assert!(error.to_string().contains("too many links"));
    assert!(open_repository_input(&root, None, &refused)
        .unwrap_err()
        .is::<OutsideRoots>());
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
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&path).is_err() {
        let probe =
            platform::open_component(&directory, name, true, Access::Feature, false, true, false);
        let Err(denied) = probe else {
            panic!("an unreadable feature yielded a content handle");
        };
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(denied.to_string(), "regular feature file is not readable");
        assert!(open_repository_input(&root, None, &path).is_err());
    }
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

#[cfg(unix)]
std::thread_local! {
    pub(super) static FEATURE_NAME_FAILURE: std::cell::Cell<Option<io::ErrorKind>> = const { std::cell::Cell::new(None) };
    static LEAF_OPEN_FAILURE: std::cell::Cell<Option<(&'static str, i32)>> = const {
        std::cell::Cell::new(None)
    };
}

/// Supplies one open error for the named leaf on the current test thread.
#[cfg(unix)]
pub(super) fn injected_leaf_open_error(name: &std::ffi::OsStr) -> Option<io::Error> {
    LEAF_OPEN_FAILURE.with(|failure| {
        let (expected, errno) = failure.get()?;
        if name != expected {
            return None;
        }
        failure.set(None);
        Some(io::Error::from_raw_os_error(errno))
    })
}

/// Creates two ordered Ruby load roots and a selected source containing the supplied requests.
#[cfg(any(unix, windows))]
fn ruby_dependency_fixture(source: &str) -> (tempfile::TempDir, PathBuf) {
    let fixture = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(fixture.path()).unwrap();
    for name in ["first", "second"] {
        std::fs::create_dir(root.join(name)).unwrap();
    }
    std::fs::write(
        root.join(".cuke-dedup.json"),
        r#"{"rubyLoadPaths":["first","second"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("entry.rb"), source).unwrap();
    (fixture, root)
}

/// Returns the resolved targets of a selected Ruby source under its configured load paths.
#[cfg(any(unix, windows))]
fn ruby_dependency_targets(root: &Path) -> Vec<PathBuf> {
    use crate::config::Config;
    use crate::discovery::{DiscoveredFiles, ExcludeSet};
    use crate::ruby::{RubyAdapter, RUBY};
    use crate::source_adapter::{SourceFile, StatefulSourceAdapter};

    let config = Config::load(root, Default::default()).unwrap();
    let mut files = DiscoveredFiles {
        definitions: vec![SourceFile {
            path: root.join("entry.rb"),
            language: RUBY,
        }],
        ..DiscoveredFiles::default()
    };
    RubyAdapter::discover_dependencies(&config, &ExcludeSet::default(), &mut files);
    assert_eq!(files.errors, Vec::<String>::new());
    assert_eq!(
        files.dependency_gaps.len(),
        0,
        "source misses and request refusals must stay local to the load"
    );
    files
        .dependencies
        .into_iter()
        .map(|edge| edge.target)
        .collect()
}

/// Playwright keeps its configured spelling and distinguishes a failed lookup from a miss.
#[cfg(unix)]
#[test]
fn framework_literals_report_file_lookup_errors() {
    use crate::framework_descriptor::framework_pattern;
    let dir = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(dir.path()).unwrap();
    std::fs::write(root.join("smoke"), "").unwrap();
    let mut warnings = Vec::new();
    let pattern =
        |path, warnings: &mut Vec<String>| framework_pattern(&root, path, "feature", warnings);
    assert_eq!(
        pattern("missing", &mut warnings).as_deref(),
        Some("missing/**/*.feature")
    );
    assert_eq!(pattern("smoke", &mut warnings).as_deref(), Some("smoke"));
    assert!(warnings.is_empty());
    for errno in [libc::EIO, libc::EACCES] {
        warnings.clear();
        LEAF_OPEN_FAILURE.set(Some(("smoke", errno)));
        assert_eq!(
            pattern("smoke", &mut warnings).as_deref(),
            Some("smoke/**/*.feature")
        );
        assert_eq!(LEAF_OPEN_FAILURE.take(), None);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("smoke"));
        assert!(warnings[0].contains(&io::Error::from_raw_os_error(errno).to_string()));
    }
    std::os::unix::fs::symlink("smoke", root.join("inside")).unwrap();
    for path in ["inside", "smoke"] {
        warnings.clear();
        FEATURE_NAME_FAILURE.set(Some(io::ErrorKind::Other));
        assert_eq!(pattern(path, &mut warnings).as_deref(), Some(path));
        assert_eq!(FEATURE_NAME_FAILURE.take(), None);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("native spelling"));
        assert!(warnings[0].contains(path));
        warnings.clear();
        assert_eq!(pattern(path, &mut warnings).as_deref(), Some(path));
        assert!(warnings.is_empty());
    }
}

/// Descriptor exhaustion refuses one Ruby load while a missing file permits fallback.
#[cfg(unix)]
#[test]
fn descriptor_exhaustion_stops_ruby_candidate_fallback() {
    let (_fixture, root) = ruby_dependency_fixture("require 'probe'\nrequire 'control'\n");
    let first = root.join("first/probe.rb");
    let second = root.join("second/probe.rb");
    let control = root.join("second/control.rb");
    std::fs::write(&second, "").unwrap();
    std::fs::write(&control, "").unwrap();
    assert_eq!(ruby_dependency_targets(&root), [second, control.clone()]);

    std::fs::write(&first, "").unwrap();
    assert_eq!(ruby_dependency_targets(&root), [first, control.clone()]);
    for errno in [libc::EMFILE, libc::ENFILE] {
        LEAF_OPEN_FAILURE.set(Some(("probe.rb", errno)));
        assert_eq!(
            ruby_dependency_targets(&root).as_slice(),
            std::slice::from_ref(&control),
            "a failed first open with errno {errno} must stop that Ruby load"
        );
        assert_eq!(LEAF_OPEN_FAILURE.take(), None);
    }
}

/// A metadata-only directory lookup verifies the opened kind even after an earlier directory stat.
#[cfg(windows)]
#[test]
fn windows_directory_open_verifies_the_returned_handle() {
    use cap_primitives::fs as handle;

    let fixture = tempfile::tempdir().unwrap();
    let directory = Path::new("directory");
    let file = Path::new("source.rb");
    std::fs::create_dir(fixture.path().join(directory)).unwrap();
    std::fs::write(fixture.path().join(file), "").unwrap();
    let parent =
        handle::open_ambient_dir(fixture.path(), cap_primitives::ambient_authority()).unwrap();
    let directory_stat = handle::stat(&parent, directory, handle::FollowSymlinks::No).unwrap();
    let file_stat = handle::stat(&parent, file, handle::FollowSymlinks::No).unwrap();
    let access = Access::Directory { list: false };
    let open =
        |name, stat| platform::open_regular_component(&parent, name, false, access, true, stat);

    let Entry::Directory(opened) = open(directory, &directory_stat).unwrap() else {
        panic!("metadata-only open did not retain the directory handle");
    };
    assert!(opened.metadata().unwrap().is_dir());

    let Err(error) = open(file, &directory_stat) else {
        panic!("opened file was accepted as a directory after a directory stat");
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "Git input path changed during lookup");

    let Err(error) = open(file, &file_stat) else {
        panic!("a known file was accepted for a directory lookup");
    };
    assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
}

/// A known regular file in place of a parent lets Ruby search its next load root.
#[cfg(windows)]
#[test]
fn windows_ruby_falls_back_after_a_non_directory_parent() {
    let (_fixture, root) = ruby_dependency_fixture("require 'pkg/item'\n");
    std::fs::create_dir(root.join("second/pkg")).unwrap();
    let first_parent = root.join("first/pkg");
    let second = root.join("second/pkg/item.rb");
    std::fs::write(&second, "").unwrap();
    std::fs::write(&first_parent, "").unwrap();
    assert_eq!(ruby_dependency_targets(&root), [second]);

    std::fs::remove_file(&first_parent).unwrap();
    std::fs::create_dir(&first_parent).unwrap();
    let first = first_parent.join("item.rb");
    std::fs::write(&first, "").unwrap();
    assert_eq!(ruby_dependency_targets(&root), [first]);
}
