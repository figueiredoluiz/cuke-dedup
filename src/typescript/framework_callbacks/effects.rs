//! Module identity, supplier snapshots and mutation positions never grant callback provenance.

use super::{Binding, Bindings, Key, Origin, Value};
use crate::typescript::ast::push_named_children_reverse;
use crate::typescript::module_resolver::{ModuleIdentity, RegistrationOutcome};
use crate::typescript::node_text;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tree_sitter::Node;

mod aliases;

type Identities = Arc<BTreeSet<ModuleIdentity>>;

#[derive(Clone)]
pub(super) struct ModuleObject {
    identities: Identities,
    sources: Identities,
    key: Option<ModuleIdentity>,
}

impl ModuleObject {
    /// Package entrypoints retain both mutable object identity and function-value provenance.
    pub(super) fn package(module: &str) -> Self {
        let key = ModuleIdentity::Package(module.to_owned());
        let identities = Arc::new(BTreeSet::from([key.clone()]));
        Self {
            sources: Arc::clone(&identities),
            identities,
            key: Some(key),
        }
    }

    /// ESM package namespaces keep immutable slots and their initialization suppliers separate.
    pub(super) fn package_namespace(module: &str) -> Self {
        let mut object = Self::package(module);
        let key = ModuleIdentity::PackageNamespace(module.to_owned());
        object.identities = Arc::new(BTreeSet::from([key.clone()]));
        object.key = Some(key);
        object
    }

    /// Default payloads expose possible mutable objects while retaining no registration value.
    pub(super) fn possible_default_value(mut self) -> Self {
        self.identities = Arc::new(
            self.identities
                .iter()
                .chain(self.sources.iter())
                .filter(|identity| {
                    !matches!(
                        identity,
                        ModuleIdentity::Namespace(_) | ModuleIdentity::PackageNamespace(_)
                    )
                })
                .cloned()
                .collect(),
        );
        self
    }

    /// A copied barrel has its own object identity while retaining supplier snapshot evidence.
    pub(super) fn resolved(outcome: &RegistrationOutcome) -> Self {
        Self {
            identities: Arc::clone(&outcome.object_identities),
            sources: Arc::clone(&outcome.authority_sources),
            key: outcome
                .resolution
                .as_ref()
                .and_then(|resolution| resolution.module_path.as_deref())
                .map(|path| ModuleIdentity::Local(Arc::from(path))),
        }
    }
}

#[derive(Default)]
pub(super) struct ModuleEffects<'tree> {
    objects: BTreeMap<usize, ModuleObject>,
    imports: BTreeMap<Key, ModuleObject>,
    named_imports: BTreeMap<Key, ModuleObject>,
    first_load: BTreeMap<ModuleIdentity, usize>,
    assignments: BTreeMap<Key, Vec<(Node<'tree>, Node<'tree>)>>,
    invalidated: BTreeMap<ModuleIdentity, usize>,
    generation: usize,
    work: std::cell::Cell<usize>,
    refused: std::cell::Cell<bool>,
}

impl<'tree> Bindings<'tree, '_> {
    /// Records only definite unconditional loads as proof that copied values already exist.
    pub(super) fn record_module_load(&mut self, node: Node<'tree>, object: ModuleObject) {
        if straight_line(node) {
            self.first_module_load(&object, load_position(node));
        }
        self.effects.objects.insert(node.id(), object);
    }

    /// Static imports initialize before the importing module's ordinary statements.
    pub(super) fn record_module_import(&mut self, node: Node<'_>, key: Key, object: ModuleObject) {
        self.first_module_load(&object, load_position(node));
        self.effects.imports.insert(key, object);
    }

    /// Named imported values capture initialization evidence without exposing their supplier object.
    pub(super) fn record_named_import(&mut self, node: Node<'_>, key: Key, object: ModuleObject) {
        self.first_module_load(&object, load_position(node));
        self.effects.named_imports.insert(key, object);
    }

    /// Keeps the earliest proven load of the same resolved module across distinct specifiers.
    fn first_module_load(&mut self, object: &ModuleObject, at: usize) {
        if let Some(key) = &object.key {
            self.effects
                .first_load
                .entry(key.clone())
                .and_modify(|time| *time = (*time).min(at))
                .or_insert(at);
        }
    }

    /// A module load can mutate a dependency without exporting a callback itself.
    pub(super) fn apply_module_effects(
        &mut self,
        node: Node<'_>,
        effects: &BTreeSet<ModuleIdentity>,
    ) {
        let at = load_position(node);
        self.record_module_effects(effects.iter().cloned(), at);
    }

    /// Earlier events matter even when the set of affected identities stays the same size.
    fn record_module_effects(
        &mut self,
        identities: impl IntoIterator<Item = ModuleIdentity>,
        at: usize,
    ) {
        for identity in identities {
            if self
                .effects
                .invalidated
                .get(&identity)
                .is_none_or(|previous| at < *previous)
            {
                self.effects.invalidated.insert(identity, at);
                self.effects.generation = self.effects.generation.saturating_add(1);
            }
        }
    }

    /// Rebinding values remain separate from property writes and callback evidence.
    pub(super) fn collect_rebindings(&mut self, nodes: &[Node<'tree>]) {
        for node in nodes
            .iter()
            .copied()
            .filter(|node| node.kind() == "assignment_expression")
        {
            if let (Some(left), Some(right)) = (
                node.child_by_field_name("left")
                    .filter(|left| left.kind() == "identifier"),
                node.child_by_field_name("right"),
            ) {
                self.effects
                    .assignments
                    .entry(self.key(left, node_text(left, self.source)))
                    .or_default()
                    .push((node, right));
            }
        }
    }

    /// A property reaches its receiver; rebinding a local cannot mutate its previous object.
    pub(super) fn invalidate_module_write(&mut self, target: Node<'tree>) {
        let mut pending = vec![target];
        while let Some(node) = pending.pop() {
            match (node.kind(), node.child_by_field_name("object")) {
                ("member_expression" | "subscript_expression", Some(object)) => {
                    let identities = self.module_identities(object, Some(1));
                    self.record_module_effects(identities, effect_position(target));
                }
                (
                    "member_expression"
                    | "subscript_expression"
                    | "identifier"
                    | "shorthand_property_identifier_pattern",
                    _,
                ) => {}
                _ => push_named_children_reverse(node, &mut pending), // pattern-ok: patterns can contain property targets.
            }
        }
    }

    /// A module object stored in an unmodeled property can be reached and changed through that slot.
    pub(super) fn invalidate_module_store(&mut self, node: Node<'tree>) {
        let stored = node
            .child_by_field_name("left")
            .filter(|left| matches!(left.kind(), "member_expression" | "subscript_expression"))
            .and_then(|_| node.child_by_field_name("right"));
        if let Some(value) = stored {
            let identities = self.module_identities(value, None);
            self.record_module_effects(identities, effect_position(node));
        }
    }

    /// Explicit value escapes share identity effects with property stores and unknown call arguments.
    pub(super) fn invalidate_module_escape(&mut self, value: Node<'tree>, context: Node<'_>) {
        if matches!(
            context.kind(),
            "return_statement"
                | "yield_expression"
                | "throw_statement"
                | "template_substitution"
                | "export_statement"
                | "arrow_function"
        ) {
            let identities = self.module_identities(value, None);
            self.record_module_effects(identities, effect_position(context));
        }
    }

    /// Invalidates unknown arguments at execution, while preserving a read-only namespace receiver.
    fn invalidate_call_value(&mut self, value: Node<'tree>, at: usize, receiver: bool) {
        let mut identities = self.module_identities(value, None);
        if receiver {
            identities.retain(|identity| {
                !matches!(
                    identity,
                    ModuleIdentity::Namespace(_) | ModuleIdentity::PackageNamespace(_)
                )
            });
        }
        self.record_module_effects(identities, at);
    }

    /// Object slots are checked at use; copied functions are checked at their first definite load.
    fn object_invalidated(&self, object: &ModuleObject, at: usize) -> bool {
        let snapshot = self.snapshot_position(object);
        self.identities_invalidated(&object.identities, at)
            || self.identities_invalidated(&object.sources, snapshot)
    }

    /// Named callable values check both their original slot and suppliers at initialization.
    fn named_import_invalidated(&self, key: &Key) -> bool {
        self.effects.named_imports.get(key).is_some_and(|object| {
            let at = self.snapshot_position(object);
            self.identities_invalidated(&object.identities, at)
                || self.identities_invalidated(&object.sources, at)
        })
    }

    /// A missing definite snapshot cannot be treated as an early successful copy.
    fn snapshot_position(&self, object: &ModuleObject) -> usize {
        object
            .key
            .as_ref()
            .and_then(|key| self.effects.first_load.get(key))
            .copied()
            .unwrap_or(usize::MAX)
    }

    /// Ordered unknown loads affect module identities; exhausted proof invalidates all provenance.
    fn identities_invalidated(&self, identities: &BTreeSet<ModuleIdentity>, at: usize) -> bool {
        self.effects.refused.get()
            || (!identities.is_empty()
                && self
                    .effects
                    .invalidated
                    .get(&ModuleIdentity::Unknown)
                    .is_some_and(|time| *time <= at))
            || identities.iter().any(|identity| {
                self.effects
                    .invalidated
                    .get(identity)
                    .is_some_and(|time| *time <= at)
            })
    }

    /// Checks an actual require receiver without turning identity-only loads into callback values.
    pub(super) fn module_load_invalidated(&self, node: Node<'_>) -> bool {
        self.effects
            .objects
            .get(&node.id())
            .is_some_and(|object| self.object_invalidated(object, lookup_position(node)))
    }

    /// Imports and initializer aliases use the same mutable-object check at their read position.
    pub(super) fn module_binding_invalidated(
        &self,
        node: Node<'tree>,
        key: &Key,
        value: &Value,
    ) -> bool {
        if self.effects.refused.get() {
            return true;
        }
        if self.effects.invalidated.is_empty() {
            return false;
        }
        let at = lookup_position(node);
        if matches!(value, Value::Export(_) | Value::Fallback(_)) {
            return self.named_import_invalidated(key)
                || self
                    .effects
                    .invalidated
                    .get(&ModuleIdentity::Unknown)
                    .is_some_and(|time| *time <= at);
        }
        self.effects
            .imports
            .get(key)
            .is_some_and(|object| self.object_invalidated(object, at))
            || self.identities_invalidated(&self.module_identities(node, None), at)
    }

    /// Collects object identities separately from the packages supplying copied function values.
    fn module_identities(
        &self,
        node: Node<'tree>,
        member_depth: Option<usize>,
    ) -> BTreeSet<ModuleIdentity> {
        let mut result = BTreeSet::new();
        self.module_references(node, 0, member_depth, &mut result);
        result
    }

    /// Bounds alias work before following parsed values or publishing any partial proof.
    fn module_references(
        &self,
        node: Node<'tree>,
        depth: usize,
        member_depth: Option<usize>,
        result: &mut BTreeSet<ModuleIdentity>,
    ) {
        if depth > 32 || !self.module_work_available() {
            self.effects.refused.set(true);
            result.insert(ModuleIdentity::Unknown);
        } else if member_depth.is_none()
            && matches!(
                self.value(node, 0, true),
                Some(Value::Export(_) | Value::Fallback(_))
            )
        {
            // A copied callable value does not expose the object holding its original slot.
        } else if let Some(object) = self.effects.objects.get(&node.id()) {
            result.extend(object.identities.iter().cloned());
        } else {
            self.module_reference_kind(node, depth, member_depth, result);
        }
    }

    /// Charges every identity lookup and transparent alias hop against the same source allowance.
    fn module_work_available(&self) -> bool {
        let work = self.effects.work.get().saturating_add(1);
        self.effects.work.set(work);
        let available = work <= self.source.len().saturating_mul(8).max(1024);
        if !available {
            self.effects.refused.set(true);
        }
        available
    }

    /// Own-property writes do not reach spread sources; deeper writes and escapes can.
    fn module_reference_kind(
        &self,
        node: Node<'tree>,
        depth: usize,
        member_depth: Option<usize>,
        result: &mut BTreeSet<ModuleIdentity>,
    ) {
        match (node.kind(), node.child_by_field_name("object")) {
            ("identifier" | "shorthand_property_identifier", _) => {
                self.binding_references(node, depth, member_depth, result)
            }
            ("member_expression" | "subscript_expression", Some(object)) => {
                self.module_references(
                    object,
                    depth + 1,
                    member_depth.map(|value| value + 1),
                    result,
                );
            }
            ("object" | "array", _) if member_depth == Some(1) => {}
            ("call_expression" | "member_expression" | "subscript_expression", _) => {} // fail-closed: missing receivers and arbitrary returns cannot prove identity.
            _ => self.value_references(node, depth, member_depth, result),
        }
    }

    /// Object effects traverse spreads, unlike ordinary registration-value extraction.
    fn value_references(
        &self,
        node: Node<'tree>,
        depth: usize,
        member_depth: Option<usize>,
        result: &mut BTreeSet<ModuleIdentity>,
    ) {
        let mut values = Vec::new();
        if node.kind() == "spread_element" {
            values.extend(node.named_child(0));
        } else {
            crate::typescript::push_value_positions(node, self.source, &mut values);
        }
        for value in values {
            self.module_references(
                value,
                depth + 1,
                member_depth.map(|value| value.saturating_sub(1).max(1)),
                result,
            );
        }
    }

    /// Losing a callee's authority exposes its arguments in a bounded monotone closure.
    pub(super) fn close_module_escapes(&mut self, nodes: &[Node<'tree>]) {
        let mut pending: Vec<_> = nodes
            .iter()
            .copied()
            .filter(|node| matches!(node.kind(), "call_expression" | "new_expression"))
            .collect();
        for _ in 0..32 {
            let before = self.effects.generation;
            pending.retain(|call| self.call_keeps_arguments(*call));
            if before == self.effects.generation {
                return;
            }
        }
        self.record_module_effects([ModuleIdentity::Unknown], 0); // fail-closed: exhausted closure removes authority.
    }

    /// Only a still-proven framework callee may retain argument authority.
    fn call_keeps_arguments(&mut self, call: Node<'tree>) -> bool {
        let known = call
            .child_by_field_name("function")
            .and_then(|function| self.value(function, 0, false));
        let non_registration = known.as_ref().is_some_and(Value::is_non_registration);
        if !non_registration
            && matches!(
                known,
                Some(Value::Export(_) | Value::Fallback(_) | Value::Scenario(_))
            )
        {
            return true;
        }
        let at = effect_position(call);
        if let Some(function) = call
            .child_by_field_name("function")
            .filter(|_| !non_registration)
        {
            if !self.inert_call(function) {
                if let Some(object) = function.child_by_field_name("object") {
                    self.invalidate_call_value(object, at, true);
                }
            }
        }
        if let Some(arguments) = call.child_by_field_name("arguments") {
            for argument in arguments.named_children(&mut arguments.walk()) {
                self.invalidate_call_value(argument, at, false);
            }
        }
        false
    }
}

/// An uncertain execution can happen before any proven use.
fn effect_position(node: Node<'_>) -> usize {
    if straight_line(node) {
        node.end_byte()
    } else {
        0
    }
}

/// Deferred lookups cannot assume a namespace remained unchanged after its source definition.
fn lookup_position(node: Node<'_>) -> usize {
    if straight_line(node) {
        node.start_byte()
    } else {
        usize::MAX
    }
}

/// Only unconditional module execution proves when a load or rebinding happens.
fn straight_line(mut node: Node<'_>) -> bool {
    while let Some(parent) = node.parent() {
        if !matches!(
            parent.kind(),
            "program"
                | "expression_statement"
                | "assignment_expression"
                | "variable_declarator"
                | "lexical_declaration"
                | "variable_declaration"
                | "member_expression"
                | "subscript_expression"
                | "parenthesized_expression"
                | "arguments"
                | "call_expression"
                | "new_expression"
                | "object"
                | "array"
                | "pair"
                | "spread_element"
        ) {
            return false;
        }
        node = parent;
    }
    true
}

/// Static ESM loads are hoisted, while import-equals follows ordinary CommonJS execution order.
fn load_position(node: Node<'_>) -> usize {
    if node.kind() == "import_statement" && !crate::typescript::ast::import_requires_loader(node) {
        0
    } else {
        effect_position(node)
    }
}
