//! Closed load phase: an allowlist of load-time statement shapes under which instance-method bodies
//! of suite classes cannot run while support and step files load.
//!
//! The load phase of a file is its top-level statements and, recursively, the bodies of the class
//! and module declarations among them. Handler blocks and method bodies are not part of it. When
//! every load-phase statement of every analyzed file is allowed and every load resolves, the only
//! load-time execution is the runner's DSL entry points called with literal arguments (which store
//! blocks without calling them), loading other closed files, and creating new classes and modules
//! with instance methods, proven inert local mixins and bounded preloaded value construction. No load-time code then calls a user method, creates an instance of a user class, or hands
//! a user class to other code, so dynamic dispatch inside those methods cannot change registration.
//! Assumption: a suite class whose name is not a Ruby core constant is not also defined and used
//! during load by the runner or its dependencies.

use super::{
    literal_string, regex_literal, regex_syntax_translation, registration, syntax_error, text,
};
use std::collections::BTreeSet;
use tree_sitter::Node;

mod methods;
pub(super) use methods::ordinary_method;
mod structs;
pub(super) use structs::{candidate as struct_candidate, receiver as struct_receiver};
mod versions;
pub(super) use versions::{candidate as version_candidate, inert as version_constructor};

/// Maximum number of nested declarations checked by the closed-load proof.
const MAX_DECLARATION_DEPTH: usize = 64;

/// Constants that exist before suite files load, so a suite declaration of one reopens it: the
/// top-level constants of Ruby 4.0.5 with RubyGems (`Object.constants`), plus the standard
/// libraries, Bundler and the initial constants observed in Cucumber-Ruby 10.2.0 support files. Sorted.
const CORE_CONSTANTS: [&str; 191] = [
    "ARGF",
    "ARGV",
    "Addrinfo",
    "ArgumentError",
    "Array",
    "BasicObject",
    "BasicSocket",
    "BigDecimal",
    "BigMath",
    "Binding",
    "Builder",
    "Bundler",
    "CGI",
    "CROSS_COMPILING",
    "Class",
    "ClosedQueueError",
    "Comparable",
    "Complex",
    "ConditionVariable",
    "Cucumber",
    "Data",
    "Date",
    "DateTime",
    "Delegator",
    "DidYouMean",
    "Diff",
    "Digest",
    "Dir",
    "ENV",
    "EOFError",
    "ERB",
    "Encoding",
    "EncodingError",
    "Enumerable",
    "Enumerator",
    "Errno",
    "ErrorHighlight",
    "Etc",
    "Exception",
    "FFI",
    "FalseClass",
    "Fiber",
    "FiberError",
    "File",
    "FileTest",
    "FileUtils",
    "Float",
    "FloatDomainError",
    "Forwardable",
    "FrozenError",
    "GC",
    "Gem",
    "Gherkin",
    "Hash",
    "IO",
    "IOError",
    "IPAddr",
    "IPSocket",
    "IndexError",
    "Integer",
    "Interrupt",
    "JSON",
    "Kernel",
    "KeyError",
    "LoadError",
    "LocalJumpError",
    "Logger",
    "Marshal",
    "MatchData",
    "Math",
    "Memoist",
    "Method",
    "MiniMime",
    "Module",
    "Monitor",
    "MonitorMixin",
    "MultiTest",
    "Mutex",
    "NameError",
    "Net",
    "NilClass",
    "NoMatchingPatternError",
    "NoMatchingPatternKeyError",
    "NoMemoryError",
    "NoMethodError",
    "NotImplementedError",
    "Numeric",
    "Object",
    "ObjectSpace",
    "Open3",
    "OpenSSL",
    "OpenStruct",
    "OptParse",
    "OptionParser",
    "PP",
    "Pathname",
    "PrettyPrint",
    "Proc",
    "Process",
    "Psych",
    "Queue",
    "RUBYGEMS_ACTIVATION_MONITOR",
    "RUBY_COPYRIGHT",
    "RUBY_DESCRIPTION",
    "RUBY_ENGINE",
    "RUBY_ENGINE_VERSION",
    "RUBY_PATCHLEVEL",
    "RUBY_PLATFORM",
    "RUBY_RELEASE_DATE",
    "RUBY_REVISION",
    "RUBY_VERSION",
    "Ractor",
    "Random",
    "Range",
    "RangeError",
    "Rational",
    "RbConfig",
    "Refinement",
    "Regexp",
    "RegexpError",
    "Resolv",
    "Ruby",
    "RubyInstaller",
    "RubyVM",
    "RuntimeError",
    "STDERR",
    "STDIN",
    "STDOUT",
    "ScanError",
    "ScriptError",
    "SecureRandom",
    "SecurityError",
    "Set",
    "Shellwords",
    "Signal",
    "SignalException",
    "SimpleDelegator",
    "SingleForwardable",
    "Singleton",
    "SizedQueue",
    "Socket",
    "SocketError",
    "Spec",
    "StandardError",
    "StopIteration",
    "String",
    "StringIO",
    "StringScanner",
    "Struct",
    "Symbol",
    "SyntaxError",
    "SyntaxSuggest",
    "Sys",
    "SystemCallError",
    "SystemExit",
    "SystemStackError",
    "TCPServer",
    "TCPSocket",
    "TOPLEVEL_BINDING",
    "Tempfile",
    "Thread",
    "ThreadError",
    "ThreadGroup",
    "Time",
    "Timeout",
    "TracePoint",
    "TrueClass",
    "TypeError",
    "UDPSocket",
    "UNIXServer",
    "UNIXSocket",
    "URI",
    "UnboundMethod",
    "UncaughtThrowError",
    "UnicodeNormalize",
    "WIN32OLE",
    "WIN32OLEQueryInterfaceError",
    "WIN32OLERuntimeError",
    "WIN32OLE_EVENT",
    "WIN32OLE_METHOD",
    "WIN32OLE_PARAM",
    "WIN32OLE_RECORD",
    "WIN32OLE_TYPE",
    "WIN32OLE_TYPELIB",
    "WIN32OLE_VARIABLE",
    "WIN32OLE_VARIANT",
    "Warning",
    "Win32",
    "YAML",
    "ZeroDivisionError",
    "Zlib",
];

/// Scenario hooks: their blocks run only during scenarios, like step handlers.
const SCENARIO_HOOKS: [&str; 5] = ["After", "AfterStep", "Around", "Before", "BeforeStep"];

/// Whether `name` is a scenario hook, whose block runs only during scenarios. Hooks that can run
/// around loading or configuration (`BeforeAll`, `AfterAll`, `AfterConfiguration`,
/// `InstallPlugin`) are not.
pub(super) fn scenario_hook(name: &str) -> bool {
    SCENARIO_HOOKS.contains(&name)
}

/// Whether every load-phase statement of `program` is an allowed shape. A file with syntax errors
/// is never closed.
pub(super) fn closed(
    program: Node<'_>,
    source: &str,
    mixins: Option<&BTreeSet<usize>>,
    superclasses: Option<&BTreeSet<usize>>,
    constants: Option<&BTreeSet<usize>>,
) -> bool {
    syntax_error(program, source).is_none()
        && closed_statements(program, source, mixins, superclasses, constants)
}

/// Checks the load statements of an already syntax-validated source snapshot.
pub(super) fn closed_statements(
    program: Node<'_>,
    source: &str,
    mixins: Option<&BTreeSet<usize>>,
    superclasses: Option<&BTreeSet<usize>>,
    constants: Option<&BTreeSet<usize>>,
) -> bool {
    closed_candidates(
        program,
        source,
        superclasses,
        &|node| mixins.is_some_and(|sites| sites.contains(&node.start_byte())),
        &|node| constants.is_some_and(|sites| sites.contains(&node.start_byte())),
    )
}

/// Shares the allowlist for cheap shape refusal before allocating optional constant evidence.
pub(super) fn closed_candidates(
    program: Node<'_>,
    source: &str,
    superclasses: Option<&BTreeSet<usize>>,
    mixins: &dyn Fn(Node<'_>) -> bool,
    constants: &dyn Fn(Node<'_>) -> bool,
) -> bool {
    StatementPolicy {
        source,
        mixins,
        superclasses,
        constants,
    }
    .statements_allowed(program, 0)
}

/// Verifies eager DSL calls while preparing mixin evidence for an exact source snapshot.
pub(super) fn mixin_eager_calls_supported(
    program: Node<'_>,
    source: &str,
    mut admit: impl FnMut(usize) -> bool,
) -> bool {
    let mut cursor = program.walk();
    let mut calls = program
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "call");
    calls.all(|call| call_allowed(call, source, Some(&mut admit)))
}

/// Whether an optional mixin proof can read this source with the same encoding as Ruby.
///
/// Ruby reads an encoding comment on the first line or after a shebang, including modelines and
/// the permissive fallback that scans for the suffix "coding". Unrecognized or inconsistent
/// directives at those locations cannot establish the identity of the parsed source. An explicit
/// ASCII-compatible encoding is supported only when literal bytes cannot be changed by escapes.
pub(super) fn supports_mixin_source_encoding(source: &str) -> bool {
    const INLINE_SPACE: [char; 5] = [' ', '\t', '\r', '\x0b', '\x0c'];
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    let after_shebang = first.starts_with("#!").then(|| lines.next()).flatten();
    let encoding_independent = std::cell::OnceCell::new();
    std::iter::once(first)
        .chain(after_shebang)
        .filter_map(|line| line.trim_start_matches(INLINE_SPACE).strip_prefix('#'))
        .all(|comment| {
            comment
                .as_bytes()
                .windows(b"coding".len())
                .enumerate()
                .filter(|(_, marker)| marker.eq_ignore_ascii_case(b"coding"))
                // An ASCII marker ends at a UTF-8 character boundary.
                .filter_map(|(start, marker)| {
                    comment[start + marker.len()..]
                        .trim_start_matches(INLINE_SPACE)
                        .strip_prefix([':', '='])
                })
                .all(|value| {
                    let value = value.trim_start_matches(INLINE_SPACE);
                    let encoding = if let Some(quoted) = value.strip_prefix('"') {
                        // fail-closed: a missing closing quote leaves the encoding unknown.
                        let Some((encoding, _)) = quoted.split_once('"') else {
                            return false;
                        };
                        encoding
                    } else {
                        value
                            .split([' ', '\t', '\r', '\x0b', '\x0c', ';', '"'])
                            .next()
                            .unwrap_or_default()
                    };
                    encoding.eq_ignore_ascii_case("UTF-8")
                        || ((encoding.eq_ignore_ascii_case("US-ASCII")
                            || encoding.eq_ignore_ascii_case("ISO-8859-1"))
                            && *encoding_independent
                                .get_or_init(|| source.is_ascii() && !source.contains('\\')))
                })
        })
}

/// Admits and validates the original input under the Ruby 4.0 grammar for mixin evidence.
pub(super) fn mixin_syntax_supported(
    source: &str,
    root: Node<'_>,
    admit: impl FnMut(usize) -> bool,
) -> bool {
    if !mixin_escape_depth_supported(source) {
        return false;
    }
    // fail-closed: unbounded or unmodeled syntax supplies no executable declarations.
    let Some(comments) = mixin_syntax_comments(root, source, admit) else {
        return false;
    };
    let options = ruby_prism::Options::default()
        .version(ruby_prism::Version::CRuby4_0)
        .build();
    let parsed = ruby_prism::parse_with_options(source.as_bytes(), &options);
    let native_comments = parsed.comments().map(|comment| {
        let location = comment.location();
        comment_span(source, location.start() as usize..location.end() as usize)
    });
    if parsed.data_loc().is_some() || !comments.into_iter().eq(native_comments) {
        return false;
    }
    parsed.errors().all(|diagnostic| {
        let location = diagnostic.location();
        diagnostic.message() == b"dynamic constant assignment"
            && constant_operator_assignment(
                root,
                location.start() as usize,
                location.end() as usize,
            )
    })
}

/// Bounds the original input to an ordinary control and meta combination before Prism lexes it.
fn mixin_escape_depth_supported(source: &str) -> bool {
    let mut remaining = source.as_bytes();
    let mut modifiers = 0;
    while let [_, rest @ ..] = remaining {
        match remaining {
            [b'\\', b'c', suffix @ ..] | [b'\\', b'C' | b'M', b'-', suffix @ ..] => {
                modifiers += 1;
                if modifiers > 2 {
                    return false;
                }
                remaining = suffix;
            }
            _ => {
                modifiers = 0;
                remaining = rest;
            }
        }
    }
    true
}

/// Checks byte escapes within each expanded symbol word before Ruby interns it.
fn mixin_symbol_array_supported(raw: &str) -> bool {
    if !raw.starts_with("%I") || !raw.contains('\\') {
        return true;
    }
    // Subexpressions have independent quoting and encodings.
    if raw.contains("#{") || raw.contains("#@") || raw.contains("#$") {
        return false;
    }
    let mut chars = raw.chars().peekable();
    let mut bytes = Vec::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            continue;
        }
        bytes.clear();
        loop {
            // fail-closed: a trailing escape cannot establish an internable symbol.
            let Some(escaped) = chars.next() else {
                return false;
            };
            if super::double_quoted_escape(escaped, &mut chars, &mut bytes).is_none() {
                return false;
            }
            // A word separator cannot complete the previous word's UTF-8 character.
            if escaped.is_ascii_whitespace() || chars.next_if_eq(&'\\').is_none() {
                break;
            }
        }
        if std::str::from_utf8(&bytes).is_err() {
            return false;
        }
    }
    true
}

/// Checks the 16-bit keyword field only where Ruby compiles a signature or a keyword call.
fn mixin_keyword_count_supported(
    node: Node<'_>,
    source: &str,
    limit: usize,
    admit: &mut impl FnMut(usize) -> bool,
) -> bool {
    if node.named_child_count() <= limit {
        return true;
    }
    let mut cursor = node.walk();
    if !matches!(node.kind(), "argument_list" | "element_reference") {
        // Ordinary hash and array entries are positional data, independent of the keyword limit.
        return node
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "keyword_parameter")
            .nth(limit)
            .is_none();
    }
    let pairs = || {
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .filter(|child| child.kind() == "pair")
            .count()
    };
    if pairs() <= limit {
        return true;
    }
    // A splat or non-symbol key makes Ruby build a runtime hash instead of a static keyword table.
    if node.named_children(&mut cursor).any(|child| {
        matches!(child.kind(), "splat_argument" | "hash_splat_argument")
            || child.kind() == "pair"
                && child
                    .child_by_field_name("key")
                    .is_some_and(|key| match key.kind() {
                        "hash_key_symbol" | "simple_symbol" | "delimited_symbol" => false,
                        "string" => key.next_sibling().is_some_and(|token| token.kind() == "=>"),
                        _ => true,
                    })
    }) {
        return true;
    }
    let mut names = BTreeSet::new();
    let mut pairs = node
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "pair");
    pairs
        .try_for_each(|pair| {
            let key = pair.child_by_field_name("key")?;
            let spelling = text(key, source);
            let name = match key.kind() {
                "simple_symbol" => spelling.strip_prefix(':').unwrap_or(spelling),
                _ => spelling,
            };
            // Unmodeled quoting can overestimate the distinct count. Repeated spellings need one slot.
            if !names.contains(name) {
                if names.len() == limit || !admit(64) {
                    return None;
                }
                names.insert(name);
            }
            Some(())
        })
        .is_some()
}

/// Compares comment text at its original offsets without the line terminator.
fn comment_span(source: &str, range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let text = source[range.clone()].trim_end_matches(['\r', '\n']);
    range.start..range.start + text.len()
}

/// A Ruby heredoc delimiter consumes its complete line, apart from optional indentation.
fn complete_heredoc_end(node: Node<'_>, source: &str) -> bool {
    let start = node.start_byte();
    let line_start = start - node.start_position().column;
    let indent = &source.as_bytes()[line_start..start];
    let suffix = &source.as_bytes()[node.end_byte()..];
    indent.iter().all(|byte| matches!(byte, b' ' | b'\t'))
        && (suffix.is_empty() || suffix.starts_with(b"\n") || suffix.starts_with(b"\r\n"))
}

/// Bounds compiler work and records where the discovery grammar found comment text.
fn mixin_syntax_comments(
    root: Node<'_>,
    source: &str,
    mut admit: impl FnMut(usize) -> bool,
) -> Option<Vec<std::ops::Range<usize>>> {
    const MAX_MIXIN_SYNTAX_DEPTH: usize = 160;
    const MAX_NUMERIC_TOKEN_BYTES: usize = 256;
    let mut comments = Vec::new();
    let mut cursor = root.walk();
    let mut rescue_depths = vec![0usize];
    loop {
        let node = cursor.node();
        let depth = cursor.depth() as usize;
        // Prism's recovery visitor follows sibling rescues as a linked list.
        let rescue_depth = &mut rescue_depths[depth];
        *rescue_depth += usize::from(node.is_named() && node.kind() == "rescue");
        if depth + *rescue_depth > MAX_MIXIN_SYNTAX_DEPTH
            || (matches!(node.kind(), "integer" | "float")
                && node.byte_range().len() > MAX_NUMERIC_TOKEN_BYTES)
            || (node.kind() == "heredoc_end" && !complete_heredoc_end(node, source))
            || !mixin_keyword_count_supported(node, source, usize::from(u16::MAX), &mut admit)
            || (node.kind() == "symbol_array" && !mixin_symbol_array_supported(text(node, source)))
            || (node.kind() == "regex"
                && (!admit(64 + node.byte_range().len()) || !mixin_regex_supported(node, source)))
        {
            return None;
        }
        if node.kind() == "comment" {
            if !admit(2 * size_of::<std::ops::Range<usize>>()) {
                return None; // fail-closed: retaining the next span exceeds the proof budget.
            }
            comments.push(comment_span(source, node.byte_range()));
        }
        if cursor.goto_first_child() {
            let inherited = *rescue_depth;
            rescue_depths.push(inherited);
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(comments);
            }
            rescue_depths.pop();
        }
    }
}

/// Ruby 4.0 compiles constant compound assignments in methods. Match the exact assignment
/// span reported by standalone Prism, keeping plain assignments and other errors rejected.
fn constant_operator_assignment(root: Node<'_>, start: usize, end: usize) -> bool {
    root.named_descendant_for_byte_range(start, end)
        .is_some_and(|node| {
            node.byte_range() == (start..end)
                && node.kind() == "operator_assignment"
                && node
                    .child_by_field_name("left")
                    .is_some_and(|target| matches!(target.kind(), "constant" | "scope_resolution"))
        })
}

/// Checks the bounded, static regex subset even in Ruby bodies that are never called.
fn mixin_regex_supported(node: Node<'_>, source: &str) -> bool {
    const MAX_MIXIN_REGEX_BYTES: usize = 4096;
    let raw = text(node, source);
    let mut cursor = node.walk();
    if raw.len() > MAX_MIXIN_REGEX_BYTES
        || node
            .named_children(&mut cursor)
            .any(|child| child.kind() == "interpolation")
    {
        return false;
    }
    regex_literal(raw).is_some_and(|(pattern, flags)| {
        // Case folding affects matching, but it does not change this subset's syntax.
        let flags = flags.replace('i', "");
        // Rust recognizes extra class set operators that are not in the shared subset.
        if pattern.contains("--") || pattern.contains("~~") {
            return false;
        }
        regex_syntax_translation(&pattern, &flags, super::RegexPurpose::MixinSyntax).is_ok_and(
            |translated| {
                regex_syntax::ast::parse::ParserBuilder::new()
                    .nest_limit(64)
                    .build()
                    .parse(&translated.expression())
                    .is_ok()
            },
        )
    })
}

/// The direct root, class or module scope holding the plain method that contains `call`.
/// The caller must establish closed loading and, for declarations, namespace ownership.
pub(super) fn contained_scope(call: Node<'_>) -> Option<Node<'_>> {
    let parent = ancestors(call)
        .find(|node| {
            matches!(
                node.kind(),
                "method" | "singleton_method" | "class" | "module" | "program"
            )
        })
        .filter(|method| method.kind() == "method")
        .and_then(|method| method.parent())?;
    match parent.kind() {
        "program" => Some(parent),
        "body_statement" => parent
            .parent()
            .filter(|scope| matches!(scope.kind(), "class" | "module")),
        _ => None, // fail-closed: conditional, nested and wrapped definitions have no direct owner.
    }
}

/// Top-level `require`/`require_relative` calls of `program`.
pub(super) fn load_requires<'a>(
    program: Node<'a>,
    source: &'a str,
) -> impl Iterator<Item = Node<'a>> + 'a {
    let mut cursor = program.walk();
    let statements: Vec<_> = program.named_children(&mut cursor).collect();
    statements.into_iter().filter(move |statement| {
        statement.kind() == "call"
            && statement
                .child_by_field_name("method")
                .is_some_and(|method| {
                    matches!(text(method, source), "require" | "require_relative")
                })
    })
}

/// The strict ancestors of `node`, nearest first.
fn ancestors(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    std::iter::successors(node.parent(), Node::parent)
}

/// Shared inputs for recursive statement and declaration admission.
struct StatementPolicy<'a> {
    source: &'a str,
    mixins: &'a dyn Fn(Node<'_>) -> bool,
    superclasses: Option<&'a BTreeSet<usize>>,
    constants: &'a dyn Fn(Node<'_>) -> bool,
}

impl StatementPolicy<'_> {
    /// Whether every named statement under the scope is allowed at this declaration depth.
    fn statements_allowed(&self, scope: Node<'_>, depth: usize) -> bool {
        let mut cursor = scope.walk();
        let statements: Vec<_> = scope.named_children(&mut cursor).collect();
        statements
            .into_iter()
            .all(|statement| match statement.kind() {
                "comment" => true,
                "class" | "module" => self.declaration_allowed(statement, depth),
                "method" => {
                    depth > 0
                        || statement.child_by_field_name("name").is_some_and(|name| {
                            methods::ordinary_root_method(text(name, self.source))
                        })
                }
                "assignment" | "constant" | "scope_resolution" => (self.constants)(statement),
                "call" => {
                    if depth > 0 {
                        (self.mixins)(statement)
                    } else {
                        call_allowed(statement, self.source, None)
                    }
                }
                _ => false, // fail-closed: any other load-phase statement may run arbitrary code.
            })
    }

    /// A fresh namespace with no inheritance or a proven inert superclass and an allowed body.
    fn declaration_allowed(&self, declaration: Node<'_>, depth: usize) -> bool {
        let fresh = depth < MAX_DECLARATION_DEPTH
            && (declaration.child_by_field_name("superclass").is_none()
                || self
                    .superclasses
                    .is_some_and(|sites| sites.contains(&declaration.start_byte())))
            && declaration
                .child_by_field_name("name")
                .is_some_and(|name| fresh_path(text(name, self.source), depth > 0));
        fresh
            && declaration
                .child_by_field_name("body")
                .is_none_or(|body| self.statements_allowed(body, depth + 1))
    }
}

/// A constant path whose segments are plain constants and that cannot name a Ruby core constant or
/// a protected namespace. A single-segment name declared inside another declaration is always a
/// new constant of that namespace (`module Support; class String` creates `Support::String`);
/// a top-level, absolute (`::X`) or qualified name is looked up, so its full spelling and first
/// segment must not be core or protected.
pub(super) fn fresh_path(path: &str, nested: bool) -> bool {
    let absolute = path.starts_with("::");
    let path = path.strip_prefix("::").unwrap_or(path);
    let first = path.split("::").next().unwrap_or_default();
    let looked_up = !nested || absolute || path.contains("::");
    !path.is_empty()
        && path.split("::").all(|segment| {
            segment
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        && (!looked_up
            || [path, first].iter().all(|name| {
                CORE_CONSTANTS.binary_search(name).is_err()
                    && !super::ownership::protected_namespace(name)
            }))
}

/// A receiverless registration, hook or literal load whose arguments execute no user code.
fn call_allowed(
    call: Node<'_>,
    source: &str,
    mixin_work: Option<&mut dyn FnMut(usize) -> bool>,
) -> bool {
    let Some(name) = call
        .child_by_field_name("receiver")
        .is_none()
        .then(|| call.child_by_field_name("method"))
        .flatten()
        .map(|method| text(method, source))
    else {
        return false;
    };
    let arguments: Vec<_> = call
        .child_by_field_name("arguments")
        .map(|arguments| {
            let mut cursor = arguments.walk();
            arguments
                .named_children(&mut cursor)
                .filter(|argument| argument.kind() != "comment")
                .collect()
        })
        .unwrap_or_default();
    if matches!(name, "require" | "require_relative") {
        return call.child_by_field_name("block").is_none()
            && arguments.len() == 1
            && literal(arguments[0]);
    }
    if let Some(admit) = mixin_work {
        return call.child_by_field_name("block").is_some()
            && mixin_dsl_call_allowed(name, &arguments, source, admit);
    }
    (registration(name) || name == "ParameterType" || scenario_hook(name))
        && arguments.iter().all(|argument| match argument.kind() {
            "pair" => pair_allowed(*argument, source),
            "hash" => {
                let mut cursor = argument.walk();
                let pairs: Vec<_> = argument.named_children(&mut cursor).collect();
                pairs
                    .into_iter()
                    .all(|pair| pair.kind() == "comment" || pair_allowed(pair, source))
            }
            _ => literal(*argument),
        })
}

/// Checks the group boundaries Cucumber-Ruby reads when registering a regex step.
fn cucumber_regex_groups_supported(pattern: &str) -> bool {
    let mut bytes = pattern.as_bytes().iter();
    let mut in_class = false;
    let mut groups = 0usize;
    while let Some(&byte) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next();
            }
            b'[' => in_class = true,
            b']' => in_class = false,
            b'(' if !in_class => {
                let after = bytes.as_slice();
                if after.starts_with(b"?<") && !matches!(after.get(2), Some(b'=' | b'!')) {
                    return false;
                }
                groups += 1;
            }
            b')' if !in_class => {
                // fail-closed: an unmatched closing group prevents eager Cucumber registration.
                let Some(parent) = groups.checked_sub(1) else {
                    return false;
                };
                groups = parent;
            }
            _ => {} // pattern-ok: other bytes do not change Cucumber's group builder.
        }
    }
    groups == 0
}

/// Checks eager Cucumber shapes with no external value or parameter registry mutation.
fn mixin_dsl_call_allowed(
    name: &str,
    arguments: &[Node<'_>],
    source: &str,
    admit: &mut dyn FnMut(usize) -> bool,
) -> bool {
    const MAX_MATCHER_BYTES: usize = 4096;
    if registration(name) {
        let [matcher] = arguments else {
            return false; // fail-closed: the mixin pass proves one literal matcher and inline block.
        };
        if matcher.kind() == "regex" {
            return matcher.byte_range().len() <= MAX_MATCHER_BYTES
                && regex_literal(text(*matcher, source))
                    .is_some_and(|(pattern, _)| cucumber_regex_groups_supported(&pattern));
        }
        return matcher.kind() == "string"
            && matcher.byte_range().len() <= MAX_MATCHER_BYTES
            && literal(*matcher)
            && literal_string(text(*matcher, source))
                .is_some_and(|pattern| supported_mixin_expression(&pattern, admit));
    }
    matches!(name, "Before" | "After" | "AfterStep" | "Around")
        && arguments.iter().all(|tag| {
            tag.kind() == "string"
                && literal(*tag)
                && literal_string(text(*tag, source)).is_some_and(|tag| {
                    tag.strip_prefix('@').is_some_and(|tag| {
                        !tag.is_empty()
                            && tag.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric()
                                    || matches!(byte, b'_' | b'-' | b'.' | b':')
                            })
                    })
                })
        })
}

/// Parses a Cucumber expression whose parameter names exist in the default Ruby registry.
fn supported_mixin_expression(pattern: &str, admit: &mut dyn FnMut(usize) -> bool) -> bool {
    use cucumber_expressions::ast::SingleExpression::Parameter;

    crate::resource_limits::parse_cucumber_expression(pattern, admit).is_ok_and(|expression| {
        expression.0.iter().all(|term| {
            let Parameter(parameter) = term else {
                return true; // pattern-ok: non-parameter terms need no registry entry.
            };
            matches!(
                *parameter.input.fragment(),
                "" | "int"
                    | "float"
                    | "word"
                    | "string"
                    | "bigdecimal"
                    | "biginteger"
                    | "byte"
                    | "short"
                    | "long"
                    | "double"
            )
        })
    })
}

/// A hash pair with a symbol key and a literal or transformer value.
fn pair_allowed(pair: Node<'_>, source: &str) -> bool {
    pair.kind() == "pair"
        && pair
            .child_by_field_name("key")
            .is_some_and(|key| matches!(key.kind(), "hash_key_symbol" | "simple_symbol"))
        && pair
            .child_by_field_name("value")
            .is_some_and(|value| literal(value) || transformer(value, source))
}

/// A lambda literal, or a receiverless `lambda`/`proc` call with a block and no arguments.
fn transformer(value: Node<'_>, source: &str) -> bool {
    super::bindings::callable_literal(value, source).is_some()
}

/// A literal that evaluates without calling user code: an uninterpolated string, regex or symbol,
/// a number, `true`, `false` or `nil`.
pub(super) fn literal(node: Node<'_>) -> bool {
    literal_candidate(node)
        && !super::descendants(node)
            .iter()
            .any(|inner| inner.kind() == "interpolation")
}

/// A cheap scalar syntax candidate; interpolation is checked only after proof-work admission.
pub(super) fn literal_candidate(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "string"
            | "regex"
            | "simple_symbol"
            | "delimited_symbol"
            | "integer"
            | "float"
            | "true"
            | "false"
            | "nil"
    )
}

/// Constructor blocks execute eagerly and alternate dispatch syntax is outside this proof.
pub(super) fn plain_constructor(call: Node<'_>, source: &str) -> bool {
    call.kind() == "call"
        && call.child_by_field_name("block").is_none()
        && call
            .child_by_field_name("method")
            .is_some_and(|node| text(node, source) == "new")
        && call
            .child_by_field_name("operator")
            .is_some_and(|node| text(node, source) == ".")
}

/// Nested builtin lookup must bypass lexical and inherited constants explicitly.
pub(super) fn core_reference(
    statement: Node<'_>,
    receiver: Node<'_>,
    source: &str,
    path: &str,
) -> bool {
    let spelling = text(receiver, source);
    if let Some(rooted) = spelling.strip_prefix("::") {
        rooted == path
    } else {
        spelling == path
            && statement
                .parent()
                .is_some_and(|node| node.kind() == "program")
    }
}

#[cfg(test)]
pub(super) mod tests;
