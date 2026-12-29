use super::*;
use crate::discovery::SourceFile;
use crate::typescript::TYPESCRIPT;
use std::path::PathBuf;

/// Sorted behaviour event ids and their anchors for matcher blocking.
fn event_views(definitions: &[StepDefinition]) -> [Vec<Vec<usize>>; 2] {
    let mut sorted = behavior_event_ids(definitions);
    sorted.iter_mut().for_each(|events| events.sort_unstable());
    [sorted, behavior_anchor_event_ids(definitions)]
}

/// First TypeScript definition extracted from `Given('abc', ...)` with a three-call handler.
fn definition() -> StepDefinition {
    crate::typescript::extract(
        "Given('abc', () => { open(); fill(); save(); });",
        &SourceFile {
            path: PathBuf::from("steps.ts"),
            language: TYPESCRIPT,
        },
    )
    .unwrap()
    .remove(0)
}

/// Error pair finding from `left` to `right`: 0.75 similarities, comparison evidence, no cluster.
fn pair_finding(
    rule: Rule,
    left: &StepDefinition,
    right: &StepDefinition,
    suppression: Option<&str>,
) -> Finding {
    Finding {
        original_fingerprint: None,
        rule,
        severity: Severity::Error,
        message: "pair".to_owned(),
        primary: left.location.clone(),
        related: vec![right.location.clone()],
        evidence: FindingEvidence {
            matcher_similarity: Some(0.75),
            handler_similarity: Some(0.75),
            matcher_difference: "pair matcher evidence".to_owned(),
            handler_evidence: "pair handler evidence".to_owned(),
            comparison: Some(definition_comparison(left, right)),
            cluster: None,
        },
        suggested_action: "review pair".to_owned(),
        suppression: suppression.map(|reason| Suppression {
            reason: reason.to_owned(),
        }),
    }
}

/// `count` copies of `definition()` at `steps/{i}.ts` with matcher and normalized `step {i}`.
fn located_definitions(count: usize) -> Vec<StepDefinition> {
    (0..count)
        .map(|index| {
            let mut definition = definition();
            definition.location.path = PathBuf::from(format!("steps/{index}.ts"));
            definition.matcher = format!("step {index}");
            definition.normalized_matcher = definition.matcher.clone();
            definition
        })
        .collect()
}

/// Runs pair verification with the supplied configuration and returns retained evidence and census.
fn analyzed_pairs(definitions: &[StepDefinition], config: &Config) -> (Vec<Finding>, PairAnalysis) {
    let suppressions = SuppressionIndex::new(config, definitions);
    let mut findings = Vec::new();
    let analysis =
        analyze_definition_pairs(definitions, config, &suppressions, &mut findings, None);
    (findings, analysis)
}

/// Four near-duplicate pair findings stay separate, each keeping comparison and no cluster.
#[test]
fn fuzzy_pair_evidence_is_never_collapsed_into_clusters() {
    let definitions = located_definitions(5);
    let mut findings = definitions
        .windows(2)
        .map(|pair| pair_finding(Rule::NearDuplicateStep, &pair[0], &pair[1], None))
        .collect::<Vec<_>>();

    collapse_large_pair_findings(&mut findings, 0);

    assert_eq!(findings.len(), 4);
    assert!(findings.iter().all(|finding| {
        finding.evidence.comparison.is_some() && finding.evidence.cluster.is_none()
    }));
}

/// A suppressed duplicate-handler pair stays a pair; four chained active pairs form one
/// five-member cluster.
#[test]
fn cluster_reporting_does_not_cross_suppression_partitions() {
    let definitions = located_definitions(6);
    let mut findings = vec![pair_finding(
        Rule::DuplicateHandler,
        &definitions[0],
        &definitions[1],
        Some("accepted legacy pair"),
    )];
    findings.extend(
        definitions[1..]
            .windows(2)
            .map(|pair| pair_finding(Rule::DuplicateHandler, &pair[0], &pair[1], None)),
    );

    collapse_large_pair_findings(&mut findings, 0);

    assert_eq!(findings.len(), 2);
    let suppressed = findings
        .iter()
        .find(|finding| finding.suppression.is_some())
        .unwrap();
    assert!(suppressed.evidence.comparison.is_some());
    assert_eq!(suppressed.related.len(), 1);
    let active = findings
        .iter()
        .find(|finding| finding.suppression.is_none())
        .unwrap();
    assert_eq!(active.related.len(), 4);
    assert_eq!(active.evidence.cluster.as_ref().unwrap().member_count, 5);
}

/// Derives classes, event and anchor ids for `definitions`; runs matcher blocking into `builder`.
fn insert_blocking_candidates(definitions: &[StepDefinition], builder: &mut CandidateBuilder) {
    let classes = comparison_classes(definitions);
    let anchor_events = behavior_anchor_event_ids(definitions);
    insert_matcher_blocking_candidates(definitions, &classes, &anchor_events, builder, false);
}

/// Inserting a source sets only its own flag; a normalized-matcher-only set cannot feed near.
#[test]
fn candidate_source_flags_preserve_independent_rule_inputs() {
    let mut sources = CandidateSources::default();
    for source in CandidateSource::ALL {
        assert!(!sources.contains(source));
        sources.insert(source);
        assert!(sources.contains(source));
    }
    assert!(sources.can_feed_near_matcher());
    let mut normalized_only = CandidateSources::default();
    normalized_only.insert(CandidateSource::NormalizedMatcher);
    assert!(!normalized_only.can_feed_near_matcher());
}

/// Trigram keys are lowercased, char-based (CJK), deduplicated, with digit runs collapsed to `0`;
/// short matchers yield one key and empty yields none.
#[test]
fn matcher_shingle_keys_are_case_folded_unicode_safe_and_deduplicated() {
    let keys = |values: &[&str]| {
        let mut keys = values
            .iter()
            .map(|value| encode_matcher_characters(&value.chars().collect::<Vec<_>>()))
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys
    };
    assert_eq!(matcher_shingle_keys(""), Some(Vec::new()));
    assert_eq!(matcher_shingle_keys("AB"), Some(keys(&["ab"])));
    assert_eq!(matcher_shingle_keys("Abca"), Some(keys(&["abc", "bca"])));
    assert_eq!(
        matcher_shingle_keys("再生再生"),
        Some(keys(&["再生再", "生再生"]))
    );
    assert_eq!(matcher_shingle_keys("aaaa"), Some(keys(&["aaa"])));
    assert_eq!(
        matcher_shingle_keys("Step 123"),
        Some(keys(&["ste", "tep", "ep ", "p 0"]))
    );
}

/// A 1M repeated-char matcher yields one key; distinct trigrams past the cap yield `None`.
#[test]
fn matcher_shingle_keys_bound_allocation_for_large_inputs() {
    assert_eq!(
        matcher_shingle_keys(&"a".repeat(1_000_000))
            .expect("one repeated shingle")
            .len(),
        1
    );
    let diverse = (0..MAX_MATCHER_SHINGLES_PER_DEFINITION + 1_000)
        .filter_map(|offset| char::from_u32(0x1_000 + u32::try_from(offset).unwrap()))
        .collect::<String>();
    assert!(matcher_shingle_keys(&diverse).is_none());
}

/// Exceeding the shingle cap, event-work or proposal budget adds no candidate and records one skip.
#[test]
fn matcher_blocking_fails_closed_when_a_work_budget_is_exceeded() {
    let mut oversized = definition();
    oversized.normalized_matcher = (0..MAX_MATCHER_SHINGLES_PER_DEFINITION + 1_000)
        .filter_map(|offset| char::from_u32(0x1_000 + u32::try_from(offset).unwrap()))
        .collect();
    let mut builder = CandidateBuilder::new(usize::MAX);
    insert_blocking_candidates(&[oversized], &mut builder);
    assert!(builder.candidates.is_empty());
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].skipped,
        1
    );

    let left = definition();
    let mut right = definition();
    right.matcher = "abd".to_owned();
    right.normalized_matcher = "abd".to_owned();
    right.handler.alpha_normalized = "different-alpha".to_owned();
    right.handler.structural = "different-structure".to_owned();
    let definitions = [left, right];
    let classes = comparison_classes(&definitions);
    let relationships = classes.relationships(0, 1);
    let mut sorted_events = behavior_event_ids(&definitions);
    sorted_events
        .iter_mut()
        .for_each(|events| events.sort_unstable());
    let anchor_events = behavior_anchor_event_ids(&definitions);
    let mut event_work = MAX_MATCHER_BLOCKING_EVENT_WORK;
    let mut builder = CandidateBuilder::new(usize::MAX);
    assert!(!try_insert_matcher_blocking_candidate(
        relationships,
        BehaviorEventViews {
            sorted: &sorted_events,
            anchors: &anchor_events,
        },
        0,
        1,
        &mut event_work,
        &mut builder
    ));
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].skipped,
        1
    );

    let mut left = definition();
    left.handler.behavior_signature = vec!["method:instance async".to_owned()];
    let mut right = definition();
    right.matcher = "abd".to_owned();
    right.normalized_matcher = "abd".to_owned();
    right.handler.alpha_normalized = "different-alpha".to_owned();
    right.handler.structural = "different-structure".to_owned();
    right.handler.behavior_signature = vec!["method:instance sync".to_owned()];
    let definitions = [left, right];
    let classes = comparison_classes(&definitions);
    let [sorted_events, anchor_events] = event_views(&definitions);
    let mut considered = HashSet::new();
    let mut proposal_work = MAX_MATCHER_BLOCKING_PROPOSAL_WORK;
    let mut event_work = 0;
    let mut builder = CandidateBuilder::new(usize::MAX);
    assert!(!consider_matcher_blocking_pair(
        &definitions,
        &classes,
        &sorted_events,
        &anchor_events,
        0,
        1,
        &mut considered,
        &mut proposal_work,
        &mut event_work,
        &mut builder,
    ));
    assert_eq!(proposal_work, MAX_MATCHER_BLOCKING_PROPOSAL_WORK + 1);
    assert_eq!(event_work, 0);
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].skipped,
        1
    );
}

/// Checks `meaningful_handler`, structural-source ownership and the handler-gate prefilter cases;
/// a sync/async method pair is never evaluated by matcher blocking.
#[test]
fn handler_prefilters_are_safe_upper_bounds_for_the_near_rule() {
    let base = definition();
    assert!(meaningful_handler(&base));
    let mut trivial = base.clone();
    trivial.handler.trivial = true;
    assert!(!meaningful_handler(&trivial));
    let mut unresolved = base.clone();
    unresolved.handler.comparable = false;
    assert!(!meaningful_handler(&unresolved));

    let mut same_structure = base.clone();
    same_structure.handler.alpha_normalized = "different".to_owned();
    let definitions = [base.clone(), same_structure.clone()];
    let classes = comparison_classes(&definitions);
    assert!(covered_by_structural_source(classes.relationships(0, 1)));
    same_structure
        .handler
        .behavior_signature
        .push("notify".to_owned());
    let definitions = [base.clone(), same_structure];
    let classes = comparison_classes(&definitions);
    assert!(!covered_by_structural_source(classes.relationships(0, 1)));
    assert!(!covered_by_structural_source(classes.relationships(0, 0)));

    let cases = [
        (vec!["call:a", "b", "c", "d"], vec!["call:a", "b"], true),
        (
            vec!["call:a", "b", "c", "d", "e"],
            vec!["call:a", "b"],
            false,
        ),
        (
            vec!["call:a", "call:a", "call:a"],
            vec!["call:a", "call:b", "call:b"],
            false,
        ),
        (
            vec!["call:a", "call:b", "call:b"],
            vec!["call:a", "call:a", "call:a"],
            false,
        ),
        (vec!["if_statement"], vec!["if_statement"], false),
        (vec![], vec!["call:a"], false),
    ];
    for (left, right, expected) in cases {
        let mut left_definition = base.clone();
        let mut right_definition = base.clone();
        right_definition.handler.alpha_normalized = "different-alpha".to_owned();
        right_definition.handler.structural = "different-structure".to_owned();
        left_definition.handler.behavior_signature = left.into_iter().map(str::to_owned).collect();
        right_definition.handler.behavior_signature =
            right.into_iter().map(str::to_owned).collect();
        let definitions = [left_definition, right_definition];
        let classes = comparison_classes(&definitions);
        let [sorted_events, anchor_events] = event_views(&definitions);
        assert_eq!(
            can_reach_handler_similarity_gate(
                classes.relationships(0, 1),
                &sorted_events[0],
                &sorted_events[1],
                &anchor_events[0],
                &anchor_events[1],
            ),
            expected
        );
    }

    let empty_events = Vec::<usize>::new();
    let mut structurally_equal = base.clone();
    structurally_equal.handler.alpha_normalized = "different-alpha".to_owned();
    let definitions = [base, structurally_equal];
    let classes = comparison_classes(&definitions);
    assert!(!classes.relationships(0, 1).same_handler);
    assert!(classes.relationships(0, 1).same_handler_structure);
    let different_events = PairRelationships {
        same_ordered_events: false,
        ..classes.relationships(0, 1)
    };
    // Equal AST shapes cannot bypass conflicting assertion behavior before insertion.
    assert!(!can_reach_handler_similarity_gate(
        different_events,
        &[1],
        &[2],
        &[1],
        &[2],
    ));
    // Reordered events cannot use the exact-sequence shortcut, but the multiset overlap remains
    // a safe upper bound: final ordered similarity decides whether the candidate is retained.
    assert!(can_reach_handler_similarity_gate(
        different_events,
        &[1, 2, 3],
        &[1, 2, 3],
        &[1, 2, 3],
        &[1, 2, 3],
    ));
    assert!(can_reach_handler_similarity_gate(
        different_events,
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        &[1, 2, 3, 4, 5, 6, 7, 8, 9],
        &[1],
        &[1],
    ));
    assert!(can_reach_handler_similarity_gate(
        classes.relationships(0, 1),
        &empty_events,
        &empty_events,
        &empty_events,
        &empty_events,
    ));

    let mut sync_method = definitions[0].clone();
    sync_method.matcher = "the account status is ready".to_owned();
    sync_method.normalized_matcher = sync_method.matcher.clone();
    sync_method.handler.alpha_normalized = "sync-alpha".to_owned();
    sync_method.handler.structural = "sync-structure".to_owned();
    sync_method.handler.behavior_signature = vec![
        "method:instance sync".to_owned(),
        "assert:expect#toBe:subject:value".to_owned(),
    ];
    let mut async_method = sync_method.clone();
    async_method.matcher = "the account status is steady".to_owned();
    async_method.normalized_matcher = async_method.matcher.clone();
    async_method.handler.alpha_normalized = "async-alpha".to_owned();
    async_method.handler.structural = "async-structure".to_owned();
    async_method.handler.behavior_signature[0] = "method:instance async".to_owned();
    let definitions = [sync_method, async_method];
    let mut builder = CandidateBuilder::new(usize::MAX);
    insert_blocking_candidates(&definitions, &mut builder);
    assert!(builder.candidates.is_empty());
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].evaluated,
        0
    );
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].skipped,
        0
    );
}

/// Repeated long behaviour events intern to one id per distinct event, and disjoint event lists
/// score 0.0 handler similarity.
#[test]
fn behavior_events_are_interned_before_pairwise_sequence_comparison() {
    let mut definitions = located_definitions(6);
    for (definition, events) in definitions.iter_mut().zip([
        &["call:a", "call:b", "call:a"][..],
        &["method:async", "call:a", "call:b", "call:a"],
        &["call:a", "call:a", "call:b"],
        &["call:a", "call:b"],
        &["method:sync"],
        &[],
    ]) {
        definition.handler.behavior_signature = events.iter().map(|s| s.to_string()).collect();
    }
    let classes = comparison_classes(&definitions);
    for (left, right, equal) in [(0, 1, true), (0, 2, false), (0, 3, false), (4, 5, true)] {
        let pair = classes.relationships(left, right);
        assert_eq!(pair.same_ordered_events, equal);
        assert!(serde_json::to_value(pair)
            .unwrap()
            .get("sameOrderedEvents")
            .is_none());
    }

    let prefix = "x".repeat(4_096);
    let mut left = definition();
    let mut right = definition();
    left.handler.behavior_signature = vec![format!("{prefix}a"); 256];
    right.handler.behavior_signature = vec![format!("{prefix}b"); 256];

    let events = behavior_event_ids(&[left, right]);
    assert_eq!(events[0].len(), 256);
    assert_eq!(events[1].len(), 256);
    assert!(events[0].iter().all(|event| *event == events[0][0]));
    assert!(events[1].iter().all(|event| *event == events[1][0]));
    assert_ne!(events[0][0], events[1][0]);
    assert_eq!(
        handler_similarity_with_relationship(false, false, true, &events[0], &events[1]),
        0.0
    );
}

/// A matcher-blocking pair that fails the near-wording gate is evaluated once without charging
/// handler LCS work, so the census is neither truncated nor skipped.
#[test]
fn matcher_blocking_rejections_do_not_spend_handler_lcs_work() {
    let mut left = definition();
    left.matcher = format!("abc {}", "x".repeat(64));
    left.normalized_matcher = left.matcher.clone();
    left.handler.alpha_normalized = "left-alpha".to_owned();
    left.handler.structural = "left-structure".to_owned();
    left.handler.behavior_signature = vec!["call:shared-event".to_owned(); 10_000];

    let mut right = definition();
    right.matcher = format!("abc {}", "y".repeat(64));
    right.normalized_matcher = right.matcher.clone();
    right.handler.alpha_normalized = "right-alpha".to_owned();
    right.handler.structural = "right-structure".to_owned();
    right.handler.behavior_signature = vec!["call:shared-event".to_owned(); 10_000];

    let definitions = [left, right];
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    let generated = definition_pair_candidates(&definitions, &config);
    let candidate = generated.candidates.values().next().unwrap();
    assert_eq!(generated.candidates.len(), 1);
    assert_eq!(candidate.owner, CandidateSource::MatcherBlocking);
    assert!(candidate.sources.contains(CandidateSource::MatcherBlocking));
    assert!(!is_near_matcher(
        &definitions[0],
        &definitions[1],
        &matcher_words(&definitions[0]),
        &matcher_words(&definitions[1]),
        matcher_similarity(&definitions[0], &definitions[1])
    ));

    let (findings, analysis) = analyzed_pairs(&definitions, &config);

    assert!(!analysis.census.truncated);
    assert_eq!(analysis.census.candidate_comparisons_evaluated, 1);
    assert_eq!(analysis.census.skipped_candidate_comparisons, 0);
    assert_eq!(
        analysis.census.candidate_sources["matcherBlocking"].evaluated,
        1
    );
    assert!(analysis.incomplete.is_none());
    assert!(findings.is_empty());
}

/// Checks that a surviving matcher-blocking pair reports its rounded matcher score and 60% ordered-handler similarity.
#[test]
fn matcher_blocking_survivors_retain_computed_similarity_evidence() {
    let mut left = definition();
    left.matcher = "the account record is enabled".to_owned();
    left.normalized_matcher = left.matcher.clone();
    left.handler.alpha_normalized = "left-alpha".to_owned();
    left.handler.structural = "left-structure".to_owned();
    left.handler.behavior_signature = [
        "call:open",
        "call:fill",
        "call:save",
        "call:close",
        "call:archive",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    let mut right = definition();
    right.matcher = "the account records are enabled".to_owned();
    right.normalized_matcher = right.matcher.clone();
    right.handler.alpha_normalized = "right-alpha".to_owned();
    right.handler.structural = "right-structure".to_owned();
    right.handler.behavior_signature = ["call:open", "call:fill", "call:save"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let expected_matcher_similarity = matcher_similarity(&left, &right);
    let definitions = [left, right];
    let directory = tempfile::tempdir().unwrap();
    let mut config = Config::load(directory.path(), Default::default()).unwrap();
    config.near_duplicate_handler_similarity = 0.5;
    let generated = definition_pair_candidates(&definitions, &config);
    let candidate = generated.candidates.values().next().unwrap();
    assert_eq!(generated.candidates.len(), 1);
    assert_eq!(candidate.owner, CandidateSource::MatcherBlocking);

    let suppressions = SuppressionIndex::new(&config, &definitions);
    let mut findings = Vec::new();
    let analysis =
        analyze_definition_pairs(&definitions, &config, &suppressions, &mut findings, None);

    assert!(!analysis.census.truncated);
    assert_eq!(analysis.census.candidate_comparisons_evaluated, 1);
    let finding = findings
        .iter()
        .find(|finding| finding.rule == Rule::NearDuplicateStep)
        .expect("near-duplicate finding");
    assert_eq!(
        finding.evidence.matcher_similarity,
        Some(round_score(expected_matcher_similarity))
    );
    assert_eq!(finding.evidence.handler_similarity, Some(0.6));
    assert_eq!(
        finding.evidence.handler_evidence,
        "Handlers share 60.0% ordered behavior"
    );
    assert!(finding.evidence.comparison.is_some());

    let mut capped_findings = Vec::new();
    let capped = analyze_definition_pairs_with_word_storage(
        &definitions,
        &config,
        &suppressions,
        &mut capped_findings,
        None,
        0,
    );
    assert!(capped_findings.is_empty());
    assert!(capped.incomplete.is_some());
    assert!(capped.census.incomplete);
    assert!(capped.census.truncated);
    assert_eq!(capped.census.candidate_comparisons_evaluated, 0);
    assert_eq!(capped.census.skipped_candidate_comparisons, 1);
    assert_eq!(
        capped.census.candidate_sources["matcherBlocking"].evaluated,
        0
    );
    assert_eq!(
        capped.census.candidate_sources["matcherBlocking"].skipped,
        1
    );
}

/// Keeps visited matcher-only findings and reports the later unfunded word-based pair.
#[test]
fn ruby_matcher_word_cutoff_preserves_verified_prefix() {
    let definitions = crate::analysis::tests::ruby_definitions(
        r#"
Given('initial dispatch confirmation') { send_dispatch() }
Given('initial dispatch confirmation') { view_dispatch() }
Then('the save button is shown') { page.choose('left') }
Then('the cancel button is shown') { page.choose('right') }
"#,
    );
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    let suppressions = SuppressionIndex::new(&config, &definitions);
    assert_eq!(definitions.len(), 4);
    let mut cache = MatcherWordCache {
        entries: HashMap::new(),
        storage: WorkBudget::new(1024),
    };
    assert!(cache.admit(2, &definitions[2]));
    let first_charge = cache.storage.spent();
    assert!(cache.admit(2, &definitions[2]));
    assert_eq!(cache.storage.spent(), first_charge);
    assert!(cache.entries[&2]
        .iter()
        .eq(["the", "save", "button", "is", "shown"]));
    assert!(cache.admit(3, &definitions[3]));
    let exact = cache.storage.spent();

    for (limit, expected_evaluated, expected_skipped, wants_parameterization) in [
        (exact, 2, 0, true),
        (exact - 1, 1, 1, false),
        (0, 1, 1, false),
    ] {
        let mut findings = Vec::new();
        let mut records = PairRecords::default();
        let analysis = analyze_definition_pairs_with_word_storage(
            &definitions,
            &config,
            &suppressions,
            &mut findings,
            Some(&mut records),
            limit,
        );
        assert!(findings
            .iter()
            .any(|finding| finding.rule == Rule::DuplicateMatcher));
        assert_eq!(
            findings
                .iter()
                .any(|finding| finding.rule == Rule::ParameterizationCandidate),
            wants_parameterization,
        );
        assert_eq!(
            analysis.census.candidate_comparisons_evaluated,
            expected_evaluated
        );
        assert_eq!(
            analysis.census.skipped_candidate_comparisons,
            expected_skipped
        );
        assert_eq!(analysis.incomplete.is_some(), !wants_parameterization);
        assert_eq!(analysis.census.incomplete, !wants_parameterization);
        assert_eq!(analysis.census.truncated, !wants_parameterization);
        let mut output = Vec::new();
        crate::analysis::pair_records::write_pairs(
            &definitions,
            &records,
            &config.root,
            &mut output,
        )
        .unwrap();
        let rows = std::str::from_utf8(&output).unwrap().lines().count();
        assert_eq!(rows, expected_evaluated);
        assert_eq!(
            analysis.census.candidate_sources["normalizedMatcher"].evaluated,
            1
        );
        assert_eq!(
            analysis.census.candidate_sources["structuralHandler"].skipped,
            expected_skipped
        );
    }
}

/// Processes pairs whose matcher shape or similarity already rules out word-based findings.
#[test]
fn ruby_matcher_word_budget_does_not_cut_ineligible_pairs() {
    let mut left =
        crate::analysis::tests::ruby_definitions("Given('control') { open(); fill(); save() }")
            .remove(0);
    left.matcher = "the account record is enabled".to_owned();
    left.normalized_matcher = left.matcher.clone();
    let mut right = left.clone();
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();

    for (matcher, kind, shares_handler) in [
        ("close", MatcherKind::CucumberExpression, true),
        (
            "the account records are enabled",
            MatcherKind::RegularExpression,
            true,
        ),
        ("close", MatcherKind::CucumberExpression, false),
    ] {
        right.matcher = matcher.to_owned();
        right.normalized_matcher = right.matcher.clone();
        right.matcher_kind = kind;
        if !shares_handler {
            right.handler.alpha_normalized = "independent value".to_owned();
        }
        let definitions = [left.clone(), right.clone()];
        let suppressions = SuppressionIndex::new(&config, &definitions);
        for limit in [usize::MAX, 0] {
            let mut findings = Vec::new();
            let analysis = analyze_definition_pairs_with_word_storage(
                &definitions,
                &config,
                &suppressions,
                &mut findings,
                None,
                limit,
            );
            assert!(
                analysis.incomplete.is_none(),
                "{matcher} {kind:?} at {limit}"
            );
            assert_eq!(analysis.census.candidate_comparisons_evaluated, 1);
            assert_eq!(
                findings
                    .iter()
                    .map(|finding| finding.rule)
                    .collect::<Vec<_>>(),
                if shares_handler {
                    vec![Rule::DuplicateHandler]
                } else {
                    vec![]
                },
            );
        }
    }
}

/// Checks that either enabled rule retains real similarity evidence when the other pair rule is disabled.
#[test]
fn disabled_source_rules_do_not_leak_placeholder_similarity_evidence() {
    let mut left = definition();
    left.matcher = "the account is enabled".to_owned();
    left.normalized_matcher = left.matcher.clone();
    let mut right = left.clone();
    right.matcher = "the accounts are enabled".to_owned();
    right.normalized_matcher = right.matcher.clone();
    let expected_matcher_similarity = round_score(matcher_similarity(&left, &right));
    let definitions = [left, right];
    let directory = tempfile::tempdir().unwrap();
    let mut config = Config::load(directory.path(), Default::default()).unwrap();
    config.rules.insert(Rule::DuplicateHandler, Severity::Off);

    let suppressions = SuppressionIndex::new(&config, &definitions);
    let mut findings = Vec::new();
    let analysis =
        analyze_definition_pairs(&definitions, &config, &suppressions, &mut findings, None);

    assert!(!analysis.census.truncated);
    assert!(!findings
        .iter()
        .any(|finding| finding.rule == Rule::DuplicateHandler));
    let near = findings
        .iter()
        .find(|finding| finding.rule == Rule::NearDuplicateStep)
        .expect("near-duplicate finding");
    assert_eq!(
        near.evidence.matcher_similarity,
        Some(expected_matcher_similarity)
    );
    assert_eq!(near.evidence.handler_similarity, Some(1.0));
    assert!(near.evidence.comparison.is_some());

    config.rules.insert(Rule::DuplicateHandler, Severity::Error);
    config.rules.insert(Rule::NearDuplicateStep, Severity::Off);
    let suppressions = SuppressionIndex::new(&config, &definitions);
    let mut findings = Vec::new();
    let analysis = analyze_definition_pairs_with_word_storage(
        &definitions,
        &config,
        &suppressions,
        &mut findings,
        None,
        0,
    );

    assert!(!analysis.census.truncated);
    assert!(!findings
        .iter()
        .any(|finding| finding.rule == Rule::NearDuplicateStep));
    let duplicate = findings
        .iter()
        .find(|finding| finding.rule == Rule::DuplicateHandler)
        .expect("duplicate-handler finding");
    assert_eq!(
        duplicate.evidence.matcher_similarity,
        Some(expected_matcher_similarity)
    );
    assert_eq!(duplicate.evidence.handler_similarity, Some(1.0));
    assert!(duplicate.evidence.comparison.is_some());
}

/// Checks that disabling parameterization avoids oversized matcher work for a structural-only candidate without marking analysis incomplete.
#[test]
fn disabled_parameterization_skips_unreachable_structural_matcher_work() {
    let mut left = definition();
    left.matcher = format!("{}b", "a".repeat(100_000));
    left.normalized_matcher = left.matcher.clone();
    left.handler.alpha_normalized = "left-alpha".to_owned();

    let mut right = left.clone();
    right.matcher = format!("{}c", "a".repeat(100_000));
    right.normalized_matcher = right.matcher.clone();
    right.handler.alpha_normalized = "right-alpha".to_owned();

    let definitions = [left, right];
    let directory = tempfile::tempdir().unwrap();
    let mut config = Config::load(directory.path(), Default::default()).unwrap();
    config
        .rules
        .insert(Rule::ParameterizationCandidate, Severity::Off);
    assert_ne!(config.severity(Rule::NearDuplicateStep), Severity::Off);
    assert!(
        matrix_work(
            definitions[0].normalized_matcher.chars().count(),
            definitions[1].normalized_matcher.chars().count(),
        ) > MAX_PAIR_MATRIX_WORK
    );

    let generated = definition_pair_candidates(&definitions, &config);
    let candidate = generated.candidates.values().next().unwrap();
    assert_eq!(generated.candidates.len(), 1);
    assert_eq!(candidate.owner, CandidateSource::StructuralHandler);
    assert!(candidate
        .sources
        .contains(CandidateSource::StructuralHandler));

    let suppressions = SuppressionIndex::new(&config, &definitions);
    let mut findings = Vec::new();
    let analysis =
        analyze_definition_pairs(&definitions, &config, &suppressions, &mut findings, None);

    assert!(!analysis.census.truncated);
    assert_eq!(analysis.census.candidate_comparisons_evaluated, 1);
    assert_eq!(analysis.census.skipped_candidate_comparisons, 0);
    assert_eq!(
        analysis.census.candidate_sources["structuralHandler"].evaluated,
        1
    );
    assert!(analysis.incomplete.is_none());
    assert!(findings.is_empty());
}

/// Checks stage-specific work charges, shortcut exemptions, overflow handling, and exact budget boundaries.
#[test]
fn work_accounting_contract_charges_similarity_stages_and_enforces_boundaries() {
    let mut left = definition();
    let mut right = left.clone();
    left.handler.alpha_normalized = format!("{}a", "x".repeat(10_000));
    right.handler.alpha_normalized = format!("{}b", "x".repeat(10_000));
    left.handler.structural = "shared-structure".repeat(1_000);
    right.handler.structural = left.handler.structural.clone();
    left.handler.behavior_signature = vec!["left".to_owned(); 2];
    right.handler.behavior_signature = vec!["right".to_owned(); 3];
    let pair = [left, right];
    let unrelated = PairRelationships {
        exact_matcher: false,
        normalized_matcher: false,
        same_handler: false,
        same_handler_structure: false,
        same_structure: false,
        same_deferred_assertions: true,
        same_ordered_events: false,
    };
    let work = |pair: &[StepDefinition; 2], relationships, stage| {
        let input = PairWorkInput {
            left: &pair[0],
            right: &pair[1],
            left_matcher_length: 3,
            right_matcher_length: 5,
            left_comparison_bytes: definition_comparison_bytes(&pair[0]),
            right_comparison_bytes: definition_comparison_bytes(&pair[1]),
            relationships,
        };
        pair_similarity_work(&input, stage)
    };
    assert_eq!(
        work(&pair, unrelated, PairSimilarityWork::Matcher),
        matrix_work(3, 5)
    );
    assert_eq!(
        work(&pair, unrelated, PairSimilarityWork::Handler),
        matrix_work(2, 3)
    );
    assert!(work(&pair, unrelated, PairSimilarityWork::Evidence) > 100_000);
    for (left_partial, right_partial) in [(true, false), (false, true), (true, true)] {
        let mut partial = pair.clone();
        for (definition, partial_stream) in partial.iter_mut().zip([left_partial, right_partial]) {
            if partial_stream {
                crate::analysis::tests::set_framework(definition, crate::ruby::CUCUMBER_RUBY);
            }
        }
        assert_eq!(work(&partial, unrelated, PairSimilarityWork::Handler), 0);
        assert_eq!(
            work(&partial, unrelated, PairSimilarityWork::Matcher),
            matrix_work(3, 5)
        );
        assert!(work(&partial, unrelated, PairSimilarityWork::Evidence) > 100_000);
    }

    assert_eq!(
        work(
            &pair,
            PairRelationships {
                normalized_matcher: true,
                ..unrelated
            },
            PairSimilarityWork::Matcher,
        ),
        0
    );
    assert_eq!(
        work(
            &pair,
            PairRelationships {
                same_handler: true,
                ..unrelated
            },
            PairSimilarityWork::Handler
        ),
        0
    );
    assert_eq!(
        work(
            &pair,
            PairRelationships {
                same_handler_structure: true,
                ..unrelated
            },
            PairSimilarityWork::Handler
        ),
        matrix_work(2, 3)
    );
    assert_eq!(
        work(
            &pair,
            PairRelationships {
                same_handler_structure: true,
                same_structure: true,
                ..unrelated
            },
            PairSimilarityWork::Handler
        ),
        0
    );

    let mut total = 0;
    assert!(charge_work(&mut total, 5, 5));
    assert_eq!(total, 5);
    assert!(!charge_work(&mut total, 1, 5));
    assert_eq!(total, 5);
    let mut overflow = u64::MAX;
    assert!(!charge_work(&mut overflow, 1, u64::MAX));
    assert_eq!(overflow, u64::MAX);

    let mut similarity = 0;
    assert!(charge_similarity_work(
        &mut similarity,
        MAX_TOTAL_PAIR_SIMILARITY_WORK
    ));
    assert!(!charge_similarity_work(&mut similarity, 1));

    let mut matrix = 0;
    assert!(charge_matrix_work(&mut matrix, MAX_PAIR_MATRIX_WORK));
    assert!(charge_matrix_work(&mut matrix, 1));
    assert_eq!(matrix, MAX_PAIR_MATRIX_WORK + 1);
    let mut exhausted_matrix_total = MAX_TOTAL_PAIR_SIMILARITY_WORK;
    assert!(!charge_matrix_work(&mut exhausted_matrix_total, 1));
    let mut oversized_matrix = 0;
    assert!(!charge_matrix_work(
        &mut oversized_matrix,
        MAX_PAIR_MATRIX_WORK + 1
    ));
    assert_eq!(oversized_matrix, 0);

    let definitions = crate::typescript::extract(
        "Given('same', () => perform(1));\nGiven('same', () => perform(2));\nGiven('same', () => perform(3));",
        &SourceFile {
            path: PathBuf::from("steps.ts"),
            language: TYPESCRIPT,
        },
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    let generated = definition_pair_candidates(&definitions, &config);
    assert_eq!(generated.candidates.len(), 2);
    assert!(generated.candidates.values().all(|candidate| candidate
        .sources
        .contains(CandidateSource::NormalizedMatcher)));
    assert!(generated.candidates.values().all(|candidate| !candidate
        .sources
        .contains(CandidateSource::StructuralHandler)));
}

/// Checks suppression lookup charges include only the rules scheduled for each candidate source.
#[test]
fn work_accounting_contract_charges_only_rules_that_will_be_evaluated() {
    let left = definition();
    let mut right = left.clone();
    right.matcher = "different matcher".to_owned();
    right.normalized_matcher = right.matcher.clone();
    right.handler.alpha_normalized = "different-alpha".to_owned();
    let definitions = [left, right];
    let directory = tempfile::tempdir().unwrap();
    let mut config = Config::load(directory.path(), Default::default()).unwrap();
    config.suppressions = [
        Rule::ParameterizationCandidate,
        Rule::NearDuplicateStep,
        Rule::NearDuplicateStep,
    ]
    .into_iter()
    .map(|rule| crate::config::SuppressionConfig {
        rule,
        reason: "temporary migration".to_owned(),
        path: Some("**".to_owned()),
        matcher: None,
    })
    .collect();
    let suppressions = SuppressionIndex::new(&config, &definitions);
    let mut sources = CandidateSources::default();
    sources.insert(CandidateSource::StructuralHandler);
    let candidate = CandidatePair {
        left: 0,
        right: 1,
        sources,
        owner: CandidateSource::StructuralHandler,
    };

    let parameterization_work = suppressions.lookup_work(Rule::ParameterizationCandidate, &[0, 1]);
    let near_work = suppressions.lookup_work(Rule::NearDuplicateStep, &[0, 1]);
    assert_eq!(near_work, parameterization_work * 2);
    assert_eq!(
        candidate_suppression_work(
            &[Some(Rule::ParameterizationCandidate)],
            &candidate,
            &suppressions,
        ),
        parameterization_work
    );
    assert_eq!(
        candidate_suppression_work(&[Some(Rule::NearDuplicateStep)], &candidate, &suppressions,),
        near_work
    );
    assert_eq!(
        candidate_suppression_work(
            &[
                Some(Rule::ParameterizationCandidate),
                None,
                Some(Rule::NearDuplicateStep),
            ],
            &candidate,
            &suppressions,
        ),
        parameterization_work + near_work
    );
    assert_eq!(
        candidate_suppression_work(&[], &candidate, &suppressions),
        0
    );

    config.suppressions = vec![crate::config::SuppressionConfig {
        rule: Rule::DuplicateHandler,
        reason: "temporary migration".to_owned(),
        path: Some("**".to_owned()),
        matcher: None,
    }];
    let suppressions = SuppressionIndex::new(&config, &definitions);
    let mut identical_sources = CandidateSources::default();
    identical_sources.insert(CandidateSource::IdenticalHandler);
    let identical_candidate = CandidatePair {
        sources: identical_sources,
        owner: CandidateSource::IdenticalHandler,
        ..candidate
    };
    let duplicate_work = suppressions.lookup_work(Rule::DuplicateHandler, &[0, 1]);
    assert_eq!(
        candidate_suppression_work(
            &[Some(Rule::DuplicateHandler)],
            &identical_candidate,
            &suppressions,
        ),
        duplicate_work
    );
}

/// Checks that a saturated posting produces adjacent lexical candidates without recording skipped work.
#[test]
fn saturated_matcher_postings_use_a_linear_lexical_fallback() {
    let base = definition();
    let definitions = (0..=MAX_MATCHER_BLOCKING_POSTING)
        .map(|index| {
            let mut definition = base.clone();
            definition.matcher = format!("the account record {index:03} is enabled");
            definition.normalized_matcher = definition.matcher.clone();
            definition.handler.alpha_normalized = format!("alpha-{index}");
            definition.handler.structural = format!("structure-{index}");
            definition.handler.behavior_signature = vec![
                "call:open".to_owned(),
                "call:fill".to_owned(),
                format!("call:specific-{index}"),
            ];
            definition
        })
        .collect::<Vec<_>>();
    let mut builder = CandidateBuilder::new(usize::MAX);
    insert_blocking_candidates(&definitions, &mut builder);
    assert_eq!(builder.candidates.len(), definitions.len() - 1);
    assert!(builder.candidates.contains_key(&candidate_pair(0, 1)));
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].skipped,
        0
    );
}

/// Checks that saturated interleaved postings retain adjacent candidates within each behavior group.
#[test]
fn saturated_matcher_fallback_keeps_interleaved_postings_independent() {
    let base = definition();
    let definitions = (0..=MAX_MATCHER_BLOCKING_POSTING)
        .flat_map(|index| {
            ["aaa", "bbb"].into_iter().enumerate().map({
                let base = base.clone();
                move |(group, shingle)| {
                    let mut definition = base.clone();
                    definition.matcher = format!("{index:03} {shingle} shared");
                    definition.normalized_matcher = definition.matcher.clone();
                    definition.handler.alpha_normalized = format!("alpha-{group}-{index}");
                    definition.handler.structural = format!("structure-{group}-{index}");
                    definition.handler.behavior_signature = vec![
                        format!("call:group-{group}"),
                        "call:open".to_owned(),
                        "call:fill".to_owned(),
                        "call:save".to_owned(),
                    ];
                    definition
                }
            })
        })
        .collect::<Vec<_>>();

    let mut builder = CandidateBuilder::new(usize::MAX);
    insert_blocking_candidates(&definitions, &mut builder);

    assert!(builder.candidates.contains_key(&candidate_pair(0, 2)));
    assert!(builder.candidates.contains_key(&candidate_pair(1, 3)));
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].skipped,
        0
    );
}

/// Checks candidate deduplication and saturated-posting fallback work.
#[test]
fn repeated_posting_pairs_are_charged_once_and_fallback_requires_saturation() {
    let base = definition();
    let shared_prefix = (0..80)
        .filter_map(|offset| char::from_u32(0x1_000 + offset))
        .collect::<String>();
    let definitions = (0..MAX_MATCHER_BLOCKING_POSTING)
        .map(|index| {
            let mut definition = base.clone();
            definition.matcher = format!(
                "{shared_prefix}{}",
                char::from_u32(0x2_000 + u32::try_from(index).unwrap()).unwrap()
            );
            definition.normalized_matcher = definition.matcher.clone();
            definition.handler.alpha_normalized = format!("alpha-{index}");
            definition.handler.structural = format!("structure-{index}");
            definition.handler.behavior_signature = vec![format!("event-{index}")];
            definition
        })
        .collect::<Vec<_>>();
    let mut builder = CandidateBuilder::new(usize::MAX);
    insert_blocking_candidates(&definitions, &mut builder);
    assert!(builder.candidates.is_empty());
    assert_eq!(
        builder.sources[&CandidateSource::MatcherBlocking].skipped,
        0
    );

    let mut left = base.clone();
    left.matcher = "ab".to_owned();
    left.normalized_matcher = left.matcher.clone();
    let mut right = base;
    right.matcher = "ac".to_owned();
    right.normalized_matcher = right.matcher.clone();
    let mut builder = CandidateBuilder::new(usize::MAX);
    insert_blocking_candidates(&[left, right], &mut builder);
    assert!(builder.candidates.is_empty());
}

/// Checks symmetric near-match eligibility, work limits, and positive controls.
#[test]
fn mixed_near_profiles_preserve_outcomes_and_budget_in_both_orders() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    for (complete, same_handler, oversized) in [
        (false, false, false),
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let mut left = definition();
        crate::analysis::tests::set_framework(&mut left, crate::ruby::CUCUMBER_RUBY);
        left.handler.effect_stream = crate::model::EffectStream::Complete;
        let mut right = left.clone();
        right.location.line += 1;
        left.matcher = if oversized {
            format!("{}b", "a".repeat(1100))
        } else {
            "the parcel status is verified".into()
        };
        right.matcher = if oversized {
            format!("{}c", "a".repeat(1100))
        } else {
            "the parcel status is now verified".into()
        };
        left.normalized_matcher = left.matcher.clone();
        right.normalized_matcher = right.matcher.clone();
        if !complete {
            right.handler.effect_stream = crate::model::EffectStream::Partial;
        }
        if !complete && same_handler {
            left.handler.effect_stream = crate::model::EffectStream::Partial;
        }
        if !same_handler {
            right.handler.alpha_normalized = "different-alpha".into();
            right.handler.structural = "different-structure".into();
        }
        for definitions in [[left.clone(), right.clone()], [right.clone(), left.clone()]] {
            let suppressions = SuppressionIndex::new(&config, &definitions);
            let mut findings = Vec::new();
            let analysis =
                analyze_definition_pairs(&definitions, &config, &suppressions, &mut findings, None);
            assert!(
                analysis.incomplete.is_none(),
                "complete={complete}, same={same_handler}, oversized={oversized}"
            );
            assert!(!analysis.census.truncated);
            assert_eq!(analysis.census.candidate_comparisons_evaluated, 1);
            assert_eq!(
                findings.iter().any(|finding| matches!(
                    finding.rule,
                    Rule::NearDuplicateStep | Rule::DuplicateHandler
                )),
                complete || same_handler
            );
        }
    }
}

/// Identical Ruby actions can parameterize literals but cannot justify a wording match.
#[test]
fn ruby_pair_event_streams_preserve_rule_selection() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    let prefix = "page.open(); ".repeat(32);
    for (tail, expected) in [
        (
            "page.choose('right')",
            Some(Rule::ParameterizationCandidate),
        ),
        ("page.choose(2)", None),
        ("page.confirm('right')", Some(Rule::NearDuplicateStep)),
    ] {
        let mut definitions = crate::analysis::tests::ruby_definitions(&format!(
            "Given('the parcel status is verified') {{ {prefix}page.choose('left') }}\n\
             Given('the parcel status is now verified') {{ {prefix}{tail} }}"
        ));
        assert_eq!(definitions.len(), 2);
        assert!(definitions
            .iter()
            .all(|d| d.handler.effect_stream == crate::model::EffectStream::ActionOnly));
        for _ in 0..2 {
            let suppressions = SuppressionIndex::new(&config, &definitions);
            let mut findings = Vec::new();
            let analysis =
                analyze_definition_pairs(&definitions, &config, &suppressions, &mut findings, None);
            assert!(!analysis.census.incomplete);
            assert_eq!(
                analysis.census.candidate_comparisons_evaluated,
                usize::from(expected.is_some()),
                "{tail}"
            );
            assert!(
                findings.iter().map(|f| f.rule).eq(expected),
                "{tail}: {findings:?}"
            );
            definitions.reverse();
        }
    }
}

/// An action-only stream on either side turns identical event streams behind different handlers
/// into value-only differences, never near duplicates; two complete streams stay near.
#[test]
fn action_only_stream_on_either_side_excludes_identical_event_streams() {
    use crate::model::EffectStream::{ActionOnly, Complete};
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    for (left_stream, right_stream, near) in [
        (Complete, Complete, true),
        (ActionOnly, Complete, false),
        (Complete, ActionOnly, false),
        (ActionOnly, ActionOnly, false),
    ] {
        let mut left = definition();
        crate::analysis::tests::set_framework(&mut left, crate::ruby::CUCUMBER_RUBY);
        let mut right = left.clone();
        right.location.line += 1;
        left.matcher = "the parcel status is verified".into();
        right.matcher = "the parcel status is now verified".into();
        left.normalized_matcher = left.matcher.clone();
        right.normalized_matcher = right.matcher.clone();
        left.handler.effect_stream = left_stream;
        right.handler.effect_stream = right_stream;
        right.handler.alpha_normalized = "different-alpha".into();
        right.handler.structural = "different-structure".into();
        for definitions in [[left.clone(), right.clone()], [right.clone(), left.clone()]] {
            let suppressions = SuppressionIndex::new(&config, &definitions);
            let mut findings = Vec::new();
            analyze_definition_pairs(&definitions, &config, &suppressions, &mut findings, None);
            assert_eq!(
                findings
                    .iter()
                    .any(|finding| finding.rule == Rule::NearDuplicateStep),
                near,
                "{left_stream:?}/{right_stream:?}"
            );
        }
    }
}

/// Handlers that share alpha form, structure and events fall into one handler class only while
/// effect stream and capture scope also agree; the structural class ignores both.
#[test]
fn handler_classes_follow_behavior_identity() {
    use crate::model::EffectStream::{ActionOnly, Complete};
    let mut base = definition();
    base.handler.effect_stream = ActionOnly;
    base.handler.capture_scope = Some("4:9".to_owned());
    let with = |stream, scope: Option<&str>| {
        let mut other = base.clone();
        other.handler.effect_stream = stream;
        other.handler.capture_scope = scope.map(str::to_owned);
        other
    };
    let definitions = [
        base.clone(),
        with(ActionOnly, Some("4:9")),
        with(Complete, Some("4:9")),
        with(ActionOnly, Some("7:12")),
        with(ActionOnly, None),
    ];
    let classes = comparison_classes(&definitions);
    for (index, same) in [(1, true), (2, false), (3, false), (4, false)] {
        assert_eq!(
            classes.alpha_handler[0] == classes.alpha_handler[index],
            same
        );
        assert_eq!(
            classes.structure_and_behavior[0] == classes.structure_and_behavior[index],
            same
        );
        assert_eq!(
            classes.structural_handler[0],
            classes.structural_handler[index]
        );
    }
}

/// Exact-matcher identity keys on the flags the dialect declares effective: reordered and
/// repeated flags never separate two definitions, JavaScript execution-only flags do not, and
/// Ruby encoding flags do. The normalized text is held equal, so the exact class alone decides.
#[test]
fn exact_matcher_class_keys_on_effective_flags() {
    let same_class = |ruby: bool, left: &str, right: &str| {
        let mut definitions = located_definitions(2);
        for (definition, flags) in definitions.iter_mut().zip([left, right]) {
            definition.matcher = "^step$".to_owned();
            definition.normalized_matcher = "^step$".to_owned();
            definition.matcher_kind = MatcherKind::RegularExpression;
            definition.matcher_flags = flags.to_owned();
            if ruby {
                definition.analysis_policy =
                    crate::source_adapter::adapter_for_language(crate::ruby::RUBY)
                        .unwrap()
                        .analysis_policy();
            }
        }
        let classes = comparison_classes(&definitions);
        classes.exact_matcher[0] == classes.exact_matcher[1]
    };
    // (Ruby dialect, left, right, same class): JavaScript drops `g`, `y`, `d` and `n`; Ruby keeps
    // every native flag, so its `n` and `u` rows are the opposite-answer controls.
    for (ruby, left, right, same) in [
        (false, "", "g", true),
        (false, "yd", "", true),
        (false, "im", "mi", true),
        (false, "", "i", false),
        (false, "s", "u", false),
        (false, "v", "u", false),
        (false, "n", "", true),
        (true, "n", "", false),
        (true, "u", "n", false),
        (true, "im", "mii", true),
        (true, "", "", true),
        (true, "", "i", false),
    ] {
        assert_eq!(
            same_class(ruby, left, right),
            same,
            "{left:?} against {right:?} (ruby: {ruby})"
        );
    }
}

/// Checks matcher blocking charges and stores a pair once, under a key no other pair shares, in
/// either orientation, and stores no pair an early exclusion rejects.
#[test]
fn matcher_blocking_stores_each_charged_pair_once_under_its_own_key() {
    let definitions = (0..5)
        .map(|index| {
            let mut definition = definition();
            // The last definition repeats the first one's matcher: an early exclusion.
            let matcher = format!("m{}", index % 4);
            definition.matcher = matcher.clone();
            definition.normalized_matcher = matcher;
            definition.handler.alpha_normalized = format!("alpha-{index}");
            definition.handler.structural = format!("structure-{index}");
            // Alternating async and sync handlers: each charged pair is rejected as runtime
            // incompatible before any event work.
            let mode = if index % 2 == 0 { "async" } else { "sync" };
            definition.handler.behavior_signature = vec![format!("method:instance {mode}")];
            definition
        })
        .collect::<Vec<_>>();
    let classes = comparison_classes(&definitions);
    let [sorted_events, anchor_events] = event_views(&definitions);
    let mut considered = HashSet::new();
    let mut proposal_work = 0;
    let mut event_work = 0;
    let mut builder = CandidateBuilder::new(usize::MAX);
    {
        let mut proposals_after = |left, right| {
            assert!(consider_matcher_blocking_pair(
                &definitions,
                &classes,
                &sorted_events,
                &anchor_events,
                left,
                right,
                &mut considered,
                &mut proposal_work,
                &mut event_work,
                &mut builder,
            ));
            proposal_work
        };
        assert_eq!(proposals_after(0, 3), 1);
        assert_eq!(proposals_after(3, 0), 1);
        // A key from the sum or a truncated index would equal (0, 3)'s.
        assert_eq!(proposals_after(1, 2), 2);
        assert_eq!(proposals_after(0, 4), 2);
    }
    assert_eq!(considered.len(), 2);
    assert_eq!(event_work, 0);
    assert!(builder.candidates.is_empty());
}

/// Repeated large pair evidence stops the verifier before allocation can grow with every edge;
/// the retained prefix stays usable and the census identifies the unevaluated remainder.
#[test]
fn pair_evidence_byte_budget_marks_analysis_incomplete() {
    let template = definition();
    let matcher = "界".repeat(6_000);
    let definitions = (0..800)
        .map(|index| {
            let mut definition = template.clone();
            definition.matcher = matcher.clone();
            definition.normalized_matcher = matcher.clone();
            definition.location.path = PathBuf::from(format!("steps/{index}.ts"));
            definition
        })
        .collect::<Vec<_>>();
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    let (findings, analysis) = analyzed_pairs(&definitions, &config);
    assert!(analysis.census.truncated);
    assert!(analysis.census.skipped_candidate_comparisons > 0);
    assert!(analysis.incomplete.is_some());
    assert!(!findings.is_empty());
    assert!(analysis.census.candidate_comparisons_evaluated < 799);
    assert!(serde_json::to_vec(&findings).unwrap().len() <= MAX_FINDING_EVIDENCE_BYTES);
}

/// Normalized matcher diagnostics sample both source and normalized text while preserving
/// semantic baseline identity and unrelated later duplicate findings.
#[test]
fn normalized_matcher_evidence_is_bounded_without_losing_findings() {
    let mut definitions = located_definitions(4);
    for (index, definition) in definitions.iter_mut().enumerate() {
        definition.matcher = match index {
            0 => "A".repeat(9_000),
            1 => "a".repeat(9_000),
            _ => "later duplicate".to_owned(), // fixture: remaining definitions form the positive control
        };
        definition.normalized_matcher = definition.matcher.to_lowercase();
    }
    let directory = tempfile::tempdir().unwrap();
    let config = Config::load(directory.path(), Default::default()).unwrap();
    let (findings, analysis) = analyzed_pairs(&definitions, &config);
    assert!(analysis.incomplete.is_none());
    let finding = findings
        .iter()
        .find(|finding| finding.rule == Rule::NormalizedMatcher)
        .unwrap();
    assert!(
        finding.evidence.matcher_difference.len()
            <= 2 * super::super::evidence::MAX_EVIDENCE_TEXT_BYTES + 32
    );
    assert!(finding
        .evidence
        .matcher_difference
        .contains("bytes omitted"));
    let mut legacy = finding.clone();
    legacy.evidence.matcher_difference = format!(
        "`{}` normalizes to `{}`",
        definitions[1].matcher, definitions[1].normalized_matcher
    );
    assert_eq!(
        crate::modes::finding_fingerprint(finding),
        crate::modes::finding_fingerprint(&legacy)
    );
    assert!(findings
        .iter()
        .any(|finding| finding.rule == Rule::DuplicateMatcher
            && finding.primary == definitions[2].location));
}
