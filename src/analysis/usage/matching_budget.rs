use crate::config::Config;
use crate::resource_limits::{
    WorkBudget, MAX_DIRECT_MATCHES, MAX_DIRECT_MATCH_SCANS, MAX_MATCH_SCAN_BYTES,
};

/// Shares each pass's weighted byte allowance between the scopes of a mixed suite.
pub(super) fn scan_byte_limit(config: &Config) -> usize {
    #[cfg(test)]
    let limit = config.matcher_scan_bytes.unwrap_or(MAX_MATCH_SCAN_BYTES);
    #[cfg(not(test))]
    let limit = MAX_MATCH_SCAN_BYTES;
    config.analysis_allowance(limit)
}

/// Allowances for automaton scans, weighted bytes and emitted matcher identifiers in one matching pass.
#[derive(Clone, Copy)]
pub(super) struct MatchingBudget {
    pub(super) scan_bytes: WorkBudget,
    limits: [usize; 2],
    remaining: [usize; 2],
}

impl Default for MatchingBudget {
    /// Creates the production allowances for either direct or indirect matching.
    fn default() -> Self {
        Self::new(
            MAX_DIRECT_MATCH_SCANS,
            MAX_DIRECT_MATCHES,
            MAX_MATCH_SCAN_BYTES,
        )
    }
}

impl MatchingBudget {
    /// Creates explicit allowances so final-outcome tests can exercise exact boundaries.
    pub(super) const fn new(scans: usize, matches: usize, bytes: usize) -> Self {
        Self {
            scan_bytes: WorkBudget::new(bytes),
            limits: [scans, matches],
            remaining: [scans, matches],
        }
    }

    /// Admits automaton invocations before they run.
    pub(super) fn admit_scans(&mut self, scans: usize) -> bool {
        Self::admit(&mut self.remaining[0], scans)
    }

    /// Admits matcher identifiers before they enter usage or ambiguity state.
    pub(super) fn admit_matches(&mut self, matches: usize) -> bool {
        Self::admit(&mut self.remaining[1], matches)
    }

    /// Atomically deducts fitting work without changing the allowance after refusal.
    fn admit(remaining: &mut usize, amount: usize) -> bool {
        if amount > *remaining {
            return false;
        }
        *remaining -= amount;
        true
    }

    /// Describes a conservative cutoff without claiming omitted direct findings are absent.
    pub(super) fn diagnostic(&self) -> String {
        format!(
            "direct feature matching exceeded its safety limits ({} automaton scans, {} weighted scan bytes or {} emitted matches); ambiguity findings are partial, unused-definition findings were disabled and static matcher overlap was skipped",
            self.limits[0], self.scan_bytes.limit(), self.limits[1]
        )
    }
}
