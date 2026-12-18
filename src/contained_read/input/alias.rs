//! Selects an authorized root and charges its configured alias spelling.

use super::{normalized_checkout_prefixes, platform, Access, OutsideRoots, RootMatch};
use anyhow::Result;
use std::path::Path;

/// The shared allowance was spent before an alias prefix could be verified.
#[derive(Debug)]
pub(super) struct LinkLimitExceeded;

impl std::fmt::Display for LinkLimitExceeded {
    /// Reports the existing Git path diagnostic for a spent alias allowance.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("too many links in the configured Git input path")
    }
}

impl std::error::Error for LinkLimitExceeded {}

/// Uses a matching canonical root or charges the hops of its verified operator alias.
pub(super) fn relative_to_root<'a>(
    root: &'a Path,
    alias: Option<&Path>,
    normalized: &Path,
    access: Access,
    rebase_budget: Option<usize>,
) -> Result<Option<RootMatch<'a>>> {
    // Canonical matches and fixed macOS mount spellings incur no symlink charge.
    if let Some(relative) = normalized_checkout_prefixes(root, None, normalized) {
        return Ok(Some((root, relative, 0)));
    }
    let Some(alias) = alias else {
        return Ok(None);
    };
    let Some(relative) = normalized_checkout_prefixes(root, Some(alias), normalized) else {
        return Ok(None);
    };
    let hops = operator_alias_hops(alias, access, rebase_budget)?;
    Ok(Some((root, relative, hops)))
}

/// Uses the prior admission rule until a Unix rebase supplies the remaining allowance.
fn operator_alias_hops(
    alias: &Path,
    access: Access,
    rebase_budget: Option<usize>,
) -> Result<usize> {
    #[cfg(unix)]
    if let Some(allowance) = rebase_budget {
        return match platform::bounded_alias_hops(alias, allowance) {
            Err(error) if error.is::<LinkLimitExceeded>() => Err(error),
            result => result.map_err(|_| OutsideRoots.into()),
        };
    }
    let _ = rebase_budget;
    platform::alias_hops(alias, access.link_limit()).ok_or_else(|| OutsideRoots.into())
}
