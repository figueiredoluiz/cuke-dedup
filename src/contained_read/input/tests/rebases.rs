//! Alias-budget controls for rebased source and directory paths.

use super::*;

/// Charges selected alias hops on both kinds of rebase before continuing the walk.
#[cfg(unix)]
#[test]
fn root_rebases_charge_the_selected_alias_hops() {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    let root = base.join("checkout");
    let library = base.join("lib");
    let alias = base.join("lib-alias");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir_all(library.join("pkg")).unwrap();
    std::os::unix::fs::symlink(&library, &alias).unwrap();
    let source = library.join("pkg/helper.rb");
    std::fs::write(&source, "# helper").unwrap();
    let libraries = [library.clone()];
    let aliases = [Some(alias.clone())];
    let roots = InputRoots::new(&root, &libraries).with_library_aliases(&aliases);
    let limit = Access::Source(None).link_limit();

    for (kind, destination) in [
        ("absolute", alias.join("pkg")),
        ("parent", PathBuf::from("../lib-alias/pkg")),
    ] {
        let exact = redirect_chain(&root, &format!("{kind}-exact"), limit - 1, &destination);
        let over = redirect_chain(&root, &format!("{kind}-over"), limit, &destination);
        assert_eq!(
            roots.readable_file(&exact.join("helper.rb")).unwrap(),
            Some(source.clone())
        );
        assert_eq!(
            roots.directory_target(&exact).unwrap(),
            Some(library.join("pkg"))
        );
        assert_eq!(roots.readable_file(&over.join("helper.rb")).unwrap(), None);
        assert_eq!(roots.directory_target(&over).unwrap(), None);
    }
}

/// A broken alias target is inspected only when the rebase can afford its link.
#[cfg(unix)]
#[test]
fn exhausted_rebases_skip_broken_alias_targets() {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    let root = base.join("checkout");
    let alias = base.join("alias");
    let intermediate = base.join("intermediate");
    std::fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(&root, &intermediate).unwrap();
    std::os::unix::fs::symlink(&intermediate, &alias).unwrap();
    let roots = InputRoots::new(&root, &[]).with_project_alias(&alias);
    std::fs::remove_file(&intermediate).unwrap();
    let limit = Access::Source(None).link_limit();

    for (kind, destination) in [
        ("absolute", alias.join("pkg")),
        ("parent", PathBuf::from("../alias/pkg")),
    ] {
        let within = redirect_chain(&root, &format!("{kind}-broken"), limit - 1, &destination);
        let over = redirect_chain(&root, &format!("{kind}-over"), limit, &destination);
        assert!(roots
            .readable_file(&within.join("helper.rb"))
            .unwrap_err()
            .is::<OutsideRoots>());
        assert!(roots
            .directory_target(&within)
            .unwrap_err()
            .is::<OutsideRoots>());
        assert_eq!(roots.readable_file(&over.join("helper.rb")).unwrap(), None);
        assert_eq!(roots.directory_target(&over).unwrap(), None);
    }

    let destination = alias.join("config");
    let git_limit = Access::Git.link_limit();
    let within = redirect_chain(&root, "git-broken", git_limit - 1, &destination);
    let over = redirect_chain(&root, "git-over", git_limit, &destination);
    assert!(open_repository_input(&root, Some(&alias), &within)
        .unwrap_err()
        .is::<OutsideRoots>());
    let error = open_repository_input(&root, Some(&alias), &over).unwrap_err();
    assert!(error.to_string().contains("too many links"));
}

/// A valid Git alias opens at the cumulative limit and reports the established excess error.
#[test]
fn git_rebase_alias_keeps_valid_limit_outcomes() {
    use std::io::Read;

    let temp = tempfile::tempdir().unwrap();
    let base = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    let root = base.join("checkout");
    let alias = base.join("linked-checkout");
    std::fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    std::fs::write(root.join("config"), "selected git input").unwrap();
    let limit = Access::Git.link_limit();
    let destination = alias.join("config");
    let exact = redirect_chain(&root, "git-valid-exact", limit - 1, &destination);
    let excess = redirect_chain(&root, "git-valid-excess", limit, &destination);
    let mut opened = open_repository_input(&root, Some(&alias), &exact)
        .unwrap()
        .expect("the exact-limit alias selects a regular file");
    let mut contents = String::new();
    opened.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "selected git input");
    let error = open_repository_input(&root, Some(&alias), &excess).unwrap_err();
    assert_eq!(
        error.to_string(),
        "too many links in the configured Git input path"
    );
}

/// Counts a case-only alias during a rebase and preserves the in-budget spelling.
#[cfg(target_os = "macos")]
#[test]
fn native_case_alias_rebases_share_the_link_limit() {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::contained_read::canonical_platform_path(temp.path()).unwrap();
    let project = base.join("project");
    let library = base.join("library");
    let variant = base.join("LIBRARY");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir_all(library.join("pkg")).unwrap();
    let source = library.join("pkg/helper.rb");
    std::fs::write(&source, "# helper").unwrap();

    // On an insensitive volume, the variant already names the directory without a link.
    let alias_hops = usize::from(!variant.exists());
    if alias_hops == 1 {
        std::os::unix::fs::symlink(&library, &variant).unwrap();
    }
    let roots = InputRoots::new(&project, std::slice::from_ref(&library));
    let limit = Access::Source(None).link_limit();
    for (kind, destination) in [
        ("absolute", variant.join("pkg")),
        ("parent", PathBuf::from("../LIBRARY/pkg")),
    ] {
        let within = redirect_chain(
            &project,
            &format!("{kind}-case-within"),
            limit - alias_hops,
            &destination,
        );
        assert_eq!(
            roots.readable_file(&within.join("helper.rb")).unwrap(),
            Some(source.clone())
        );
        assert_eq!(
            roots.directory_target(&within).unwrap(),
            Some(library.join("pkg"))
        );

        let over = redirect_chain(
            &project,
            &format!("{kind}-case-over"),
            limit + 1 - alias_hops,
            &destination,
        );
        assert_eq!(roots.readable_file(&over.join("helper.rb")).unwrap(), None);
        assert_eq!(roots.directory_target(&over).unwrap(), None);
    }
}
