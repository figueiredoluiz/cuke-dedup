//! Shared fixture builders and bounded generators for behavioral regression tests.

/// Creates automatic-file inputs with known file types for refusal and replacement controls.
pub(crate) mod automatic_file;
/// Materializes feature documents from the generated semantic model.
pub(crate) mod feature_model;
/// Runs isolated Git commands for native comparison fixtures.
#[cfg(target_os = "linux")]
pub(crate) mod fixture_git;
/// Runs generated cases with explicit, repeatable property-test settings.
pub(crate) mod property_runner;
