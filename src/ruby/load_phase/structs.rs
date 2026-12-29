//! Literal constructor syntax; identity, freshness and suite closure are proved by the caller.

use super::{core_reference, plain_constructor};
use crate::ruby::{bindings::semantic_children, static_method_name, text};
use std::collections::BTreeSet;
use tree_sitter::Node;

/// Recognizes constructor syntax without decoding members before proof-budget admission.
pub(in crate::ruby) fn candidate<'a>(declaration: Node<'a>, source: &str) -> Option<Node<'a>> {
    let superclass = declaration.child_by_field_name("superclass")?;
    let call = superclass.named_child(0)?;
    let receiver = call.child_by_field_name("receiver")?;
    if declaration.kind() != "class" || !plain_constructor(call, source) {
        return None;
    }
    // Nested unqualified lookup can inherit a different Struct through a local mixin.
    if !core_reference(declaration, receiver, source, "Struct") {
        return None;
    }
    Some(call)
}

/// Decodes literal members only after the caller admits the complete source to proof work.
pub(in crate::ruby) fn receiver<'a>(declaration: Node<'a>, source: &str) -> Option<Node<'a>> {
    let call = candidate(declaration, source)?;
    let arguments = call
        .child_by_field_name("arguments")
        .map(semantic_children)
        .unwrap_or_default();
    if valid_arguments(&arguments, source) {
        call.child_by_field_name("receiver")
    } else {
        None
    }
}

/// Accepts only anonymous constructors with distinct ordinary literal members and one known option.
fn valid_arguments(mut arguments: &[Node<'_>], source: &str) -> bool {
    if let Some(option) = arguments.last().filter(|node| node.kind() == "pair") {
        if !keyword_option(*option, source) {
            return false;
        }
        arguments = &arguments[..arguments.len() - 1];
    }
    // A leading string creates a named constant on Struct, even if it looks like a member.
    if arguments
        .first()
        .is_some_and(|node| node.kind() == "string")
    {
        return false;
    }
    if arguments.first().is_some_and(|node| node.kind() == "nil") {
        arguments = &arguments[1..];
    }
    let mut members = BTreeSet::new();
    arguments.iter().all(|node| {
        static_method_name(*node, source)
            .is_some_and(|name| member_name(&name) && members.insert(name))
    })
}

/// A keyword pair cannot invoke conversions or pass an unrecognized constructor option.
fn keyword_option(option: Node<'_>, source: &str) -> bool {
    option.child_by_field_name("key").is_some_and(|node| {
        node.kind() == "hash_key_symbol" && text(node, source) == "keyword_init"
    }) && option
        .child_by_field_name("value")
        .is_some_and(|node| matches!(node.kind(), "true" | "false" | "nil"))
}

/// Restricts members to ordinary ASCII identifiers, excluding setters and unproved names.
fn member_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}
