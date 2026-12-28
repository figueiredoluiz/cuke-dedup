//! Native spelling for literal paths from Cucumber configuration only.

use super::{expand_path, is_glob, normalized_path};
use crate::contained_read::input::InputRoots;
use anyhow::Result;
use std::path::{Component, Path};

/// Resolves proven native literals while preserving wildcard and uncertain-path behavior.
pub(super) fn pattern(
    root: &Path,
    value: &str,
    extension: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let value = normalized_path(value, warnings)?;
    let native = literal_spelling(root, &value);
    let value = spelling_or_configured(value, native, warnings);
    Some(expand_path(root, value, extension))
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
                "could not verify native spelling of framework path `{value}` ({error:#}); retaining configured spelling"
            ));
            value
        }
    }
}

/// Reuses contained identity proofs without following links named by the literal.
fn literal_spelling(root: &Path, value: &str) -> Result<Option<String>> {
    if is_glob(value) || !unlinked_literal(root, Path::new(value)) {
        return Ok(None);
    }
    let path = root.join(value);
    let roots = InputRoots::new(root, &[]);
    let native = if path.is_dir() {
        roots.directory_target(&path)?
    } else if file_request(&path, value) {
        roots.readable_file(&path)?
    } else {
        None // fail-closed: a directory-form or unproven request cannot become a file selection.
    };
    Ok(native
        .as_deref()
        .and_then(|path| path.strip_prefix(root).ok())
        .and_then(Path::to_str)
        .map(|path| path.replace('\\', "/")))
}

/// Preserves directory markers before accepting the native classification of a file.
fn file_request(path: &Path, value: &str) -> bool {
    // pattern-ok: normalized Cucumber paths use / separators, including directory markers.
    !value.ends_with('/') && !value.ends_with("/.") && path.is_file()
}

/// Unknown prefixes, links and non-relative components cannot grant native selection.
fn unlinked_literal(root: &Path, relative: &Path) -> bool {
    let mut prefix = root.to_path_buf();
    relative.components().all(|component| {
        let Component::Normal(name) = component else {
            return false; // fail-closed: only ordinary relative literals gain native spelling.
        };
        prefix.push(name);
        prefix
            .symlink_metadata()
            .is_ok_and(|metadata| !metadata.file_type().is_symlink())
    })
}

/// Native uncertainty preserves the configured selection and reports its specific cause.
#[cfg(test)]
#[test]
fn native_spelling_requires_proof_and_reports_identity_failures() {
    for (native, expected, diagnostics) in [
        (Ok(Some("Suite".to_owned())), "Suite", vec![]),
        (Ok(None), "suite", vec![]),
        (Err(anyhow::anyhow!("identity unavailable")), "suite", vec!["could not verify native spelling of framework path `suite` (identity unavailable); retaining configured spelling".to_owned()]),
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
