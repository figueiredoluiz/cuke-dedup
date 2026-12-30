//! Contained framework literal lookups and native spelling for Cucumber paths.

use super::{expand_path, normalized_path};
use crate::contained_read::input::{InputRoots, OutsideRoots};
use anyhow::Result;
use std::path::{Component, Path, PathBuf};

/// Resolves proven native literals while preserving wildcard and uncertain-path behavior.
pub(super) fn pattern(
    root: &Path,
    value: &str,
    extension: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let value = normalized_path(value, warnings)?;
    Some(expand_path(root, value, extension, true, warnings))
}

/// An identity-check failure cannot silently grant a differently spelled selection.
fn spelling_or_configured(
    value: String,
    native: Result<Option<String>>,
    warnings: &mut Vec<String>,
) -> String {
    match native {
        Ok(Some(native)) => native,
        Ok(None) => value, // fail-closed: unproven spelling retains the original selection.
        Err(error) => {
            warnings.push(format!(
                "could not verify framework path `{value}` ({error:#}); retaining configured spelling"
            ));
            value
        }
    }
}

/// File type and spelling must come from the same contained lookup.
pub(super) enum Target {
    File(PathBuf),
    Directory(PathBuf),
}

/// Accepts only project-relative names before asking the handle-based reader for a target.
pub(super) fn lookup(root: &Path, value: &str) -> Result<Option<Target>> {
    if (cfg!(windows) && value.contains(':'))
        || !Path::new(value)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Ok(None);
    }
    let path = root.join(value);
    let roots = InputRoots::new(root, &[]);
    if let Some(directory) = roots.directory_target(&path)? {
        return Ok(Some(Target::Directory(directory)));
    }
    // A trailing directory marker must never select a regular file.
    if value.ends_with('/') || value.ends_with("/.") {
        return Ok(None);
    }
    Ok(roots.feature_file(&path)?.map(Target::File))
}

/// Keep the configured name for links, even when their target has a verified type.
pub(super) fn selection(
    root: &Path,
    value: String,
    target: Result<Option<Target>>,
    native_spelling: bool,
    warnings: &mut Vec<String>,
) -> String {
    let native = match target {
        Ok(Some(Target::Directory(path) | Target::File(path)))
            if native_spelling && unlinked_literal(root, Path::new(&value)) =>
        {
            Ok(path
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .map(|path| path.replace('\\', "/")))
        }
        Ok(_) => return value, // fail-closed: keep aliases and non-native selections as configured.
        Err(error) if error.is::<OutsideRoots>() && !unlinked_literal(root, Path::new(&value)) => {
            return value
        }
        Err(error) => Err(error),
    };
    spelling_or_configured(value, native, warnings)
}

/// Unknown prefixes, links and non-relative components cannot grant native selection.
fn unlinked_literal(root: &Path, relative: &Path) -> bool {
    let mut prefix = root.to_path_buf();
    relative.components().all(|component| {
        let Component::Normal(name) = component else {
            return false; // fail-closed: only ordinary relative literals gain native spelling.
        };
        prefix.push(name);
        prefix.symlink_metadata().is_ok_and(|metadata| {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            }
            #[cfg(not(windows))]
            {
                !metadata.file_type().is_symlink()
            }
        })
    })
}

/// Native uncertainty preserves the configured selection and reports its specific cause.
#[cfg(test)]
#[test]
fn native_spelling_requires_proof_and_reports_identity_failures() {
    for (native, expected, diagnostics) in [
        (Ok(Some("Suite".to_owned())), "Suite", vec![]),
        (Ok(None), "suite", vec![]),
        (Err(anyhow::anyhow!("identity unavailable")), "suite", vec!["could not verify framework path `suite` (identity unavailable); retaining configured spelling".to_owned()]),
    ] {
        let mut warnings = Vec::new();
        assert_eq!(spelling_or_configured("suite".to_owned(), native, &mut warnings), expected);
        assert_eq!(warnings, diagnostics);
    }
}

/// Existing literals, root selection and unsupported traversal retain their distinct patterns.
#[cfg(test)]
#[test]
fn native_literal_normalization_preserves_scope_boundaries() {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::canonical_platform_path(directory.path()).unwrap();
    std::fs::create_dir(root.join("Suite")).unwrap();
    std::fs::write(root.join("Suite/Login.feature"), "").unwrap();
    for (input, expected) in [
        ("Suite/", Some("Suite/**/*.feature")),
        ("Suite/Login.feature:3:4", Some("Suite/Login.feature")),
        (
            "Suite/Login.feature/",
            Some("Suite/Login.feature/**/*.feature"),
        ),
        ("Suite/Login.feature/.", Some("Suite/Login.feature/.")),
        ("Suite/*.FEATURE", Some("Suite/*.FEATURE")),
        (".", Some("**/*.feature")),
        ("../Missing/", Some("../Missing/**/*.feature")),
        ("", None),
    ] {
        let mut warnings = Vec::new();
        assert_eq!(
            pattern(&root, input, "feature", &mut warnings).as_deref(),
            expected,
            "{input}"
        );
        assert!(warnings.is_empty(), "{input}: {warnings:?}");
    }
}
