//! Ordered CommonJS writes, kept separate from immutable ESM export facts.

use super::{
    call_member, collect_augmented_commonjs_export_assignment, collect_commonjs_export_assignment,
    collect_object_assign_exports, commonjs_export_target, export_position,
    is_export_object_argument, mark_export_object_exposure, node_text, CommonjsExportTarget,
    ExportFacts, ExportPosition, ExportScope, ExportValue, Reexport,
};
use std::collections::BTreeSet;
use tree_sitter::Node;

pub(super) struct OrderedExports {
    facts: ExportFacts,
    native: bool,
    exports_attached: bool,
    uncertain: bool,
    runtime_names: BTreeSet<String>,
    may_alias_dependencies: bool,
    mutable_record: bool,
}

impl OrderedExports {
    /// Starts with `exports` and `module.exports` naming the same fresh object.
    pub(super) fn new(scope: &ExportScope<'_>) -> Self {
        Self {
            facts: ExportFacts::default(),
            native: scope.native_commonjs(),
            exports_attached: true,
            uncertain: !scope.native_commonjs() || scope.has_module_effects(),
            runtime_names: BTreeSet::new(),
            may_alias_dependencies: !scope.native_commonjs(),
            mutable_record: false,
        }
    }

    /// Visits runtime nodes in source order; unsupported references cannot retain authority.
    pub(super) fn observe<'tree>(
        &mut self,
        node: Node<'tree>,
        source: &'tree [u8],
        scope: &ExportScope<'tree>,
    ) {
        if !self.native {
            return;
        }
        match node.kind() {
            "assignment_expression" => self.assignment(node, source, scope),
            "augmented_assignment_expression" => {
                collect_augmented_commonjs_export_assignment(node, source, &mut self.facts);
                self.uncertain |= self.facts.incomplete;
            }
            "call_expression" | "new_expression" => self.call(node, source, scope),
            "identifier" if matches!(node_text(node, source), "module" | "exports") => {
                self.uncertain |= !modeled_reference(node, source);
            }
            _ => {} // pattern-ok: only module-record effects contribute export facts.
        }
    }

    /// Applies replacement before recording the new value, preserving earlier load dependencies.
    fn assignment<'tree>(
        &mut self,
        node: Node<'tree>,
        source: &'tree [u8],
        scope: &ExportScope<'tree>,
    ) {
        let Some((left, target)) = node
            .child_by_field_name("left")
            .and_then(|left| commonjs_export_target(left, source).map(|target| (left, target)))
        else {
            return; // fail-closed: malformed or unrelated targets supply no export edge.
        };
        self.mutable_record = true;
        if !matches!(export_position(node), ExportPosition::ModuleBody) {
            collect_commonjs_export_assignment(node, source, scope, &mut self.facts);
            self.uncertain |= self.facts.incomplete;
            return;
        }
        match target {
            CommonjsExportTarget::All => self.replace_object(node, source, scope),
            CommonjsExportTarget::Named(name) => {
                if !self.exports_attached && targets_exports_alias(left, source) {
                    return;
                }
                self.invalidate_forwarded_object();
                self.replace_property(node, name, source, scope);
            }
            CommonjsExportTarget::Opaque => {
                self.invalidate_forwarded_object();
                self.uncertain = true;
            }
        }
        collect_commonjs_export_assignment(node, source, scope, &mut self.facts);
        self.uncertain |= self.facts.incomplete;
    }

    /// Replacing the module record detaches the original alias but preserves prior load effects.
    fn replace_object<'tree>(
        &mut self,
        node: Node<'tree>,
        source: &'tree [u8],
        scope: &ExportScope<'tree>,
    ) {
        keep_dependencies(&mut self.facts, false);
        self.runtime_names.clear();
        self.exports_attached = false;
        self.may_alias_dependencies = node
            .child_by_field_name("right")
            .is_some_and(|right| matches!(scope.classify(right, source), ExportValue::Opaque));
    }

    /// An own-property replacement masks earlier copied exports at that name.
    fn replace_property<'tree>(
        &mut self,
        node: Node<'tree>,
        name: &str,
        source: &'tree [u8],
        scope: &ExportScope<'tree>,
    ) {
        remove_name(&mut self.facts, name);
        self.runtime_names.remove(name);
        if node
            .child_by_field_name("right")
            .is_some_and(|right| scope.is_inert(right, source))
        {
            self.runtime_names.insert(name.to_owned());
        }
    }

    /// A shared object's destructive write remains observable even after its module record detaches.
    fn invalidate_forwarded_object(&mut self) {
        for edge in &mut self.facts.reexports {
            if edge.object_forward {
                edge.effectful = true;
                self.uncertain = true;
            }
        }
    }

    /// Only the existing direct Object.assign export merge has a modeled mutation contract.
    fn call<'tree>(&mut self, node: Node<'tree>, source: &'tree [u8], scope: &ExportScope<'tree>) {
        mark_export_object_exposure(node, source, &mut self.facts);
        let modeled = call_member(node, source) == Some(("Object", "assign"))
            && node
                .child_by_field_name("arguments")
                .and_then(|arguments| arguments.named_child(0))
                .is_some_and(|target| {
                    matches!(
                        commonjs_export_target(target, source),
                        Some(CommonjsExportTarget::All)
                    )
                });
        self.mutable_record |= modeled;
        if modeled && !known_framework_copy(node, source, scope) {
            self.invalidate_forwarded_object();
        }
        collect_object_assign_exports(node, source, scope, &mut self.facts);
        if !modeled
            && node
                .child_by_field_name("arguments")
                .is_some_and(|arguments| {
                    arguments
                        .named_children(&mut arguments.walk())
                        .any(|argument| is_export_object_argument(argument, source))
                })
        {
            self.invalidate_forwarded_object();
            self.uncertain = true;
        }
        self.uncertain |= self.facts.incomplete;
    }

    /// Runtime CommonJS writes prevent treating a mixed source's exports as immutable ESM slots.
    pub(super) fn mutable_record(&self) -> bool {
        self.mutable_record
    }

    /// Publishes final capabilities only after the complete module has passed the uncertainty check.
    pub(super) fn finish(
        mut self,
        esm: &mut ExportFacts,
        scope: &ExportScope<'_>,
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let mixed = !esm.explicit_runtime_names.is_empty() || !esm.reexports.is_empty();
        self.uncertain |= self
            .facts
            .direct_export_names
            .iter()
            .any(|name| scope.binding_reassigned(&name.local));
        if self.uncertain {
            self.refuse_authority(scope);
        } else if !mixed {
            for edge in &mut self.facts.reexports {
                edge.omission_stable = !edge.star && !edge.specifiers.is_empty();
            }
        }
        for edge in &mut self.facts.reexports {
            edge.ordered_copy = true;
        }
        esm.direct_export_names
            .extend(self.facts.direct_export_names);
        esm.reexports.extend(self.facts.reexports);
        esm.star_omission_uncertain |= self.facts.star_omission_uncertain;
        esm.incomplete |= self.facts.incomplete;
        (self.runtime_names, self.facts.explicit_runtime_names)
    }
    /// Refusal drops callable exports while preserving dependency identities and load effects.
    fn refuse_authority(&mut self, scope: &ExportScope<'_>) {
        self.facts.incomplete |= !self.facts.direct_export_names.is_empty()
            || self
                .facts
                .reexports
                .iter()
                .any(|edge| edge.star || !edge.specifiers.is_empty());
        keep_dependencies(&mut self.facts, true);
        if self.may_alias_dependencies || scope.has_module_effects() {
            self.facts
                .reexports
                .extend(
                    scope
                        .module_dependencies()
                        .iter()
                        .map(|(module, mode)| Reexport {
                            mode: *mode,
                            module: module.clone(),
                            specifiers: Vec::new(),
                            star: false,
                            omission_stable: false,
                            object_forward: self.may_alias_dependencies,
                            effectful: scope.has_module_effects(),
                            ..Reexport::default()
                        }),
                );
        }
    }
}

/// Removes the replaced property's authority from prior named and copied exports.
pub(super) fn remove_name(facts: &mut ExportFacts, name: &str) {
    facts.explicit_runtime_names.remove(name);
    facts
        .direct_export_names
        .retain(|entry| entry.exported != name);
    for edge in &mut facts.reexports {
        if edge.star {
            edge.excluded_names.insert(name.to_owned());
        }
        edge.specifiers.retain(|(_, exported)| exported != name);
    }
}

/// A replaced export no longer supplies bindings, but its module load still executes.
fn keep_dependencies(facts: &mut ExportFacts, preserve_identity: bool) {
    facts.explicit_runtime_names.clear();
    facts.direct_export_names.clear();
    for edge in &mut facts.reexports {
        edge.object_forward &= preserve_identity;
        edge.star = false;
        edge.specifiers.clear();
        edge.omission_stable = false;
        edge.excluded_names.clear();
    }
}

/// Distinguishes the original `exports` alias from the module's current exported object.
fn targets_exports_alias(left: Node<'_>, source: &[u8]) -> bool {
    left.child_by_field_name("object").is_some_and(|object| {
        object.kind() == "identifier" && node_text(object, source) == "exports"
    })
}

/// Module objects may appear only in a direct write or the modeled merge target.
fn modeled_reference(mut node: Node<'_>, source: &[u8]) -> bool {
    while let Some(parent) = node.parent().filter(|parent| {
        matches!(parent.kind(), "member_expression" | "subscript_expression")
            && parent
                .child_by_field_name("object")
                .is_some_and(|object| object.id() == node.id())
    }) {
        node = parent;
    }
    node.parent().is_some_and(|parent| {
        if parent.kind() == "assignment_expression" {
            return parent
                .child_by_field_name("left")
                .is_some_and(|left| left.id() == node.id());
        }
        parent.kind() == "arguments"
            && parent
                .named_child(0)
                .is_some_and(|first| first.id() == node.id())
            && parent
                .parent()
                .is_some_and(|call| call_member(call, source) == Some(("Object", "assign")))
    })
}

/// A pure framework copy into a shared callback-free object preserves the modeled augmentation.
fn known_framework_copy<'tree>(
    node: Node<'tree>,
    source: &'tree [u8],
    scope: &ExportScope<'tree>,
) -> bool {
    node.child_by_field_name("arguments").is_some_and(|arguments| {
        arguments.named_children(&mut arguments.walk()).skip(1).all(|value| {
            matches!(scope.classify(value, source), ExportValue::Module(module) if super::is_supported_module(module))
        })
    })
}
