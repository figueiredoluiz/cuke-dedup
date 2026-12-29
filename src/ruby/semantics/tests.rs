use crate::model::{EffectStream, Rule};
use crate::source_adapter::semantics::CaptureContext;
use crate::source_adapter::SourceFile;

/// One Ruby definition whose typed handler facts are reset to the defaults.
fn plain_definition() -> crate::model::StepDefinition {
    let file = SourceFile {
        path: "steps.rb".into(),
        language: crate::ruby::RUBY,
    };
    let (mut extracted, _) = super::super::extract("Given('a') { work() }", &file).unwrap();
    let mut definition = extracted.definitions.remove(0);
    definition.handler.behavior_signature.clear();
    definition.handler.effect_stream = EffectStream::Partial;
    definition.handler.capture_scope = None;
    definition
}

/// Each stream regime selects its own flag combination.
#[test]
fn profile_flags_follow_the_typed_effect_stream() {
    for (stream, same_handler, event_similarity, distinct_events) in [
        (EffectStream::Partial, true, false, false),
        (EffectStream::Complete, false, true, false),
        (EffectStream::ActionOnly, false, true, true),
    ] {
        let mut definition = plain_definition();
        definition.handler.effect_stream = stream;
        let profile = definition.analysis_profile();
        assert_eq!(
            (
                profile.requires_identical_handler,
                profile.scores_event_overlap,
                profile.excludes_identical_event_streams
            ),
            (same_handler, event_similarity, distinct_events),
            "{stream:?}"
        );
    }
}

/// The capture context is lexical-file exactly when a capture scope is declared, whatever the
/// key.
#[test]
fn capture_context_follows_the_typed_capture_scope() {
    for (scope, lexical) in [(None, false), (Some(""), true), (Some("4:9"), true)] {
        let mut definition = plain_definition();
        definition.handler.capture_scope = scope.map(str::to_owned);
        assert_eq!(
            definition.capture_context() == CaptureContext::LexicalFile,
            lexical,
            "{scope:?}"
        );
    }
}

/// Checks exact-handler fallback for legacy streams without losing positive findings.
#[test]
fn legacy_partial_events_keep_exact_policy_and_positive_controls() {
    let root = tempfile::tempdir().unwrap();
    let config = crate::config::Config::load(root.path(), Default::default()).unwrap();
    let file = SourceFile {
        path: root.path().join("steps.rb"),
        language: crate::ruby::RUBY,
    };
    for (second, expected) in [("first", true), ("second", false)] {
        let source = format!("Given('the parcel status is verified') {{ first() }}; Then('the parcel status is now verified') {{ {second}() }}");
        let (mut extracted, _) = super::super::extract(&source, &file).unwrap();
        for definition in &mut extracted.definitions {
            definition.handler.behavior_signature = vec!["call:shared".into()];
            definition.handler.effect_stream = EffectStream::Partial;
            assert!(!definition.analysis_profile().scores_event_overlap);
            assert!(definition.analysis_profile().requires_identical_handler);
        }
        let outcome = crate::analysis::analyze_with_step_usage(
            extracted.definitions,
            vec![],
            &config,
            &Default::default(),
        )
        .unwrap();
        assert!(outcome.incomplete.is_empty());
        let result = outcome.result;
        assert_eq!(
            result.findings.iter().any(|finding| matches!(
                finding.rule,
                Rule::DuplicateHandler | Rule::NearDuplicateStep | Rule::ParameterizationCandidate
            )),
            expected
        );
    }
}

/// Verify real parsed usage controls final unused findings without dropping the registration.
fn assert_indirect_usage_outcome(
    source: &str,
    unknown: bool,
    file: &SourceFile,
    config: &crate::config::Config,
) {
    let (definitions, _) = super::super::extract("Given('unused') { work() }", file).unwrap();
    let (usage, _) = super::super::extract(source, file).unwrap();
    let outcome = crate::analysis::analyze_with_step_usage(
        definitions.definitions,
        vec![],
        config,
        &usage.indirect_usage.unwrap(),
    )
    .unwrap();
    assert_eq!(outcome.result.definitions.len(), 1, "{source}");
    let rules: Vec<_> = outcome.result.findings.iter().map(|f| f.rule).collect();
    let expected_rules = if unknown {
        vec![]
    } else {
        vec![Rule::UnusedDefinition]
    };
    assert_eq!(rules, expected_rules, "{source}");
    let expected_incomplete = if unknown {
        vec!["Ruby indirect step usage is unresolved; unused-definition findings are disabled"]
    } else {
        vec![]
    };
    assert_eq!(outcome.incomplete, expected_incomplete, "{source}");
}

/// Keep unused findings conservative for overridden step methods while unrelated helpers retain them.
#[test]
fn overridden_step_methods_disable_unused_definition_findings() {
    use crate::model::Severity;
    let root = tempfile::tempdir().unwrap();
    let file = SourceFile {
        path: root.path().join("steps.rb"),
        language: crate::ruby::RUBY,
    };
    let mut config = crate::config::Config::load(root.path(), Default::default()).unwrap();
    config
        .rules
        .insert(Rule::UnusedDefinition, Severity::Warning);
    for (source, unknown) in [
        ("def step(*args); end", true),
        ("def steps(*args); end", true),
        ("def self.step(*args); end", true),
        ("def self.steps(*args); end", true),
        ("class Helper; def step(*args); end; end", true),
        ("class Helper; def self.steps(*args); end; end", true),
        ("def helper; end", false),
        ("def self.helper; end", false),
        ("class Helper; def helper; end; end", false),
        ("def stepper; end", false),
        ("def self.steps_extra; end", false),
        ("step 'other'", false),
        ("steps 'other'", true),
        ("def helper(", true),
    ] {
        assert_indirect_usage_outcome(source, unknown, &file, &config);
    }
}
