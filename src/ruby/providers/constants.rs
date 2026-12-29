//! Inert constant statements within the existing closed-suite load proof.

use super::{constant, mixins, qualified, Graph, Node};
use crate::ruby::{descendants, load_phase};
use std::collections::{BTreeMap, BTreeSet};

/// Only complete eager statements can extend the closed-load allowlist.
pub(super) fn candidate(node: Node<'_>, source: &str) -> bool {
    statement_shape(node, source)
        && node.parent().is_some_and(|parent| {
            parent.kind() == "program"
                || (parent.kind() == "body_statement"
                    && parent
                        .parent()
                        .is_some_and(|owner| matches!(owner.kind(), "class" | "module")))
        })
        && lexical_scope(node)
}

type Namespaces<'graph, 'tree> = BTreeMap<&'graph str, (usize, Node<'tree>)>;

/// Only scalar/reference syntax and the finite core constructor can become value candidates.
fn statement_shape(node: Node<'_>, source: &str) -> bool {
    match node.kind() {
        "constant" | "scope_resolution" => true,
        "assignment" => node
            .child_by_field_name("left")
            .filter(|left| left.kind() == "constant")
            .zip(node.child_by_field_name("right"))
            .is_some_and(|(_, value)| {
                load_phase::literal_candidate(value)
                    || matches!(value.kind(), "constant" | "scope_resolution")
                    || load_phase::version_candidate(node, source).is_some()
            }),
        _ => false, // fail-closed: only constant statement shapes can acquire these facts.
    }
}

impl<'a> Graph<'a> {
    /// Rejects already-open load shapes before optional constant metadata can consume a budget.
    pub(super) fn constant_shapes_closed(&self, superclasses: &[BTreeSet<usize>]) -> bool {
        self.units.iter().enumerate().all(|(unit, input)| {
            load_phase::closed_candidates(
                input.tree.root_node(),
                &input.source,
                Some(&superclasses[unit]),
                &|node| mixins::candidate_mixin_call(node, &input.source),
                &|node| {
                    candidate(node, &input.source)
                        && self.inert_constant_value(node, unit).is_some_and(|value| {
                            load_phase::literal(value)
                                || constant(value, &input.source).is_some()
                                || load_phase::version_constructor(node, &input.source)
                        })
                },
            )
        })
    }

    /// Records reads only after their unique declaration is available at this load point.
    pub(super) fn load_constants(&self) -> Option<Vec<BTreeSet<usize>>> {
        let mut result = vec![BTreeSet::new(); self.units.len()];
        if self.constant_statements().next().is_none() {
            return Some(result);
        }
        let namespaces = self.constant_namespaces()?;
        for (unit, node, value) in self.constant_statements() {
            if load_phase::literal(value)
                || load_phase::version_constructor(node, &self.units[unit].source)
                || self
                    .reference(value, unit)
                    .is_some_and(|key| self.load_constant_available(&key, value, unit, &namespaces))
            {
                if !self.admit_shadow_entries(1) {
                    return None;
                }
                // Only statements are inert; assignment RHS references still expose their owner.
                result[unit].insert(node.start_byte());
            }
        }
        (!self.budget_exhausted()).then_some(result)
    }

    /// Shares the cheap eager-shape filter without retaining another candidate index.
    fn constant_statements(&self) -> impl Iterator<Item = (usize, Node<'a>, Node<'a>)> + '_ {
        self.units
            .iter()
            .enumerate()
            .flat_map(move |(unit, input)| {
                descendants(input.tree.root_node())
                    .into_iter()
                    .filter(|node| candidate(*node, &input.source))
                    .filter_map(move |node| {
                        self.inert_constant_value(node, unit)
                            .map(|value| (unit, node, value))
                    })
            })
    }

    /// Index eager simple declarations without adding a second namespace resolver.
    fn constant_namespaces(&self) -> Option<Namespaces<'_, 'a>> {
        let mut namespaces = Namespaces::new();
        for (unit, input) in self.units.iter().enumerate() {
            for (node, name) in mixins::eager_declarations(input.tree.root_node())
                .filter_map(|(_, node)| node.child_by_field_name("name").map(|name| (node, name)))
                .filter(|(node, _)| lexical_scope(*node))
                .filter(|(_, name)| name.kind() == "constant")
            {
                let spelling = qualified(name, &input.source)?;
                let (key, _) = self.namespaces.get_key_value(&spelling)?;
                if self.charge_proof_work(key.len()) || !self.admit_shadow_entries(1) {
                    return None;
                }
                namespaces.insert(key.as_str(), (unit, node));
            }
        }
        Some(namespaces)
    }

    /// Restrict writes to unique, unprotected plain bindings; a value is proved separately.
    fn inert_constant_value<'n>(&self, node: Node<'n>, unit: usize) -> Option<Node<'n>> {
        if node.kind() != "assignment" {
            return Some(node);
        }
        let left = node.child_by_field_name("left")?;
        let key = qualified(left, &self.units[unit].source)?;
        (left.kind() == "constant"
            && load_phase::fresh_path(&key, false)
            && !self.namespaces.contains_key(&key)
            && self
                .definitions
                .get(&key)
                .is_some_and(|defs| defs.len() == 1))
        .then(|| node.child_by_field_name("right"))
        .flatten()
    }

    /// Prefixes must be actual namespaces, never scalar values, aliases or inherited members.
    fn load_constant_available(
        &self,
        key: &str,
        node: Node<'_>,
        unit: usize,
        namespaces: &Namespaces<'_, '_>,
    ) -> bool {
        if self.charge_proof_work(key.len())
            || !load_phase::fresh_path(key, false)
            || !self.constant_lookup_supported(node, unit, key)
        {
            return false;
        }
        let position = self.position(unit, node, false);
        for (end, _) in key.match_indices("::") {
            if !self.load_namespace_available(&key[..end], position, namespaces) {
                return false;
            }
        }
        self.load_binding_available(key, position, namespaces)
    }

    /// A value requires completed initialization; namespace creation starts before its body.
    fn load_binding_available(
        &self,
        key: &str,
        position: super::Position,
        namespaces: &Namespaces<'_, '_>,
    ) -> bool {
        if let Some(definitions) = self.definitions.get(key) {
            definitions.first().is_some_and(|definition| {
                definitions.len() == 1
                    && candidate(definition.assignment, &self.units[definition.unit].source)
                    && !self.namespaces.contains_key(key)
                    && self.available(
                        position,
                        self.position(definition.unit, definition.assignment, true),
                        &mut BTreeSet::new(),
                    )
            })
        } else {
            self.load_namespace_available(key, position, namespaces)
        }
    }

    /// A composed ancestor must not silently replace a fallback root constant's namespace.
    fn constant_lookup_supported(&self, node: Node<'_>, unit: usize, key: &str) -> bool {
        let source = &self.units[unit].source;
        if super::text(node, source).starts_with("::")
            || constant(node, source).as_deref() != Some(key)
        {
            return true;
        }
        for body in std::iter::successors(node.parent(), Node::parent)
            .filter(|scope| matches!(scope.kind(), "class" | "module"))
            .filter_map(|scope| scope.child_by_field_name("body"))
        {
            if self.charge_proof_work(body.named_child_count()) {
                return false;
            }
            if crate::ruby::bindings::semantic_children(body)
                .iter()
                .any(|child| mixins::candidate_mixin_call(*child, source))
            {
                return false;
            }
        }
        true
    }

    /// Creating a namespace precedes its body; assigning a value above must finish its RHS first.
    fn load_namespace_available(
        &self,
        key: &str,
        position: super::Position,
        namespaces: &Namespaces<'_, '_>,
    ) -> bool {
        self.namespaces.get(key) == Some(&1)
            && !self.definitions.contains_key(key)
            && namespaces.get(key).is_some_and(|(unit, declaration)| {
                self.available(
                    position,
                    self.position(*unit, *declaration, false),
                    &mut BTreeSet::new(),
                )
            })
    }
}

/// Keep constant lookup within the lexical subset modeled by the existing graph.
fn lexical_scope(node: Node<'_>) -> bool {
    std::iter::successors(node.parent(), Node::parent)
        .enumerate()
        .all(|(depth, scope)| {
            depth < 64
                && match scope.kind() {
                    "program" | "body_statement" => true,
                    "class" | "module" => {
                        scope.child_by_field_name("superclass").is_none()
                            && scope
                                .child_by_field_name("name")
                                .is_some_and(|name| name.kind() == "constant")
                    }
                    _ => false, // fail-closed: inherited, qualified, deferred or conditional lookup is unproved.
                }
        })
}
