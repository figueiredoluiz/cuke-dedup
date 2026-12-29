use super::evidence::{
    definition_comparison, evidence_text, handler_evidence, matcher_difference, retain_finding,
    MAX_FINDING_EVIDENCE_BYTES,
};
use super::pair_records::{PairRecord, PairRecords};
use super::similarity::{
    bounded_matcher_words, event_overlap_available, handler_runtime_compatible,
    handler_similarity_with_relationship, has_parameterizable_word_span, has_polarity_conflict,
    matcher_similarity, matchers_share_syntax, near_matcher_similarity_gate, round_score,
    MatcherWords, PARAMETERIZATION_SIMILARITY_GATE,
};
#[cfg(test)]
use super::similarity::{is_near_matcher, matcher_words};
use super::suppression::SuppressionIndex;
use super::{AnalysisCensus, CandidateSourceCensus};
use crate::config::Config;
use crate::matcher::FlagIdentity;
use crate::model::{
    BehaviorEventRef, BehaviorIdentity, DefinitionCluster, Finding, FindingEvidence, MatcherKind,
    Rule, Severity, SourceLocation, StepDefinition, Suppression,
};
use crate::resource_limits::WorkBudget;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::Hash;

const MATCHER_SHINGLE_WIDTH: usize = 3;
const MAX_MATCHER_SHINGLES_PER_DEFINITION: usize = 4_096;
const MAX_MATCHER_SHINGLES_TOTAL: usize = 250_000;
const MAX_MATCHER_BLOCKING_POSTING: usize = 256;
const MAX_MATCHER_BLOCKING_PROPOSAL_WORK: u64 = 2_000_000;
const MAX_MATCHER_BLOCKING_EVENT_WORK: u64 = 10_000_000;
// A single edit-distance or LCS matrix may cost this many cells before the pair is refused.
// Tests use a far smaller ceiling so the inputs that cross it stay small: an input sized to the
// production ceiling costs 100,000,000 real cell operations whenever the budget is removed, which
// is slow enough to look like a hang rather than a failure when the budget itself is under test.
#[cfg(not(test))]
const MAX_PAIR_MATRIX_WORK: u64 = 100_000_000;
#[cfg(test)]
const MAX_PAIR_MATRIX_WORK: u64 = 1_000_000;
const MAX_TOTAL_PAIR_SIMILARITY_WORK: u64 = 1_000_000_000;
const MAX_PAIR_WORD_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_TOTAL_PAIR_SUPPRESSION_WORK: u64 = 100_000_000;
const PAIR_LINEAR_SCAN_MULTIPLIER: u64 = 4;
const HANDLER_SIMILARITY_GATE: f64 = 0.5;
const MIN_CLUSTER_DEFINITIONS: usize = 5;

#[derive(Clone, Copy)]
enum PairSimilarityWork {
    Matcher,
    Handler,
    Evidence,
}

struct PairWorkInput<'a> {
    left: &'a StepDefinition,
    right: &'a StepDefinition,
    left_matcher_length: usize,
    right_matcher_length: usize,
    left_comparison_bytes: u64,
    right_comparison_bytes: u64,
    relationships: PairRelationships,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CandidateSource {
    NormalizedMatcher,
    IdenticalHandler,
    StructuralHandler,
    MatcherBlocking,
}

impl CandidateSource {
    const ALL: [Self; 4] = [
        Self::NormalizedMatcher,
        Self::IdenticalHandler,
        Self::StructuralHandler,
        Self::MatcherBlocking,
    ];

    /// Key under which this source's counts appear in the census `candidate_sources` map.
    fn as_str(self) -> &'static str {
        match self {
            Self::NormalizedMatcher => "normalizedMatcher",
            Self::IdenticalHandler => "identicalHandler",
            Self::StructuralHandler => "structuralHandler",
            Self::MatcherBlocking => "matcherBlocking",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct CandidateSources(u8);

impl CandidateSources {
    /// Records `source` in the bit set.
    fn insert(&mut self, source: CandidateSource) {
        self.0 |= 1 << source as u8;
    }

    /// Reports whether `source` proposed this pair.
    fn contains(self, source: CandidateSource) -> bool {
        self.0 & (1 << source as u8) != 0
    }

    /// True when any source other than `NormalizedMatcher` proposed the pair; only those feed
    /// near-duplicate verification.
    fn can_feed_near_matcher(self) -> bool {
        self.contains(CandidateSource::IdenticalHandler)
            || self.contains(CandidateSource::StructuralHandler)
            || self.contains(CandidateSource::MatcherBlocking)
    }
}

#[derive(Debug, Clone, Copy)]
struct CandidatePair {
    left: usize,
    right: usize,
    sources: CandidateSources,
    owner: CandidateSource,
}

/// Equalities between two definitions on each comparison axis; serialized by `--emit-pairs`.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PairRelationships {
    exact_matcher: bool,
    normalized_matcher: bool,
    same_handler: bool,
    same_handler_structure: bool,
    same_structure: bool,
    same_deferred_assertions: bool,
}

struct ComparisonClasses {
    exact_matcher: Vec<usize>,
    normalized_matcher: Vec<usize>,
    handler_available: Vec<bool>,
    alpha_handler: Vec<usize>,
    structural_handler: Vec<usize>,
    structure_and_behavior: Vec<usize>,
    deferred_assertions: Vec<usize>,
}

impl ComparisonClasses {
    /// Compares the two definitions' class ids on each comparison axis.
    fn relationships(&self, left: usize, right: usize) -> PairRelationships {
        let available = self.handler_available[left] && self.handler_available[right];
        PairRelationships {
            exact_matcher: self.exact_matcher[left] == self.exact_matcher[right],
            normalized_matcher: self.normalized_matcher[left] == self.normalized_matcher[right],
            same_handler: available && self.alpha_handler[left] == self.alpha_handler[right],
            same_handler_structure: available
                && self.structural_handler[left] == self.structural_handler[right],
            same_structure: available
                && self.structure_and_behavior[left] == self.structure_and_behavior[right],
            same_deferred_assertions: available
                && self.deferred_assertions[left] == self.deferred_assertions[right],
        }
    }
}

pub(super) struct PairAnalysis {
    pub(super) census: AnalysisCensus,
    pub(super) incomplete: Option<String>,
}

/// Verifies candidate pairs under both adapter policies and bounded comparison work.
pub(super) fn analyze_definition_pairs(
    definitions: &[StepDefinition],
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    records: Option<&mut PairRecords>,
) -> PairAnalysis {
    analyze_definition_pairs_with_word_storage(
        definitions,
        config,
        suppressions,
        findings,
        records,
        config.analysis_allowance(MAX_PAIR_WORD_CACHE_BYTES),
    )
}

/// Verifies candidates with an independently supplied matcher-word storage allowance.
fn analyze_definition_pairs_with_word_storage(
    definitions: &[StepDefinition],
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    findings: &mut Vec<Finding>,
    mut records: Option<&mut PairRecords>,
    word_storage: usize,
) -> PairAnalysis {
    let first_pair_finding = findings.len();
    let mut generated = definition_pair_candidates(definitions, config);
    let matcher_lengths = definitions
        .iter()
        .map(|definition| definition.normalized_matcher.chars().count())
        .collect::<Vec<_>>();
    let mut word_cache = MatcherWordCache {
        entries: HashMap::new(),
        storage: WorkBudget::new(word_storage),
    };
    let comparison_bytes = definitions
        .iter()
        .map(definition_comparison_bytes)
        .collect::<Vec<_>>();
    let classes = &generated.comparison_classes;
    let behavior_events = &generated.behavior_events;
    let mut forests = FindingForests::new(
        definitions.len(),
        config.analysis_allowance(MAX_FINDING_EVIDENCE_BYTES),
    );
    let mut similarity_work = MAX_TOTAL_PAIR_SIMILARITY_WORK
        - config.analysis_work_allowance(MAX_TOTAL_PAIR_SIMILARITY_WORK);
    let mut suppression_work = 0_u64;
    let suppression_limit = config.analysis_work_allowance(MAX_TOTAL_PAIR_SUPPRESSION_WORK);
    let mut evaluated = 0_usize;
    for candidate in generated.candidates.values() {
        let left_index = candidate.left;
        let right_index = candidate.right;
        let left = &definitions[left_index];
        let right = &definitions[right_index];
        let positional = !left.analysis_profile().matches_by_text()
            || !right.analysis_profile().matches_by_text();
        let relationships = classes.relationships(left_index, right_index);
        let exact_matcher = relationships.exact_matcher;
        let normalized_matcher = relationships.normalized_matcher && !positional;
        let same_handler = relationships.same_handler;
        let same_structure = relationships.same_structure;
        let meaningful_handlers = left.handler.comparable
            && right.handler.comparable
            && !left.handler.trivial
            && !right.handler.trivial
            && handler_runtime_compatible(left, right);
        let pair_work = PairWorkInput {
            left,
            right,
            left_matcher_length: matcher_lengths[left_index],
            right_matcher_length: matcher_lengths[right_index],
            left_comparison_bytes: comparison_bytes[left_index],
            right_comparison_bytes: comparison_bytes[right_index],
            relationships,
        };

        let normalized_rule = candidate
            .sources
            .contains(CandidateSource::NormalizedMatcher)
            .then_some(if exact_matcher {
                Rule::DuplicateMatcher
            } else {
                Rule::NormalizedMatcher
            })
            .filter(|_| normalized_matcher);
        let duplicate_handler = candidate
            .sources
            .contains(CandidateSource::IdenticalHandler)
            && !normalized_matcher
            && same_handler
            && meaningful_handlers;
        let structural_handler = candidate
            .sources
            .contains(CandidateSource::StructuralHandler)
            && !normalized_matcher
            && !same_handler
            && !(positional && exact_matcher)
            && same_structure
            && meaningful_handlers;
        let requires_identical_handler = left.analysis_profile().requires_identical_handler
            || right.analysis_profile().requires_identical_handler;
        let near_handler = (!requires_identical_handler || same_handler)
            && !value_only_difference(
                left,
                right,
                same_handler,
                &behavior_events[left_index],
                &behavior_events[right_index],
            )
            && candidate.sources.can_feed_near_matcher()
            && !(positional && same_handler)
            && relationships.same_deferred_assertions
            && !structural_handler
            && !normalized_matcher
            && meaningful_handlers;
        let rule_is_active = |rule| config.severity(rule) != Severity::Off;
        let parameterization_needed =
            structural_handler && rule_is_active(Rule::ParameterizationCandidate);
        let near_matcher_needed = near_handler && rule_is_active(Rule::NearDuplicateStep);
        let matcher_is_needed = !normalized_matcher
            && ((duplicate_handler && rule_is_active(Rule::DuplicateHandler))
                || parameterization_needed
                || near_matcher_needed);

        if matcher_is_needed
            && !charge_matrix_work(
                &mut similarity_work,
                pair_similarity_work(&pair_work, PairSimilarityWork::Matcher),
            )
        {
            break;
        }
        let matcher_similarity = if normalized_matcher {
            1.0
        } else if matcher_is_needed {
            matcher_similarity(left, right)
        } else {
            0.0
        };
        let parameterization_text_passes =
            parameterization_needed && matcher_similarity >= PARAMETERIZATION_SIMILARITY_GATE;
        let near_text_passes = near_matcher_needed
            && matcher_similarity
                >= near_matcher_similarity_gate(
                    matcher_lengths[left_index].max(matcher_lengths[right_index]),
                );
        let (parameterization_candidate, near_duplicate_candidate) =
            if (parameterization_text_passes || near_text_passes)
                && matchers_share_syntax(left, right)
            {
                if !word_cache.admit(left_index, left) || !word_cache.admit(right_index, right) {
                    break;
                }
                let left_words = &word_cache.entries[&left_index];
                let right_words = &word_cache.entries[&right_index];
                let polarity_matches = !has_polarity_conflict(left_words, right_words);
                (
                    parameterization_text_passes
                        && polarity_matches
                        && has_parameterizable_word_span(left_words, right_words),
                    near_text_passes && polarity_matches,
                )
            } else {
                (false, false)
            };
        let handler_is_needed = normalized_rule.is_some_and(rule_is_active)
            || (duplicate_handler && rule_is_active(Rule::DuplicateHandler))
            || parameterization_candidate
            || near_duplicate_candidate;
        if handler_is_needed
            && !charge_matrix_work(
                &mut similarity_work,
                pair_similarity_work(&pair_work, PairSimilarityWork::Handler),
            )
        {
            break;
        }
        let handler_computed = handler_is_needed && handler_runtime_compatible(left, right);
        let handler_similarity = if handler_computed {
            handler_similarity_with_relationship(
                same_handler,
                relationships.same_structure,
                event_overlap_available(left, right),
                &behavior_events[left_index],
                &behavior_events[right_index],
            )
        } else {
            0.0
        };

        let normalized_finding = normalized_rule.filter(|rule| rule_is_active(*rule));
        let duplicate_finding = (duplicate_handler && rule_is_active(Rule::DuplicateHandler))
            .then_some(Rule::DuplicateHandler);
        let handler_finding = if parameterization_candidate {
            Some(Rule::ParameterizationCandidate)
        } else if near_duplicate_candidate
            && handler_similarity >= config.near_duplicate_handler_similarity
        {
            Some(Rule::NearDuplicateStep)
        } else {
            None
        };
        let finding_rules = [normalized_finding, duplicate_finding, handler_finding];
        let finding_count = finding_rules.iter().flatten().count();
        let evidence_work = pair_similarity_work(&pair_work, PairSimilarityWork::Evidence)
            .saturating_mul(u64::try_from(finding_count).unwrap_or(u64::MAX));
        let candidate_suppression_work =
            candidate_suppression_work(&finding_rules, candidate, suppressions);
        if !charge_similarity_work(&mut similarity_work, evidence_work)
            || !charge_work(
                &mut suppression_work,
                candidate_suppression_work,
                suppression_limit,
            )
        {
            break;
        }

        if normalized_finding == Some(Rule::DuplicateMatcher) {
            push_pair_finding(
                findings,
                &mut forests,
                config,
                suppressions,
                PairFindingDescriptor {
                    rule: Rule::DuplicateMatcher,
                    left_index,
                    right_index,
                    left,
                    right,
                    message: "Two step definitions use the same effective matcher",
                    matcher_similarity,
                    handler_similarity,
                    matcher_difference: Cow::Borrowed("Matchers are textually identical"),
                    handler_evidence: Cow::Owned(handler_evidence(left, right)),
                    suggested_action:
                        "Keep one definition or make the matchers intentionally distinct",
                },
            );
        } else if normalized_finding == Some(Rule::NormalizedMatcher) {
            push_pair_finding(
                findings,
                &mut forests,
                config,
                suppressions,
                PairFindingDescriptor {
                    rule: Rule::NormalizedMatcher,
                    left_index,
                    right_index,
                    left,
                    right,
                    message: "Two matchers are equivalent after normalization",
                    matcher_similarity,
                    handler_similarity,
                    matcher_difference: Cow::Owned(format!(
                        "`{}` normalizes to `{}`",
                        evidence_text(&right.matcher),
                        evidence_text(&right.normalized_matcher)
                    )),
                    handler_evidence: Cow::Owned(handler_evidence(left, right)),
                    suggested_action:
                        "Consolidate the definitions or use clearly distinct matchers",
                },
            );
        }

        if duplicate_finding.is_some() {
            push_pair_finding(
                findings,
                &mut forests,
                config,
                suppressions,
                PairFindingDescriptor {
                    rule: Rule::DuplicateHandler,
                    left_index,
                    right_index,
                    left,
                    right,
                    message: if positional {
                        "Scenario steps use the same normalized implementation"
                    } else {
                        "Different matchers use the same normalized implementation"
                    },
                    matcher_similarity,
                    handler_similarity,
                    matcher_difference: Cow::Owned(matcher_difference(left, right)),
                    handler_evidence: Cow::Borrowed(
                        "Handlers are identical after parameter and local-variable normalization",
                    ),
                    suggested_action:
                        "Review whether one parameterized step can replace both definitions",
                },
            );
        }

        if handler_finding == Some(Rule::ParameterizationCandidate) {
            push_pair_finding(
                findings,
                &mut forests,
                config,
                suppressions,
                PairFindingDescriptor {
                    rule: Rule::ParameterizationCandidate,
                    left_index,
                    right_index,
                    left,
                    right,
                    message: "Handler structures differ primarily in literal values",
                    matcher_similarity,
                    handler_similarity,
                    matcher_difference: Cow::Owned(matcher_difference(left, right)),
                    handler_evidence: Cow::Borrowed(
                        "Handlers have the same control flow and calls after literal normalization",
                    ),
                    suggested_action:
                        "Consider replacing the literal differences with a step parameter",
                },
            );
        } else if handler_finding == Some(Rule::NearDuplicateStep) {
            push_pair_finding(
                findings,
                &mut forests,
                config,
                suppressions,
                PairFindingDescriptor {
                    rule: Rule::NearDuplicateStep,
                    left_index,
                    right_index,
                    left,
                    right,
                    message:
                        "Matcher wording is very close and handler behavior substantially overlaps",
                    matcher_similarity,
                    handler_similarity,
                    matcher_difference: Cow::Owned(matcher_difference(left, right)),
                    handler_evidence: if same_structure {
                        Cow::Owned(handler_evidence(left, right))
                    } else {
                        Cow::Owned(format!(
                            "Handlers share {:.1}% ordered behavior",
                            handler_similarity * 100.0
                        ))
                    },
                    suggested_action:
                        "Check for wording drift and consolidate if the steps express one behavior",
                },
            );
        }
        if forests.evidence_exhausted {
            break;
        }
        if let Some(records) = records.as_deref_mut() {
            records.push(|| PairRecord {
                left: left_index,
                right: right_index,
                sources: CandidateSource::ALL
                    .into_iter()
                    .filter(|source| candidate.sources.contains(*source))
                    .map(CandidateSource::as_str)
                    .collect(),
                owner: candidate.owner.as_str(),
                positional,
                relationships,
                meaningful_handlers,
                matcher_similarity: (matcher_is_needed || normalized_finding.is_some())
                    .then_some(matcher_similarity),
                handler_similarity: handler_computed.then_some(handler_similarity),
                rules: finding_rules.into_iter().flatten().collect(),
            });
        }
        evaluated += 1;
    }
    if evaluated < generated.candidates.len() {
        generated.mark_verification_truncated(evaluated);
    }
    collapse_large_pair_findings(findings, first_pair_finding);
    let incomplete = generated.incompleteness(config);
    PairAnalysis {
        census: generated.census,
        incomplete,
    }
}

/// Matchers split on first use, with an allowance for the retained lists and map entries.
struct MatcherWordCache {
    entries: HashMap<usize, MatcherWords>,
    storage: WorkBudget,
}

impl MatcherWordCache {
    /// Reuses the complete cached list or admits its storage before inserting it.
    fn admit(&mut self, index: usize, definition: &StepDefinition) -> bool {
        if self.entries.contains_key(&index) {
            return true;
        }
        // Include spare buckets and their control bytes, including the first allocation.
        let entry_bytes = 4 * std::mem::size_of::<(usize, MatcherWords)>() + 64;
        if !self.storage.admit(entry_bytes) {
            return false;
        }
        let Some(words) = bounded_matcher_words(definition, &mut self.storage) else {
            return false;
        };
        self.entries.insert(index, words);
        true
    }
}

/// Estimated cost of one similarity stage for a pair. Matcher: a matrix over normalized-matcher
/// character counts, zero for normalization-equal matchers. Handler: a matrix over
/// behaviour-signature lengths, only when the pair shares neither its alpha-form class nor its
/// structure class (each including the behaviour identity) and both sides support event
/// similarity, zero otherwise. Evidence: combined comparison bytes times the linear-scan
/// multiplier.
fn pair_similarity_work(input: &PairWorkInput<'_>, work: PairSimilarityWork) -> u64 {
    match work {
        PairSimilarityWork::Matcher if !input.relationships.normalized_matcher => {
            matrix_work(input.left_matcher_length, input.right_matcher_length)
        }
        PairSimilarityWork::Handler
            if !input.relationships.same_handler
                && !input.relationships.same_structure
                && event_overlap_available(input.left, input.right) =>
        {
            matrix_work(
                input.left.handler.behavior_signature.len(),
                input.right.handler.behavior_signature.len(),
            )
        }
        PairSimilarityWork::Evidence => input
            .left_comparison_bytes
            .saturating_add(input.right_comparison_bytes)
            .saturating_mul(PAIR_LINEAR_SCAN_MULTIPLIER),
        _ => 0,
    }
}

/// Sums suppression lookup work for each rule the pair would report; `None` entries cost nothing.
fn candidate_suppression_work(
    rules: &[Option<Rule>],
    candidate: &CandidatePair,
    suppressions: &SuppressionIndex<'_>,
) -> u64 {
    let indices = [candidate.left, candidate.right];
    rules.iter().flatten().fold(0_u64, |work, &rule| {
        work.saturating_add(suppressions.lookup_work(rule, &indices))
    })
}

/// Charges `work` against the run-wide pair-similarity budget; see [`charge_work`].
fn charge_similarity_work(total: &mut u64, work: u64) -> bool {
    charge_work(total, work, MAX_TOTAL_PAIR_SIMILARITY_WORK)
}

/// Adds `work` to `total` and returns true when the sum stays within `limit`; on overflow or excess
/// returns false and leaves `total` unchanged.
fn charge_work(total: &mut u64, work: u64, limit: u64) -> bool {
    let Some(next) = total.checked_add(work) else {
        return false;
    };
    if next > limit {
        return false;
    }
    *total = next;
    true
}

/// Refuses a single matrix above the per-pair ceiling without charging it; otherwise charges the
/// run-wide similarity budget.
fn charge_matrix_work(total: &mut u64, work: u64) -> bool {
    work <= MAX_PAIR_MATRIX_WORK && charge_similarity_work(total, work)
}

/// Assigns each definition a class id per comparison axis: deferred-assertion events, exact matcher
/// (kind, source text, effective identity flags), normalized-matcher partition, alpha-normalized
/// handler with behaviour identity, structural handler, and structure with behaviour identity.
fn comparison_classes(definitions: &[StepDefinition]) -> ComparisonClasses {
    let mut exact_matchers = HashMap::new();
    let mut normalized_matchers = HashMap::new();
    let mut alpha_handlers = HashMap::new();
    let mut structural_handlers = HashMap::new();
    let mut structures_and_behavior = HashMap::new();
    let mut deferred_assertions = HashMap::new();
    let mut classes = ComparisonClasses {
        exact_matcher: Vec::with_capacity(definitions.len()),
        normalized_matcher: Vec::with_capacity(definitions.len()),
        handler_available: Vec::with_capacity(definitions.len()),
        alpha_handler: Vec::with_capacity(definitions.len()),
        structural_handler: Vec::with_capacity(definitions.len()),
        structure_and_behavior: Vec::with_capacity(definitions.len()),
        deferred_assertions: Vec::with_capacity(definitions.len()),
    };
    for definition in definitions {
        classes
            .handler_available
            .push(definition.handler.has_representation());
        classes.deferred_assertions.push(intern_class(
            &mut deferred_assertions,
            definition
                .handler
                .behavior_signature
                .iter()
                .filter(|event| {
                    BehaviorEventRef::from_legacy(event.as_str()).is_deferred_assertion()
                })
                .collect::<Vec<_>>(),
        ));
        classes.exact_matcher.push(intern_class(
            &mut exact_matchers,
            (
                definition.matcher_kind,
                definition.matcher.as_str(),
                // Effective flags, not the raw string: `docs/rules.md` defines an exact duplicate
                // as the same kind, source text and *effective* flags, and the dialect declares
                // which flags are effective. Keying on the raw string classified `/x/` against
                // `/x/g` as merely normalization-equivalent, which contradicted the documented
                // contract.
                FlagIdentity::new(
                    &definition.matcher_flags,
                    definition.analysis_profile().dialect().identity_flags(),
                ),
            ),
        ));
        classes.normalized_matcher.push(intern_class(
            &mut normalized_matchers,
            matcher_partition(definition, classes.normalized_matcher.len()),
        ));
        classes.alpha_handler.push(intern_class(
            &mut alpha_handlers,
            (
                definition.handler.alpha_normalized.as_str(),
                definition.handler.behavior_identity(),
            ),
        ));
        classes.structural_handler.push(intern_class(
            &mut structural_handlers,
            definition.handler.structural.as_str(),
        ));
        classes.structure_and_behavior.push(intern_class(
            &mut structures_and_behavior,
            (
                definition.handler.structural.as_str(),
                definition.handler.behavior_identity(),
            ),
        ));
    }
    classes
}

/// Positional steps never belong to one global matcher class. Keeping their partitions
/// distinct also lets equal-text handlers reach all three handler candidate sources.
type MatcherPartition<'a> = (MatcherKind, &'a str, Option<FlagIdentity>, Option<usize>);

/// Normalized-matcher key: kind, normalized text and the dialect's identity flags. Definitions without
/// global matchers also carry their index, so each forms its own partition.
fn matcher_partition(definition: &StepDefinition, index: usize) -> MatcherPartition<'_> {
    (
        definition.matcher_kind,
        &definition.normalized_matcher,
        // Language-specific regex identity belongs in the key, never in comparison/report text.
        {
            let dialect = definition.analysis_profile().dialect();
            dialect
                .regex_key()
                .partition_flags(&definition.matcher_flags, dialect.identity_flags())
        },
        (!definition.analysis_profile().matches_by_text()).then_some(index),
    )
}

/// Returns the id already assigned to `key`, or assigns the next sequential id.
fn intern_class<K: Eq + Hash>(classes: &mut HashMap<K, usize>, key: K) -> usize {
    let next = classes.len();
    *classes.entry(key).or_insert(next)
}

/// Interns each definition's behaviour events in order, with ids shared across definitions. Method
/// events are omitted; repeated events are kept.
fn behavior_event_ids(definitions: &[StepDefinition]) -> Vec<Vec<usize>> {
    let mut events = HashMap::new();
    definitions
        .iter()
        .map(|definition| {
            definition
                .handler
                .behavior_signature
                .iter()
                .filter_map(|event| {
                    let event = BehaviorEventRef::from_legacy(event);
                    (!event.is_method()).then(|| intern_class(&mut events, event))
                })
                .collect()
        })
        .collect()
}

/// Interns each definition's blocking anchors as a sorted, deduplicated id set: calls and deferred
/// assertions verbatim, immediate assertions with the text after their last `:` removed. Other
/// events are dropped.
fn behavior_anchor_event_ids(definitions: &[StepDefinition]) -> Vec<Vec<usize>> {
    let mut events = HashMap::new();
    definitions
        .iter()
        .map(|definition| {
            let mut anchors = definition
                .handler
                .behavior_signature
                .iter()
                .filter_map(|event| match BehaviorEventRef::from_legacy(event) {
                    // Deferred anchors retain their full value and execution-context identity.
                    BehaviorEventRef::Call(_)
                    | BehaviorEventRef::Assertion { deferred: true, .. } => {
                        Some(Cow::Borrowed(event.as_str()))
                    }
                    BehaviorEventRef::Assertion {
                        deferred: false, ..
                    } => {
                        // Assertion values are semantic during final similarity verification, but
                        // candidate blocking only needs the assertion shape. Removing the final
                        // expected-arguments fingerprint lets potentially related assertions reach
                        // verification without allowing conflicting values to count as overlap.
                        event
                            .rsplit_once(':')
                            .map(|(shape, _)| Cow::Owned(shape.to_owned()))
                    }
                    _ => None,
                })
                .map(|event| intern_class(&mut events, event))
                .collect::<Vec<_>>();
            anchors.sort_unstable();
            anchors.dedup();
            anchors
        })
        .collect()
}

/// Saturating byte size of the matcher and handler text a pair comparison scans, plus each
/// behaviour event's length and one unit per event.
fn definition_comparison_bytes(definition: &StepDefinition) -> u64 {
    let fixed = [
        definition.matcher.len(),
        definition.normalized_matcher.len(),
        definition.matcher_flags.len(),
        definition.handler.exact.len(),
        definition.handler.normalized.len(),
        definition.handler.alpha_normalized.len(),
        definition.handler.structural.len(),
        definition.handler.source_snippet.len(),
    ]
    .into_iter()
    .fold(0_usize, usize::saturating_add);
    let events = definition.handler.behavior_signature.iter().fold(
        definition.handler.behavior_signature.len(),
        |total, event| total.saturating_add(event.len()),
    );
    u64::try_from(fixed.saturating_add(events)).unwrap_or(u64::MAX)
}

/// Saturating `left * right + left + right` cost of one edit-distance or LCS matrix.
fn matrix_work(left: usize, right: usize) -> u64 {
    let left = u64::try_from(left).unwrap_or(u64::MAX);
    let right = u64::try_from(right).unwrap_or(u64::MAX);
    left.saturating_mul(right)
        .saturating_add(left)
        .saturating_add(right)
}

/// Builds the bounded candidate set from four sources in order: global-matcher normalized
/// partitions (exact-text subgroups chained, then spanned), identical handlers spanned across
/// matcher partitions, structural classes enumerated across matcher groups with differing alpha
/// handlers up to the per-class limit, then matcher blocking. Only comparable, non-trivial handlers
/// feed the handler sources. Skips and truncated structural classes go to the census.
pub(super) fn definition_pair_candidates(
    definitions: &[StepDefinition],
    config: &Config,
) -> CandidateGeneration {
    let comparison_classes = comparison_classes(definitions);
    let behavior_events = behavior_event_ids(definitions);
    let behavior_anchor_events = behavior_anchor_event_ids(definitions);
    let mut normalized_matchers: HashMap<MatcherPartition<'_>, Vec<usize>> = HashMap::new();
    let mut handlers: HashMap<(&str, BehaviorIdentity<'_>), Vec<usize>> = HashMap::new();
    let mut structures: HashMap<(&str, BehaviorIdentity<'_>), Vec<usize>> = HashMap::new();

    for (index, definition) in definitions.iter().enumerate() {
        if definition.analysis_profile().matches_by_text() {
            normalized_matchers
                .entry(matcher_partition(definition, index))
                .or_default()
                .push(index);
        }
        if definition.handler.comparable && !definition.handler.trivial {
            handlers
                .entry((
                    &definition.handler.alpha_normalized,
                    definition.handler.behavior_identity(),
                ))
                .or_default()
                .push(index);
            structures
                .entry((
                    &definition.handler.structural,
                    definition.handler.behavior_identity(),
                ))
                .or_default()
                .push(index);
        }
    }

    let mut builder = CandidateBuilder::new(config.candidate_allowance());
    for group in sorted_groups(normalized_matchers) {
        let mut exact_groups: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
        for index in group {
            let definition = &definitions[index];
            exact_groups
                .entry((&definition.matcher, &definition.matcher_flags))
                .or_default()
                .push(index);
        }
        let exact_groups = sorted_groups(exact_groups);
        for exact_group in &exact_groups {
            insert_spanning(
                exact_group,
                CandidateSource::NormalizedMatcher,
                &mut builder,
            );
        }
        insert_multipartite_spanning(
            &exact_groups,
            CandidateSource::NormalizedMatcher,
            &mut builder,
        );
    }

    for group in sorted_groups(handlers) {
        let mut matcher_groups: HashMap<_, Vec<usize>> = HashMap::new();
        for index in group {
            let definition = &definitions[index];
            matcher_groups
                .entry(matcher_partition(definition, index))
                .or_default()
                .push(index);
        }
        insert_multipartite_spanning(
            &sorted_groups(matcher_groups),
            CandidateSource::IdenticalHandler,
            &mut builder,
        );
    }

    let mut structural_classes = Vec::new();
    let mut structural_class_by_definition = vec![None; definitions.len()];
    let mut handler_group_by_definition = vec![0_usize; definitions.len()];
    let mut matcher_group_by_definition = vec![0_usize; definitions.len()];
    for (class_index, group) in sorted_groups(structures).into_iter().enumerate() {
        let mut handler_groups: HashMap<&str, Vec<usize>> = HashMap::new();
        for &index in &group {
            handler_groups
                .entry(&definitions[index].handler.alpha_normalized)
                .or_default()
                .push(index);
        }
        let handler_groups = sorted_groups(handler_groups);
        for (handler_group, indexes) in handler_groups.iter().enumerate() {
            for &index in indexes {
                structural_class_by_definition[index] = Some(class_index);
                handler_group_by_definition[index] = handler_group;
            }
        }
        let mut matcher_groups: HashMap<_, Vec<usize>> = HashMap::new();
        for &index in &group {
            let definition = &definitions[index];
            matcher_groups
                .entry(matcher_partition(definition, index))
                .or_default()
                .push(index);
        }
        let matcher_groups = sorted_groups(matcher_groups);
        for (matcher_group, indexes) in matcher_groups.iter().enumerate() {
            for &index in indexes {
                matcher_group_by_definition[index] = matcher_group;
            }
        }
        let same_handler_proposals = handler_groups.iter().fold(0_u64, |total, indexes| {
            let mut matcher_counts = HashMap::new();
            for &index in indexes {
                *matcher_counts
                    .entry(matcher_group_by_definition[index])
                    .or_insert(0_u64) += 1;
            }
            total.saturating_add(multipartite_count_sizes(matcher_counts.into_values()))
        });
        structural_classes.push(StructuralClass {
            anchor: definitions[group[0]].location.clone(),
            unique_proposals: multipartite_pair_count(&matcher_groups)
                .saturating_sub(same_handler_proposals),
            matcher_groups,
        });
    }
    for &(left, right) in &builder.proposals {
        let Some(class_index) = structural_class_by_definition[left] else {
            continue;
        };
        if structural_class_by_definition[right] == Some(class_index)
            && handler_group_by_definition[left] != handler_group_by_definition[right]
            && matcher_group_by_definition[left] != matcher_group_by_definition[right]
        {
            structural_classes[class_index].unique_proposals = structural_classes[class_index]
                .unique_proposals
                .saturating_sub(1);
        }
    }

    let mut truncated_structural_classes = Vec::new();
    for structural_class in structural_classes {
        let mut inserted = 0_u64;
        let per_class_limit =
            u64::try_from(config.max_structural_class_comparisons).unwrap_or(u64::MAX);
        'groups: for left_group in 0..structural_class.matcher_groups.len() {
            for right_group in left_group + 1..structural_class.matcher_groups.len() {
                for left in &structural_class.matcher_groups[left_group] {
                    for right in &structural_class.matcher_groups[right_group] {
                        if handler_group_by_definition[*left] == handler_group_by_definition[*right]
                        {
                            continue;
                        }
                        if inserted >= per_class_limit {
                            let remaining =
                                structural_class.unique_proposals.saturating_sub(inserted);
                            if remaining > 0 {
                                builder.skip(CandidateSource::StructuralHandler, remaining);
                                truncated_structural_classes.push(structural_class.anchor.clone());
                            }
                            break 'groups;
                        }
                        match builder.insert(CandidateSource::StructuralHandler, *left, *right) {
                            InsertOutcome::Inserted => inserted = inserted.saturating_add(1),
                            InsertOutcome::Existing => {}
                            InsertOutcome::Limit => {
                                builder.skip(
                                    CandidateSource::StructuralHandler,
                                    structural_class
                                        .unique_proposals
                                        .saturating_sub(inserted)
                                        .saturating_sub(1),
                                );
                                truncated_structural_classes.push(structural_class.anchor.clone());
                                break 'groups;
                            }
                        }
                    }
                }
            }
        }
    }

    insert_matcher_blocking_candidates(
        definitions,
        &comparison_classes,
        &behavior_events,
        &behavior_anchor_events,
        &mut builder,
        config.mixed_analysis(),
    );
    let census = builder.census(truncated_structural_classes.len());
    CandidateGeneration {
        candidates: builder.candidates,
        census,
        truncated_structural_classes,
        comparison_classes,
        behavior_events,
    }
}

struct StructuralClass {
    anchor: SourceLocation,
    unique_proposals: u64,
    matcher_groups: Vec<Vec<usize>>,
}

/// Drops the keys and orders groups by their first index; an empty group sorts last.
fn sorted_groups<K>(groups: HashMap<K, Vec<usize>>) -> Vec<Vec<usize>> {
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_key(|group| group.first().copied().unwrap_or(usize::MAX));
    groups
}

/// Proposes each consecutive pair of `group`, connecting it as a chain.
fn insert_spanning(group: &[usize], source: CandidateSource, builder: &mut CandidateBuilder) {
    for pair in group.windows(2) {
        builder.insert(source, pair[0], pair[1]);
    }
}

/// Connects groups with cross-group pairs only: the first group's anchor to every member of later
/// groups, and the second group's anchor to the first group's other members. No-op for fewer than
/// two groups.
fn insert_multipartite_spanning(
    groups: &[Vec<usize>],
    source: CandidateSource,
    builder: &mut CandidateBuilder,
) {
    if groups.len() < 2 {
        return;
    }
    let first_anchor = groups[0][0];
    let second_anchor = groups[1][0];
    for group in &groups[1..] {
        for index in group {
            builder.insert(source, first_anchor, *index);
        }
    }
    for index in &groups[0][1..] {
        builder.insert(source, second_anchor, *index);
    }
}

/// Considers pairs of meaningful handlers whose normalized matchers share a shingle of the same
/// matcher kind, and proposes those that pass the cheap rejections and can reach the handler
/// similarity gate. Postings above the size cap are sampled as adjacent pairs in lexical order. A
/// definition over the per-definition shingle cap, or a corpus over the total cap, records one skip
/// and abandons the source; it also stops when a pair consideration reports exhaustion.
fn insert_matcher_blocking_candidates(
    definitions: &[StepDefinition],
    classes: &ComparisonClasses,
    behavior_events: &[Vec<usize>],
    behavior_anchor_events: &[Vec<usize>],
    builder: &mut CandidateBuilder,
    mixed_analysis: bool,
) {
    let scopes = if mixed_analysis { 2 } else { 1 };
    let mut shingle_count = 0_usize;
    let mut shingles = Vec::with_capacity(definitions.len());
    for definition in definitions {
        if !meaningful_handler(definition) {
            shingles.push(Vec::new());
            continue;
        }
        let Some(definition_shingles) = matcher_shingle_keys(&definition.normalized_matcher) else {
            builder.skip(CandidateSource::MatcherBlocking, 1);
            return;
        };
        let Some(next_count) = shingle_count.checked_add(definition_shingles.len()) else {
            builder.skip(CandidateSource::MatcherBlocking, 1);
            return;
        };
        if next_count > MAX_MATCHER_SHINGLES_TOTAL / scopes {
            builder.skip(CandidateSource::MatcherBlocking, 1);
            return;
        }
        shingle_count = next_count;
        shingles.push(definition_shingles);
    }

    let sorted_events = behavior_events
        .iter()
        .map(|events| {
            let mut events = events.clone();
            events.sort_unstable();
            events
        })
        .collect::<Vec<_>>();
    let mut postings: HashMap<(MatcherKind, u64), MatcherPosting> = HashMap::new();
    for (index, definition) in definitions.iter().enumerate() {
        if !meaningful_handler(definition) {
            continue;
        }
        for &shingle in &shingles[index] {
            postings
                .entry((definition.matcher_kind, shingle))
                .or_default()
                .insert(index);
        }
    }

    let mut ordered_postings = postings.into_iter().collect::<Vec<_>>();
    ordered_postings.sort_by_key(|(key, _)| *key);
    let mut proposal_work =
        MAX_MATCHER_BLOCKING_PROPOSAL_WORK - MAX_MATCHER_BLOCKING_PROPOSAL_WORK / scopes as u64;
    let mut event_work =
        MAX_MATCHER_BLOCKING_EVENT_WORK - MAX_MATCHER_BLOCKING_EVENT_WORK / scopes as u64;
    let mut considered_pairs = HashSet::new();
    let mut saturated_postings = Vec::new();
    for (_, posting) in &ordered_postings {
        if posting.indices.len() > MAX_MATCHER_BLOCKING_POSTING {
            saturated_postings.push(posting.indices.clone());
            continue;
        }
        if posting.indices.len() < 2 {
            continue;
        }
        for left_offset in 0..posting.indices.len() {
            for right_offset in left_offset + 1..posting.indices.len() {
                if !consider_matcher_blocking_pair(
                    definitions,
                    classes,
                    behavior_events,
                    &sorted_events,
                    behavior_anchor_events,
                    posting.indices[left_offset],
                    posting.indices[right_offset],
                    &mut considered_pairs,
                    &mut proposal_work,
                    &mut event_work,
                    builder,
                ) {
                    return;
                }
            }
        }
    }

    // A high-frequency shingle cannot be expanded without quadratic work. Keep each saturated
    // posting independent so unrelated shingle groups cannot interleave and displace its useful
    // neighbors. Complete-matcher ordering yields a deterministic linear sample per posting;
    // `considered_pairs` deduplicates overlapping postings and the shared work limits remain final.
    for mut lexical in saturated_postings {
        lexical.sort_by(|&left, &right| {
            let left = &definitions[left];
            let right = &definitions[right];
            left.matcher_kind
                .cmp(&right.matcher_kind)
                .then(left.normalized_matcher.cmp(&right.normalized_matcher))
                .then(left.location.path.cmp(&right.location.path))
                .then(left.location.line.cmp(&right.location.line))
                .then(left.location.column.cmp(&right.location.column))
        });
        for pair in lexical.windows(2) {
            if definitions[pair[0]].matcher_kind != definitions[pair[1]].matcher_kind {
                continue;
            }
            if !consider_matcher_blocking_pair(
                definitions,
                classes,
                behavior_events,
                &sorted_events,
                behavior_anchor_events,
                pair[0],
                pair[1],
                &mut considered_pairs,
                &mut proposal_work,
                &mut event_work,
                builder,
            ) {
                return;
            }
        }
    }
}

#[derive(Default)]
struct MatcherPosting {
    indices: Vec<usize>,
}

impl MatcherPosting {
    /// Appends a definition index to the posting.
    fn insert(&mut self, index: usize) {
        self.indices.push(index);
    }
}

/// Sorted distinct trigram keys of the lowercased matcher, each run of numeric characters collapsed
/// to one `0`. A matcher shorter than three characters yields one key for what it has; an empty
/// matcher yields none. Returns `None` past the per-definition shingle cap.
fn matcher_shingle_keys(matcher: &str) -> Option<Vec<u64>> {
    let mut window = ['\0'; MATCHER_SHINGLE_WIDTH];
    let mut length = 0_usize;
    let mut digit_run = false;
    let mut keys = HashSet::new();
    for character in matcher.chars().flat_map(char::to_lowercase) {
        if character.is_numeric() {
            if digit_run {
                continue;
            }
            digit_run = true;
            push_matcher_character('0', &mut window, &mut length, &mut keys);
        } else {
            digit_run = false;
            push_matcher_character(character, &mut window, &mut length, &mut keys);
        }
        if keys.len() > MAX_MATCHER_SHINGLES_PER_DEFINITION {
            return None;
        }
    }
    if length > 0 && length < MATCHER_SHINGLE_WIDTH {
        keys.insert(encode_matcher_characters(&window[..length]));
    }
    let mut keys = keys.into_iter().collect::<Vec<_>>();
    keys.sort_unstable();
    Some(keys)
}

/// Slides `character` into the trigram window and records the window's key once it is full.
fn push_matcher_character(
    character: char,
    window: &mut [char; MATCHER_SHINGLE_WIDTH],
    length: &mut usize,
    keys: &mut HashSet<u64>,
) {
    if *length < MATCHER_SHINGLE_WIDTH {
        window[*length] = character;
        *length += 1;
    } else {
        window.rotate_left(1);
        window[MATCHER_SHINGLE_WIDTH - 1] = character;
    }
    if *length == MATCHER_SHINGLE_WIDTH {
        keys.insert(encode_matcher_characters(window));
    }
}

/// Packs up to three characters into a key, 21 bits each, offset by one so a shorter window never
/// collides with a longer one.
fn encode_matcher_characters(characters: &[char]) -> u64 {
    characters
        .iter()
        .enumerate()
        .fold(0_u64, |encoded, (index, character)| {
            encoded | ((u64::from(u32::from(*character)) + 1) << (index * 21))
        })
}

/// Identical event streams behind different handlers differ only in values the events omit.
fn value_only_difference(
    left: &StepDefinition,
    right: &StepDefinition,
    same_handler: bool,
    left_events: &[usize],
    right_events: &[usize],
) -> bool {
    (left.analysis_profile().excludes_identical_event_streams
        || right.analysis_profile().excludes_identical_event_streams)
        && !same_handler
        && left_events == right_events
}

/// True when the handler is comparable and not trivial.
fn meaningful_handler(definition: &StepDefinition) -> bool {
    definition.handler.comparable && !definition.handler.trivial
}

/// True for pairs the structural-handler source owns: same structure and behaviour identity,
/// different alpha-normalized handler.
fn covered_by_structural_source(relationships: PairRelationships) -> bool {
    !relationships.same_handler && relationships.same_structure
}

/// Cheap test for whether a pair can reach the handler similarity gate. True at once for the same
/// handler structure with identical ordered events. Otherwise false when both event lists are empty
/// or the anchor sets share nothing; else true when the sorted-event multiset overlap reaches
/// `HANDLER_SIMILARITY_GATE` of the longer list.
fn can_reach_handler_similarity_gate(
    relationships: PairRelationships,
    left_ordered_events: &[usize],
    right_ordered_events: &[usize],
    left_events: &[usize],
    right_events: &[usize],
    left_anchor_events: &[usize],
    right_anchor_events: &[usize],
) -> bool {
    if relationships.same_handler_structure && left_ordered_events == right_ordered_events {
        return true;
    }
    let longest = left_events.len().max(right_events.len());
    if longest == 0 {
        return false;
    }
    if !sorted_events_overlap(left_anchor_events, right_anchor_events) {
        return false;
    }
    let mut overlap = 0_usize;
    let mut left_events = left_events.iter().peekable();
    let mut right_events = right_events.iter().peekable();
    while let (Some(left), Some(right)) = (left_events.peek(), right_events.peek()) {
        match left.cmp(right) {
            std::cmp::Ordering::Less => {
                left_events.next();
            }
            std::cmp::Ordering::Greater => {
                right_events.next();
            }
            std::cmp::Ordering::Equal => {
                left_events.next();
                right_events.next();
                overlap += 1;
            }
        }
    }
    overlap as f64 / longest as f64 >= HANDLER_SIMILARITY_GATE
}

/// Reports whether two ascending slices share any element.
fn sorted_events_overlap(left: &[usize], right: &[usize]) -> bool {
    let mut left = left.iter().peekable();
    let mut right = right.iter().peekable();
    while let (Some(left_event), Some(right_event)) = (left.peek(), right.peek()) {
        match left_event.cmp(right_event) {
            std::cmp::Ordering::Less => {
                left.next();
            }
            std::cmp::Ordering::Greater => {
                right.next();
            }
            std::cmp::Ordering::Equal => return true,
        }
    }
    false
}

/// Proposes one matcher-blocking pair after the cheap rejections, charging proposal and event work.
#[allow(clippy::too_many_arguments)]
fn consider_matcher_blocking_pair(
    definitions: &[StepDefinition],
    classes: &ComparisonClasses,
    behavior_events: &[Vec<usize>],
    sorted_events: &[Vec<usize>],
    anchor_events: &[Vec<usize>],
    left: usize,
    right: usize,
    considered_pairs: &mut HashSet<u64>,
    proposal_work: &mut u64,
    event_work: &mut u64,
    builder: &mut CandidateBuilder,
) -> bool {
    let pair = candidate_pair(left, right);
    let relationships = classes.relationships(left, right);
    if relationships.normalized_matcher
        || covered_by_structural_source(relationships)
        || builder.candidates.contains_key(&pair)
        || !considered_pairs.insert(pair_key(pair))
    {
        return true;
    }
    // Charge every unique enumerated proposal before any semantic rejection. Otherwise a large
    // posting of runtime-incompatible handlers could grow `considered_pairs` quadratically without
    // ever reaching the safety bound.
    *proposal_work = proposal_work.saturating_add(1);
    if *proposal_work > MAX_MATCHER_BLOCKING_PROPOSAL_WORK {
        builder.skip(CandidateSource::MatcherBlocking, 1);
        return false;
    }
    // A shared wrapper call cannot outweigh differing deferred assertions. Interned sequences
    // preserve values, polarity and order, and reject these pairs before charging event work.
    // An identical stream with a different handler can never become a near finding either, so
    // it must not take a candidate slot from a pair that can.
    if !relationships.same_deferred_assertions
        || !handler_runtime_compatible(&definitions[left], &definitions[right])
        || value_only_difference(
            &definitions[left],
            &definitions[right],
            relationships.same_handler,
            &behavior_events[left],
            &behavior_events[right],
        )
    {
        return true;
    }
    try_insert_matcher_blocking_candidate(
        relationships,
        BehaviorEventViews {
            ordered: behavior_events,
            sorted: sorted_events,
            anchors: anchor_events,
        },
        left,
        right,
        event_work,
        builder,
    )
}

#[derive(Clone, Copy)]
struct BehaviorEventViews<'a> {
    ordered: &'a [Vec<usize>],
    sorted: &'a [Vec<usize>],
    anchors: &'a [Vec<usize>],
}

/// Charges event work and inserts the pair when it can reach the handler similarity gate; a pair
/// below the gate is dropped and returns true. Returns false, recording one skip, when the
/// candidate limit is reached or the cumulative event work exceeds its budget; that work stays
/// charged.
fn try_insert_matcher_blocking_candidate(
    relationships: PairRelationships,
    events: BehaviorEventViews<'_>,
    left: usize,
    right: usize,
    event_work: &mut u64,
    builder: &mut CandidateBuilder,
) -> bool {
    if builder.candidates.len() >= builder.limit {
        builder.skip(CandidateSource::MatcherBlocking, 1);
        return false;
    }
    let work = u64::try_from(
        events.sorted[left]
            .len()
            .saturating_add(events.sorted[right].len())
            .saturating_add(events.anchors[left].len())
            .saturating_add(events.anchors[right].len()),
    )
    .unwrap_or(u64::MAX);
    *event_work = event_work.saturating_add(work);
    if *event_work > MAX_MATCHER_BLOCKING_EVENT_WORK {
        builder.skip(CandidateSource::MatcherBlocking, 1);
        return false;
    }
    !(can_reach_handler_similarity_gate(
        relationships,
        &events.ordered[left],
        &events.ordered[right],
        &events.sorted[left],
        &events.sorted[right],
        &events.anchors[left],
        &events.anchors[right],
    ) && builder.insert(CandidateSource::MatcherBlocking, left, right) == InsertOutcome::Limit)
}

/// Number of pairs whose members lie in different groups.
fn multipartite_pair_count(groups: &[Vec<usize>]) -> u64 {
    multipartite_count_sizes(
        groups
            .iter()
            .map(|group| u64::try_from(group.len()).unwrap_or(u64::MAX)),
    )
}

/// Saturating count of pairs whose members lie in different groups of the given sizes.
fn multipartite_count_sizes(sizes: impl IntoIterator<Item = u64>) -> u64 {
    let mut prior = 0_u64;
    let mut total = 0_u64;
    for size in sizes {
        total = total.saturating_add(prior.saturating_mul(size));
        prior = prior.saturating_add(size);
    }
    total
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InsertOutcome {
    Existing,
    Inserted,
    Limit,
}

struct CandidateBuilder {
    candidates: BTreeMap<(usize, usize), CandidatePair>,
    proposals: BTreeSet<(usize, usize)>,
    limit: usize,
    sources: BTreeMap<CandidateSource, CandidateSourceCensus>,
}

impl CandidateBuilder {
    /// Empty builder capped at `limit` candidates, with a zeroed census entry for every source.
    fn new(limit: usize) -> Self {
        Self {
            candidates: BTreeMap::new(),
            proposals: BTreeSet::new(),
            limit,
            sources: CandidateSource::ALL
                .into_iter()
                .map(|source| (source, CandidateSourceCensus::default()))
                .collect(),
        }
    }

    /// Proposes a pair. A repeat proposal adds `source` to the stored candidate, if any, and
    /// returns `Existing` without a skip. A new proposal at the limit records one skip for `source`
    /// and returns `Limit`; otherwise the pair is stored with `source` as owner and counted as
    /// evaluated.
    fn insert(&mut self, source: CandidateSource, left: usize, right: usize) -> InsertOutcome {
        let pair = candidate_pair(left, right);
        if !self.proposals.insert(pair) {
            if let Some(candidate) = self.candidates.get_mut(&pair) {
                candidate.sources.insert(source);
            }
            return InsertOutcome::Existing;
        }
        if self.candidates.len() >= self.limit {
            self.skip(source, 1);
            return InsertOutcome::Limit;
        }
        let mut sources = CandidateSources::default();
        sources.insert(source);
        self.candidates.insert(
            pair,
            CandidatePair {
                left: pair.0,
                right: pair.1,
                sources,
                owner: source,
            },
        );
        self.sources.entry(source).or_default().evaluated += 1;
        InsertOutcome::Inserted
    }

    /// Adds `count` skipped comparisons to `source`, saturating.
    fn skip(&mut self, source: CandidateSource, count: u64) {
        let metrics = self.sources.entry(source).or_default();
        metrics.skipped = metrics.skipped.saturating_add(count);
    }

    /// Census of the generated candidates; truncated when any source skipped a comparison.
    fn census(&self, truncated_structural_classes: usize) -> AnalysisCensus {
        let skipped_candidate_comparisons = self
            .sources
            .values()
            .fold(0_u64, |total, source| total.saturating_add(source.skipped));
        AnalysisCensus {
            incomplete: skipped_candidate_comparisons > 0,
            truncated: skipped_candidate_comparisons > 0,
            candidate_comparisons_evaluated: self.candidates.len(),
            skipped_candidate_comparisons,
            truncated_structural_classes,
            candidate_sources: self
                .sources
                .iter()
                .map(|(source, census)| (source.as_str().to_owned(), census.clone()))
                .collect(),
        }
    }
}

/// Orders a pair as `(min, max)` so both orientations share one key.
fn candidate_pair(left: usize, right: usize) -> (usize, usize) {
    (left.min(right), left.max(right))
}

/// One `u64` for an ordered pair: half the size of a `(usize, usize)` entry in a set that holds up
/// to `MAX_MATCHER_BLOCKING_PROPOSAL_WORK` pairs. A definition index fits in 32 bits: four billion
/// definitions cannot be held in memory.
fn pair_key((low, high): (usize, usize)) -> u64 {
    (low as u64) << 32 | high as u64
}

pub(super) struct CandidateGeneration {
    candidates: BTreeMap<(usize, usize), CandidatePair>,
    pub(super) census: AnalysisCensus,
    truncated_structural_classes: Vec<SourceLocation>,
    comparison_classes: ComparisonClasses,
    behavior_events: Vec<Vec<usize>>,
}

#[cfg(test)]
impl CandidateGeneration {
    /// Number of candidate pairs.
    pub(super) fn len(&self) -> usize {
        self.candidates.len()
    }

    /// True when no candidate pair was generated.
    pub(super) fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    /// Reports whether the pair is a candidate, in either orientation.
    pub(super) fn contains_pair(&self, left: usize, right: usize) -> bool {
        self.candidates.contains_key(&candidate_pair(left, right))
    }
}

impl CandidateGeneration {
    /// Moves candidates after the first `evaluated` in key order from evaluated to skipped, per
    /// owner source and in the totals, and marks the census truncated.
    fn mark_verification_truncated(&mut self, evaluated: usize) {
        let skipped = self.candidates.len().saturating_sub(evaluated);
        for candidate in self.candidates.values().skip(evaluated) {
            if let Some(source) = self
                .census
                .candidate_sources
                .get_mut(candidate.owner.as_str())
            {
                source.evaluated = source.evaluated.saturating_sub(1);
                source.skipped = source.skipped.saturating_add(1);
            }
        }
        self.census.candidate_comparisons_evaluated = evaluated;
        self.census.skipped_candidate_comparisons = self
            .census
            .skipped_candidate_comparisons
            .saturating_add(u64::try_from(skipped).unwrap_or(u64::MAX));
        self.census.incomplete = true;
        self.census.truncated = true;
    }

    /// Incompleteness message when the census is truncated, naming up to three truncated structural
    /// classes and the count of the rest; `None` otherwise.
    fn incompleteness(&self, config: &Config) -> Option<String> {
        self.census.truncated.then(|| {
            let mut affected = self
                .truncated_structural_classes
                .iter()
                .take(3)
                .map(|location| location.display(&config.root))
                .collect::<Vec<_>>()
                .join(", ");
            let additional = self.truncated_structural_classes.len().saturating_sub(3);
            if additional > 0 {
                affected.push_str(&format!(", and {additional} more"));
            }
            let class_detail = if affected.is_empty() {
                String::new()
            } else {
                format!("; affected structural classes start at {affected}")
            };
            format!(
                "analysis is incomplete: evaluated {} candidate definition comparisons and skipped {} after safety limits{}; partial findings are available",
                self.census.candidate_comparisons_evaluated,
                self.census.skipped_candidate_comparisons,
                class_detail
            )
        })
    }
}

struct FindingForests {
    definition_count: usize,
    forests: HashMap<(Rule, bool), DisjointSet>,
    evidence_remaining: usize,
    evidence_exhausted: bool,
}

impl FindingForests {
    /// Empty forest set; a forest is created per rule and suppression state on first use.
    fn new(definition_count: usize, evidence_remaining: usize) -> Self {
        Self {
            definition_count,
            forests: HashMap::new(),
            evidence_remaining,
            evidence_exhausted: false,
        }
    }

    /// Joins the pair in the forest for `rule` and suppression state. Returns false when they are
    /// already connected, so the caller drops the redundant finding.
    fn retain_edge(&mut self, rule: Rule, suppressed: bool, left: usize, right: usize) -> bool {
        self.forests
            .entry((rule, suppressed))
            .or_insert_with(|| DisjointSet::new(self.definition_count))
            .union(left, right)
    }
}

struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    /// `size` singleton sets.
    fn new(size: usize) -> Self {
        Self {
            parent: (0..size).collect(),
            rank: vec![0; size],
        }
    }

    /// Root of `node`'s set, compressing the path.
    fn find(&mut self, mut node: usize) -> usize {
        let mut root = node;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        while self.parent[node] != node {
            let parent = self.parent[node];
            self.parent[node] = root;
            node = parent;
        }
        root
    }

    /// Merges two sets by rank; false when they already share a root.
    fn union(&mut self, left: usize, right: usize) -> bool {
        let mut left_root = self.find(left);
        let mut right_root = self.find(right);
        if left_root == right_root {
            return false;
        }
        if self.rank[left_root] < self.rank[right_root] {
            std::mem::swap(&mut left_root, &mut right_root);
        }
        self.parent[right_root] = left_root;
        if self.rank[left_root] == self.rank[right_root] {
            self.rank[left_root] += 1;
        }
        true
    }
}

struct PairFindingDescriptor<'a> {
    rule: Rule,
    left_index: usize,
    right_index: usize,
    left: &'a StepDefinition,
    right: &'a StepDefinition,
    message: &'static str,
    matcher_similarity: f64,
    handler_similarity: f64,
    matcher_difference: Cow<'static, str>,
    handler_evidence: Cow<'static, str>,
    suggested_action: &'static str,
}

/// Appends a pair finding unless its rule is off or the pair is already connected in the forest for
/// its rule and suppression state. Attaches a matching suppression reason; scores are rounded.
fn push_pair_finding(
    findings: &mut Vec<Finding>,
    forests: &mut FindingForests,
    config: &Config,
    suppressions: &SuppressionIndex<'_>,
    finding: PairFindingDescriptor<'_>,
) {
    let severity = config.severity(finding.rule);
    if severity == Severity::Off || forests.evidence_exhausted {
        return;
    }
    let suppression_reason =
        suppressions.find_reason(finding.rule, &[finding.left_index, finding.right_index]);
    if !forests.retain_edge(
        finding.rule,
        suppression_reason.is_some(),
        finding.left_index,
        finding.right_index,
    ) {
        return;
    }
    let suppression = suppression_reason.map(|reason| Suppression {
        reason: reason.to_owned(),
    });
    forests.evidence_exhausted = !retain_finding(
        findings,
        &mut forests.evidence_remaining,
        Finding {
            original_fingerprint: None,
            rule: finding.rule,
            severity,
            message: finding.message.to_owned(),
            primary: finding.left.location.clone(),
            related: vec![finding.right.location.clone()],
            evidence: FindingEvidence {
                matcher_similarity: Some(round_score(finding.matcher_similarity)),
                handler_similarity: (finding.left.handler.has_representation()
                    && finding.right.handler.has_representation())
                .then(|| round_score(finding.handler_similarity)),
                matcher_difference: finding.matcher_difference.into_owned(),
                handler_evidence: finding.handler_evidence.into_owned(),
                comparison: Some(definition_comparison(finding.left, finding.right)),
                cluster: None,
            },
            suggested_action: finding.suggested_action.to_owned(),
            suppression,
        },
    );
}

/// Replaces each connected component of pair findings that spans at least `MIN_CLUSTER_DEFINITIONS`
/// definitions with one cluster finding. Only findings from `first_pair_finding` on, with a
/// cluster-capable rule, comparison evidence and one related location, are grouped, per rule and
/// suppression reason. Remaining pair findings keep their order; clusters follow them.
fn collapse_large_pair_findings(findings: &mut Vec<Finding>, first_pair_finding: usize) {
    let pair_findings = findings.drain(first_pair_finding..).collect::<Vec<_>>();
    let mut groups: BTreeMap<(Rule, Option<String>), Vec<usize>> = BTreeMap::new();
    for (index, finding) in pair_findings.iter().enumerate() {
        if supports_cluster_reporting(finding.rule)
            && finding.evidence.comparison.is_some()
            && finding.related.len() == 1
        {
            groups
                .entry((
                    finding.rule,
                    finding
                        .suppression
                        .as_ref()
                        .map(|suppression| suppression.reason.clone()),
                ))
                .or_default()
                .push(index);
        }
    }

    let mut collapsed = vec![false; pair_findings.len()];
    let mut cluster_findings = Vec::new();
    for edge_indices in groups.values() {
        collapse_group_components(
            &pair_findings,
            edge_indices,
            &mut collapsed,
            &mut cluster_findings,
        );
    }
    findings.extend(
        pair_findings
            .into_iter()
            .enumerate()
            .filter_map(|(index, finding)| (!collapsed[index]).then_some(finding)),
    );
    findings.extend(cluster_findings);
}

/// Rules whose pair findings may collapse into clusters: duplicate matcher, normalized matcher and
/// duplicate handler.
fn supports_cluster_reporting(rule: Rule) -> bool {
    matches!(
        rule,
        Rule::DuplicateMatcher | Rule::NormalizedMatcher | Rule::DuplicateHandler
    )
}

/// Splits one group's findings into location-connected components and replaces each component that
/// yields a cluster, marking its findings collapsed.
fn collapse_group_components(
    findings: &[Finding],
    edge_indices: &[usize],
    collapsed: &mut [bool],
    clusters: &mut Vec<Finding>,
) {
    let mut location_ids = HashMap::<SourceLocation, usize>::new();
    for &edge_index in edge_indices {
        let finding = &findings[edge_index];
        for location in std::iter::once(&finding.primary).chain(&finding.related) {
            let next_id = location_ids.len();
            location_ids.entry(location.clone()).or_insert(next_id);
        }
    }
    let mut components = DisjointSet::new(location_ids.len());
    for &edge_index in edge_indices {
        let finding = &findings[edge_index];
        components.union(
            location_ids[&finding.primary],
            location_ids[&finding.related[0]],
        );
    }
    let mut edges_by_component = BTreeMap::<usize, Vec<usize>>::new();
    for &edge_index in edge_indices {
        let root = components.find(location_ids[&findings[edge_index].primary]);
        edges_by_component.entry(root).or_default().push(edge_index);
    }
    for component_edges in edges_by_component.values() {
        let cluster = build_cluster_finding(findings, component_edges);
        let Some(cluster) = cluster else {
            continue;
        };
        for &edge_index in component_edges {
            collapsed[edge_index] = true;
        }
        clusters.push(cluster);
    }
}

/// Cluster finding for one component, or `None` when an edge lacks comparison evidence or fewer
/// than `MIN_CLUSTER_DEFINITIONS` locations take part. Members are sorted by location with the
/// first as primary; each location's fingerprint comes from the first edge naming it, and
/// fingerprints are sorted on their own. Severity, action and suppression come from the first edge.
fn build_cluster_finding(findings: &[Finding], edge_indices: &[usize]) -> Option<Finding> {
    let mut fingerprints = HashMap::<SourceLocation, String>::new();
    for &edge_index in edge_indices {
        let finding = &findings[edge_index];
        let comparison = finding.evidence.comparison.as_ref()?;
        fingerprints
            .entry(finding.primary.clone())
            .or_insert_with(|| comparison.left_fingerprint.clone());
        fingerprints
            .entry(finding.related[0].clone())
            .or_insert_with(|| comparison.right_fingerprint.clone());
    }
    if fingerprints.len() < MIN_CLUSTER_DEFINITIONS {
        return None;
    }
    let mut locations = fingerprints.keys().cloned().collect::<Vec<_>>();
    locations.sort_by(compare_locations);
    let mut definition_fingerprints = fingerprints.into_values().collect::<Vec<_>>();
    definition_fingerprints.sort();

    let representative = &findings[edge_indices[0]];
    let definition_count = locations.len();
    Some(Finding {
        original_fingerprint: None,
        rule: representative.rule,
        severity: representative.severity,
        message: format!(
            "{definition_count} step definitions form a connected `{}` cluster",
            representative.rule
        ),
        primary: locations.remove(0),
        related: locations,
        evidence: FindingEvidence {
            matcher_similarity: None,
            handler_similarity: None,
            matcher_difference: format!(
                "{} pair findings were collapsed into this cluster",
                edge_indices.len()
            ),
            handler_evidence: "Every cluster member is listed as a primary or related location"
                .to_owned(),
            comparison: None,
            cluster: Some(DefinitionCluster {
                member_count: definition_count,
                definition_fingerprints,
                pair_findings_collapsed: edge_indices.len(),
                members_truncated: false,
            }),
        },
        suggested_action: representative.suggested_action.clone(),
        suppression: representative.suppression.clone(),
    })
}

/// Orders locations by path, start line and column, then end line and column.
fn compare_locations(left: &SourceLocation, right: &SourceLocation) -> Ordering {
    left.path
        .cmp(&right.path)
        .then(left.line.cmp(&right.line))
        .then(left.column.cmp(&right.column))
        .then(left.end_line.cmp(&right.end_line))
        .then(left.end_column.cmp(&right.end_column))
}

#[cfg(test)]
mod tests;
