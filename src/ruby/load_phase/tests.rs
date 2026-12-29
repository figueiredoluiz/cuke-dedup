use super::{closed, contained_scope};

/// Parses `source` as Ruby.
pub(in crate::ruby) fn parse(source: &str) -> tree_sitter::Tree {
    crate::ruby::source_capture::record(source);
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_ruby::LANGUAGE.into())
        .unwrap();
    parser.parse(source, None).unwrap()
}

/// Each load-phase shape is closed or open as the allowlist states.
#[test]
fn load_phase_statements_follow_the_allowlist() {
    let cases = [
        ("# comment\n", true),
        ("# frozen_string_literal: true\nGiven('x') { work }\n", true),
        ("Given(/x (\\d+)/) do |n|\n  work(n)\nend\n", true),
        ("When(:symbol_step, 1, 2.5, true, false, nil) { work }\n", true),
        ("Then(%s{sym}) { work }\n", true),
        ("ParameterType(name: 'c', regexp: /r/, transformer: ->(c) { c })\n", true),
        ("ParameterType({ name: 'c', regexp: /r/, # note\n  transformer: proc { |c| c } })\n", true),
        ("ParameterType(name: 'c', regexp: /r/, transformer: lambda { |c| c })\n", true),
        ("Before('@a') do\n  setup\nend\nAfter { teardown }\nAround { |s, b| b.call }\n", true),
        ("require 'helper'\nrequire_relative '../support/helper'\n", true),
        ("module Support\n  module Inner\n    def a; end\n  end\n  class String\n    def b; end\n  end\nend\n", true),
        ("class ::Fresh\n  # note\n  def a; end\nend\nmodule Fresh::Nested\nend\n", true),
        ("class Empty; end\n", true),
        ("x = 1\n", false),
        ("puts 'x'\n", false),
        ("def top; end\n", true),
        ("World(Support)\n", false),
        ("BEGIN { work }\n", false),
        ("Given('x') { work }\n__END__\ndata\n", false),
        ("Given(\"#{x}\") { work }\n", false),
        ("Given(TEXT) { work }\n", false),
        ("Given(*steps) { work }\n", false),
        ("Given(text: 'x', other: TEXT) { work }\n", false),
        ("Given('x', &handler)\n", false),
        ("ParameterType(name: 'c', transformer: lambda(:x) { |c| c })\n", false),
        ("ParameterType(name: 'c', transformer: helper.lambda { |c| c })\n", false),
        ("ParameterType('name' => 'c')\n", false),
        ("helper.Given('x') { work }\n", false),
        ("require 'a', 'b'\n", false),
        ("require \"#{dir}/x\"\n", false),
        ("require('a') { work }\n", false),
        ("require_relative helper_path\n", false),
        ("class C < Base\nend\n", false),
        ("class String\n  def a; end\nend\n", false),
        ("module Kernel\nend\n", false),
        ("module Cucumber::Glue\nend\n", false),
        ("class Kernel::Helper\nend\n", false),
        ("class lower_case::Thing\nend\n", false),
        ("class C\n  include Comparable\nend\n", false),
        ("class C\n  def self.a; end\nend\n", false),
        ("class C\n  X = 1\nend\n", false),
        ("Given('x' { work }\n", false),
    ];
    for (source, expected) in cases {
        let actual = closed(parse(source).root_node(), source, None, None, None);
        assert_eq!(actual, expected, "{source}");
    }
}

/// The session-less path never contains a call: without finalization it cannot see the suite.
#[test]
fn session_less_extraction_keeps_the_conservative_rule() {
    let source =
        "class Helper\n  def log(level)\n    logger.send(level)\n  end\nend\nGiven('x') { work }\n";
    let file = crate::source_adapter::SourceFile {
        path: std::path::PathBuf::from("helper.rb"),
        language: crate::ruby::RUBY,
    };
    let extraction = crate::source_adapter::adapter_for_language(file.language)
        .unwrap()
        .extract(source, &file)
        .unwrap();
    assert!(
        extraction
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.location.line == 3
                && diagnostic
                    .message
                    .contains("ownership or executable source effects are unresolved")),
        "{:?}",
        extraction.diagnostics
    );
}

/// Checks finalized registration trust and preserves uncertainty for computed scenario dispatch.
fn assert_root_helper_identity(name: &str, trusted: bool) {
    let source = format!("def {name}(*args); logger.send(level); end\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n");
    assert_deferred_source_identity(&source, trusted);
}

/// Verifies the finalized adapter keeps only proven registrations and retains indirect usage.
fn assert_deferred_source_identity(source: &str, trusted: bool) {
    use crate::source_adapter::{adapter_for_language, SourceExtractionSession, SourceFile};
    let directory = tempfile::tempdir().unwrap();
    let file = SourceFile {
        path: directory.path().join("steps.rb"),
        language: crate::ruby::RUBY,
    };
    std::fs::write(&file.path, source).unwrap();
    let adapter = adapter_for_language(file.language).unwrap();
    let mut session = SourceExtractionSession::new(directory.path());
    adapter
        .prepare_session(std::slice::from_ref(&file), &mut session)
        .unwrap();
    let mut extraction = adapter
        .extract_with_session(source, &file, &mut session)
        .unwrap();
    assert!(
        extraction.indirect_usage.as_ref().unwrap().unknown,
        "{source}"
    );
    let result = session
        .finalize(&[file], &mut extraction.definitions)
        .unwrap();
    assert_eq!(
        extraction.definitions.len(),
        if trusted { 2 } else { 0 },
        "{source}: {result:?}"
    );
    assert_eq!(
        result.uncertainties.is_empty(),
        trusted,
        "{source}: {result:?}"
    );
}

/// Standard version values preserve finalized-session trust only inside the bounded proof.
#[test]
fn core_versions_keep_finalized_session_boundaries() {
    for (prelude, trusted) in [
        ("MINIMUM = Gem::Version.new('1.2')", true),
        (
            "MINIMUM = ::Gem::Version.new('1.2'); COPY = MINIMUM; COPY",
            true,
        ),
        (r#"MINIMUM = ::Gem::Version.new("\x31.\u0032")"#, true),
        (
            "# frozen_string_literal: true\nMINIMUM = ::Gem::Version.new('1.2')",
            true,
        ),
        (
            "module Local; MINIMUM = ::Gem::Version.new('1.2'); MINIMUM; end",
            true,
        ),
        (
            "MINIMUM = ::Gem::Version.new('1.2'); class Shape < Struct.new(:name); end",
            true,
        ),
        ("MINIMUM = ::Gem::Version.new('')", false),
        ("MINIMUM = ::Gem::Version.new('1..2')", false),
        ("MINIMUM = ::Gem::Version.new('1.pre')", false),
        ("MINIMUM = ::Gem::Version.new(1)", false),
        ("MINIMUM = ::Gem::Version.new", false),
        ("MINIMUM = ::Gem::Version.new('1', '2')", false),
        ("MINIMUM = ::Gem::Version.new(%q{1.2})", false),
        ("MINIMUM = ::Gem::Version.new(\"#{value}\")", false),
        (
            "MINIMUM = ::Gem::Version.new('1.2') { execute_early() }",
            false,
        ),
        ("MINIMUM = ::Gem::Version::new('1.2')", false),
        ("MINIMUM = unknown('1.2')", false),
        (
            "module Local; MINIMUM = Gem::Version.new('1.2'); end",
            false,
        ),
    ] {
        assert_version_source_identity(prelude, trusted);
    }
}

/// Finalized sessions enforce both raw-source and decoded-value work bounds.
#[test]
fn core_versions_bound_finalized_session_work() {
    for (count, trusted) in [(64, true), (65, false)] {
        assert_version_source_identity(
            &format!("MINIMUM = ::Gem::Version.new('{}')", "1".repeat(count)),
            trusted,
        );
    }
    for (count, trusted) in [(6, true), (7, false)] {
        assert_version_source_identity(
            &format!(
                "MINIMUM = ::Gem::Version.new(\"{}{}\")",
                r"\x31".repeat(30),
                "1".repeat(count)
            ),
            trusted,
        );
    }
}

/// Adds a dormant helper so optional load proof is required through the public session API.
fn assert_version_source_identity(prelude: &str, trusted: bool) {
    assert_deferred_source_identity(&format!("{prelude}\ndef dormant(level); logger.send(level); end\nGiven('same') {{ first() }}\nThen('same') {{ second() }}\n"), trusted);
}

/// Fresh helpers differ from preloaded root methods and implicit conversion/runner hooks.
#[test]
fn root_helpers_require_fresh_method_identities() {
    for name in ["dormant", "log", "ordinary_helper"] {
        assert_root_helper_identity(name, true);
    }
    for name in [
        "Given",
        "Before",
        "BeforeAll",
        "AfterAll",
        "InstallPlugin",
        "if_nil",
        "method_added",
        "const_missing",
        "to_s",
        "initialize",
        "puts",
        "to_custom",
        "deconstruct",
        "deconstruct_keys",
        "coerce",
        "marshal_dump",
        "marshal_load",
        "_dump",
        "_load",
        "encode_with",
        "init_with",
    ] {
        assert_root_helper_identity(name, false);
    }
}

/// Loop modes preload additional Kernel identities, unlike a fresh ordinary helper.
#[test]
fn root_helpers_keep_conditional_kernel_identities() {
    assert_root_helper_identity("dormant", true);
    for name in ["chomp", "chop", "gsub", "sub"] {
        assert_root_helper_identity(name, false);
    }
}

/// A call has a containing declaration only directly in an instance method of a class or
/// module body, or directly at the root; singleton methods and nested definitions have none.
#[test]
fn contained_calls_sit_in_instance_methods_of_load_phase_declarations() {
    let cases = [
        ("class C\n  def a\n    x.send(n)\n  end\nend\n", true),
        (
            "module M\n  class C\n    def a\n      [1].each { x.send(n) }\n    end\n  end\nend\n",
            true,
        ),
        ("class C\n  def self.a\n    x.send(n)\n  end\nend\n", false),
        ("def a\n  x.send(n)\nend\n", true),
        ("if condition; def a; x.send(n); end; end", false),
        (
            "class C\n  def a\n    def b\n      x.send(n)\n    end\n  end\nend\n",
            false,
        ),
        (
            "class C\n  Object.class_exec do\n    def a\n      x.send(n)\n    end\n  end\nend\n",
            false,
        ),
        ("class C\n  x.send(n)\nend\n", false),
        ("x.send(n)\n", false),
    ];
    for (source, expected) in cases {
        let tree = parse(source);
        let call = super::super::descendants(tree.root_node())
            .into_iter()
            .find(|node| {
                node.kind() == "call"
                    && node
                        .child_by_field_name("method")
                        .is_some_and(|method| &source[method.byte_range()] == "send")
            })
            .unwrap();
        assert_eq!(contained_scope(call).is_some(), expected, "{source}");
    }
}

/// Allows ordinary literal escapes and bounds consecutive modifiers in the original bytes.
#[test]
fn mixin_native_escape_depth_is_bounded() {
    for (literal, supported) in [
        (r"plain", true),
        (r"\n\r", true),
        (r"\c? \C-a \M-x", true),
        (r"\M-\C-a", true),
        (r"\c\M-a", true),
        (r"\\c\\c\\c", true),
        (r"\c\c\c", false),
        (r"\M-\C-\c", false),
        (r"\M-\M-\M-", false),
    ] {
        assert_eq!(
            super::mixin_escape_depth_supported(literal),
            supported,
            "{literal}"
        );
    }
}

/// Dynamic or invalid escaped symbols and ambiguous regexes cannot establish mixin syntax.
#[test]
fn ruby_mixin_syntax_rejects_uncertain_literal_forms() {
    for (source, valid) in [
        (r"def f; %I[\x41]; end", true),
        (r"def f; %I[\x41#{value}]; end", false),
        (r"def f; %I[\x]; end", false),
        ("def f; /[a--b]/; end", false),
        ("def f; /[a~~b]/; end", false),
        ("def f; /[ab]/; end", true),
    ] {
        let tree = parse(source);
        assert_eq!(
            super::mixin_syntax_supported(source, tree.root_node(), |_| true),
            valid,
            "{source}"
        );
    }
}

/// Comment evidence needs storage and deeply modified escapes cannot reach native parsing.
#[test]
fn mixin_syntax_requires_bounded_escapes_and_comment_storage() {
    for (source, store, valid) in [
        ("# suite\nGiven('step') { work }", true, true),
        ("# suite\nGiven('step') { work }", false, false),
        (r"def f; '\c\c\c'; end", true, false),
    ] {
        let tree = parse(source);
        let permitted = |bytes| store || bytes != 2 * size_of::<std::ops::Range<usize>>();
        assert_eq!(
            super::mixin_syntax_supported(source, tree.root_node(), permitted),
            valid,
            "{source}, {store}"
        );
    }
}

/// Reject unfinished escapes before interning expanded symbols, including an out-of-range Unicode scalar.
#[test]
fn mixin_symbol_words_require_a_complete_escape() {
    for (word, valid) in [
        (r"%I[\x41]", true),
        (r"%I[\u{110000}]", false),
        ("%I[word\\", false),
    ] {
        assert_eq!(super::mixin_symbol_array_supported(word), valid, "{word}");
    }
}

/// Cucumber's group builder consumes escapes in pairs and treats bracket contents as literal.
#[test]
fn cucumber_step_groups_follow_escape_parity_and_class_state() {
    for count in 0..=5 {
        let slashes = "\\".repeat(count);
        for (open, close, grouped) in [("(?<name>", ")", false), ("(?:", ")", true)] {
            let pattern = format!("{slashes}{open}item{slashes}{close}");
            assert_eq!(
                super::cucumber_regex_groups_supported(&pattern),
                count % 2 == 1 || grouped,
                "{pattern}"
            );
            assert!(super::cucumber_regex_groups_supported(&format!(
                "[{pattern}]"
            )));
        }
    }
    for (pattern, valid) in [("(?<=a)(?<!b)", true), ("[])]", false), ("[]([)]", false)] {
        assert_eq!(
            super::cucumber_regex_groups_supported(pattern),
            valid,
            "{pattern}"
        );
    }
}

/// Keyword limits apply separately to each signature or argument list and ignore other slots.
#[test]
fn mixin_keyword_counts_respect_each_list() {
    for (source, limit, valid) in [
        ("def f(x:, y: 1, **rest); end", 2, true),
        ("def f(x:, y: 1, **rest); end", 1, false),
        ("def f(x, y, *rest); end", 0, true),
        ("send_it(1, x: 2, y: 3)", 2, true),
        ("send_it(1, x: 2, y: 3)", 1, false),
        ("call { |x:, y:| x }", 1, false),
        ("->(x:, y:) { x }", 1, false),
        ("def f(x:); send_it(y: 1); end", 1, true),
        ("{x: 1, y: 2}", 1, true),
        ("[x: 1, y: 2]", 1, true),
        ("send_it({x: 1, y: 2})", 1, true),
        ("send_it(*rest, x: 1, y: 2)", 1, true),
        ("send_it(x: 1, y: 2, **rest)", 1, true),
        ("send_it(x: 1, y: 2, 0 => 3)", 1, true),
        ("send_it(x: 1, x: 2)", 1, true),
        ("send_it(:x => 1, x: 2)", 1, true),
        ("send_it('x' => 1, y: 2)", 1, true),
        ("self[x: 1, y: 2]", 1, false),
        ("def f; yield(x: 1, y: 2); end", 1, false),
        ("def f; super(x: 1, y: 2); end", 1, false),
    ] {
        let tree = parse(source);
        let supported = crate::ruby::descendants(tree.root_node())
            .into_iter()
            .all(|node| super::mixin_keyword_count_supported(node, source, limit, &mut |_| true));
        assert_eq!(supported, valid, "{source}");
    }
}

/// Both delimiters use Ruby's newline and backslash-continuation rules for every caller.
#[test]
fn ruby_regex_literal_decodes_logical_lines() {
    for (open, close) in [("/", "/"), ("%r{", "}")] {
        for (body, expected) in [
            ("a\r\nb", "a\nb"),
            ("a\nb", "a\nb"),
            ("a\rb", "a\rb"),
            ("a\\\r\nb", "ab"),
            ("a\\\nb", "ab"),
            ("a\\\rb", "a\\\rb"),
            ("a\\\\\r\nb", "a\\\\\nb"),
        ] {
            let raw = format!("{open}{body}{close}i");
            assert_eq!(
                crate::ruby::regex_literal(&raw),
                Some((expected.to_owned(), "i".to_owned())),
                "{raw:?}"
            );
        }
    }
}
