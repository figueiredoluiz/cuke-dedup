//! Finite value construction under the caller's closed-suite identity and load proof.

use super::{core_reference, literal, literal_string, plain_constructor, text};
use crate::ruby::bindings::semantic_children;
use tree_sitter::Node;

const MAX_LITERAL_BYTES: usize = 128;
const MAX_VERSION_BYTES: usize = 64;

/// Recognizes a core constructor without decoding arguments before proof-work admission.
pub(in crate::ruby) fn candidate<'a>(statement: Node<'a>, source: &str) -> Option<Node<'a>> {
    let call = statement.child_by_field_name("right")?;
    let receiver = call.child_by_field_name("receiver")?;
    (plain_constructor(call, source) && core_reference(statement, receiver, source, "Gem::Version"))
        .then_some(call)
}

/// Only one bounded numeric string can construct a version without invoking user conversions.
pub(in crate::ruby) fn inert(statement: Node<'_>, source: &str) -> bool {
    candidate(statement, source)
        .and_then(|call| call.child_by_field_name("arguments"))
        .is_some_and(|arguments| match semantic_children(arguments).as_slice() {
            [value] => literal_version(*value, source),
            _ => false, // fail-closed: unknown arity or keywords cannot establish a value proof.
        })
}

/// Decodes only ordinary quoted literals after bounding source work and excluding interpolation.
fn literal_version(value: Node<'_>, source: &str) -> bool {
    value.kind() == "string"
        && text(value, source).len() <= MAX_LITERAL_BYTES
        && literal(value)
        && literal_string(text(value, source)).is_some_and(|version| numeric_version(&version))
}

/// A bounded proper subset of RubyGems version syntax, without porting prerelease normalization.
fn numeric_version(value: &str) -> bool {
    value.len() <= MAX_VERSION_BYTES
        && value
            .split('.')
            .all(|segment| !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()))
}
