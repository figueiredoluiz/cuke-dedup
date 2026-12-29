use super::string_metrics::matcher_text_similarity;
#[cfg(test)]
use crate::model::BehaviorEventRef;
use crate::model::StepDefinition;
use crate::resource_limits::WorkBudget;

// Short labels need a slightly stricter composite gate because one changed token occupies a
// larger fraction of the matcher. The reported score is the stronger of normalized edit
// similarity and Jaro-Winkler, so the diagnostic and the gate cannot contradict each other.
const SHORT_MATCHER_MAX_CHARS: usize = 12;
const SHORT_SIMILARITY_GATE: f64 = 0.92;
const LONG_SIMILARITY_GATE: f64 = 0.90;

/// The normalized matcher text that every matcher comparison in this module reads.
fn matcher_comparison_text(definition: &StepDefinition) -> &str {
    &definition.normalized_matcher
}

/// The larger of Levenshtein similarity (normalized by the longer char count) and Jaro-Winkler
/// over the normalized matchers; two empty matchers score 1.0.
pub(super) fn matcher_similarity(left: &StepDefinition, right: &StepDefinition) -> f64 {
    matcher_text_similarity(
        matcher_comparison_text(left),
        matcher_comparison_text(right),
    )
}

/// Lowercased words sharing one UTF-8 buffer and one array of word end offsets.
#[derive(Default)]
pub(super) struct MatcherWords {
    text: Box<str>,
    ends: Box<[usize]>,
}

impl MatcherWords {
    /// Number of words in the cached matcher.
    fn len(&self) -> usize {
        self.ends.len()
    }

    /// Borrows a word using the UTF-8 boundaries recorded during construction.
    fn word(&self, index: usize) -> &str {
        let start = if index == 0 { 0 } else { self.ends[index - 1] };
        &self.text[start..self.ends[index]]
    }

    /// Borrows cached words in their original order.
    pub(super) fn iter(&self) -> impl Iterator<Item = &str> + '_ {
        (0..self.len()).map(|index| self.word(index))
    }
}

/// Lowercased words of the normalized matcher, with storage unlimited for ordinary test inputs.
#[cfg(test)]
pub(super) fn matcher_words(definition: &StepDefinition) -> MatcherWords {
    bounded_matcher_words(definition, &mut WorkBudget::new(usize::MAX)).unwrap()
}

/// Admits both retained buffers before copying any text or allocating offsets.
pub(super) fn bounded_matcher_words(
    definition: &StepDefinition,
    storage: &mut WorkBudget,
) -> Option<MatcherWords> {
    let mut words = words(matcher_comparison_text(definition)).peekable();
    if words.peek().is_none() {
        return Some(MatcherWords::default());
    }
    // Include space for allocator bookkeeping and minimum blocks on both shared buffers.
    if !storage.admit(2 * 32) {
        return None;
    }
    let mut count = 0;
    let mut bytes = 0;
    for word in words.clone() {
        // Context only changes which Greek sigma is emitted, and both forms have the same
        // UTF-8 width. Each input scalar emits at least one byte, bounding the conversion.
        let width = if word.is_ascii() {
            word.len()
        } else {
            word.chars()
                .flat_map(char::to_lowercase)
                .map(char::len_utf8)
                .fold(0, usize::saturating_add)
        };
        if !storage.admit(width.saturating_add(std::mem::size_of::<usize>())) {
            return None;
        }
        count += 1;
        bytes += width;
    }
    let mut text = String::with_capacity(bytes);
    let mut ends = Vec::with_capacity(count);
    for word in words {
        if word.is_ascii() {
            text.extend(word.chars().map(|character| character.to_ascii_lowercase()));
        } else {
            text.push_str(&word.to_lowercase());
        }
        ends.push(text.len());
    }
    Some(MatcherWords {
        text: text.into_boxed_str(),
        ends: ends.into_boxed_slice(),
    })
}

/// Whether compatible matchers reach the wording gate: 0.92 when the longer normalized matcher has
/// at most 12 chars, 0.90 otherwise. `similarity` is taken as given, not recomputed; the word
/// slices are each definition's [`matcher_words`].
#[cfg(test)]
pub(super) fn is_near_matcher(
    left: &StepDefinition,
    right: &StepDefinition,
    left_words: &MatcherWords,
    right_words: &MatcherWords,
    similarity: f64,
) -> bool {
    if !matchers_compatible(left, right, left_words, right_words) {
        return false;
    }
    let length = matcher_comparison_text(left)
        .chars()
        .count()
        .max(matcher_comparison_text(right).chars().count());
    similarity >= near_matcher_similarity_gate(length)
}

/// Similarity required for a pair whose longest normalized matcher has this many characters.
pub(super) fn near_matcher_similarity_gate(length: usize) -> f64 {
    if length <= SHORT_MATCHER_MAX_CHARS {
        SHORT_SIMILARITY_GATE
    } else {
        LONG_SIMILARITY_GATE
    }
}

/// Floor below which two matchers are too dissimilar to be worth proposing a shared parameter for.
pub(super) const PARAMETERIZATION_SIMILARITY_GATE: f64 = 0.6;

// A parameterization candidate should differ in a small, value-like region — the token or two that
// would become the parameter — not in a whole multi-word phrase describing different behavior. Real
// corpus false positives paired matchers whose only shared part was a prefix ("the AI chatbot
// toggle button should be visible" vs "…window should be open"); legitimate ones differ in a single
// value ("switches to dark theme" vs "…light theme"). Handlers alone cannot tell these apart because
// literal erasure collapses both into one structural class, so the matcher difference is the signal.
const MAX_PARAMETERIZED_CHANGE_WORDS: usize = 3;

/// Whether two matchers may describe the same step parameterized by a value: same kind, no polarity
/// conflict, similar enough, and differing only in a bounded value-like region. The word slices
/// are each definition's [`matcher_words`].
#[cfg(test)]
pub(super) fn is_parameterizable_matcher(
    left: &StepDefinition,
    right: &StepDefinition,
    left_words: &MatcherWords,
    right_words: &MatcherWords,
    similarity: f64,
) -> bool {
    matchers_compatible(left, right, left_words, right_words)
        && similarity >= PARAMETERIZATION_SIMILARITY_GATE
        && has_parameterizable_word_span(left_words, right_words)
}

/// Same matcher syntax and no negation/opposite-word conflict between the matchers' words — the
/// shared prerequisite for treating two matchers as variants of one step.
#[cfg(test)]
fn matchers_compatible(
    left: &StepDefinition,
    right: &StepDefinition,
    left_words: &MatcherWords,
    right_words: &MatcherWords,
) -> bool {
    matchers_share_syntax(left, right) && !has_polarity_conflict(left_words, right_words)
}

/// Checks matcher kind and dialect flags without splitting the normalized text.
pub(super) fn matchers_share_syntax(left: &StepDefinition, right: &StepDefinition) -> bool {
    left.matcher_kind == right.matcher_kind
        && left
            .analysis_profile()
            .dialect()
            .similarity_flags_match(&left.matcher_flags, &right.matcher_flags)
}

/// Whether one parameter can stand in for the changed region of these matcher words.
pub(super) fn has_parameterizable_word_span(left: &MatcherWords, right: &MatcherWords) -> bool {
    matcher_change_word_span(left, right) <= MAX_PARAMETERIZED_CHANGE_WORDS
}

/// The number of words that differ between two matchers' word lists after stripping their common
/// leading and trailing words — the size of the region a single parameter would have to stand in
/// for.
fn matcher_change_word_span(left: &MatcherWords, right: &MatcherWords) -> usize {
    let min = left.len().min(right.len());
    let mut prefix = 0;
    while prefix < min && left.word(prefix) == right.word(prefix) {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < min - prefix
        && left.word(left.len() - 1 - suffix) == right.word(right.len() - 1 - suffix)
    {
        suffix += 1;
    }
    let left_change = prefix..left.len() - suffix;
    let right_change = prefix..right.len() - suffix;
    // One parameter can stand in for a single contiguous change. A word shared between the trimmed
    // change regions splits them into two separate edits only when it sits *strictly inside* a
    // region — a word both before and after it — as "button" does in "red button shown" vs "blue
    // button hidden". A shared word that only ever sits at a region edge is an overlap within one
    // shifted value ("New York" vs "York City"), which a single parameter still covers.
    if splits_into_separate_changes(left, left_change.clone(), right, right_change.clone()) {
        return usize::MAX;
    }
    left_change.len().max(right_change.len())
}

/// Whether a word shared between the two change regions is flanked (has both a preceding and a
/// following word) in either region, marking two disjoint edits rather than one shifted value.
fn splits_into_separate_changes(
    left: &MatcherWords,
    left_change: std::ops::Range<usize>,
    right: &MatcherWords,
    right_change: std::ops::Range<usize>,
) -> bool {
    let flanked = |words: &MatcherWords, change: &std::ops::Range<usize>, word: &str| {
        (change.start + 1..change.end.saturating_sub(1))
            .any(|position| words.word(position) == word)
    };
    left_change.clone().any(|position| {
        let word = left.word(position);
        right_change
            .clone()
            .any(|position| right.word(position) == word)
            && (flanked(left, &left_change, word) || flanked(right, &right_change, word))
    })
}

/// Whether exactly one word list contains a negation word, or any word pair is a prefixed
/// opposite. Negation on both sides is not a conflict by itself; a prefixed opposite still is.
pub(super) fn has_polarity_conflict(left: &MatcherWords, right: &MatcherWords) -> bool {
    const NEGATIONS: [&str; 8] = [
        "not", "no", "never", "cannot", "cant", "without", "unable", "neither",
    ];
    let left_negative = left.iter().any(|word| NEGATIONS.contains(&word));
    let right_negative = right.iter().any(|word| NEGATIONS.contains(&word));
    if left_negative != right_negative {
        return true;
    }
    left.iter().any(|left_word| {
        right.iter().any(|right_word| {
            prefixed_opposites(left_word, right_word) || prefixed_opposites(right_word, left_word)
        })
    })
}

/// Runs of alphanumeric chars; every other char separates words.
fn words(value: &str) -> impl Iterator<Item = &str> + Clone {
    value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// Whether `negative` is an enable/disable inflection of `positive`, or `positive` (4+ bytes)
/// prefixed by `in`, `un`, `non`, `dis`, `il`, `im` or `ir`. Direction matters; callers check both.
fn prefixed_opposites(positive: &str, negative: &str) -> bool {
    matches!(
        (positive, negative),
        ("enable", "disable")
            | ("enables", "disables")
            | ("enabled", "disabled")
            | ("enabling", "disabling")
    ) || positive.len() >= 4
        && ["in", "un", "non", "dis", "il", "im", "ir"]
            .iter()
            .any(|prefix| negative.strip_prefix(prefix) == Some(positive))
}

/// Handler similarity of two definitions: 0.0 when runtime-incompatible, else the relationship
/// score over their behaviour events with method events removed.
#[cfg(test)]
pub(super) fn handler_similarity(left: &StepDefinition, right: &StepDefinition) -> f64 {
    if !handler_runtime_compatible(left, right) {
        return 0.0;
    }
    let left_events = executable_behavior_events(left);
    let right_events = executable_behavior_events(right);
    handler_similarity_with_relationship(
        left.handler.alpha_normalized == right.handler.alpha_normalized
            && left_events == right_events,
        left.handler.structural == right.handler.structural
            && left.handler.behavior_identity() == right.handler.behavior_identity(),
        event_overlap_available(left, right),
        &left_events,
        &right_events,
    )
}

// Partial streams preserve identity checks but cannot measure whole-handler overlap.
/// Whether both definitions' profiles allow event-overlap scoring.
pub(super) fn event_overlap_available(left: &StepDefinition, right: &StepDefinition) -> bool {
    left.analysis_profile().scores_event_overlap && right.analysis_profile().scores_event_overlap
}

/// Whether two represented handlers can run in the same runtime context. Rejects differing paths when either
/// captures lexical file context, differing handler domains, and differing runtime contexts when
/// both handlers have one; a handler without a runtime context does not gate.
pub(super) fn handler_runtime_compatible(left: &StepDefinition, right: &StepDefinition) -> bool {
    use crate::source_adapter::semantics::CaptureContext;
    if !left.handler.has_representation() || !right.handler.has_representation() {
        return false;
    }
    if (left.capture_context() == CaptureContext::LexicalFile
        || right.capture_context() == CaptureContext::LexicalFile)
        && left.location.path != right.location.path
    {
        return false;
    }
    if left.analysis_profile().handler_scope != right.analysis_profile().handler_scope {
        return false;
    }
    match (left.runtime_context(), right.runtime_context()) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    }
}

/// The handler's behaviour events parsed from the legacy signature, without method events.
#[cfg(test)]
fn executable_behavior_events(definition: &StepDefinition) -> Vec<BehaviorEventRef<'_>> {
    definition
        .handler
        .behavior_signature
        .iter()
        .map(|event| BehaviorEventRef::from_legacy(event))
        .filter(|event| !event.is_method())
        .collect()
}

/// 1.0 for same alpha form with equal events, else 0.95 for same structure, else 0.0 when event
/// similarity is unavailable or both streams are empty, else ordered event overlap over the longer
/// stream. The caller establishes handler identity including event equality before scoring.
pub(super) fn handler_similarity_with_relationship<T: Eq>(
    same_handler: bool,
    same_structural: bool,
    event_similarity: bool,
    left_events: &[T],
    right_events: &[T],
) -> f64 {
    if same_handler {
        return 1.0;
    }
    if same_structural {
        return 0.95;
    }
    if !event_similarity {
        return 0.0;
    }
    let max_len = left_events.len().max(right_events.len());
    if max_len == 0 {
        return 0.0;
    }
    ordered_common_subsequence_len(left_events, right_events) as f64 / max_len as f64
}

/// Length of the longest common subsequence of the two slices.
pub(super) fn ordered_common_subsequence_len<T: Eq>(left: &[T], right: &[T]) -> usize {
    let mut previous = vec![0; right.len() + 1];
    for left_event in left {
        let mut current = vec![0; right.len() + 1];
        for (index, right_event) in right.iter().enumerate() {
            current[index + 1] = if left_event == right_event {
                previous[index] + 1
            } else {
                current[index].max(previous[index + 1])
            };
        }
        previous = current;
    }
    previous[right.len()]
}

/// Rounds to three decimals, halves away from zero.
pub(super) fn round_score(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests;
