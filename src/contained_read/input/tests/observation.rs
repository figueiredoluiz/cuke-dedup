//! Final outcomes and opened-entry records for the contained Git reader.

use super::*;
use std::io::Read;

type ObservedEntry = (PathBuf, bool);
type OpenedResult = (Option<String>, Vec<ObservedEntry>);

/// Reads a selected file and records each entry opened along its route.
fn opened(roots: InputRoots<'_>, path: &Path) -> Result<OpenedResult> {
    let mut observed = Vec::new();
    let file = roots.walk_observing(path, Access::Git, |parent, name, directory| {
        observed.push((parent.join(name), directory));
        Ok(())
    })?;
    let contents = file.map(|(mut file, _)| {
        let mut contents = String::new();
        file.read_to_string(&mut contents).unwrap();
        contents
    });
    Ok((contents, observed))
}

/// Direct and linked routes return the same bytes and record their native entries in order.
#[test]
fn observer_records_direct_and_linked_files_in_open_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    std::fs::write(root.join("target.rb"), "selected").unwrap();
    std::fs::create_dir(root.join("nested")).unwrap();
    std::fs::write(root.join("nested/inside.rb"), "nested").unwrap();
    std::os::unix::fs::symlink("target.rb", root.join("second")).unwrap();
    std::os::unix::fs::symlink("second", root.join("first")).unwrap();
    let roots = InputRoots::new(&root, &[]);

    assert_eq!(
        opened(roots, &root.join("target.rb")).unwrap(),
        (
            Some("selected".into()),
            vec![(root.join("target.rb"), false)]
        )
    );
    assert_eq!(
        opened(roots, &root.join("first")).unwrap(),
        (
            Some("selected".into()),
            vec![
                (root.join("first"), false),
                (root.join("second"), false),
                (root.join("target.rb"), false)
            ]
        )
    );
    assert_eq!(
        opened(roots, &root.join("nested/inside.rb")).unwrap(),
        (
            Some("nested".into()),
            vec![
                (root.join("nested"), true),
                (root.join("nested/inside.rb"), false)
            ]
        )
    );
}

/// A broken target stays unavailable and an outside redirect stays refused.
#[test]
fn observer_keeps_missing_and_outside_targets_unavailable() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("checkout")).unwrap();
    let root =
        crate::contained_read::canonical_platform_path(&temp.path().join("checkout")).unwrap();
    std::os::unix::fs::symlink("missing.rb", root.join("broken")).unwrap();
    std::fs::write(temp.path().join("outside.rb"), "outside").unwrap();
    std::os::unix::fs::symlink("../outside.rb", root.join("outside")).unwrap();
    let roots = InputRoots::new(&root, &[]);

    assert_eq!(
        opened(roots, &root.join("broken")).unwrap(),
        (None, vec![(root.join("broken"), false)])
    );
    let mut observed = Vec::new();
    let error = roots
        .walk_observing(&root.join("outside"), Access::Git, |parent, name, _| {
            observed.push(parent.join(name));
            Ok(())
        })
        .unwrap_err();
    assert!(error.is::<OutsideRoots>());
    assert_eq!(observed, vec![root.join("outside")]);
}

/// An observer error stops the walk before a file handle reaches the caller.
#[test]
fn observer_failure_stops_before_returning_a_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    std::fs::write(root.join("target.rb"), "selected").unwrap();
    let roots = InputRoots::new(&root, &[]);
    let error = roots
        .walk_observing(&root.join("target.rb"), Access::Git, |_, _, _| {
            anyhow::bail!("observer stopped")
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "observer stopped");
    assert_eq!(
        opened(roots, &root.join("target.rb")).unwrap().0,
        Some("selected".into())
    );
}

/// Observer failures retain their type and message across every lookup policy.
#[test]
fn observer_link_limit_errors_never_become_missing_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    std::fs::write(root.join("target.rb"), "selected").unwrap();
    std::fs::create_dir(root.join("folder")).unwrap();
    let roots = InputRoots::new(&root, &[]);

    for (access, path) in [
        (Access::Source(None), root.join("target.rb")),
        (Access::Directory { list: false }, root.join("folder")),
        (Access::Git, root.join("target.rb")),
    ] {
        assert!(roots.walk(&path, access).unwrap().is_some());
        for wrapped in [false, true] {
            let error = roots
                .walk_observing(&path, access, |_, _, _| {
                    let failure: anyhow::Error = LinkLimitExceeded.into();
                    Err(if wrapped {
                        failure.context("observer limit")
                    } else {
                        failure
                    })
                })
                .expect_err("an observer failure must stop the lookup");
            assert!(error.is::<LinkLimitExceeded>());
            assert_eq!(
                error.to_string(),
                if wrapped {
                    "observer limit"
                } else {
                    "too many links in the configured Git input path"
                }
            );
        }
    }
}
