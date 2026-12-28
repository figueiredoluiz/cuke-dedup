//! Identity-only aliases use bounded iteration without weakening callback-value provenance.

use super::{straight_line, Binding, Bindings, Key, ModuleIdentity, Origin};
use std::collections::BTreeSet;
use tree_sitter::Node;

impl<'tree> Bindings<'tree, '_> {
    /// Transparent names share identity without consuming structural nesting or granting provenance.
    pub(super) fn binding_references(
        &self,
        mut node: Node<'tree>,
        depth: usize,
        member_depth: Option<usize>,
        result: &mut BTreeSet<ModuleIdentity>,
    ) {
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(node.id()) {
                return;
            }
            if !self.module_work_available() {
                result.insert(ModuleIdentity::Unknown);
                return;
            }
            let Some(value) = self.binding_reference(node, depth, member_depth, result) else {
                return;
            };
            if matches!(value.kind(), "identifier" | "shorthand_property_identifier") {
                node = value;
            } else {
                self.module_references(value, depth + 1, member_depth, result);
                return;
            }
        }
    }

    /// An alias captures its initializer's read position, independently of later rebinding.
    fn binding_reference(
        &self,
        node: Node<'tree>,
        depth: usize,
        member_depth: Option<usize>,
        result: &mut BTreeSet<ModuleIdentity>,
    ) -> Option<Node<'tree>> {
        let key = self.key(node, crate::typescript::node_text(node, self.source));
        if let Some(object) = self.effects.imports.get(&key) {
            result.extend(object.identities.iter().cloned());
        }
        if self.replacement_references(node, &key, depth, member_depth, result) {
            return None;
        }
        if let Some(Some(Binding {
            origin: Origin::Initializer(value),
            ..
        })) = self.bindings.get(&key)
        {
            if value.end_byte() <= node.start_byte() || !straight_line(node) {
                return Some(*value);
            }
        }
        None
    }

    /// Conditional or deferred rebindings include every reachable alternative.
    fn replacement_references(
        &self,
        node: Node<'tree>,
        key: &Key,
        depth: usize,
        member_depth: Option<usize>,
        result: &mut BTreeSet<ModuleIdentity>,
    ) -> bool {
        let assignments = self.effects.assignments.get(key);
        let ordered = straight_line(node)
            && assignments.is_none_or(|values| {
                values
                    .iter()
                    .all(|(assignment, _)| straight_line(*assignment))
            });
        if ordered {
            if let Some((_, value)) = assignments
                .into_iter()
                .flatten()
                .rev()
                .find(|(assignment, _)| assignment.end_byte() <= node.start_byte())
            {
                self.module_references(*value, depth + 1, member_depth, result);
                return true;
            }
        } else {
            for (_, value) in assignments.into_iter().flatten() {
                self.module_references(*value, depth + 1, member_depth, result);
            }
        }
        false
    }
}
