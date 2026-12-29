use super::evidence::{
    evidence_text, original_fallback_fingerprint, retain_finding, MAX_EVIDENCE_TEXT_BYTES,
    MAX_FINDING_EVIDENCE_BYTES,
};
use super::suppression::SuppressionIndex;
use super::CandidateSourceCensus;
use crate::config::Config;
use crate::model::{
    FeatureStep, Finding, FindingEvidence, MatcherKind, Rule, Severity, StepDefinition,
};
use crate::resource_limits::{
    compile_regex_with_limits, WorkBudget, MAX_AMBIGUITY_GROUPS, MAX_AMBIGUITY_MEMBERSHIPS,
    MAX_AMBIGUITY_PAYLOAD_BYTES, MAX_DIRECT_MATCHES, MAX_DIRECT_MATCH_CACHE_BYTES,
    MAX_DIRECT_MATCH_SCANS, MAX_REGEX_PATTERN_BYTES, MAX_STATIC_OVERLAP_FINDINGS,
};
use cucumber_expressions::expand::IntoRegexCharIter;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::{Arc, LazyLock};

mod ambiguity_budget;
use ambiguity_budget::AmbiguityBudget;
mod feature_matches;
use feature_matches::{match_text, AmbiguityRows, FeatureMatches, ScanStatus, MAX_ROW_MATCHES};
mod matching_budget;
use matching_budget::{scan_byte_limit, MatchingBudget};

static FALLBACK_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([^{}]+)\}").expect("static placeholder regex"));
const MAX_OVERLAP_SUPPRESSION_WORK: u64 = 100_000_000;
const MAX_OVERLAP_WITNESS_WORK: usize = 64 * 1024 * 1024;
const MAX_OVERLAP_WITNESS_STORAGE: usize = 16 * 1024 * 1024;
const MAX_USAGE_SUPPRESSION_WORK: u64 = 100_000_000;
const OVERLAP_PROPOSAL_WORK_MULTIPLIER: usize = 4;

/// A definition's matcher before compilation; `expression` is the regex source to index.
struct PreparedMatcher {
    expression: Option<String>,
    authoritative: bool,
}

/// A single-pass index over every prepared matcher.
///
/// `RegexSet` evaluates many patterns in one scan of the step text, replacing a per-step loop over
/// every definition. A set that exceeds the shared regex limits is split recursively, so one
/// oversized combined program cannot silently return the entire run to O(definitions x steps).
/// The index compiles a matcher only inside its set: a separate `Regex` per matcher doubled
/// compilation, which was most of the analysis allocation volume.
struct MatcherIndex {
    /// Sum of the source weights of the automata that actually run in this window.
    scan_weight: usize,
    sets: Vec<MatcherSet>,
    /// Matchers whose singleton set failed but whose own `Regex` compiled, tested one by one.
    fallback: Vec<(usize, Regex)>,
    /// Matchers that compiled neither in a set nor alone, with whether the cause was the size limit.
    rejected: Vec<(usize, bool)>,
}

struct MatcherSet {
    set: regex::RegexSet,
    /// Definition index for each pattern in `set`, in the set's own order.
    definitions: Vec<usize>,
}

impl MatcherIndex {
    /// Indexes the matchers that kept an expression, under the shared regex size and DFA limits.
    fn build(matchers: &[PreparedMatcher]) -> Self {
        Self::build_with_limits(
            matchers,
            crate::resource_limits::REGEX_SIZE_LIMIT_BYTES,
            crate::resource_limits::REGEX_DFA_SIZE_LIMIT_BYTES,
        )
    }

    /// Indexes matchers that kept an expression into `RegexSet`s under the given limits; matchers
    /// without one are not indexed. Sets are ordered by first definition index, fallback and
    /// rejected matchers ascending.
    ///
    /// A rejected matcher splits every set on its path down to a singleton, so the index is rebuilt
    /// without it: its sets, and the scan work they charge, are those of the matchers that compile.
    /// Only the size limit rejects here; `prepare_matcher` drops invalid syntax.
    fn build_with_limits(
        matchers: &[PreparedMatcher],
        size_limit: usize,
        dfa_limit: usize,
    ) -> Self {
        let mut entries = Vec::new();
        for (index, matcher) in matchers.iter().enumerate() {
            if let Some(expression) = matcher.expression.as_deref() {
                entries.push((index, expression));
            }
        }
        let mut index = Self::from_entries(&entries, size_limit, dfa_limit);
        if !index.rejected.is_empty() {
            let rejected = std::mem::take(&mut index.rejected);
            entries.retain(|(local, _)| {
                rejected
                    .binary_search_by_key(local, |(rejected, _)| *rejected)
                    .is_err()
            });
            index = Self::from_entries(&entries, size_limit, dfa_limit);
            index.rejected.extend(rejected);
            index.rejected.sort_unstable();
        }
        index
    }

    /// Builds the sets for `entries` and orders the result.
    fn from_entries(entries: &[(usize, &str)], size_limit: usize, dfa_limit: usize) -> Self {
        let mut index = Self {
            scan_weight: 0,
            sets: Vec::new(),
            fallback: Vec::new(),
            rejected: Vec::new(),
        };
        index.build_range(entries, size_limit, dfa_limit);
        index.sets.sort_by_key(|set| set.definitions[0]);
        index.fallback.sort_unstable_by_key(|(index, _)| *index);
        index.rejected.sort_unstable();
        index
    }

    /// Builds one set for `entries`; on a build error the range is halved and each half retried.
    /// A single entry that still fails is compiled alone: it goes to `fallback` when that succeeds,
    /// else to `rejected`. Empty input is a no-op.
    ///
    /// Neither form implies the other: a set compiles without capture groups, so a capture-heavy
    /// pattern can fit only as a set, while a large literal alternation can fit only alone.
    fn build_range(&mut self, entries: &[(usize, &str)], size_limit: usize, dfa_limit: usize) {
        if entries.is_empty() {
            return;
        }
        let patterns = entries
            .iter()
            .map(|(_, expression)| *expression)
            .collect::<Vec<_>>();
        match regex::RegexSetBuilder::new(&patterns)
            .size_limit(size_limit)
            .dfa_size_limit(dfa_limit)
            .build()
        {
            Ok(set) => {
                let bytes = patterns
                    .iter()
                    .fold(0_usize, |sum, pattern| sum.saturating_add(pattern.len()));
                self.charge_pattern_size(bytes);
                self.sets.push(MatcherSet {
                    set,
                    definitions: entries.iter().map(|(index, _)| *index).collect(),
                });
            }
            Err(_) if entries.len() > 1 => {
                let middle = entries.len() / 2;
                self.build_range(&entries[..middle], size_limit, dfa_limit);
                self.build_range(&entries[middle..], size_limit, dfa_limit);
            }
            Err(_) => {
                let (index, expression) = entries[0];
                match compile_regex_with_limits(expression, size_limit, dfa_limit) {
                    Ok(regex) => {
                        self.charge_pattern_size(expression.len());
                        self.fallback.push((index, regex));
                    }
                    Err(error) => self
                        .rejected
                        .push((index, matches!(error, regex::Error::CompiledTooBig(_)))),
                }
            }
        }
    }

    /// Counts one unit per started 4 KiB of regex source in a successful compilation.
    /// Even an empty pattern requires a scan. Failed attempts and rejected patterns cost no scans.
    fn charge_pattern_size(&mut self, bytes: usize) {
        self.scan_weight = self.scan_weight.saturating_add(bytes.div_ceil(4096).max(1));
    }

    /// Replaces `output` with the sorted local indices of every matcher accepting `text`; fallback
    /// matchers are tested one by one with their own regex. Refusal clears the output and skips the entire window.
    #[must_use]
    fn matches(&self, text: &str, output: &mut Vec<usize>, bytes: &mut WorkBudget) -> bool {
        output.clear();
        if !bytes.admit(text.len().max(1).saturating_mul(self.scan_weight)) {
            return false;
        }
        for indexed in &self.sets {
            let matches = indexed.set.matches(text);
            if matches.matched_any() {
                output.extend(
                    matches
                        .into_iter()
                        .map(|pattern| indexed.definitions[pattern]),
                );
            }
        }
        output.extend(
            self.fallback
                .iter()
                .filter(|(_, regex)| regex.is_match(text))
                .map(|(index, _)| *index),
        );
        output.sort_unstable();
        true
    }

    /// Work units required before a witness can be matched against this index.
    ///
    /// Each RegexSet performs one automaton scan; definitions that could not join a set require
    /// one individual regex scan. Charging this before matching closes the no-candidate case,
    /// where prior pair budgets never advanced despite repeatedly scanning the complete index.
    fn scan_work(&self) -> usize {
        self.sets.len().saturating_add(self.fallback.len())
    }
}

/// Definitions compiled per window instead of all at once.
///
/// Holding every compiled matcher and one monolithic `RegexSet` alive was ~90% of peak memory on a
/// large corpus, because a compiled program is orders of magnitude larger than the matcher text it
/// came from. Compiling a window, scanning it, and dropping it bounds peak at window size rather
/// than corpus size. Each window supplies compilation diagnostics, complete ambiguity matches,
/// and the usage or witness matches needed by the enabled rules.
/// Measured on a 10k-definition corpus with rules on: 392 MB unwindowed, 146 MB at 1,000, and
/// 133 MB at 250, with 250 also the fastest. Smaller windows keep each automaton's lazy-DFA cache
/// warm instead of thrashing one monolithic program.
const DEFAULT_MATCHER_WINDOW: usize = 250;

/// Window size override, used by the corpus gate to force cross-window behaviour.
///
/// The corpus fixtures are far smaller than the default window, so without this every fixture would
/// sit in a single window and the cross-window merge paths would never be exercised.
fn matcher_window_size() -> usize {
    std::env::var("CUKE_DEDUP_MATCHER_WINDOW")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MATCHER_WINDOW)
}

/// The part of a compiled matcher that outlives its window.
///
/// Two bits per definition, against kilobytes for the compiled program they summarize.
#[derive(Clone, Copy)]
struct MatcherSummary {
    authoritative: bool,
}

impl MatcherSummary {
    /// Summarizes a matcher after its window's index cleared the expressions it rejected.
    fn of(matcher: &PreparedMatcher) -> Self {
        Self {
            authoritative: matcher.authoritative,
        }
    }
}

/// Compiles each window in index order and hands it to `visit` before dropping it; a `Break`
/// from `visit` stops the walk, so no later window is compiled. Returns the scan work of the
/// windows visited, which is the whole corpus only when `visit` never breaks.
///
/// `visit` receives the window's start offset so local indices can be mapped back to definition
/// indices. Windows are visited in ascending order and `MatcherIndex::matches` returns sorted local
/// indices, so anything accumulated across windows is already in ascending definition order.
fn scan_windows(
    definitions: &[StepDefinition],
    parameter_types: &BTreeMap<String, String>,
    window: usize,
    mut visit: impl FnMut(
        usize,
        &[PreparedMatcher],
        &MatcherIndex,
        Vec<Option<String>>,
    ) -> ControlFlow<()>,
) -> usize {
    let mut scan_work = 0_usize;
    for start in (0..definitions.len()).step_by(window) {
        let end = (start + window).min(definitions.len());
        let (mut matchers, mut diagnostics): (Vec<_>, Vec<_>) = definitions[start..end]
            .iter()
            .map(|definition| prepare_matcher(definition, parameter_types))
            .unzip();
        let index = MatcherIndex::build(&matchers);
        // A rejected matcher has no program; only the size limit is reported.
        for &(local, too_big) in &index.rejected {
            matchers[local].expression = None;
            diagnostics[local] = too_big.then(|| regex_limit_message(&definitions[start + local]));
        }
        scan_work = scan_work.saturating_add(index.scan_work());
        if visit(start, &matchers, &index, diagnostics).is_break() {
            break;
        }
    }
    scan_work
}

enum CucumberRegexExpression {
    Compiled(String),
    Refused(&'static str),
    Unsupported,
    ResourceLimit,
}

pub(super) struct FeatureUsageOutcome {
    pub(super) used: BTreeSet<usize>,
    pub(super) incomplete: Vec<String>,
    pub(super) ambiguity_truncated: bool,
    pub(super) overlap_census: CandidateSourceCensus,
    pub(super) suppression_remaining: u64,
}

/// Compactly records which ambiguity groups contain each definition.
///
/// A broad feature step matching N definitions needs O(N) memberships. Expanding that group into
/// all N*(N-1)/2 definition pairs was both unnecessary and an adversarial memory hazard.
struct ProvenAmbiguities {
    groups: HashMap<Arc<[usize]>, usize>,
    memberships: Vec<Vec<usize>>,
}

impl ProvenAmbiguities {
    /// Creates an index with no groups and an empty membership list per definition.
    fn new(definition_count: usize) -> Self {
        Self {
            groups: HashMap::new(),
            memberships: vec![Vec::new(); definition_count],
        }
    }

    /// Counts the new proof key and memberships without allocating on a repeated group.
    fn new_group_members(&self, matched: &[usize]) -> usize {
        if self.groups.contains_key(matched) {
            0
        } else {
            matched.len()
        }
    }

    /// Reuses the admitted owned member set for repeated texts with the same ambiguity.
    fn canonical(&self, matched: &[usize]) -> Option<Arc<[usize]>> {
        self.groups
            .get_key_value(matched)
            .map(|(members, _)| Arc::clone(members))
    }

    /// Stores a pre-admitted sorted group once; membership identifiers stay in ascending order.
    fn record(&mut self, matched: Arc<[usize]>) {
        if self.groups.contains_key(matched.as_ref()) {
            return;
        }
        let identifier = self.groups.len();
        for &definition in matched.iter() {
            self.memberships[definition].push(identifier);
        }
        self.groups.insert(matched, identifier);
    }

    /// Reports whether two definitions share a recorded group by merging their sorted memberships.
    fn contains(&self, left: usize, right: usize) -> bool {
        let left = &self.memberships[left];
        let right = &self.memberships[right];
        let (mut left_index, mut right_index) = (0, 0);
        while left_index < left.len() && right_index < right.len() {
            match left[left_index].cmp(&right[right_index]) {
                std::cmp::Ordering::Less => left_index += 1,
                std::cmp::Ordering::Greater => right_index += 1,
                std::cmp::Ordering::Equal => return true,
            }
        }
        false
    }
}

type AmbiguityGroups<'a> =
    BTreeMap<(&'a std::path::Path, usize, usize), BTreeMap<Arc<[usize]>, (&'a FeatureStep, usize)>>;

#[derive(Default)]
struct AmbiguityState<'a> {
    groups: AmbiguityGroups<'a>,
    incomplete_locations: BTreeSet<(&'a std::path::Path, usize, usize)>,
}

/// Formats exact feature-step or lower-bound outline ambiguity wording for reports and identities.
fn ambiguity_message(
    step_text: &str,
    expansion_count: usize,
    definition_count: usize,
    count_is_lower_bound: bool,
) -> String {
    if count_is_lower_bound {
        return format!(
            "Scenario outline step has at least {expansion_count} ambiguous expansion{} matching {definition_count} definitions",
            if expansion_count == 1 { "" } else { "s" }
        );
    }
    if expansion_count == 1 {
        format!("Feature step `{step_text}` matches {definition_count} definitions")
    } else {
        format!(
            "Scenario outline step has {expansion_count} ambiguous expansions matching {definition_count} definitions"
        )
    }
}

enum CachedAmbiguity {
    Unseen,
    NonAmbiguous,
    Ambiguous(Arc<[usize]>),
}

struct AmbiguityCache<'a> {
    offsets: HashMap<&'a str, usize>,
    states: Vec<CachedAmbiguity>,
}

impl<'a> AmbiguityCache<'a> {
    /// Indexes distinct feature texts and starts each shared group classification unresolved.
    fn new(texts: &[&'a str]) -> Self {
        Self {
            offsets: texts
                .iter()
                .enumerate()
                .map(|(offset, &text)| (text, offset))
                .collect(),
            states: std::iter::repeat_with(|| CachedAmbiguity::Unseen)
                .take(texts.len())
                .collect(),
        }
    }
}

/// Admits source-order steps resolved by the current row batch or an earlier complete batch.
/// Without rows, unresolved texts are skipped while complete cached occurrences are finished.
fn collect_ambiguity_batch<'a>(
    steps: &'a [FeatureStep],
    rows: Option<&AmbiguityRows<'a>>,
    cache: &mut AmbiguityCache<'a>,
    budget: &mut AmbiguityBudget,
    proven: &mut ProvenAmbiguities,
    ambiguities: &mut AmbiguityState<'a>,
    cut: &mut bool,
) -> usize {
    let mut consumed = 0;
    for step in steps {
        let offset = cache.offsets[step.text.as_str()];
        let location = (
            step.location.path.as_path(),
            step.location.line,
            step.location.column,
        );
        let mut candidate = None;
        if matches!(cache.states[offset], CachedAmbiguity::Unseen) {
            let Some(rows) = rows else {
                ambiguities.incomplete_locations.insert(location);
                consumed += 1;
                continue;
            };
            let Some(matches) = rows.get(step.text.as_str()) else {
                break;
            };
            if matches.overflowed() {
                cache.states[offset] = CachedAmbiguity::NonAmbiguous;
                *cut = true;
            } else if matches.len() < 2 {
                cache.states[offset] = CachedAmbiguity::NonAmbiguous;
            } else {
                let members: Vec<_> = matches.indices().collect();
                if let Some(canonical) = proven.canonical(&members) {
                    cache.states[offset] = CachedAmbiguity::Ambiguous(canonical);
                } else {
                    candidate = Some(Arc::from(members));
                }
            }
        }
        consumed += 1;
        let (authoritative, new_group) = if let Some(candidate) = candidate {
            (candidate, true)
        } else {
            let CachedAmbiguity::Ambiguous(authoritative) = &cache.states[offset] else {
                continue;
            };
            (Arc::clone(authoritative), false)
        };
        // A later expansion of an accepted source/member group must still contribute its full
        // count after another group is refused. Unseen source positions need no member buffer.
        if *cut && !ambiguities.groups.contains_key(&location) {
            if new_group {
                cache.states[offset] = CachedAmbiguity::NonAmbiguous;
            }
            continue;
        }
        let count = authoritative.len();
        if !budget.can_hold_group(count) {
            if new_group {
                cache.states[offset] = CachedAmbiguity::NonAmbiguous;
            }
            *cut = true;
            continue;
        }
        if let Some((_, expansions)) = ambiguities
            .groups
            .get_mut(&location)
            .and_then(|groups| groups.get_mut(authoritative.as_ref()))
        {
            *expansions += 1;
            continue;
        }
        if *cut {
            if new_group {
                cache.states[offset] = CachedAmbiguity::NonAmbiguous;
            }
            continue;
        }
        if !budget.admit_group(count, proven.new_group_members(&authoritative)) {
            if new_group {
                cache.states[offset] = CachedAmbiguity::NonAmbiguous;
            }
            *cut = true;
            continue;
        }
        if new_group {
            proven.record(Arc::clone(&authoritative));
            cache.states[offset] = CachedAmbiguity::Ambiguous(Arc::clone(&authoritative));
        }
        // Borrow paths and share the admitted member set across proof, text and finding indices.
        ambiguities
            .groups
            .entry(location)
            .or_default()
            .insert(authoritative, (step, 1));
    }
    consumed
}

/// Returns distinct feature texts by first observation, which preserves admission order in batches.
fn distinct_feature_texts(steps: &[FeatureStep]) -> Vec<&str> {
    let mut seen = HashSet::new();
    steps
        .iter()
        .filter_map(|step| {
            seen.insert(step.text.as_str())
                .then_some(step.text.as_str())
        })
        .collect()
}

struct FeatureBatchScan {
    summaries: Vec<MatcherSummary>,
    incomplete: Vec<String>,
    used: BTreeSet<usize>,
    status: ScanStatus,
    scan_work: usize,
}

/// Compiles every matcher window and scans one text batch until it completes or reaches a limit.
fn scan_feature_batch(
    definitions: &[StepDefinition],
    config: &Config,
    window: usize,
    matched_texts: &mut FeatureMatches<'_>,
    matching_budget: &mut MatchingBudget,
) -> FeatureBatchScan {
    let mut summaries = Vec::with_capacity(definitions.len());
    let mut incomplete = Vec::new();
    let mut used = BTreeSet::new();
    let mut local = Vec::new();
    let mut status = if matched_texts.cache_overflowed() {
        ScanStatus::CacheOverflow
    } else {
        ScanStatus::Complete
    };
    let scan_work = if status == ScanStatus::CacheOverflow {
        0
    } else {
        scan_windows(
            definitions,
            &config.parameter_types,
            window,
            |start, matchers, index, diagnostics| {
                summaries.extend(matchers.iter().map(MatcherSummary::of));
                incomplete.extend(diagnostics.into_iter().flatten());
                if status == ScanStatus::CpuExhausted {
                    return ControlFlow::Continue(());
                }
                // Uncompiled and non-authoritative matchers can never be proven unused.
                let mut window_used: Vec<_> = matchers
                    .iter()
                    .map(|matcher| matcher.expression.is_none() || !matcher.authoritative)
                    .collect();
                status = matched_texts.scan(
                    start,
                    matchers,
                    index,
                    &mut window_used,
                    &mut local,
                    matching_budget,
                );
                used.extend(
                    window_used
                        .iter()
                        .enumerate()
                        .filter_map(|(id, &hit)| hit.then_some(start + id)),
                );
                if status == ScanStatus::CacheOverflow {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        )
    };
    FeatureBatchScan {
        summaries,
        incomplete,
        used,
        status,
        scan_work,
    }
}

/// Matches each distinct feature step text against every definition, reports `ambiguous-step` for
/// steps with more than one authoritative match, and runs static overlap within `overlap_budget`;
/// each rule is skipped when its severity is off. Definitions without an authoritative compiled
/// matcher count as used. The window size comes from `CUKE_DEDUP_MATCHER_WINDOW`, default 250.
pub(super) fn analyze_feature_usage(
    definitions: &[StepDefinition],
    steps: &[FeatureStep],
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    overlap_budget: usize,
) -> FeatureUsageOutcome {
    analyze_feature_usage_in_windows(
        definitions,
        steps,
        config,
        suppressions,
        findings,
        overlap_budget,
        matcher_window_size(),
    )
}

/// Window size is a parameter rather than an environment read so tests can vary it without
/// mutating process state, which would make them order-dependent under the default test harness.
fn analyze_feature_usage_in_windows(
    definitions: &[StepDefinition],
    steps: &[FeatureStep],
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    overlap_budget: usize,
    window: usize,
) -> FeatureUsageOutcome {
    analyze_feature_usage_with_budget(
        definitions,
        steps,
        config,
        suppressions,
        findings,
        overlap_budget,
        window,
        AmbiguityBudget::new(
            config.analysis_allowance(MAX_AMBIGUITY_MEMBERSHIPS),
            config.analysis_allowance(MAX_AMBIGUITY_GROUPS),
            config.analysis_allowance(MAX_AMBIGUITY_PAYLOAD_BYTES),
        ),
        MatchingBudget::new(
            config.analysis_allowance(MAX_DIRECT_MATCH_SCANS),
            config.analysis_allowance(MAX_DIRECT_MATCHES),
            scan_byte_limit(config),
        ),
        MAX_DIRECT_MATCH_CACHE_BYTES,
        config.analysis_allowance(MAX_ROW_MATCHES),
        config.analysis_work_allowance(MAX_USAGE_SUPPRESSION_WORK),
    )
}

/// Runs direct matching and admits ambiguity and suppression work independently of overlap limits.
#[allow(clippy::too_many_arguments)]
fn analyze_feature_usage_with_budget(
    definitions: &[StepDefinition],
    steps: &[FeatureStep],
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    overlap_budget: usize,
    window: usize,
    mut budget: AmbiguityBudget,
    mut matching_budget: MatchingBudget,
    cache_limit: usize,
    row_limit: usize,
    mut suppression_remaining: u64,
) -> FeatureUsageOutcome {
    let mut summaries: Vec<MatcherSummary> = Vec::with_capacity(definitions.len());
    let mut incomplete: Vec<String> = Vec::new();
    let mut used = BTreeSet::new();
    let mut ambiguities = AmbiguityState::default();
    let mut proven = ProvenAmbiguities::new(definitions.len());
    let ambiguity_is_reported = config.severity(Rule::AmbiguousStep) != Severity::Off;
    let mut ambiguity_cut = false;
    let mut suppression_cut = false;
    let mut direct_incomplete = None;
    let mut retained_matches = None;
    let mut scan_work = 0_usize;

    if ambiguity_is_reported {
        let texts = distinct_feature_texts(steps);
        let mut cached = AmbiguityCache::new(&texts);
        let mut pending = vec![(0_usize, texts.len())];
        let mut step_cursor = 0;
        let mut split = false;
        // Even an empty feature corpus keeps its single empty batch for diagnostics and overlap.
        while let Some((begin, end)) = pending.pop() {
            let mut matched_texts = FeatureMatches::for_texts(
                texts[begin..end].iter().copied(),
                config,
                cache_limit,
                row_limit,
            );
            let batch = scan_feature_batch(
                definitions,
                config,
                window,
                &mut matched_texts,
                &mut matching_budget,
            );

            match batch.status {
                ScanStatus::CacheOverflow if end - begin > 1 => {
                    split = true;
                    let middle = begin + (end - begin) / 2;
                    pending.push((middle, end));
                    pending.push((begin, middle));
                }
                ScanStatus::CacheOverflow => {
                    if summaries.is_empty() {
                        incomplete.extend(batch.incomplete);
                    }
                    direct_incomplete = Some(format!(
                        "direct feature matching cache exceeded its {cache_limit}-byte limit for one text; ambiguity findings are partial, unused-definition findings were disabled and static matcher overlap was skipped"
                    ));
                    break;
                }
                ScanStatus::CpuExhausted => {
                    if summaries.is_empty() {
                        summaries = batch.summaries;
                        incomplete.extend(batch.incomplete);
                        scan_work = batch.scan_work;
                    }
                    direct_incomplete = Some(matching_budget.diagnostic());
                    break;
                }
                ScanStatus::Complete => {
                    if summaries.is_empty() {
                        summaries = batch.summaries;
                        incomplete.extend(batch.incomplete);
                        scan_work = batch.scan_work;
                    }
                    used.extend(batch.used);
                    if let Some(rows) = matched_texts.rows() {
                        step_cursor += collect_ambiguity_batch(
                            &steps[step_cursor..],
                            Some(rows),
                            &mut cached,
                            &mut budget,
                            &mut proven,
                            &mut ambiguities,
                            &mut ambiguity_cut,
                        );
                    }
                    if !split && begin == 0 && end == texts.len() && pending.is_empty() {
                        retained_matches = Some(matched_texts);
                    }
                }
            }
        }
        if direct_incomplete.is_some() && step_cursor < steps.len() {
            collect_ambiguity_batch(
                &steps[step_cursor..],
                None,
                &mut cached,
                &mut budget,
                &mut proven,
                &mut ambiguities,
                &mut ambiguity_cut,
            );
        }
        debug_assert!(direct_incomplete.is_some() || step_cursor == steps.len());
    } else {
        let mut matched_texts = FeatureMatches::new(steps, config);
        let batch = scan_feature_batch(
            definitions,
            config,
            window,
            &mut matched_texts,
            &mut matching_budget,
        );
        summaries = batch.summaries;
        incomplete.extend(batch.incomplete);
        used = batch.used;
        scan_work = batch.scan_work;
        if batch.status == ScanStatus::CpuExhausted {
            direct_incomplete = Some(matching_budget.diagnostic());
        }
        retained_matches = Some(matched_texts);
    }

    if let Some(diagnostic) = direct_incomplete.as_ref() {
        // No unvisited definition can be called unused after direct matching stops.
        used.extend(0..definitions.len());
        incomplete.push(diagnostic.clone());
    }
    let severity = config.severity(Rule::AmbiguousStep);
    if ambiguity_is_reported {
        let AmbiguityState {
            groups,
            incomplete_locations,
        } = ambiguities;
        'locations: for (location, groups) in groups {
            let count_is_lower_bound = incomplete_locations.contains(&location);
            for (matched_indices, (step, expansion_count)) in groups {
                let Ok(reason) = suppressions.find_reason_with_budget(
                    Rule::AmbiguousStep,
                    &matched_indices,
                    &mut suppression_remaining,
                ) else {
                    suppression_cut = true;
                    break 'locations;
                };
                let matched_definitions: Vec<_> = matched_indices
                    .iter()
                    .map(|index| &definitions[*index])
                    .collect();
                let original_fingerprint = (matched_definitions.len() > 16
                    || matched_definitions
                        .iter()
                        .any(|definition| definition.matcher.len() > MAX_EVIDENCE_TEXT_BYTES)
                    || (!count_is_lower_bound
                        && expansion_count == 1
                        && step.text.len() > MAX_EVIDENCE_TEXT_BYTES))
                    .then(|| {
                        let message = ambiguity_message(
                            &step.text,
                            expansion_count,
                            matched_indices.len(),
                            count_is_lower_bound,
                        );
                        let mut matchers = Vec::new();
                        for (index, definition) in matched_definitions.iter().enumerate() {
                            if index > 0 {
                                matchers.push(", ");
                            }
                            matchers.extend(["`", definition.matcher.as_str(), "`"]);
                        }
                        original_fallback_fingerprint(
                            Rule::AmbiguousStep,
                            &[message.as_str()],
                            &matchers,
                            &["More than one definition accepts at least one concrete feature step"],
                        )
                    });
                let matcher_list = matched_definitions
                    .iter()
                    .take(16)
                    .map(|definition| format!("`{}`", evidence_text(&definition.matcher)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let matcher_list = if matched_definitions.len() > 16 {
                    format!(
                        "{matcher_list}, … [{} matchers omitted; digest: {}]",
                        matched_definitions.len() - 16,
                        crate::model::stable_fingerprint_parts(
                            matched_definitions
                                .iter()
                                .map(|definition| definition.matcher.as_str())
                        )
                    )
                } else {
                    matcher_list
                };
                let message = ambiguity_message(
                    &evidence_text(&step.text),
                    expansion_count,
                    matched_indices.len(),
                    count_is_lower_bound,
                );
                let handler_evidence =
                    "More than one definition accepts at least one concrete feature step";
                let suggested_action = "Make the matchers mutually exclusive";
                let sizes = [
                    message.len(),
                    matcher_list.len(),
                    handler_evidence.len(),
                    suggested_action.len(),
                    reason.map_or(0, str::len),
                    step.location.path.as_os_str().len(),
                ];
                if !budget.admit_payload(
                    sizes.into_iter().chain(
                        matched_definitions
                            .iter()
                            .map(|d| d.location.path.as_os_str().len()),
                    ),
                ) {
                    ambiguity_cut = true;
                    break 'locations;
                }
                findings.push(Finding {
                    original_fingerprint,
                    rule: Rule::AmbiguousStep,
                    severity,
                    message,
                    primary: step.location.clone(),
                    related: matched_definitions
                        .iter()
                        .map(|definition| definition.location.clone())
                        .collect(),
                    evidence: FindingEvidence {
                        matcher_similarity: None,
                        handler_similarity: None,
                        matcher_difference: matcher_list,
                        handler_evidence: handler_evidence.to_owned(),
                        comparison: None,
                        cluster: None,
                    },
                    suggested_action: suggested_action.to_owned(),
                    suppression: reason.map(|reason| crate::model::Suppression {
                        reason: reason.to_owned(),
                    }),
                });
            }
        }
    }
    // A cut may leave proofs for groups whose final payload was refused. Do not use those proofs
    // to suppress overlap, nor replace an omitted ambiguity with a confident static finding.
    if ambiguity_cut {
        incomplete.push(budget.diagnostic());
    }
    if suppression_cut {
        used.extend(0..definitions.len());
        incomplete.push(
            "ambiguous-step suppression lookup exceeded its safety limit. Ambiguity findings are partial. Unused-definition findings were disabled and static matcher overlap was skipped.".to_owned(),
        );
    }
    let analysis_cut = ambiguity_cut || suppression_cut || direct_incomplete.is_some();
    let overlap = if analysis_cut {
        OverlapOutcome {
            census: CandidateSourceCensus::default(),
            incomplete: None,
        }
    } else {
        analyze_matcher_overlap(
            definitions,
            &summaries,
            &proven,
            retained_matches.as_ref().and_then(FeatureMatches::rows),
            config,
            suppressions,
            findings,
            overlap_budget,
            window,
            scan_work,
        )
    };
    if let Some(diagnostic) = overlap.incomplete {
        incomplete.push(diagnostic);
    }
    FeatureUsageOutcome {
        used,
        incomplete,
        ambiguity_truncated: analysis_cut,
        overlap_census: overlap.census,
        suppression_remaining,
    }
}

struct OverlapOutcome {
    census: CandidateSourceCensus,
    incomplete: Option<String>,
}

/// Reports matcher pairs that can both accept one step text, without needing a feature corpus.
///
/// `ambiguous-step` can only fire for overlaps a discovered feature actually exercises. A suite
/// with no features, a generated corpus, or simply an unused overlap therefore hides a defect
/// that fails at runtime the first time someone writes the step. This pass synthesizes one
/// witness per Cucumber Expression and matches it against every definition, so the overlap is
/// reported from the definitions alone.
///
/// Witnesses are only synthesized for Cucumber Expressions, whose parameter types have known
/// sample values. Regular expressions are never reversed into a sample — that would be unsound —
/// but they are still matched against, which is what catches a regex duplicating an expression.
#[allow(clippy::too_many_arguments)]
fn analyze_matcher_overlap(
    definitions: &[StepDefinition],
    summaries: &[MatcherSummary],
    proven: &ProvenAmbiguities,
    matched_texts: Option<&AmbiguityRows<'_>>,
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    work_budget: usize,
    window: usize,
    // Automaton scans one witness costs across the whole corpus, measured by the step-matching
    // walk and spent here to bound the witness walk. Sound only because both walks build the same
    // windows from the same definitions under the same limits, so `MatcherIndex` splits the same
    // way and the count is identical, and because the step-matching visitor never breaks.
    // Changing the window size between the two walks, or breaking that walk early, would break it.
    scan_work: usize,
) -> OverlapOutcome {
    let severity = config.severity(Rule::OverlappingMatcher);
    if severity == Severity::Off || definitions.len() < 2 {
        return OverlapOutcome {
            census: CandidateSourceCensus::default(),
            incomplete: None,
        };
    }
    let proposal_budget = work_budget.saturating_mul(OVERLAP_PROPOSAL_WORK_MULTIPLIER);

    // An index scan costs work even when it finds no candidates. Use the configured bound rather
    // than the pair budget so a scan with no proposals can finish at an exact pair limit.
    let witness_scan_budget = config.analysis_allowance(
        config
            .max_candidate_comparisons
            .saturating_mul(OVERLAP_PROPOSAL_WORK_MULTIPLIER),
    );
    let scan_capacity = witness_scan_budget
        .checked_div(scan_work)
        .unwrap_or(usize::MAX);
    let (witnesses, witness_cutoff) =
        collect_overlap_witnesses(definitions, summaries, config, scan_capacity);

    let (proposals, overflow, _source) = collect_overlap_proposals(
        definitions,
        summaries,
        config,
        window,
        &witnesses,
        proposal_budget,
        matched_texts,
    );

    let mut considered = HashSet::new();
    let mut evaluated = 0_usize;
    let mut retained = 0_usize;
    let mut evidence_remaining = config.analysis_allowance(MAX_FINDING_EVIDENCE_BYTES);
    let finding_limit = config.analysis_allowance(MAX_STATIC_OVERLAP_FINDINGS);
    let suppression_limit = config.analysis_work_allowance(MAX_OVERLAP_SUPPRESSION_WORK);
    let mut truncated = matches!(witness_cutoff, Some(WitnessCutoff::Scan)) || overflow;
    let mut suppression_work = 0_u64;
    'definitions: for ((left, witness), accepted) in witnesses.iter().zip(proposals.iter()) {
        for right in accepted.iter().copied() {
            let pair = if *left < right {
                (*left, right)
            } else {
                (right, *left)
            };
            if considered.contains(&pair) {
                continue;
            }
            if evaluated == work_budget {
                truncated = true;
                break 'definitions;
            }
            considered.insert(pair);
            evaluated += 1;
            if proven.contains(pair.0, pair.1) {
                continue;
            }
            if retained == finding_limit {
                truncated = true;
                break 'definitions;
            }
            let lookup_work = suppressions.lookup_work(Rule::OverlappingMatcher, &[pair.0, pair.1]);
            let Some(next_suppression_work) = suppression_work.checked_add(lookup_work) else {
                truncated = true;
                break 'definitions;
            };
            if next_suppression_work > suppression_limit {
                truncated = true;
                break 'definitions;
            }
            suppression_work = next_suppression_work;
            let suppression = suppressions
                .find_reason(Rule::OverlappingMatcher, &[pair.0, pair.1])
                .map(|reason| crate::model::Suppression {
                    reason: reason.to_owned(),
                });
            let left_matcher = definitions[pair.0].matcher.as_str();
            let right_matcher = definitions[pair.1].matcher.as_str();
            let original_fingerprint = [left_matcher, right_matcher, witness.as_str()]
                .iter()
                .any(|text| text.len() > MAX_EVIDENCE_TEXT_BYTES)
                .then(|| {
                    original_fallback_fingerprint(
                        Rule::OverlappingMatcher,
                        &[
                            "Matchers `",
                            left_matcher,
                            "` and `",
                            right_matcher,
                            "` both accept the step `",
                            witness,
                            "`",
                        ],
                        &["`", left_matcher, "` ↔ `", right_matcher, "`"],
                        &[
                            "No feature step exercises this overlap yet; `",
                            witness,
                            "` would be ambiguous at runtime",
                        ],
                    )
                });
            // Sample before formatting: no temporary contains both full matchers or witnesses.
            let witness = evidence_text(witness);
            if !retain_finding(findings, &mut evidence_remaining, Finding {
                original_fingerprint,
                rule: Rule::OverlappingMatcher,
                severity,
                message: format!(
                    "Matchers `{}` and `{}` both accept the step `{witness}`",
                    evidence_text(&definitions[pair.0].matcher), evidence_text(&definitions[pair.1].matcher)
                ),
                primary: definitions[pair.0].location.clone(),
                related: vec![definitions[pair.1].location.clone()],
                evidence: FindingEvidence {
                    matcher_similarity: None,
                    handler_similarity: None,
                    matcher_difference: format!(
                        "`{}` ↔ `{}`",
                        evidence_text(&definitions[pair.0].matcher), evidence_text(&definitions[pair.1].matcher)
                    ),
                    handler_evidence: format!(
                        "No feature step exercises this overlap yet; `{witness}` would be ambiguous at runtime"
                    ),
                    comparison: None,
                    cluster: None,
                },
                suggested_action: "Make the matchers mutually exclusive before a feature reaches both"
                    .to_owned(),
                suppression,
            }) {
                truncated = true;
                break 'definitions;
            }
            retained += 1;
        }
    }
    OverlapOutcome {
        census: CandidateSourceCensus {
            evaluated,
            skipped: u64::from(truncated),
        },
        incomplete: if truncated {
            Some(format!(
                "static matcher-overlap analysis is incomplete: evaluated {evaluated} definition comparisons and skipped at least 1 after safety limits; partial findings are available"
            ))
        } else {
            witness_cutoff.map(|_| {
                "static matcher-overlap analysis is incomplete: witness preparation reached its safety limits; partial findings are available".to_owned()
            })
        },
    }
}

/// Keeps the longest affordable prefix of authoritative, distinct expression witnesses.
fn collect_overlap_witnesses(
    definitions: &[StepDefinition],
    summaries: &[MatcherSummary],
    config: &Config,
    scan_capacity: usize,
) -> (Vec<(usize, String)>, Option<WitnessCutoff>) {
    let limits = (MAX_OVERLAP_WITNESS_WORK, MAX_OVERLAP_WITNESS_STORAGE);
    #[cfg(test)]
    let limits = config.witness_limits.unwrap_or(limits);
    let mut budget = WitnessBudget::new((
        config.analysis_allowance(limits.0),
        config.analysis_allowance(limits.1),
    ));
    let mut groups = HashSet::new();
    let mut witnesses = Vec::new();
    let mut samples = HashMap::new();
    for (left, definition) in definitions.iter().enumerate() {
        // A non-authoritative member must not claim the slot of an authoritative member behind it.
        // Regexes can still accept a witness in the proposal pass.
        if !summaries[left].authoritative
            || definition.matcher_kind != MatcherKind::CucumberExpression
        {
            continue;
        }
        let key = (definition.matcher_kind, &definition.normalized_matcher);
        // Allow for both the membership check and insertion, even for an empty expression.
        let lookup = definition.normalized_matcher.len().saturating_mul(2);
        if !budget.work.admit(lookup.saturating_add(1)) {
            return (witnesses, Some(WitnessCutoff::Preparation));
        }
        if groups.contains(&key) {
            continue;
        }
        if !budget.storage.admit(4 * std::mem::size_of_val(&key)) {
            return (witnesses, Some(WitnessCutoff::Preparation));
        }
        groups.insert(key);
        match witness_for(
            definition,
            &config.parameter_types,
            &mut samples,
            &mut budget,
            witnesses.len() < scan_capacity,
        ) {
            Ok(Some(witness)) => witnesses.push((left, witness)),
            Ok(None) => {}
            Err(cutoff) => return (witnesses, Some(cutoff)),
        }
    }
    (witnesses, None)
}

/// Each witness's proposable matches across every window, storing at most `budget` of them; the
/// flag reports a refused scan or proposal. Proposable means the three filters a single
/// pass applies: another authoritative definition whose matcher is not equivalent.
fn collect_overlap_proposals(
    definitions: &[StepDefinition],
    summaries: &[MatcherSummary],
    config: &Config,
    window: usize,
    witnesses: &[(usize, String)],
    budget: usize,
    matched_texts: Option<&AmbiguityRows<'_>>,
) -> (Vec<Vec<usize>>, bool, OverlapProposalSource) {
    if witnesses.is_empty() {
        return (Vec::new(), false, OverlapProposalSource::FeatureCache);
    }
    if let Some(proposals) = matched_texts.and_then(|matched_texts| {
        cached_overlap_proposals(definitions, summaries, witnesses, budget, matched_texts)
    }) {
        return (proposals, false, OverlapProposalSource::FeatureCache);
    }
    let mut proposals: Vec<Vec<usize>> = vec![Vec::new(); witnesses.len()];
    let mut stored = 0_usize;
    let mut overflow = false;
    let mut local = Vec::new();
    // **Equivalence with a single pass holds only until the budget is exhausted.** Windows are
    // walked outermost, so the stored stream is window-major while a single pass was witness-major;
    // when the cap cuts it, which pairs survive depends on the window size. That is accepted:
    // restoring witness-major order would hold every window alive at once or need a third walk, and
    // a run that sets `incomplete` already promises only a subset ("the absence of a finding proves
    // nothing", see `analyze_with_diagnostics`). A run that does not truncate is byte-identical at
    // any window size. The cap is checked per proposable match, so a witness cut mid-list keeps a
    // partial match set; that is sound because the cut marks the pass incomplete, and no later
    // window is compiled.
    let mut scan_bytes = WorkBudget::new(scan_byte_limit(config));
    scan_windows(
        definitions,
        &config.parameter_types,
        window,
        // Summaries and compilation diagnostics were already collected by the step-matching pass;
        // recompiling here must not duplicate them.
        |start, _, index, _diagnostics| {
            for ((left, witness), accepted) in witnesses.iter().zip(proposals.iter_mut()) {
                if !index.matches(witness, &mut local, &mut scan_bytes) {
                    overflow = true;
                    return ControlFlow::Break(());
                }
                let definition = &definitions[*left];
                for right in local.iter().map(|index| index + start) {
                    if right == *left || !summaries[right].authoritative {
                        continue;
                    }
                    // Equivalent matchers are already reported as duplicates; overlap adds nothing.
                    if definition.matcher_kind == definitions[right].matcher_kind
                        && definition.normalized_matcher == definitions[right].normalized_matcher
                    {
                        continue;
                    }
                    if stored == budget {
                        overflow = true;
                        return ControlFlow::Break(());
                    }
                    accepted.push(right);
                    stored += 1;
                }
            }
            ControlFlow::Continue(())
        },
    );
    (proposals, overflow, OverlapProposalSource::CompiledWindows)
}

#[derive(Debug, PartialEq, Eq)]
enum OverlapProposalSource {
    FeatureCache,
    CompiledWindows,
}

/// Reuses complete first-pass matches when every selected witness is an observed feature text.
///
/// Falling back on a missing text or the first proposal beyond `budget` preserves the window-major
/// partial subset and truncation behavior of the compiled scan. A complete cached proposal stream
/// is order-equivalent after each witness's definition indices are accumulated across all windows.
fn cached_overlap_proposals(
    definitions: &[StepDefinition],
    summaries: &[MatcherSummary],
    witnesses: &[(usize, String)],
    budget: usize,
    matched_texts: &AmbiguityRows<'_>,
) -> Option<Vec<Vec<usize>>> {
    let mut proposals = Vec::with_capacity(witnesses.len());
    let mut stored = 0_usize;
    for (left, witness) in witnesses {
        let matches = matched_texts.get(witness.as_str())?;
        let definition = &definitions[*left];
        let mut accepted = Vec::new();
        for right in matches.indices() {
            if right == *left || !summaries[right].authoritative {
                continue;
            }
            if definition.matcher_kind == definitions[right].matcher_kind
                && definition.normalized_matcher == definitions[right].normalized_matcher
            {
                continue;
            }
            if stored == budget {
                return None;
            }
            accepted.push(right);
            stored += 1;
        }
        proposals.push(accepted);
    }
    Some(proposals)
}

/// Parameter-type samples already derived, by comparison domain label and type name.
type ParameterSamples = HashMap<&'static str, HashMap<String, Option<String>>>;

/// Construction and retained-storage allowances for static overlap witnesses.
struct WitnessBudget {
    work: WorkBudget,
    storage: WorkBudget,
}

impl WitnessBudget {
    /// Starts with separate allowances for work and retained storage.
    fn new((work, storage): (usize, usize)) -> Self {
        Self {
            work: WorkBudget::new(work),
            storage: WorkBudget::new(storage),
        }
    }
}

/// Distinguishes a resource cutoff from an expression with no known sample.
#[derive(Clone, Copy, Debug)]
enum WitnessCutoff {
    Preparation,
    Scan,
}

/// Builds one concrete text an authoritative Cucumber Expression can accept.
fn witness_for(
    definition: &StepDefinition,
    parameter_types: &BTreeMap<String, String>,
    samples: &mut ParameterSamples,
    budget: &mut WitnessBudget,
    scan_fits: bool,
) -> Result<Option<String>, WitnessCutoff> {
    if definition.matcher_kind != MatcherKind::CucumberExpression {
        return Ok(None);
    }

    // The two passes traverse the input for placeholders and literal fragments. Count rendered
    // bytes separately before allocating or copying them.
    if !budget
        .work
        .admit(definition.matcher.len().saturating_mul(4))
    {
        return Err(WitnessCutoff::Preparation);
    }
    let mut bytes = 0_usize;
    let supported = visit_witness(definition, parameter_types, samples, budget, |fragment| {
        bytes = bytes.saturating_add(fragment.len());
    })?;
    if !supported {
        return Ok(None);
    }

    // Account for the retained witness and its proposal row, including vector spare capacity.
    let row_bytes =
        4 * (std::mem::size_of::<(usize, String)>() + std::mem::size_of::<Vec<usize>>());
    if !scan_fits {
        return Err(WitnessCutoff::Scan);
    }
    if !budget.work.admit(bytes) || !budget.storage.admit(bytes.saturating_add(row_bytes)) {
        return Err(WitnessCutoff::Preparation);
    }

    let mut witness = String::with_capacity(bytes);
    let supported = visit_witness(definition, parameter_types, samples, budget, |fragment| {
        witness.push_str(fragment);
    })?;
    debug_assert!(supported && witness.len() == bytes);
    Ok(Some(witness))
}

/// Visits the literal slices and known samples that make up a witness.
fn visit_witness(
    definition: &StepDefinition,
    parameter_types: &BTreeMap<String, String>,
    samples: &mut ParameterSamples,
    budget: &mut WitnessBudget,
    mut emit: impl FnMut(&str),
) -> Result<bool, WitnessCutoff> {
    let mut offset = 0;
    for capture in FALLBACK_PLACEHOLDER.captures_iter(&definition.matcher) {
        let whole = capture.get(0).expect("whole match");
        witness_literal(&definition.matcher[offset..whole.start()], &mut emit);
        let sample = match &capture[1] {
            "int" => "1",
            "float" => "1.5",
            "word" => "sample",
            "string" => "\"sample\"",
            name => {
                let Some(pattern) = parameter_types.get(name) else {
                    return Ok(false);
                };
                let profile = definition.analysis_profile();
                let by_name = samples.entry(profile.domain.label).or_default();
                if !by_name.contains_key(name) {
                    let bytes = name.len().saturating_add(pattern.len());
                    let row_bytes = 4 * std::mem::size_of::<(String, Option<String>)>();
                    if !budget.work.admit(bytes)
                        || !budget.storage.admit(bytes.saturating_add(row_bytes))
                    {
                        return Err(WitnessCutoff::Preparation);
                    }
                    // Built-in samples fit the reserved pattern bytes. A caller dialect can
                    // return a longer sample or keep excess capacity even for a short value.
                    let sample = profile.dialect().parameter_sample(pattern);
                    let capacity = sample.as_ref().map_or(0, String::capacity);
                    if !budget.storage.admit(capacity.saturating_sub(pattern.len())) {
                        return Err(WitnessCutoff::Preparation);
                    }
                    by_name.insert(name.to_owned(), sample);
                }
                let Some(sample) = by_name.get(name).and_then(Option::as_deref) else {
                    return Ok(false);
                };
                sample
            }
        };
        emit(sample);
        offset = whole.end();
    }
    witness_literal(&definition.matcher[offset..], &mut emit);
    Ok(true)
}

/// Emits one rendering of optional groups, alternatives and escapes without a character buffer.
fn witness_literal(mut literal: &str, emit: &mut impl FnMut(&str)) {
    // A parenthesis without any closer must not rescan the rest of the literal.
    let closing_suffix = literal.rfind(')').map(|index| literal.len() - index);
    while !literal.is_empty() {
        match literal.as_bytes()[0] {
            b'\\' => {
                literal = &literal[1..];
                let escaped = literal.chars().next().map_or(0, char::len_utf8);
                emit(&literal[..escaped]);
                literal = &literal[escaped..];
            }
            b'(' if closing_suffix.is_some_and(|suffix| literal.len() > suffix) => {
                let end = literal
                    .find(')')
                    .expect("closing parenthesis checked above");
                emit(&literal[1..end]);
                literal = &literal[end + 1..];
            }
            b'(' => {
                emit("(");
                literal = &literal[1..];
            }
            b'/' => {
                let end = literal.find(char::is_whitespace).unwrap_or(literal.len());
                literal = &literal[end..];
            }
            _ => {
                let end = literal.find(['\\', '(', '/']).unwrap_or(literal.len());
                emit(&literal[..end]);
                literal = &literal[end..];
            }
        }
    }
}

/// Marks definitions reached by statically known indirect step texts (`step 'x'`) as used.
pub(super) fn apply_indirect_usage(
    definitions: &[StepDefinition],
    usage: Option<&crate::source_adapter::IndirectStepUsage>,
    config: &Config,
    outcome: &mut FeatureUsageOutcome,
) {
    apply_indirect_usage_with_budget(
        definitions,
        usage,
        config,
        outcome,
        matcher_window_size(),
        MatchingBudget::new(
            MAX_DIRECT_MATCH_SCANS,
            MAX_DIRECT_MATCHES,
            scan_byte_limit(config),
        ),
    );
}

/// Charges known indirect usage across all windows and disables unused reporting if a scan or
/// emitted match exceeds the allowance. Missing or unresolved usage retains the same fallback.
fn apply_indirect_usage_with_budget(
    definitions: &[StepDefinition],
    usage: Option<&crate::source_adapter::IndirectStepUsage>,
    config: &Config,
    outcome: &mut FeatureUsageOutcome,
    window: usize,
    mut budget: MatchingBudget,
) {
    let Some(invoking) = definitions
        .iter()
        .map(StepDefinition::analysis_profile)
        .find(|profile| profile.step_invocation)
    else {
        return;
    };
    let Some(usage) = usage.filter(|usage| !usage.unknown) else {
        outcome.used.extend(0..definitions.len());
        outcome.incomplete.push(format!(
            "{} indirect step usage is unresolved; unused-definition findings are disabled",
            invoking.domain.display_name
        ));
        return;
    };
    if usage.texts.is_empty()
        || config.severity(Rule::UnusedDefinition) == Severity::Off
        || outcome.used.len() == definitions.len()
    {
        return;
    }
    let mut matched = Vec::new();
    let mut truncated = false;
    scan_windows(
        definitions,
        &config.parameter_types,
        window,
        |start, _, index, _| {
            if index.scan_work() == 0 {
                return ControlFlow::Continue(());
            }
            for text in &usage.texts {
                if !match_text(index, text, &mut matched, &mut budget) {
                    truncated = true;
                    return ControlFlow::Break(());
                }
                outcome
                    .used
                    .extend(matched.iter().map(|index| index + start));
            }
            ControlFlow::Continue(())
        },
    );
    if truncated {
        outcome.used.extend(0..definitions.len());
        outcome.incomplete.push(
            "indirect step matching exceeded its safety limits. Unused-definition findings were disabled."
                .to_owned(),
        );
    }
}

/// Reports `unused-definition` for each definition not in `used`; does nothing when the rule is
/// off, and skips definitions whose matchers are not global (Jest-Cucumber). A suppression
/// refusal stops the sweep, returning an incomplete diagnostic and preserving admitted findings.
#[cfg(test)]
pub(super) fn analyze_unused(
    definitions: &[StepDefinition],
    used: &BTreeSet<usize>,
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    suppression_remaining: u64,
) -> Option<String> {
    analyze_unused_with_limits(
        definitions,
        used,
        config,
        suppressions,
        findings,
        suppression_remaining,
        super::UNUSED_FINDING_LIMITS,
    )
}

/// Admits unused evidence by record count and retained payload before building each finding.
pub(super) fn analyze_unused_with_limits(
    definitions: &[StepDefinition],
    used: &BTreeSet<usize>,
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    mut suppression_remaining: u64,
    (max_records, max_bytes): (usize, usize),
) -> Option<String> {
    const PREFIX: &str = "Step definition `";
    const SUFFIX: &str = "` is not used by the feature corpus";
    const DIFFERENCE: &str = "No discovered feature step matched this definition";
    const ACTION: &str = "Remove the definition or add the missing feature usage";
    const OMITTED: &str =
        "Unused-definition findings are partial because retained evidence reached its safety limit.";

    let severity = config.severity(Rule::UnusedDefinition);
    if severity == Severity::Off {
        return None;
    }
    let first = findings.len();
    let mut bytes = crate::resource_limits::WorkBudget::new(max_bytes);
    for (index, definition) in definitions.iter().enumerate() {
        if used.contains(&index) || !definition.analysis_profile().matches_by_text() {
            continue;
        }
        if findings.len() - first == max_records {
            return Some(OMITTED.to_owned());
        }
        let Ok(reason) = suppressions.find_reason_with_budget(
            Rule::UnusedDefinition,
            &[index],
            &mut suppression_remaining,
        ) else {
            return Some(
                "unused-definition suppression lookup exceeded its safety limit. Unused-definition findings are partial."
                    .to_owned(),
            );
        };
        let retained_bytes = (std::mem::size_of::<Finding>()
            + PREFIX.len()
            + SUFFIX.len()
            + DIFFERENCE.len()
            + ACTION.len()
            + definition.matcher.len().min(MAX_EVIDENCE_TEXT_BYTES))
        .saturating_add(
            definition
                .location
                .path
                .as_os_str()
                .as_encoded_bytes()
                .len(),
        )
        .saturating_add(reason.map_or(0, str::len));
        if !bytes.admit(retained_bytes) {
            return Some(OMITTED.to_owned());
        }
        findings.push(Finding {
            original_fingerprint: (definition.matcher.len() > MAX_EVIDENCE_TEXT_BYTES).then(|| {
                original_fallback_fingerprint(
                    Rule::UnusedDefinition,
                    &[PREFIX, &definition.matcher, SUFFIX],
                    &[DIFFERENCE],
                    &[""],
                )
            }),
            rule: Rule::UnusedDefinition,
            severity,
            message: format!("{PREFIX}{}{SUFFIX}", evidence_text(&definition.matcher)),
            primary: definition.location.clone(),
            related: Vec::new(),
            evidence: FindingEvidence {
                matcher_similarity: None,
                handler_similarity: None,
                matcher_difference: DIFFERENCE.to_owned(),
                handler_evidence: String::new(),
                comparison: None,
                cluster: None,
            },
            suggested_action: ACTION.to_owned(),
            suppression: reason.map(|reason| crate::model::Suppression {
                reason: reason.to_owned(),
            }),
        });
    }
    None
}

/// Prepares a definition's matcher for its window's index, returning a diagnostic only for
/// resource limits. Non-global and literal matchers get no expression and are non-authoritative,
/// as is a regex the dialect cannot translate. Oversized matchers have no expression and a
/// diagnostic. Refused fallback expansions cannot supply overlap witnesses.
/// A Cucumber Expression the library cannot expand uses the permissive fallback, authoritative
/// only when every placeholder resolved.
fn prepare_matcher(
    definition: &StepDefinition,
    parameter_types: &BTreeMap<String, String>,
) -> (PreparedMatcher, Option<String>) {
    match (
        definition.analysis_profile().matches_by_text(),
        definition.matcher_kind,
    ) {
        (false, _) | (_, MatcherKind::Literal) => (
            PreparedMatcher {
                expression: None,
                authoritative: false,
            },
            None,
        ),
        (_, MatcherKind::RegularExpression) => {
            if definition.matcher.len() > MAX_REGEX_PATTERN_BYTES {
                return (
                    PreparedMatcher {
                        expression: None,
                        authoritative: true,
                    },
                    Some(regex_limit_message(definition)),
                );
            }
            let expression = definition
                .analysis_profile()
                .dialect()
                .translate(&definition.matcher, &definition.matcher_flags)
                .map(|translated| translated.expression());
            let Some(expression) = expression else {
                return (
                    PreparedMatcher {
                        expression: None,
                        authoritative: false,
                    },
                    None,
                );
            };
            let (expression, error) = checked_expression(expression, definition);
            (
                PreparedMatcher {
                    expression,
                    authoritative: true,
                },
                error,
            )
        }
        (_, MatcherKind::CucumberExpression) => {
            prepare_cucumber_matcher(definition, parameter_types, MAX_REGEX_PATTERN_BYTES)
        }
    }
}

/// Prepares either Cucumber expression expansion under one source-byte limit.
fn prepare_cucumber_matcher(
    definition: &StepDefinition,
    parameter_types: &BTreeMap<String, String>,
    limit: usize,
) -> (PreparedMatcher, Option<String>) {
    let (expression, authoritative) = match cucumber_regex_expression(&definition.matcher, limit) {
        CucumberRegexExpression::Compiled(expression) => (Some(expression), true),
        CucumberRegexExpression::ResourceLimit => (None, true),
        CucumberRegexExpression::Refused(reason) => {
            let location = &definition.location;
            let message = format!(
                "step matcher at {}:{}:{} {reason}",
                location.path.display(),
                location.line,
                location.column
            );
            return (
                PreparedMatcher {
                    expression: None,
                    authoritative: false,
                },
                Some(message),
            );
        }
        CucumberRegexExpression::Unsupported => {
            // Declared parameters preserve authority. Unknown parameters only supply approximate
            // matches, and a refused expansion cannot provide a match or an overlap witness.
            match fallback_cucumber_expression_regex(&definition.matcher, parameter_types, limit) {
                Some(fallback) => (Some(fallback.expression), fallback.exact),
                None => (None, false),
            }
        }
    };
    let (expression, error) = match expression {
        Some(expression) => checked_expression(expression, definition),
        None => (None, Some(regex_limit_message(definition))),
    };
    (
        PreparedMatcher {
            expression,
            authoritative,
        },
        error,
    )
}

/// Expands a Cucumber Expression to regex source: `Unsupported` when parsing or expansion fails,
/// `ResourceLimit` when the matcher or the expansion exceeds the supplied byte limit.
fn cucumber_regex_expression(matcher: &str, limit: usize) -> CucumberRegexExpression {
    if matcher.len() > limit {
        return CucumberRegexExpression::ResourceLimit;
    }
    use crate::resource_limits::{parse_cucumber_expression, CucumberExpressionParseError};

    let expression = match parse_cucumber_expression(matcher, |_| true) {
        Ok(expression) => expression,
        Err(CucumberExpressionParseError::ResourceLimit) => {
            return CucumberRegexExpression::Refused(
                "exceeds the Cucumber expression parser work limit; simplify the matcher",
            )
        }
        Err(CucumberExpressionParseError::InvalidNesting) => {
            return CucumberRegexExpression::Refused(
                "contains an invalid nested Cucumber expression",
            )
        }
        Err(CucumberExpressionParseError::Unsupported) => {
            return CucumberRegexExpression::Unsupported
        }
    };
    let mut expanded = BoundedRegexSource::new(matcher.len(), limit);
    for character in expression.into_regex_char_iter() {
        let Ok(character) = character else {
            return CucumberRegexExpression::Unsupported;
        };
        if expanded.push_char(character).is_none() {
            return CucumberRegexExpression::ResourceLimit;
        }
    }
    CucumberRegexExpression::Compiled(expanded.text)
}

/// Regex source that refuses a fragment before growing beyond its byte allowance.
struct BoundedRegexSource {
    text: String,
    remaining: usize,
}

impl BoundedRegexSource {
    /// Starts a bounded buffer with room for the input size, up to the output limit.
    fn new(input_bytes: usize, limit: usize) -> Self {
        Self {
            text: String::with_capacity(input_bytes.min(limit)),
            remaining: limit,
        }
    }

    /// Appends a fragment only when its bytes fit.
    fn push_str(&mut self, fragment: &str) -> Option<()> {
        self.remaining = self.remaining.checked_sub(fragment.len())?;
        self.text.push_str(fragment);
        Some(())
    }

    /// Appends a scalar, charging its UTF-8 bytes.
    fn push_char(&mut self, scalar: char) -> Option<()> {
        self.push_str(scalar.encode_utf8(&mut [0; 4]))
    }

    /// Escapes literal text directly into the bounded buffer.
    fn push_escaped(&mut self, literal: &str) -> Option<()> {
        for scalar in literal.chars() {
            if regex_syntax::is_meta_character(scalar) {
                self.push_str(r"\")?;
            }
            self.push_char(scalar)?;
        }
        Some(())
    }
}

/// Keeps `expression` for the index unless it exceeds `MAX_REGEX_PATTERN_BYTES`, which yields
/// the resource-limit diagnostic, or does not parse, which drops it with no diagnostic.
///
/// The parser has the `regex` builder's defaults, so it rejects exactly the patterns that fail
/// with a syntax error. Unparsed, such a pattern would reach `MatcherIndex` and rebuild its window.
fn checked_expression(
    expression: String,
    definition: &StepDefinition,
) -> (Option<String>, Option<String>) {
    if expression.len() > MAX_REGEX_PATTERN_BYTES {
        (None, Some(regex_limit_message(definition)))
    } else if regex_syntax::Parser::new().parse(&expression).is_err() {
        (None, None)
    } else {
        (Some(expression), None)
    }
}

/// Formats the resource-limit diagnostic with the definition's path, line and column.
fn regex_limit_message(definition: &StepDefinition) -> String {
    format!(
        "step matcher at {}:{}:{} exceeds the {}-byte regex resource limit; simplify the matcher or remove its source from definition discovery",
        definition.location.path.display(),
        definition.location.line,
        definition.location.column,
        MAX_REGEX_PATTERN_BYTES
    )
}

/// A fallback pattern plus whether every placeholder in it resolved to a known type.
struct FallbackExpression {
    expression: String,
    exact: bool,
}

/// Builds the existing anchored fallback within the output budget. Built-in parameter names use
/// fixed patterns, declared names use their configured pattern and unknown names mark it approximate.
fn fallback_cucumber_expression_regex(
    expression: &str,
    parameter_types: &BTreeMap<String, String>,
    limit: usize,
) -> Option<FallbackExpression> {
    let mut output = BoundedRegexSource::new(expression.len(), limit);
    output.push_str("^")?;
    let mut offset = 0;
    let mut exact = true;
    for capture in FALLBACK_PLACEHOLDER.captures_iter(expression) {
        let whole = capture.get(0).expect("whole match");
        push_fallback_literal(&mut output, &expression[offset..whole.start()])?;
        let name = &capture[1];
        match name {
            "int" => output.push_str(r"-?\d+")?,
            "float" => output.push_str(r"-?(?:\d+\.)?\d+")?,
            "word" => output.push_str(r"\S+")?,
            "string" => output.push_str(r#"(?:"[^"]*"|'[^']*')"#)?,
            _ => match parameter_types.get(name) {
                Some(pattern) => {
                    output.push_str("(?:")?;
                    output.push_str(pattern)?;
                    output.push_str(")")?;
                }
                None => {
                    output.push_str(r".+")?;
                    exact = false;
                }
            },
        }
        offset = whole.end();
    }
    push_fallback_literal(&mut output, &expression[offset..])?;
    output.push_str("$")?;
    Some(FallbackExpression {
        expression: output.text,
        exact,
    })
}

/// Escapes whitespace runs and emits the fallback syntax for each non-whitespace token.
fn push_fallback_literal(output: &mut BoundedRegexSource, mut literal: &str) -> Option<()> {
    while let Some(first) = literal.chars().next() {
        let whitespace = first.is_whitespace();
        let end = literal
            .find(|scalar: char| scalar.is_whitespace() != whitespace)
            .unwrap_or(literal.len());
        let (token, rest) = literal.split_at(end);
        if whitespace {
            output.push_escaped(token)?;
        } else {
            push_fallback_token(output, token)?;
        }
        literal = rest;
    }
    Some(())
}

/// Splits alternatives before interpreting optional text.
fn push_fallback_token(output: &mut BoundedRegexSource, token: &str) -> Option<()> {
    let Some((first, rest)) = token.split_once('/') else {
        return push_fallback_optional(output, token);
    };
    output.push_str("(?:")?;
    push_fallback_optional(output, first)?;
    for alternative in rest.split('/') {
        output.push_str("|")?;
        push_fallback_optional(output, alternative)?;
    }
    output.push_str(")")
}

/// Escapes text and translates closed optional groups, treating an unclosed group as literal.
fn push_fallback_optional(output: &mut BoundedRegexSource, mut token: &str) -> Option<()> {
    while let Some((prefix, rest)) = token.split_once('(') {
        output.push_escaped(prefix)?;
        let Some((optional, suffix)) = rest.split_once(')') else {
            output.push_str(r"\(")?;
            return output.push_escaped(rest);
        };
        output.push_str("(?:")?;
        output.push_escaped(optional)?;
        output.push_str(")?")?;
        token = suffix;
    }
    output.push_escaped(token)
}

#[cfg(test)]
mod tests;
