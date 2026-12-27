//! Conservative effects of module objects used while initializing a CommonJS module.

use super::super::{call_member, is_erased_export_capability_syntax, require_specifier};
use super::{node_text, push_named_children_reverse, RequireBindings};
use crate::typescript::ast::{
    import_has_runtime_module_reference, import_requires_loader, import_statement_module,
};
use crate::typescript::registrations::{for_each_import_binding, ImportBinding};
use std::collections::BTreeSet;
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct ModuleEffects {
    pub(super) changed: bool,
    pub(super) dependencies: BTreeSet<String>,
    pub(super) reassigned: BTreeSet<String>,
}

impl ModuleEffects {
    /// Collects module loads and a bounded alias closure before examining mutations and escapes.
    pub(super) fn collect(
        root: Node<'_>,
        source: &[u8],
        loader: &RequireBindings,
        native_object: bool,
    ) -> Self {
        let mut result = Self::default();
        let mut nodes = Vec::new();
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            if is_erased_export_capability_syntax(node) {
                continue;
            }
            if let Some(module) = require_specifier(node, source, loader)
                .or_else(|| runtime_import(node, source, loader))
            {
                result.dependencies.insert(module.to_owned());
            }
            record_reassignment(node, source, &mut result.reassigned);
            nodes.push(node);
            push_named_children_reverse(node, &mut pending);
        }
        let Some(marked) = alias_closure(&nodes, source, loader) else {
            result.changed = true;
            return result;
        };
        result.changed = nodes
            .iter()
            .copied()
            .any(|node| effect(node, source, loader, &marked, native_object));
        result
    }
}

/// Marks descendants once per iteration, avoiding repeated walks of nested call arguments.
fn module_positions(
    nodes: &[Node<'_>],
    source: &[u8],
    loader: &RequireBindings,
    aliases: &BTreeSet<String>,
) -> BTreeSet<usize> {
    let mut marked = BTreeSet::new();
    for node in nodes.iter().rev().copied() {
        let direct = require_specifier(node, source, loader).is_some()
            || (node.kind() == "identifier" && aliases.contains(node_text(node, source)));
        if direct
            || node
                .named_children(&mut node.walk())
                .any(|child| marked.contains(&child.id()))
        {
            marked.insert(node.id());
        }
    }
    marked
}

/// Captures aliases and containers conservatively; exhausting the fixed bound never grants trust.
fn alias_closure(
    nodes: &[Node<'_>],
    source: &[u8],
    loader: &RequireBindings,
) -> Option<BTreeSet<usize>> {
    let mut aliases = imported_module_names(nodes, source, loader);
    for _ in 0..32 {
        let marked = module_positions(nodes, source, loader, &aliases);
        let before = aliases.len();
        for node in nodes
            .iter()
            .copied()
            .filter(|node| node.kind() == "variable_declarator")
        {
            if let (Some(name), Some(value)) = (
                node.child_by_field_name("name"),
                node.child_by_field_name("value"),
            ) {
                if name.kind() == "identifier" && marked.contains(&value.id()) {
                    aliases.insert(node_text(name, source).to_owned());
                }
            }
        }
        if before == aliases.len() {
            return Some(marked);
        }
    }
    None // fail-closed: excessive alias depth refuses the CommonJS capability proof.
}

/// Runtime namespace and default imports can expose objects; named function copies do not.
fn imported_module_names(
    nodes: &[Node<'_>],
    source: &[u8],
    loader: &RequireBindings,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for node in nodes
        .iter()
        .copied()
        .filter(|node| runtime_import(*node, source, loader).is_some())
    {
        for_each_import_binding(node, source, |binding| match binding {
            ImportBinding::Namespace(name) | ImportBinding::Default(name) => {
                names.insert(name.to_owned());
            }
            ImportBinding::Named { .. } => {} // pattern-ok: copied values do not expose sibling slots.
        });
    }
    names
}

/// A property write or unknown call can change a module object; rebinding a local cannot.
fn effect(
    node: Node<'_>,
    source: &[u8],
    loader: &RequireBindings,
    marked: &BTreeSet<usize>,
    native_object: bool,
) -> bool {
    match node.kind() {
        "assignment_expression" | "augmented_assignment_expression" => {
            assignment_effect(node, marked)
        }
        "update_expression" => node
            .child_by_field_name("argument")
            .is_some_and(|argument| marked.contains(&argument.id())),
        "unary_expression" if deletes_value(node, source) => node
            .child_by_field_name("argument")
            .is_some_and(|argument| marked.contains(&argument.id())),
        "call_expression" | "new_expression"
            if require_specifier(node, source, loader).is_none() =>
        {
            call_effect(node, source, marked, native_object)
        }
        "return_statement" | "yield_expression" | "throw_statement" => marked.contains(&node.id()),
        _ => false, // pattern-ok: only value mutation and escape can alter a loaded export object.
    }
}

/// Object.assign reads its sources, while its target and unknown callees may mutate shared values.
fn call_effect(
    node: Node<'_>,
    source: &[u8],
    marked: &BTreeSet<usize>,
    native_object: bool,
) -> bool {
    if native_object && call_member(node, source) == Some(("Object", "assign")) {
        return node
            .child_by_field_name("arguments")
            .and_then(|arguments| arguments.named_child(0))
            .is_some_and(|target| marked.contains(&target.id()));
    }
    node.child_by_field_name("function")
        .and_then(|function| function.child_by_field_name("object"))
        .is_some_and(|receiver| marked.contains(&receiver.id()))
        || node
            .child_by_field_name("arguments")
            .is_some_and(|arguments| marked.contains(&arguments.id()))
}

/// Replacing a local callback binding cannot preserve its initializer's callable authority.
fn record_reassignment(node: Node<'_>, source: &[u8], names: &mut BTreeSet<String>) {
    let target = match node.kind() {
        "assignment_expression" | "augmented_assignment_expression" | "for_in_statement" => {
            node.child_by_field_name("left")
        }
        "update_expression" => node.child_by_field_name("argument"),
        _ => None, // pattern-ok: declarations and property reads do not replace a binding.
    };
    if let Some(target) = target
        .filter(|target| !matches!(target.kind(), "member_expression" | "subscript_expression"))
    {
        crate::typescript::assertions::collect_binding_names(target, source, names);
    }
}

impl super::ExportScope<'_> {
    /// Loaded module objects with unmodeled writes or escapes cannot supply export authority.
    pub(in crate::typescript::module_resolver) fn has_module_effects(&self) -> bool {
        self.module_effects.changed
    }

    /// Retains known module identities even when their export capabilities must be refused.
    pub(in crate::typescript::module_resolver) fn module_dependencies(&self) -> &BTreeSet<String> {
        &self.module_effects.dependencies
    }

    /// A reassigned local no longer supplies its initializer's callback capability.
    pub(in crate::typescript::module_resolver) fn binding_reassigned(&self, name: &str) -> bool {
        self.module_effects.reassigned.contains(name)
    }

    /// Local declarations or rebinding remove the native CommonJS module record.
    pub(in crate::typescript::module_resolver) fn native_commonjs(&self) -> bool {
        ["module", "exports"]
            .iter()
            .all(|name| !self.declarations.contains_key(*name) && !self.mutated.contains(*name))
    }

    /// A read-only const require can be spread without treating that copy as mutation of its source.
    pub(super) fn binding_is_opaque(&self, name: &str, source: &[u8]) -> bool {
        let read_only_module = !self.module_effects.changed
            && self
                .declarations
                .get(name)
                .and_then(|initializer| *initializer)
                .is_some_and(|initializer| {
                    require_specifier(initializer, source, &self.loader).is_some()
                });
        self.mutated.contains(name) && !read_only_module
    }
}

/// Other unary operations read a value without deleting the referenced property.
fn deletes_value(node: Node<'_>, source: &[u8]) -> bool {
    node.child_by_field_name("operator")
        .is_some_and(|operator| node_text(operator, source) == "delete")
}

/// Rebinding a name does not mutate the module object previously held by it.
fn assignment_effect(node: Node<'_>, marked: &BTreeSet<usize>) -> bool {
    node.child_by_field_name("left")
        .is_some_and(|left| left.kind() != "identifier" && marked.contains(&left.id()))
}

/// Side-effect imports execute without exporting any names; type-only and shadowed loads do not.
fn runtime_import<'a>(
    node: Node<'_>,
    source: &'a [u8],
    loader: &RequireBindings,
) -> Option<&'a str> {
    if node.kind() != "import_statement" || !import_has_runtime_module_reference(node) {
        return None;
    }
    if import_requires_loader(node) && !loader.available(node) {
        return None;
    }
    import_statement_module(node, source)
}
