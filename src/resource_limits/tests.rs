use super::*;
use std::fs;

mod properties;

/// Rejects unescaped nested openers while preserving valid escapes and adjacent parts.
#[test]
fn cucumber_expression_rejects_nesting_before_parsing() {
    // pattern-ok: accepted rows also require a successful parse.
    for (matcher, supported) in [
        ("plain text", true),
        ("one(s) {int} {}(next)", true),
        (r"literal \(x\) \{y\}", true),
        (r"(left\() {int}", true),
        (r"(right\)) {}", true),
        (r"\\(literal)", true),
        ("(emoji 🦀 }) {name)} (next)", true),
        (r"(a\)(b))", false),
        (r"{a\}{b}}", false),
        ("((optional))", false),
        ("{outer{inner}}", false),
        ("({int})", false),
        ("{outer(literal)}", false),
    ] {
        assert_eq!(
            cucumber_expression_parse_work(matcher).is_some(),
            supported,
            "{matcher}"
        );
        let parsed = parse_cucumber_expression(matcher, |_| {
            assert!(supported, "nested pattern reached the parser: {matcher}");
            true
        });
        if supported {
            assert!(parsed.is_ok(), "{matcher}");
        } else {
            assert!(
                matches!(parsed, Err(CucumberExpressionParseError::InvalidNesting)),
                "{matcher}"
            );
        }
    }
}

/// Dangling optional text only uses fallback when the remaining parameters are not nested.
#[test]
fn cucumber_expression_preserves_dangling_optional_fallback() {
    for text in [
        "open(unclosed {colour}",
        r"open(unclosed {colour} \)",
        "open(more( {colour} {size}",
        "open(unclosed {colour} item(s)",
        "open(unclosed {name)}",
    ] {
        assert!(
            matches!(
                parse_cucumber_expression(text, |_| panic!("fallback must bypass parsing")),
                Err(CucumberExpressionParseError::Unsupported)
            ),
            "{text}"
        );
    }
    for text in ["open(unclosed {colour})", "open(unclosed {colour} {{size}}"] {
        assert!(
            matches!(
                parse_cucumber_expression(text, |_| panic!("invalid nesting must bypass parsing")),
                Err(CucumberExpressionParseError::InvalidNesting)
            ),
            "{text}"
        );
    }
}

/// Charges lookahead across adjacent or escaped words before parsing a valid expression.
#[test]
fn cucumber_expression_admits_estimated_parse_work() {
    for (matcher, expected) in [
        ("(a)(b)", 9),
        ("prefix(a)(b)", 21),
        ("(a)(b)suffix", 27),
        ("x(a)(b)/y", 9),
        (r"x(a)(b)\/y", 28),
        ("x(a)/y (a)(b)", 16),
        ("x(a)/y{int}(a)(b)", 20),
        (r"(a){x\/y}(b)", 12),
        ("(a){int}(b)", 11),
        ("{int}{int}", 10),
        (r"(a)\{int\}(b)", 26),
        ("(a) (b)", 7),
        (r"(a)\ (b)", 16),
        ("(a b)(c)", 11),
        (r"\(literal\) next", 16),
    ] {
        assert_eq!(
            cucumber_expression_parse_work(matcher),
            Some(expected),
            "{matcher}"
        );
        assert!(
            parse_cucumber_expression(matcher, |work| work == expected).is_ok(),
            "{matcher}"
        );
        assert!(matches!(
            parse_cucumber_expression(matcher, |work| work < expected),
            Err(CucumberExpressionParseError::ResourceLimit)
        ));
    }
}

/// A hard parser refusal still reports its estimated cost to the enclosing work budget.
#[test]
fn cucumber_expression_charges_hard_limit_refusals() {
    let matcher = "a".repeat(MAX_CUCUMBER_EXPRESSION_WORK + 1);
    let mut observed = None;
    let result = parse_cucumber_expression(&matcher, |work| {
        observed = Some(work);
        true
    });
    assert!(matches!(
        result,
        Err(CucumberExpressionParseError::ResourceLimit)
    ));
    assert_eq!(observed, Some(matcher.len()));
}

/// Reads a file of exactly `limit` bytes and rejects one byte more as an input-limit error.
#[test]
fn bounded_reader_accepts_exact_limit_and_rejects_next_byte() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("input.ts");
    fs::write(&path, "1234").unwrap();
    assert_eq!(read_utf8(&path, "source", 4).unwrap(), "1234");

    fs::write(&path, "12345").unwrap();
    let error = read_utf8(&path, "source", 4).unwrap_err();
    assert!(is_fatal_input_error(&error));
    assert!(error.to_string().contains("4-byte input limit"));
}

/// Invalid UTF-8 under the limit fails with a UTF-8 error not classified as an input limit.
#[test]
fn bounded_reader_rejects_invalid_utf8_without_misclassifying_it_as_a_limit() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("input.ts");
    fs::write(&path, [0xff]).unwrap();

    let error = read_utf8(&path, "source", 4).unwrap_err();
    assert!(!is_fatal_input_error(&error));
    assert!(error.to_string().contains("not valid UTF-8"));
}

/// Accepts metadata at the exact boundary and reuses the standard diagnostic above it.
#[test]
fn known_input_limit_only_rejects_metadata_above_the_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dependency.rb");
    fs::write(&path, "1234").unwrap();
    assert_eq!(known_input_limit_exceeded(&path, "source", 4), None);

    fs::write(&path, "12345").unwrap();
    let diagnostic = known_input_limit_exceeded(&path, "source", 4).unwrap();
    assert!(diagnostic.contains("dependency.rb"));
    assert!(diagnostic.contains("4-byte input limit"));
}

/// `/dev/zero`, which metadata does not size, is cut off at the limit by the bounded read.
#[cfg(unix)]
#[test]
fn bounded_reader_limits_special_files_without_reliable_metadata_lengths() {
    let error = read_utf8(Path::new("/dev/zero"), "special input", 4).unwrap_err();
    assert!(is_fatal_input_error(&error));
    assert!(error.to_string().contains("4-byte input limit"));
}

/// A 1,000-way alternation exceeds a 128-byte program limit with `CompiledTooBig(128)`.
#[test]
fn regex_builder_enforces_the_configured_program_limit() {
    let pattern = (0..1_000)
        .map(|index| format!("literal-{index}"))
        .collect::<Vec<_>>()
        .join("|");
    let error = compile_regex_with_limits(&pattern, 128, 128).unwrap_err();
    assert!(matches!(error, regex::Error::CompiledTooBig(128)));
}

/// `charge` takes every amount, saturating, and reports exceeded only once work passes the
/// limit; reaching the limit exactly is not exhaustion, and exhaustion persists.
#[test]
fn work_budget_charge_exceeds_only_past_the_limit_and_saturates() {
    for (limit, charges, expected) in [
        (0, &[0][..], &[false][..]),
        (0, &[1, 0], &[true, true]),
        (2, &[1, 1], &[false, false]),
        (2, &[2, 1, 0], &[false, true, true]),
        (usize::MAX, &[usize::MAX, usize::MAX], &[false, false]),
        (usize::MAX - 1, &[usize::MAX, 1], &[true, true]),
    ] {
        let mut budget = WorkBudget::new(limit);
        let answers: Vec<_> = charges
            .iter()
            .map(|amount| budget.charge(*amount))
            .collect();
        assert_eq!(answers, expected, "{limit} {charges:?}");
        let total = charges
            .iter()
            .fold(0usize, |sum, amount| sum.saturating_add(*amount));
        assert_eq!(
            budget.spent(),
            total,
            "a charge past the limit is still taken"
        );
        assert_eq!(budget.limit(), limit);
    }
}

/// `admit` charges only amounts that keep the total within the limit, so one-unit admissions
/// stop at exactly `limit` units, like a `count >= limit` check before charging; `fits`
/// answers the same question without charging.
#[test]
fn work_budget_admit_charges_only_what_fits() {
    for limit in 0..4 {
        let mut budget = WorkBudget::new(limit);
        let admitted = (0..8).take_while(|_| budget.admit(1)).count();
        assert_eq!((admitted, budget.spent()), (limit, limit));
        assert!(!budget.admit(1), "a refused admission charges nothing");
        assert_eq!(budget.spent(), limit);
    }
    let mut bytes = WorkBudget::new(4);
    assert!(bytes.fits(4) && !bytes.fits(5) && !bytes.fits(usize::MAX));
    assert_eq!(bytes.spent(), 0, "`fits` charges nothing");
    assert!(bytes.admit(3));
    assert!(!bytes.admit(2));
    assert!(
        bytes.admit(1),
        "a smaller amount still fits after a refusal"
    );
    assert!(bytes.admit(0));
    assert!(!bytes.admit(usize::MAX));
    assert_eq!(bytes.spent(), 4);
}

/// Exhaustion from either total latches across passes, a new pass restarts only pass work,
/// and work within the limit never latches.
#[test]
fn pass_budget_latches_exhaustion_across_passes() {
    let mut budget = PassBudget::new(2);
    assert!(!budget.charge_pass(2));
    assert!(!budget.begin_pass());
    assert!(!budget.charge_pass(2), "pass work restarts with each pass");
    assert!(!budget.charge_run(2));
    assert_eq!(budget.spent(), (2, 2));
    assert!(budget.charge_pass(1));
    assert!(budget.begin_pass(), "pass exhaustion survives a new pass");
    assert_eq!(budget.spent(), (2, 0));
    assert!(budget.charge_pass(0) && budget.exhausted());

    let mut run = PassBudget::new(2);
    assert!(run.charge_run(3));
    assert!(run.begin_pass() && run.charge_pass(0));
    run.set_limit(usize::MAX);
    assert!(run.exhausted(), "a raised limit does not clear the latch");

    let mut lowered = PassBudget::new(4);
    assert!(!lowered.charge_run(2) && !lowered.charge_pass(2));
    lowered.set_limit(1);
    assert!(
        lowered.exhausted(),
        "a lowered limit latches work already over it"
    );

    let mut raised = PassBudget::new(0);
    raised.set_limit(3);
    assert!(!raised.charge_run(3) && !raised.charge_pass(3));
    assert_eq!(raised.spent(), (3, 3));

    // Totals saturate instead of wrapping, so work past `usize::MAX` stays exhausted.
    let mut saturated = PassBudget::new(usize::MAX - 1);
    assert!(saturated.charge_run(usize::MAX) && saturated.charge_run(1));
    assert!(saturated.charge_pass(usize::MAX) && saturated.charge_pass(usize::MAX));
    assert_eq!(saturated.spent(), (usize::MAX, usize::MAX));
    let mut at_limit = PassBudget::new(usize::MAX);
    assert!(!at_limit.charge_run(usize::MAX) && !at_limit.charge_pass(usize::MAX));
}

/// Pins each release limit constant to its value.
#[test]
fn release_resource_limits_match_the_documented_policy() {
    assert_eq!(MAX_PROJECT_INPUT_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_CONCRETE_FEATURE_STEPS, 250_000);
    assert_eq!(MAX_FEATURE_STEP_PAYLOAD_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_FEATURE_STEP_SCAN_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_CONFIG_INPUT_BYTES, 1024 * 1024);
    assert_eq!(MAX_SUPPRESSION_REASON_CHARS, 512);
    assert_eq!(MAX_BASELINE_INPUT_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_REGEX_PATTERN_BYTES, 1024 * 1024);
    assert_eq!(REGEX_SIZE_LIMIT_BYTES, 1024 * 1024);
    assert_eq!(REGEX_DFA_SIZE_LIMIT_BYTES, 2 * 1024 * 1024);
    assert_eq!(MAX_STATIC_OVERLAP_FINDINGS, 10_000);
    assert_eq!(MAX_AMBIGUITY_MEMBERSHIPS, 1_000_000);
    assert_eq!(MAX_AMBIGUITY_GROUPS, 25_000);
    assert_eq!(MAX_AMBIGUITY_PAYLOAD_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_MATCH_SCAN_BYTES, 256 * 1024 * 1024);
    assert_eq!(MAX_DIRECT_MATCH_SCANS, 64_000_000);
    assert_eq!(MAX_DIRECT_MATCHES, 64_000_000);
    assert_eq!(MAX_DIRECT_MATCH_CACHE_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_REGISTRATION_MODULES, 1_024);
    assert_eq!(MAX_REGISTRATION_MODULE_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_ASSERTION_RESOLUTION_WORK, 1_000_000);
    assert_eq!(MAX_ECMASCRIPT_HANDLER_WORK_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_REGISTRATION_RESOLUTION_STATES, 16_384);
    assert_eq!(MAX_PROJECT_CONFIG_EXTENDS_DEPTH, 16);
    assert_eq!(MAX_PROJECT_METADATA_FILES, 1_024);
    assert_eq!(MAX_PROJECT_METADATA_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_PROJECT_MODULE_MAPPINGS, 16_384);
    assert_eq!(MAX_MEMOIZED_RESOLUTION_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_WORKSPACE_SCAN_ENTRIES, 100_000);
    assert_eq!(MAX_DEPENDENCY_CANDIDATE_PROBES, 1_000_000);
    assert_eq!(MAX_CHANGED_PATH_RECORDS, 100_000);
    assert_eq!(MAX_CHANGED_PATH_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_DISCOVERY_WALK_ENTRIES, 1_000_000);
    assert_eq!(MAX_DISCOVERY_SELECTED_FILES, 100_000);
    assert_eq!(MAX_DISCOVERY_SOURCE_BYTES, 512 * 1024 * 1024);
    assert_eq!(MAX_DISCOVERY_GLOB_EVALUATIONS, 64_000_000);
    assert_eq!(MAX_GHERKIN_MARKDOWN_CANDIDATES, 10_000);
    assert_eq!(MAX_GHERKIN_MARKDOWN_PROBE_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_GHERKIN_MARKDOWN_PROBES, 128);
    assert_eq!(GHERKIN_MARKDOWN_RESTORE_BATCH_SIZE, 32);
    assert_eq!(MAX_CANDIDATE_COMPARISONS, 2_000_000);
    assert_eq!(MAX_STRUCTURAL_CLASS_COMPARISONS, 250_000);
    assert_eq!(SOURCE_CLASSIFICATION_PREFIX_BYTES, 64 * 1024);
    assert_eq!(MINIFIED_MEAN_LINE_BYTES, 200);
    assert_eq!(MAX_REPORT_FIELD_BYTES, 8 * 1024);
    assert_eq!(MAX_BUFFERED_REPORT_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_UNUSED_FINDINGS, 10_000);
    assert_eq!(MAX_ORACLE_RECORDS, 100_000);
    assert_eq!(MAX_ORACLE_OUTPUT_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_DIAGNOSTIC_RECORDS, 4_096);
    assert_eq!(MAX_DIAGNOSTIC_BYTES, 1024 * 1024);
}

/// Every `pub(crate) const` in `resource_limits.rs` has an `assert_eq!` in the policy test above.
#[test]
fn every_release_limit_constant_is_pinned() {
    let policy = include_str!("tests.rs")
        .split("fn release_resource_limits_match_the_documented_policy")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("policy test body");
    let declared = include_str!("../resource_limits.rs")
        .lines()
        .filter_map(|line| line.strip_prefix("pub(crate) const "))
        .filter_map(|rest| rest.split(':').next())
        .collect::<Vec<_>>();
    assert!(declared.len() >= 26);
    let unpinned = declared
        .into_iter()
        .filter(|name| !policy.contains(&format!("assert_eq!({name},")))
        .collect::<Vec<_>>();
    assert_eq!(unpinned, Vec::<&str>::new());
}

/// The writer accepts exactly its ceiling and rejects the next write before forwarding bytes.
#[test]
fn limited_writer_enforces_exact_byte_boundary() {
    use std::io::Write;
    let mut writer = LimitedWriter {
        inner: Vec::new(),
        remaining: 4,
    };
    writer.write_all("🦀".as_bytes()).unwrap();
    writer.flush().unwrap();
    assert!(writer.write_all(b"x").is_err());
    assert_eq!(writer.inner, "🦀".as_bytes());
    assert_eq!(writer.remaining, 0);
}

/// Sampling preserves short inputs, cuts at UTF-8 boundaries, and counts the original bytes cut.
#[test]
fn sampled_text_counts_omitted_bytes_at_unicode_boundaries() {
    let exact = "🦀".repeat(32);
    assert_eq!(sample_text(&exact, 128), exact);
    let longer = format!("{exact}a");
    let sampled = sample_text(&longer, 127);
    let expected_prefix = "🦀".repeat(15);
    assert_eq!(sampled, format!("{expected_prefix}… [69 bytes omitted]"));
    assert!(sampled.len() <= 127);
}
