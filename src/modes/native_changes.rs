//! Projects existing Git records onto admitted native spellings without changing selection.

use super::index_links::{fold, same_entry};
use crate::resource_limits::{WorkBudget, MAX_CHANGED_PATH_BYTES, MAX_DISCOVERY_WALK_ENTRIES};
use anyhow::{ensure, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Adds only proven regular-file aliases, before either diagnostics or findings are filtered.
pub(crate) fn project_native_changes<'a>(
    root: &Path,
    selected: impl IntoIterator<Item = &'a Path>,
    changed: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    project_with_limits(
        root,
        selected,
        changed,
        MAX_DISCOVERY_WALK_ENTRIES,
        MAX_CHANGED_PATH_BYTES,
        |record, selected, work| {
            let path = root.join(selected);
            Ok(same_entry(root, selected, &path, work)? && same_entry(root, record, &path, work)?)
        },
    )
}

/// Collects aliases transactionally; the proof seam also exercises exhaustion on case-sensitive hosts.
fn project_with_limits<'a>(
    root: &Path,
    selected: impl IntoIterator<Item = &'a Path>,
    changed: &mut BTreeSet<PathBuf>,
    work: usize,
    bytes: usize,
    mut prove: impl FnMut(&Path, &Path, &mut WorkBudget) -> Result<bool>,
) -> Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    let mut work = WorkBudget::new(work);
    let mut bytes = WorkBudget::new(bytes);
    let groups = candidate_groups(root, changed, &mut work, &mut bytes)?;
    let mut aliases = BTreeSet::new();
    for path in selected {
        ensure!(work.admit(1), "Git path projection exceeds its work limit");
        // fail-closed: only admitted in-scope paths absent from the changed set need proof.
        let Some(relative) = pending_relative(root, path, changed, &aliases) else {
            continue;
        };
        if let Some(candidates) = groups.get(&fold(relative)) {
            if has_alias(candidates, relative, &mut work, &mut prove)? {
                ensure!(
                    bytes.admit(path.as_os_str().len()),
                    "Git path projection exceeds its byte limit"
                );
                aliases.insert(path.to_owned());
            }
        }
    }
    changed.extend(aliases);
    Ok(())
}

/// Leaves exact members, duplicate inputs and selected sibling roots untouched.
fn pending_relative<'a>(
    root: &Path,
    path: &'a Path,
    changed: &BTreeSet<PathBuf>,
    aliases: &BTreeSet<PathBuf>,
) -> Option<&'a Path> {
    if changed.contains(path) || aliases.contains(path) {
        return None;
    }
    path.strip_prefix(root).ok()
}

/// Considers every candidate with an ordinary native-entry proof, charging each attempt first.
fn has_alias(
    candidates: &[&Path],
    selected: &Path,
    work: &mut WorkBudget,
    prove: &mut impl FnMut(&Path, &Path, &mut WorkBudget) -> Result<bool>,
) -> Result<bool> {
    for candidate in candidates {
        ensure!(work.admit(1), "Git path projection exceeds its work limit");
        if prove(candidate, selected, work)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Charges each record and retained key before indexing bounded Git candidates.
fn candidate_groups<'a>(
    root: &Path,
    changed: &'a BTreeSet<PathBuf>,
    work: &mut WorkBudget,
    bytes: &mut WorkBudget,
) -> Result<BTreeMap<PathBuf, Vec<&'a Path>>> {
    use std::collections::btree_map::Entry;
    let mut groups: BTreeMap<PathBuf, Vec<&Path>> = BTreeMap::new();
    for path in changed {
        ensure!(work.admit(1), "Git path projection exceeds its work limit");
        // fail-closed: outside-root records cannot prove an alias in this analysis scope.
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let entries = match groups.entry(fold(relative)) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                ensure!(
                    bytes.admit(entry.key().as_os_str().len()),
                    "Git path projection exceeds its byte limit"
                );
                entry.insert(Vec::new())
            }
        };
        entries.push(relative);
    }
    Ok(groups)
}

#[cfg(test)]
mod tests;
