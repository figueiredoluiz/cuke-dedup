//! Lexical provenance for callback-scoped Jest steps and the Vitest plugin's exports.
//!
//! A spelling never confers trust. Imports, immutable aliases and parameters of proven
//! synchronous framework callbacks are the only origins; writes invalidate the binding.

use super::assertions::{
    collect_binding_names, is_local_scope, nearest_function_scope, BindingScopes, FileScopes,
    ScopeParents,
};
use super::ast::{
    import_has_runtime_bindings, import_has_runtime_module_reference, import_requires_loader,
    import_statement_module, is_const_declaration, push_named_children_reverse,
};
use super::frameworks::{
    callback_model, export, is_supported_module, may_name_registration,
    registration_exports_for_module, RegistrationExport, RegistrationExportKind,
    RegistrationExports,
};
use super::module_resolver::{require_specifier, RegistrationResolver, ResolutionResourceLimit};
use super::project_resolution::ModuleMode;

mod effects;
use super::node_text;
use super::registrations::{
    for_each_import_binding, registration_arguments, registration_callee,
    unwrap_registration_callee, ImportBinding, ModuleRequest, RegistrationCallee,
    UnresolvedModuleReason,
};
use crate::model::Framework;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use tree_sitter::Node;

type Key = (usize, String);
type Registration = (String, String, Framework);

#[derive(Default)]
pub(super) struct FrameworkCalls {
    pub(super) omissions: BTreeMap<ModuleRequest, UnresolvedModuleReason>,
    pub(super) attributed_inline: BTreeMap<usize, String>,
    pub(super) redundant_inline: BTreeSet<usize>,
    registrations: BTreeMap<usize, Registration>,
    pub(super) handled: BTreeSet<usize>,
    pub(super) incomplete: BTreeSet<usize>,
    pub(super) inert: BTreeSet<usize>,
}

impl FrameworkCalls {
    /// Preserve failures from bare imports and inline requires without repeating binding diagnostics.
    fn record_omission(
        &mut self,
        registrations: &super::registrations::RegistrationNames,
        node: Node<'_>,
        module: &str,
        reason: Option<String>,
    ) {
        if let Some(reason) = reason {
            let request = (module.to_owned(), ModuleMode::for_reference(node));
            if registrations.unresolved_reasons.contains_key(&request) {
                return;
            }
            self.omissions
                .entry(request)
                .or_insert(UnresolvedModuleReason {
                    reason,
                    row: node.start_position().row,
                    byte_offset: node.start_byte(),
                    byte_column: node.start_position().column,
                });
        }
    }

    /// Returns the proven registration attributed to this callee's source offset, if any.
    pub(super) fn registration(&self, callee: Node<'_>) -> Option<Registration> {
        self.registrations.get(&callee.start_byte()).cloned()
    }
}

/// Identifies frameworks whose calls require the callback-aware provenance model.
pub(super) fn uses_callbacks(framework: Framework) -> bool {
    callback_model(framework).is_some()
}

/// Whether `framework` supports a CommonJS `require` of its entrypoint.
fn supports_commonjs(framework: Framework) -> bool {
    callback_model(framework).is_some_and(|model| model.commonjs)
}

#[derive(Clone)]
enum Value {
    Export(RegistrationExport),
    Fallback(RegistrationExport),
    Namespace(RegistrationExports),
    /// The scenario function a framework's feature export passes to its callback.
    Scenario(Framework),
    /// The steps object a framework's scenario callback receives.
    Steps(Framework),
    /// Framework-derived or depth-limited value whose callable origin remains unproved.
    Unknown,
}

impl Value {
    /// Non-registration provenance survives aliases but grants no execution or assertion trust.
    fn is_non_registration(&self) -> bool {
        matches!(self, Self::Export(export) if export.kind == RegistrationExportKind::NonRegistration)
    }

    /// Resolves a known namespace, scenario modifier or step property without inventing unknown exports.
    fn property(self, name: &str) -> Option<Self> {
        match self {
            Self::Namespace(exports) => exports.get(name).cloned().map(Self::Export),
            Self::Scenario(framework)
                if callback_model(framework)
                    .is_some_and(|model| model.scenario_modifiers.contains(&name)) =>
            {
                Some(Self::Scenario(framework))
            }
            Self::Steps(framework) => callback_model(framework)?
                .steps
                .iter()
                .find(|(step, _)| *step == name)
                .map(|&(step, kind)| Self::Export(export(step, kind, framework))),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum Origin<'tree> {
    Imported(Value),
    Required(Node<'tree>, Value),
    Initializer(Node<'tree>),
    Parameter(Node<'tree>),
    Forwarded(Node<'tree>),
}

struct Binding<'tree> {
    origin: Origin<'tree>,
    properties: Vec<String>,
    certain: bool,
}

struct Bindings<'tree, 'source> {
    root: usize,
    source: &'source [u8],
    scopes: &'source BindingScopes,
    parents: &'source ScopeParents,
    enclosing: BTreeMap<usize, usize>,
    bindings: BTreeMap<Key, Option<Binding<'tree>>>,
    writes: BTreeSet<Key>,
    requires: BTreeMap<usize, Value>,
    effects: effects::ModuleEffects<'tree>,
    registrations: &'source super::registrations::RegistrationNames,
    forwarded_targets: BTreeSet<usize>,
}

impl<'tree> Bindings<'tree, '_> {
    /// Records a declaration's shadow, retaining only a proven synchronous registration forwarder as its origin.
    fn shadow_declaration(&mut self, node: Node<'tree>, root: Node<'tree>) {
        if let Some(name) = node.child_by_field_name("name") {
            let key = self.key(node.parent().unwrap_or(root), node_text(name, self.source));
            let target = (node.kind() == "function_declaration"
                && !node
                    .children(&mut node.walk())
                    .any(|child| child.kind() == "async"))
            .then(|| {
                super::registrations::forwarded_callee(
                    node.child_by_field_name("body")?,
                    node_text(name, self.source),
                    &super::registrations::plain_parameter_names(
                        node.child_by_field_name("parameters")?,
                        self.source,
                    )?,
                    self.source,
                )
            })
            .flatten();
            self.forwarded_targets
                .extend(target.map(|target| target.start_byte()));
            let binding = target.map(|target| Binding {
                origin: Origin::Forwarded(target),
                properties: Vec::new(),
                certain: true,
            });
            self.bindings
                .entry(key)
                .and_modify(|binding| *binding = None)
                .or_insert(binding);
        }
    }

    /// Checks that lexical declarations and, unless ignored, writes leave `require` available at this node.
    fn loader_available(&self, node: Node<'_>, ignore_writes: bool) -> bool {
        let key = self.key(node, "require");
        !self.bindings.contains_key(&key)
            && (ignore_writes || !self.writes.contains(&key))
            && !self
                .scopes
                .get(&key.0)
                .is_some_and(|names| names.contains("require"))
    }

    /// Resolves a name to its nearest indexed lexical binding or the module root.
    fn key(&self, node: Node<'_>, name: &str) -> Key {
        let mut scope = self.enclosing[&node.id()];
        while scope != self.root {
            if self
                .scopes
                .get(&scope)
                .is_some_and(|names| names.contains(name))
            {
                break;
            }
            scope = self.parents[&scope];
        }
        (scope, name.to_owned())
    }

    /// Records binding origins and destructuring paths, marking unsupported forms and duplicate bindings uncertain.
    fn bind(&mut self, pattern: Node<'tree>, origin: Origin<'tree>, certain: bool) {
        let mut pending = vec![(pattern, Vec::new(), certain)];
        while let Some((pattern, properties, certain)) = pending.pop() {
            match pattern.kind() {
                "identifier" | "shorthand_property_identifier_pattern" => {
                    let key = self.key(pattern, node_text(pattern, self.source));
                    let binding = Binding {
                        origin: origin.clone(),
                        properties,
                        certain,
                    };
                    self.bindings
                        .entry(key)
                        .and_modify(|value| *value = None)
                        .or_insert(Some(binding));
                }
                "required_parameter" => {
                    if let Some(pattern) = pattern.child_by_field_name("pattern") {
                        pending.push((pattern, properties, certain));
                    }
                }
                "object_pattern" => {
                    let mut cursor = pattern.walk();
                    for property in pattern.named_children(&mut cursor) {
                        let (name, target) = match property.kind() {
                            "shorthand_property_identifier_pattern" => (
                                Some(node_text(property, self.source).to_owned()),
                                Some(property),
                            ),
                            "pair_pattern" => (
                                property.child_by_field_name("key").and_then(|key| {
                                    let key = if key.kind() == "computed_property_name" {
                                        key.named_child(0)?
                                    } else {
                                        key
                                    };
                                    if key.kind() == "property_identifier" {
                                        Some(node_text(key, self.source).to_owned())
                                    } else {
                                        super::matcher::static_string_key(key, self.source)
                                    }
                                }),
                                property.child_by_field_name("value"),
                            ),
                            _ => (None, None),
                        };
                        if let (Some(name), Some(target)) = (name, target) {
                            let mut path = properties.clone();
                            path.push(name);
                            pending.push((target, path, certain));
                        } else {
                            pending.push((property, properties.clone(), false));
                        }
                    }
                }
                _ => {
                    let mut names = BTreeSet::new();
                    collect_binding_names(pattern, self.source, &mut names);
                    for name in names {
                        self.bindings.insert(
                            self.key(pattern, &name),
                            Some(Binding {
                                origin: origin.clone(),
                                properties: properties.clone(),
                                certain: false,
                            }),
                        );
                    }
                }
            }
        }
    }

    // Local values supply exclusion evidence only; they never confer framework trust.
    /// Resolves bounded immutable local object aliases as exclusion evidence without granting framework trust.
    fn local_value(&self, node: Node<'tree>, depth: usize) -> Option<Node<'tree>> {
        if depth > 32 {
            return None;
        }
        let node = unwrap_registration_callee(node)?;
        if node.kind() == "object" {
            return Some(node);
        }
        let callee = if node.kind() == "shorthand_property_identifier" {
            RegistrationCallee::Identifier(node_text(node, self.source))
        } else {
            registration_callee(node, self.source)?
        };
        match callee {
            RegistrationCallee::Identifier(name) => {
                let key = self.key(node, name);
                if self.writes.contains(&key) {
                    return None;
                }
                let binding = self.bindings.get(&key)?.as_ref()?;
                let Origin::Initializer(initializer) = binding.origin else {
                    return None;
                };
                if !binding.certain
                    || initializer.end_byte() > node.start_byte()
                    || initializer
                        .parent()
                        .and_then(|n| n.parent())
                        .and_then(|n| n.parent())
                        .is_some_and(|n| n.kind() == "export_statement")
                {
                    return None;
                }
                let mut value = self.local_value(initializer, depth + 1)?;
                for property in &binding.properties {
                    value = self.local_member(value, property)?;
                }
                Some(value)
            }
            RegistrationCallee::Property { object, name } => {
                self.local_member(self.local_value(object, depth + 1)?, &name)
            }
        }
    }

    /// Checks whether a reference resolves to a supported local object value.
    fn local_reference(&self, node: Node<'tree>) -> bool {
        (node.kind() == "shorthand_property_identifier"
            || registration_callee(node, self.source).is_some())
            && self.local_value(node, 0).is_some()
    }

    /// Resolves a static object-literal member, rejecting ambiguous keys, accessors and unsupported members.
    fn local_member(&self, object: Node<'tree>, name: &str) -> Option<Node<'tree>> {
        if object.kind() != "object" {
            return None;
        }
        let mut result = None;
        let mut keys = BTreeSet::new();
        for member in object
            .named_children(&mut object.walk())
            .filter(|n| n.kind() != "comment")
        {
            let (key, value) = match member.kind() {
                "method_definition"
                    if !member
                        .children(&mut member.walk())
                        .any(|n| matches!(n.kind(), "get" | "set")) =>
                {
                    (member.child_by_field_name("name")?, member)
                }
                "pair" => (
                    member.child_by_field_name("key")?,
                    member.child_by_field_name("value")?,
                ),
                _ => return None,
            };
            let key = if key.kind() == "computed_property_name" {
                key.named_child(0)?
            } else {
                key
            };
            let key = if key.kind() == "property_identifier" {
                node_text(key, self.source).to_owned()
            } else {
                super::matcher::static_string_key(key, self.source)?
            };
            if matches!(key.as_str(), "__proto__" | "toString" | "valueOf")
                || !keys.insert(key.clone())
            {
                return None;
            }
            if key == name {
                result = Some(value);
            }
        }
        result.and_then(unwrap_registration_callee)
    }

    /// Recognizes a locally resolved callable with an empty body and parameters that require no modeled initialization.
    fn inert_call(&self, function: Node<'tree>) -> bool {
        let Some(value) = self.local_value(function, 0) else {
            return false;
        };
        if !matches!(
            value.kind(),
            "method_definition" | "arrow_function" | "function_expression" | "generator_function"
        ) {
            return false;
        }
        let Some(body) = value.child_by_field_name("body") else {
            return false;
        };
        if body.kind() != "statement_block"
            || body
                .named_children(&mut body.walk())
                .any(|n| n.kind() != "comment")
        {
            return false;
        }
        let mut parameters: Vec<_> = value
            .child_by_field_name("parameters")
            .into_iter()
            .collect();
        while let Some(parameter) = parameters.pop() {
            if matches!(
                parameter.kind(),
                "assignment_pattern" | "object_pattern" | "array_pattern"
            ) || parameter.child_by_field_name("value").is_some()
            {
                return false;
            }
            push_named_children_reverse(parameter, &mut parameters);
        }
        true
    }

    /// Resolves bounded framework provenance, preserving uncertainty for writes, unsupported properties and uncertain bindings.
    fn value(&self, node: Node<'tree>, depth: usize, ignore_writes: bool) -> Option<Value> {
        if depth > 32 {
            return Some(Value::Unknown);
        }
        let node = unwrap_registration_callee(node)?;
        let callee = if node.kind() == "shorthand_property_identifier" {
            Some(RegistrationCallee::Identifier(node_text(node, self.source)))
        } else {
            registration_callee(node, self.source)
        };
        match callee {
            Some(RegistrationCallee::Identifier(name)) => {
                let key = self.key(node, name);
                if !ignore_writes && self.writes.contains(&key) {
                    return self.value(node, depth + 1, true).map(|_| Value::Unknown);
                }
                if key.0 == self.root {
                    if let Some(export) = self.registrations.fallback_export(name) {
                        return Some(Value::Fallback(export.clone()));
                    }
                }
                let binding = self.bindings.get(&key)?.as_ref()?;
                let mut value = match &binding.origin {
                    Origin::Imported(value) => Some(value.clone()),
                    Origin::Required(import, value) => self
                        .loader_available(*import, ignore_writes)
                        .then(|| value.clone()),
                    Origin::Initializer(value) if value.end_byte() <= node.start_byte() => {
                        self.value(*value, depth + 1, ignore_writes)
                    }
                    Origin::Parameter(callback) => {
                        self.callback_value(*callback, depth + 1, ignore_writes)
                    }
                    Origin::Forwarded(target) => self
                        .value(*target, depth + 1, ignore_writes)
                        .filter(|value| {
                            matches!(value, Value::Unknown)
                                || matches!(value, Value::Export(export) | Value::Fallback(export)
                            if export.kind == RegistrationExportKind::Call)
                        }),
                    _ => None,
                }?;
                if !binding.certain {
                    return Some(Value::Unknown);
                }
                for property in &binding.properties {
                    value = value.property(property).unwrap_or(Value::Unknown);
                }
                if !ignore_writes && self.module_binding_invalidated(node, &key, &value) {
                    value = Value::Unknown;
                }
                Some(value)
            }
            Some(RegistrationCallee::Property { object, name }) => Some(
                self.value(object, depth + 1, ignore_writes)?
                    .property(&name)
                    .unwrap_or(Value::Unknown),
            ),
            None if node.kind() == "subscript_expression" => self
                .value(
                    node.child_by_field_name("object")?,
                    depth + 1,
                    ignore_writes,
                )
                .map(|_| Value::Unknown),
            None if node.kind() == "call_expression" => self
                .loader_available(node, ignore_writes)
                .then(|| self.requires.get(&node.id()).cloned())
                .flatten()
                .map(|value| {
                    if !ignore_writes && self.module_load_invalidated(node) {
                        Value::Unknown
                    } else {
                        value
                    }
                }),
            _ => None,
        }
    }

    /// Resolves the step or scenario value supplied to a proven synchronous second-argument framework callback.
    fn callback_value(
        &self,
        callback: Node<'tree>,
        depth: usize,
        ignore_writes: bool,
    ) -> Option<Value> {
        if !matches!(callback.kind(), "arrow_function" | "function_expression")
            || callback.child_by_field_name("body").is_none()
            || callback
                .children(&mut callback.walk())
                .any(|child| child.kind() == "async")
        {
            return None;
        }
        let arguments = callback
            .parent()
            .filter(|node| node.kind() == "arguments")?;
        let mut cursor = arguments.walk();
        let mut positional = arguments
            .named_children(&mut cursor)
            .filter(|child| child.kind() != "comment");
        if positional.next()?.kind() == "spread_element" || positional.next()?.id() != callback.id()
        {
            return None;
        }
        let call = arguments.parent()?;
        match self.value(
            call.child_by_field_name("function")?,
            depth + 1,
            ignore_writes,
        )? {
            Value::Export(export) if export.kind == RegistrationExportKind::Feature => {
                Some(Value::Scenario(export.framework))
            }
            Value::Scenario(framework) => Some(Value::Steps(framework)),
            _ => None,
        }
    }

    /// Marks written or escaped binding roots and their initializer aliases as untrusted.
    fn invalidate(&mut self, target: Node<'tree>) {
        let mut stack = vec![target];
        while let Some(node) = stack.pop() {
            match node.kind() {
                "identifier"
                | "shorthand_property_identifier_pattern"
                | "shorthand_property_identifier" => {
                    let key = self.key(node, node_text(node, self.source));
                    if self.writes.insert(key.clone()) {
                        if let Some(Some(Binding {
                            origin: Origin::Initializer(value),
                            ..
                        })) = self.bindings.get(&key)
                        {
                            stack.push(*value);
                        }
                    }
                }
                "member_expression" | "subscript_expression" => {
                    stack.extend(node.child_by_field_name("object"))
                }
                "pair_pattern" => stack.extend(node.child_by_field_name("value")),
                "call_expression" | "ambient_declaration" => {}
                _ => push_named_children_reverse(node, &mut stack),
            }
        }
    }
}

/// Finds a direct inline receiver and whether its member has registration evidence.
fn inline_registration_receiver<'tree, 'source>(
    call: Node<'tree>,
    source: &'source [u8],
    scopes: &FileScopes,
) -> Option<(Node<'tree>, &'source str, String, bool)> {
    let RegistrationCallee::Property { object, name } =
        registration_callee(call.child_by_field_name("function")?, source)?
    else {
        return None;
    };
    let module = require_specifier(object, source, &scopes.loader)?;
    if is_supported_module(module) {
        return None;
    }
    let registration_like = may_name_registration(&name)
        || registration_arguments(call)
            .and_then(|arguments| arguments.get(1).copied())
            .and_then(unwrap_registration_callee)
            .is_some_and(|callback| {
                matches!(callback.kind(), "arrow_function" | "function_expression")
            });
    Some((object, module, name.into_owned(), registration_like))
}

/// A const member copy can enable the walker only through actual callback export metadata.
fn inline_callback_alias(
    node: Node<'_>,
    source: &[u8],
    scopes: &FileScopes,
    file: &Path,
    resolver: &mut RegistrationResolver,
) -> Result<bool> {
    if !node.parent().is_some_and(is_const_declaration) {
        return Ok(false);
    }
    let Some(value) = node.child_by_field_name("value") else {
        return Ok(false);
    };
    let Some(RegistrationCallee::Property { object, name }) = registration_callee(value, source)
    else {
        return Ok(false);
    };
    let Some(module) = require_specifier(object, source, &scopes.loader) else {
        return Ok(false);
    };
    let exports = if is_supported_module(module) {
        registration_exports_for_module(module)
    } else {
        resolver
            .registration_exports_for(file, module, ModuleMode::Require)?
            .resolution
            .map(|value| value.exports)
            .unwrap_or_default()
    };
    Ok(exports.get(name.as_ref()).is_some_and(|export| {
        supports_commonjs(export.framework)
            && export.kind != RegistrationExportKind::NonRegistration
    }))
}

/// Selects bindingless runtime imports without changing contextual CommonJS call selection.
fn bare_runtime_import_module<'source>(
    node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source str> {
    (node.kind() == "import_statement"
        && import_has_runtime_module_reference(node)
        && !import_has_runtime_bindings(node))
    .then(|| import_statement_module(node, source))
    .flatten()
}

/// Discovers callback-scoped registrations and incomplete calls after resolving imports, bindings, mutations and escapes.
pub(super) fn discover<'tree>(
    root: Node<'tree>,
    source: &[u8],
    file: &Path,
    resolver: &mut RegistrationResolver,
    registrations: &super::registrations::RegistrationNames,
    file_scopes: &FileScopes,
) -> Result<FrameworkCalls> {
    let callback_framework = registrations.has_callback_framework();
    let mut result = FrameworkCalls::default();
    // Collect only called receivers. Resolving a side effect or an arbitrary
    // property read here would turn unrelated links into missing registrations.
    let mut inline = Vec::new();
    let mut direct_inline = Vec::new();
    let mut has_object = false;
    let mut inline_callbacks = false;
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if let Some(module) =
            bare_runtime_import_module(node, source).filter(|module| !is_supported_module(module))
        {
            let outcome =
                resolver.registration_exports_for(file, module, ModuleMode::for_reference(node))?;
            result.record_omission(registrations, node, module, outcome.reason);
        }
        match node.kind() {
            "ambient_declaration" => continue,
            "object" => has_object = true,
            "variable_declarator" if !callback_framework => {
                inline_callbacks |=
                    inline_callback_alias(node, source, file_scopes, file, resolver)?;
            }
            "call_expression" => {
                if let Some((receiver, module, name, registration_like)) =
                    inline_registration_receiver(node, source, file_scopes)
                {
                    if registration_like {
                        inline.push((receiver, module));
                    }
                    // unreachable: both selectors required these callee fields.
                    let function = node
                        .child_by_field_name("function")
                        .expect("inline call callee");
                    let loader = receiver
                        .child_by_field_name("function")
                        .expect("direct require callee");
                    direct_inline.push((
                        node,
                        receiver,
                        function,
                        loader,
                        module,
                        name,
                        registration_like,
                    ));
                }
            }
            _ => {}
        }
        push_named_children_reverse(node, &mut pending);
    }
    if !callback_framework && !has_object {
        let mut proved_missing = BTreeSet::new();
        // Keep the existing callback-shaped omission probe and its exact named proof together.
        for (_, receiver, function, loader, module, name, _) in
            direct_inline.iter().filter(|entry| entry.6)
        {
            let outcome = resolver.registration_exports_for(file, module, ModuleMode::Require)?;
            inline_callbacks |= outcome
                .resolution
                .as_ref()
                .and_then(|value| value.exports.get(name))
                .is_some_and(|export| {
                    supports_commonjs(export.framework)
                        && export.kind != RegistrationExportKind::NonRegistration
                });
            let proved = outcome.reason.is_some() && outcome.omitted_named.contains(name);
            result.record_omission(registrations, *receiver, module, outcome.reason);
            if proved {
                proved_missing.insert(((*module).to_owned(), name.clone()));
                result
                    .attributed_inline
                    .insert(function.id(), (*module).to_owned());
                result.redundant_inline.insert(loader.id());
            }
        }
        // A named export can be omitted even when this file has no callback-framework
        // evidence. The direct receiver has already passed the shared loader check;
        // attribute only names the resolver proves absent, without enabling extraction.
        let mut globally_limited = false;
        for (_, receiver, function, loader, module, name, _) in
            direct_inline.iter().filter(|entry| !entry.6).cloned()
        {
            if globally_limited {
                if proved_missing.contains(&(module.to_owned(), name)) {
                    result
                        .attributed_inline
                        .insert(function.id(), module.to_owned());
                    result.redundant_inline.insert(loader.id());
                }
                continue;
            }
            let outcome = resolver.registration_exports_for(file, module, ModuleMode::Require)?;
            let proved = outcome.reason.is_some() && outcome.omitted_named.contains(&name);
            if let Some(limit) = outcome.resource_limit {
                result.record_omission(registrations, receiver, module, outcome.reason);
                if limit == ResolutionResourceLimit::Global {
                    globally_limited = true;
                }
                continue;
            }
            if proved {
                result.record_omission(registrations, receiver, module, outcome.reason);
                proved_missing.insert((module.to_owned(), name));
                result
                    .attributed_inline
                    .insert(function.id(), module.to_owned());
                result.redundant_inline.insert(loader.id());
            }
        }
        if !inline_callbacks {
            return Ok(result);
        }
    }
    let inline: BTreeSet<_> = inline.into_iter().map(|(call, _)| call.id()).collect();
    let mut bindings = Bindings {
        root: root.id(),
        source,
        scopes: &file_scopes.bindings,
        parents: &file_scopes.parents,
        enclosing: BTreeMap::new(),
        bindings: BTreeMap::new(),
        writes: BTreeSet::new(),
        requires: BTreeMap::new(),
        effects: effects::ModuleEffects::default(),
        registrations,
        forwarded_targets: BTreeSet::new(),
    };
    let mut nodes = Vec::new();
    let mut pending = vec![(root, root.id())];
    while let Some((node, scope)) = pending.pop() {
        let scope = if is_local_scope(node) {
            node.id()
        } else {
            scope
        };
        bindings.enclosing.insert(node.id(), scope);
        nodes.push(node);
        super::ast::push_named_children_reverse_scoped(node, scope, &mut pending);
    }
    let mut omitted_named_by_module: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in nodes.iter().copied() {
        match node.kind() {
            "import_statement" if import_has_runtime_module_reference(node) => {
                let requires_loader = import_requires_loader(node);
                if requires_loader && !file_scopes.loader.available(node) {
                    continue;
                }
                let Some(module) = import_statement_module(node, source) else {
                    continue;
                };
                let (mut exports, identity) = if is_supported_module(module) {
                    (
                        registration_exports_for_module(module),
                        if requires_loader {
                            effects::ModuleObject::package(module)
                        } else {
                            effects::ModuleObject::package_namespace(module)
                        },
                    )
                } else {
                    let outcome = resolver.registration_exports_for(
                        file,
                        module,
                        ModuleMode::for_reference(node),
                    )?;
                    bindings.apply_module_effects(node, &outcome.effects);
                    let object = effects::ModuleObject::resolved(&outcome);
                    (
                        outcome
                            .resolution
                            .map(|value| value.exports)
                            .unwrap_or_default(),
                        object,
                    )
                };
                if requires_loader {
                    exports.retain(|_, export| supports_commonjs(export.framework));
                }
                bindings.record_module_load(node, identity.clone());
                for_each_import_binding(node, source, |binding| {
                    let (name, value, object) = match binding {
                        ImportBinding::Named { exported, local } => (
                            local,
                            exports
                                .get(exported)
                                .cloned()
                                .filter(|export| uses_callbacks(export.framework))
                                .map(Value::Export),
                            None,
                        ),
                        ImportBinding::Namespace(name) => (
                            name,
                            exports
                                .values()
                                .any(|export| uses_callbacks(export.framework))
                                .then(|| Value::Namespace(exports.clone())),
                            Some(identity.clone()),
                        ),
                        ImportBinding::Default(name) => {
                            (name, None, Some(identity.clone().possible_default_value()))
                        }
                    };
                    if let Some(object) = object {
                        bindings.record_module_import(node, (root.id(), name.to_owned()), object);
                    } else if matches!(value, Some(Value::Export(_))) {
                        bindings.record_named_import(
                            node,
                            (root.id(), name.to_owned()),
                            identity.clone(),
                        );
                    }
                    bindings
                        .bindings
                        .entry((root.id(), name.to_owned()))
                        .and_modify(|binding| *binding = None)
                        .or_insert_with(|| {
                            value.map(|value| Binding {
                                origin: if requires_loader {
                                    Origin::Required(node, value)
                                } else {
                                    Origin::Imported(value)
                                },
                                properties: Vec::new(),
                                certain: true,
                            })
                        });
                });
            }
            "call_expression" => {
                if let Some(module) = require_specifier(node, source, &file_scopes.loader) {
                    let mut exports = if is_supported_module(module) {
                        bindings.record_module_load(node, effects::ModuleObject::package(module));
                        registration_exports_for_module(module)
                    } else {
                        let outcome =
                            resolver.registration_exports_for(file, module, ModuleMode::Require)?;
                        bindings.apply_module_effects(node, &outcome.effects);
                        bindings
                            .record_module_load(node, effects::ModuleObject::resolved(&outcome));
                        if outcome.reason.is_some() {
                            omitted_named_by_module
                                .entry(module.to_owned())
                                .or_default()
                                .extend(outcome.omitted_named);
                        }
                        if outcome.omitted_link
                            || outcome.resource_limit.is_some()
                            || inline.contains(&node.id())
                        {
                            result.record_omission(registrations, node, module, outcome.reason);
                        }
                        outcome
                            .resolution
                            .map(|value| value.exports)
                            .unwrap_or_default()
                    };
                    exports.retain(|_, export| supports_commonjs(export.framework));
                    if !exports.is_empty() {
                        bindings
                            .requires
                            .insert(node.id(), Value::Namespace(exports));
                    }
                }
            }
            "variable_declarator" => {
                if let Some(pattern) = node.child_by_field_name("name") {
                    let mut names = BTreeSet::new();
                    collect_binding_names(pattern, source, &mut names);
                    if let Some(value) = node.child_by_field_name("value") {
                        bindings.bind(
                            pattern,
                            Origin::Initializer(value),
                            node.parent().is_some_and(is_const_declaration),
                        );
                        for name in names {
                            bindings
                                .bindings
                                .entry(bindings.key(pattern, &name))
                                .or_insert(None);
                        }
                        continue;
                    }
                    for name in names {
                        bindings.bindings.insert(bindings.key(pattern, &name), None);
                    }
                }
            }
            "arrow_function"
            | "function_expression"
            | "generator_function"
            | "function_declaration"
            | "generator_function_declaration"
            | "method_definition" => {
                if let Some(parameter) = node.child_by_field_name("parameter").or_else(|| {
                    node.child_by_field_name("parameters")
                        .and_then(|parameters| parameters.named_child(0))
                }) {
                    bindings.bind(parameter, Origin::Parameter(node), true);
                }
                if matches!(
                    node.kind(),
                    "function_declaration" | "generator_function_declaration"
                ) {
                    bindings.shadow_declaration(node, root);
                }
            }
            "class_declaration" | "abstract_class_declaration" | "enum_declaration" => {
                bindings.shadow_declaration(node, root);
            }
            _ => {}
        }
    }
    inline_callbacks |= direct_inline.iter().any(|(_, receiver, _, _, _, name, _)| {
        matches!(bindings.requires.get(&receiver.id()), Some(Value::Namespace(exports))
            if exports.get(name).is_some_and(|export| export.kind != RegistrationExportKind::NonRegistration))
    });
    bindings.collect_rebindings(&nodes);
    for node in nodes.iter().copied() {
        let target = match node.kind() {
            "assignment_expression" | "augmented_assignment_expression" => {
                node.child_by_field_name("left")
            }
            "update_expression" => node.child_by_field_name("argument"),
            "unary_expression"
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|operator| node_text(operator, source) == "delete") =>
            {
                node.child_by_field_name("argument")
            }
            "for_in_statement"
                if super::assertions::loop_binding_keyword(
                    node,
                    node.child_by_field_name("left").unwrap_or(node),
                )
                .is_none() =>
            {
                node.child_by_field_name("left")
            }
            _ => None,
        };
        if let Some(target) = target {
            bindings.invalidate_module_store(node);
            bindings.invalidate_module_write(target);
            bindings.invalidate(target);
        }
    }
    // Unknown code can mutate a framework object handed to it, including through a container.
    // Collect before invalidating so traversal order cannot change which aliases lose trust.
    let mut escaped = Vec::new();
    for node in nodes.iter().copied() {
        let mut values: Vec<_> = match node.kind() {
            "object" | "array" => {
                let mut values = Vec::new();
                super::push_value_positions(node, source, &mut values);
                values
            }
            "assignment_expression" | "augmented_assignment_expression" => {
                node.child_by_field_name("right").into_iter().collect()
            }
            "return_statement"
            | "yield_expression"
            | "throw_statement"
            | "template_substitution" => node.named_children(&mut node.walk()).collect(),
            "export_statement" if super::ast::export_has_runtime_bindings(node) => {
                node.named_children(&mut node.walk()).collect()
            }
            "arrow_function" => node.child_by_field_name("body").into_iter().collect(),
            _ => Vec::new(),
        };
        while let Some(value) = values.pop() {
            bindings.invalidate_module_escape(value, node);
            if bindings.local_reference(value) {
                escaped.push(value);
            } else if matches!(value.kind(), "export_clause" | "export_specifier") {
                push_named_children_reverse(value, &mut values);
            } else {
                super::push_value_positions(value, source, &mut values);
            }
        }
    }
    for call in nodes
        .iter()
        .copied()
        .filter(|node| matches!(node.kind(), "call_expression" | "new_expression"))
    {
        if let Some(function) = call.child_by_field_name("function") {
            if !bindings.inert_call(function) {
                if let Some(RegistrationCallee::Property { object, .. }) =
                    registration_callee(function, source)
                {
                    if bindings.local_reference(object) {
                        escaped.push(object);
                    }
                }
            }
        }
        let known = call
            .child_by_field_name("function")
            .and_then(|function| bindings.value(function, 0, false))
            .filter(|value| !value.is_non_registration());
        if matches!(
            known,
            Some(Value::Export(_) | Value::Fallback(_) | Value::Scenario(_))
        ) {
            continue;
        }
        let mut arguments: Vec<_> = call.child_by_field_name("arguments").into_iter().collect();
        while let Some(argument) = arguments.pop() {
            if let Some(value) = bindings.value(argument, 0, false) {
                if !value.is_non_registration() {
                    escaped.push(argument);
                }
            } else if bindings.local_reference(argument) {
                escaped.push(argument);
            } else if argument.kind() != "call_expression" {
                super::push_value_positions(argument, source, &mut arguments);
            }
        }
    }
    for argument in escaped {
        bindings.invalidate(argument);
    }
    bindings.close_module_escapes(&nodes);
    for call in nodes
        .into_iter()
        .filter(|node| node.kind() == "call_expression")
    {
        let Some(function) = call.child_by_field_name("function") else {
            continue;
        };
        if bindings.inert_call(function) {
            result.inert.insert(function.start_byte());
        }
        let value = bindings.value(function, 0, false);
        if !callback_framework && (!inline_callbacks || matches!(value, Some(Value::Fallback(_)))) {
            continue;
        }
        let non_registration = value.as_ref().is_some_and(Value::is_non_registration);
        let fallback = matches!(&value, Some(Value::Fallback(_)));
        match value {
            Some(Value::Export(export) | Value::Fallback(export))
                if export.kind == RegistrationExportKind::Call =>
            {
                result.handled.insert(function.start_byte());
                if bindings.forwarded_targets.contains(&function.start_byte()) {
                    continue;
                }
                let executes = fallback
                    || !callback_model(export.framework).is_some_and(|model| model.scenario_scoped)
                    || nearest_function_scope(call.parent()).is_some_and(|callback| {
                        matches!(
                            bindings.callback_value(callback, 0, false),
                            Some(Value::Steps(steps)) if steps == export.framework
                        )
                    });
                if executes {
                    result.registrations.insert(
                        function.start_byte(),
                        (
                            node_text(function, source).to_owned(),
                            export.canonical,
                            export.framework,
                        ),
                    );
                } else {
                    result.incomplete.insert(function.start_byte());
                }
            }
            Some(Value::Export(_)) | Some(Value::Scenario(_)) if !non_registration => {
                result.handled.insert(function.start_byte());
                let callback = call.child_by_field_name("arguments").and_then(|arguments| {
                    arguments
                        .named_children(&mut arguments.walk())
                        .filter(|child| child.kind() != "comment")
                        .nth(1)
                });
                if callback
                    .and_then(|callback| bindings.callback_value(callback, 0, false))
                    .is_none()
                {
                    result.incomplete.insert(function.start_byte());
                }
            }
            _ => {
                if non_registration {
                    result.handled.insert(function.start_byte());
                }
                // Mutated roots, dynamic properties and escaped framework values are incomplete.
                let mut references = vec![function];
                references.extend(
                    call.child_by_field_name("arguments")
                        .into_iter()
                        .flat_map(|args| args.named_children(&mut args.walk()).collect::<Vec<_>>()),
                );
                if references.into_iter().any(|node| {
                    bindings
                        .value(node, 0, false)
                        .or_else(|| bindings.value(node, 0, true))
                        .is_some_and(|value| !value.is_non_registration())
                }) {
                    result.handled.insert(function.start_byte());
                    result.incomplete.insert(function.start_byte());
                }
            }
        }
    }
    // A proved partial module already reports the loader failure. Keep only calls with a
    // stable direct receiver, so unrelated uncertainty and rebound loaders stay visible.
    let omissions = &result.omissions;
    let candidates = direct_inline
        .into_iter()
        .filter(|(_, receiver, _, _, module, _, _)| {
            let request = ((*module).to_owned(), ModuleMode::Require);
            (omissions.contains_key(&request)
                || registrations.unresolved_reasons.contains_key(&request))
                && bindings.loader_available(*receiver, false)
        });
    for (call, _, function, loader, module, name, registration_like) in candidates {
        let omitted_member = omitted_named_by_module
            .get(module)
            .is_some_and(|names| names.contains(&name));
        if omitted_member {
            result
                .attributed_inline
                .insert(function.id(), module.to_owned());
        } else if result.incomplete.contains(&function.start_byte())
            && !registration_like
            && !matches!(
                bindings.value(function, 0, false),
                Some(Value::Export(_) | Value::Fallback(_) | Value::Scenario(_))
            )
            && registration_arguments(call).is_some_and(|arguments| arguments.is_empty())
        {
            result.redundant_inline.insert(function.id());
        }
        if omitted_member || result.incomplete.contains(&loader.start_byte()) {
            result.redundant_inline.insert(loader.id());
        }
    }
    Ok(result)
}
