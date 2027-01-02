use super::assertions::{
    collect_binding_names, is_module_declaration, nearest_function_scope, BindingScopes,
    FileScopes, RequireBindings,
};
use super::ast::{
    call_string_argument, export_has_runtime_bindings, import_has_runtime_bindings,
    import_has_runtime_module_reference, import_module, import_requires_loader,
    import_statement_module, is_top_level_variable, is_type_only_declaration,
    is_type_only_specifier, push_named_children_reverse,
};
use super::frameworks::{
    framework_for_module, is_supported_module, may_name_registration,
    registration_exports_for_framework, registration_exports_for_module, RegistrationExport,
    RegistrationExportKind, RegistrationExports, DEFAULT_REGISTRATIONS, REGISTRATIONS,
};
use super::matcher::static_string_key;
use super::module_resolver::{merge_framework, RegistrationResolver};
use super::node_text;
use super::project_resolution::ModuleMode;
use crate::model::Framework;
use crate::typescript::frameworks::PLAYWRIGHT_BDD;
use anyhow::Result;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use tree_sitter::Node;

/// Failure attribution follows the syntax that selected a conditional package target.
pub(super) type ModuleRequest = (String, ModuleMode);

/// A specifier that failed static resolution, with the import that requested it.
pub(super) struct UnresolvedModuleReason {
    pub(super) reason: String,
    pub(super) row: usize,
    pub(super) byte_offset: usize,
    pub(super) byte_column: usize,
}

pub(super) struct RegistrationNames {
    /// Inner calls of resolved transparent wrappers; their outer calls own the definitions.
    pub(super) forwarded_callees: BTreeSet<usize>,
    pub(super) module_paths: BTreeMap<String, std::path::PathBuf>,
    aliases: RegistrationExports,
    fallback_aliases: BTreeSet<String>,
    namespaces: BTreeMap<String, RegistrationExports>,
    /// First static failure for each module request.
    pub(super) unresolved_reasons: BTreeMap<ModuleRequest, UnresolvedModuleReason>,
    pub(super) framework: Framework,
    scoped: ScopedRegistrations,
    configured: BTreeSet<String>,
}

/// A name and its binding scope. Name first, so all bindings of a name sort together.
type BindingKey = (String, usize);

/// An unresolved namespace preserves the loader and how the binding was introduced.
#[derive(Clone)]
struct UnresolvedNamespace {
    request: ModuleRequest,
    require_call: bool,
    package_names: Option<Rc<BTreeSet<String>>>,
}

impl UnresolvedNamespace {
    /// CommonJS values may be promises. A failed lookup alone cannot identify their then method as a step.
    fn registration(&self, member: &str) -> Option<&ModuleRequest> {
        (REGISTRATIONS.contains(&member)
            && !(self.require_call && member == "then")
            && self
                .package_names
                .as_ref()
                .is_none_or(|names| !names.contains(member)))
        .then_some(&self.request)
    }

    /// A missing package member warrants a call-shape check, never registration authority.
    fn partial(&self, member: &str) -> Option<&ModuleRequest> {
        (member != "then" && !self.package_names.as_ref()?.contains(member))
            .then_some(&self.request)
    }
}

/// Runtime lexical bindings and the registration evidence attached to each binding.
/// A name bound locally with no entry in these maps is untrusted, even when an outer
/// binding has the same spelling.
#[derive(Default)]
struct ScopedRegistrations {
    root: usize,
    bindings: Rc<BindingScopes>,
    aliases: BTreeMap<BindingKey, RegistrationExport>,
    namespaces: BTreeMap<BindingKey, RegistrationExports>,
    factories: BTreeSet<BindingKey>,
    /// Bindings that name a registration of a module that failed to resolve, with that module.
    unresolved_aliases: BTreeMap<BindingKey, ModuleRequest>,
    /// Unmatched exports that require a callback-shaped call.
    partial_aliases: BTreeMap<BindingKey, PartialAlias>,
    /// Evidence for calls to local helpers that replace a partial CommonJS binding.
    writes: BTreeMap<BindingKey, BindingWrites>,
    /// Bindings that name a namespace or default import of a module that failed to resolve.
    unresolved_namespaces: BTreeMap<BindingKey, UnresolvedNamespace>,
}

impl ScopedRegistrations {
    /// Shares the file's lexical scopes and starts with no registration evidence.
    fn new(root: Node<'_>, scopes: &FileScopes) -> Self {
        Self {
            root: root.id(),
            bindings: Rc::clone(&scopes.bindings),
            aliases: BTreeMap::new(),
            namespaces: BTreeMap::new(),
            factories: BTreeSet::new(),
            unresolved_aliases: BTreeMap::new(),
            partial_aliases: BTreeMap::new(),
            writes: BTreeMap::new(),
            unresolved_namespaces: BTreeMap::new(),
        }
    }

    /// Finds the nearest scope binding a name, falling back to the root for undeclared names.
    fn key(&self, node: Node<'_>, name: &str) -> BindingKey {
        let mut parent = Some(node);
        while let Some(scope) = parent {
            if self
                .bindings
                .get(&scope.id())
                .is_some_and(|names| names.contains(name))
            {
                return (name.to_owned(), scope.id());
            }
            parent = scope.parent();
        }
        (name.to_owned(), self.root)
    }

    /// Returns evidence at the nearest binding. Most names have none anywhere in the file, and
    /// for those the ancestor walk in `key` is skipped: `Node::parent` descends from the root.
    fn evidence<'a, V>(
        &self,
        evidence: &'a BTreeMap<BindingKey, V>,
        node: Node<'_>,
        name: &str,
    ) -> Option<&'a V> {
        evidence
            .range((name.to_owned(), 0)..)
            .next()
            .filter(|((bound, _), _)| bound == name)
            .and_then(|_| evidence.get(&self.key(node, name)))
    }

    /// Returns registration evidence for the name at its nearest lexical binding.
    fn alias(&self, node: Node<'_>, name: &str) -> Option<&RegistrationExport> {
        self.evidence(&self.aliases, node, name)
    }

    /// Returns namespace exports for the name at its nearest lexical binding.
    fn namespace(&self, node: Node<'_>, name: &str) -> Option<&RegistrationExports> {
        self.evidence(&self.namespaces, node, name)
    }

    /// Returns the unresolved module behind the name's nearest lexical binding, when that binding
    /// is an unresolved registration import or a local alias of one.
    fn unresolved_alias(&self, node: Node<'_>, name: &str) -> Option<&ModuleRequest> {
        self.evidence(&self.unresolved_aliases, node, name)
    }

    /// A copy observes the binding at its initializer, even when called after a later write.
    fn partial_alias(&self, node: Node<'_>, name: &str, usage: Node<'_>) -> Option<&PartialAlias> {
        let alias = self.evidence(&self.partial_aliases, node, name)?;
        if alias.request.1 == ModuleMode::Require
            && self
                .evidence(&self.writes, node, name)
                .is_some_and(|writes| writes.replaced_before(usage))
        {
            return None; // pattern-ok: this use observes a proven no-op replacement.
        }
        Some(alias)
    }

    /// Returns the unresolved module behind the name's nearest lexical binding, when that binding
    /// is an unresolved namespace or default import.
    fn unresolved_namespace(&self, node: Node<'_>, name: &str) -> Option<&UnresolvedNamespace> {
        self.evidence(&self.unresolved_namespaces, node, name)
    }

    /// Keeps known registrations distinct from members that still need a call-shape check.
    fn unresolved_member(
        &mut self,
        key: BindingKey,
        namespace: &UnresolvedNamespace,
        member: &str,
    ) {
        if let Some(request) = namespace.registration(member) {
            self.unresolved_aliases.insert(key, request.clone());
        } else if let Some(request) = namespace.partial(member) {
            self.partial_aliases.insert(
                key,
                PartialAlias {
                    request: request.clone(),
                    reason: MISSING_PACKAGE_EXPORT.to_owned(),
                },
            );
        }
    }

    /// Retains the exported name even when the local binding is renamed.
    fn unresolved_pattern(
        &mut self,
        pattern: Node<'_>,
        source: &[u8],
        namespace: &UnresolvedNamespace,
    ) {
        for (member, local) in pattern_bindings(pattern, source) {
            self.unresolved_member(self.key(pattern, local), namespace, &member);
        }
    }

    /// Checks whether the nearest lexical binding has registration-factory evidence.
    fn factory(&self, node: Node<'_>, name: &str) -> bool {
        self.factories.contains(&self.key(node, name))
    }
}

impl RegistrationNames {
    /// Returns a root registration only when the name is also recorded as a fallback alias.
    pub(super) fn fallback_export(&self, name: &str) -> Option<&RegistrationExport> {
        self.scoped
            .aliases
            .get(&(name.to_owned(), self.scoped.root))
            .filter(|_| self.fallback_aliases.contains(name))
    }

    /// Recognizes non-callback registration aliases at a binding, using root evidence for explicitly configured names.
    pub(super) fn recognizes_alias_at(&self, node: Node<'_>, name: &str) -> bool {
        let registration = if self.configured.contains(name) {
            self.scoped
                .aliases
                .get(&(name.to_owned(), self.scoped.root))
        } else {
            self.scoped.alias(node, name)
        };
        registration
            .is_some_and(|export| !super::framework_callbacks::uses_callbacks(export.framework))
    }

    /// Checks the selected framework and discovered alias or namespace exports for callback-framework evidence.
    pub(super) fn has_callback_framework(&self) -> bool {
        super::framework_callbacks::uses_callbacks(self.framework)
            || self
                .aliases
                .values()
                .chain(
                    self.namespaces
                        .values()
                        .flat_map(|exports| exports.values()),
                )
                .any(|export| super::framework_callbacks::uses_callbacks(export.framework))
    }

    /// Checks root-scope aliases for registrations outside the callback-framework extraction path.
    pub(super) fn recognizes_alias(&self, name: &str) -> bool {
        self.scoped
            .aliases
            .get(&(name.to_owned(), self.scoped.root))
            .is_some_and(|export| !super::framework_callbacks::uses_callbacks(export.framework))
    }

    /// Checks whether a root namespace contains any registration outside the callback-framework extraction path.
    pub(super) fn recognizes_namespace(&self, name: &str) -> bool {
        self.scoped
            .namespaces
            .get(&(name.to_owned(), self.scoped.root))
            .is_some_and(|exports| {
                exports
                    .values()
                    .any(|export| !super::framework_callbacks::uses_callbacks(export.framework))
            })
    }
}

pub(super) enum RegistrationCallee<'tree, 'source> {
    Identifier(&'source str),
    Property {
        object: Node<'tree>,
        name: Cow<'source, str>,
    },
}

#[derive(Default)]
struct RegistrationDiscovery<'tree> {
    loader: Option<&'tree RequireBindings>,
    aliases: RegistrationExports,
    fallback_aliases: BTreeSet<String>,
    namespaces: BTreeMap<String, RegistrationExports>,
    assignments: Vec<(String, String)>,
    scoped_assignments: Vec<(Node<'tree>, Node<'tree>)>,
    namespace_destructures: Vec<(Node<'tree>, String)>,
    /// Static property reads can carry a missing module through an alias without proving a registration.
    member_reads: Vec<(Node<'tree>, Node<'tree>)>,
    /// `import X = ns.Member` bindings: the alias name, the namespace and the member.
    namespace_aliases: Vec<(Node<'tree>, String, String)>,
    shadowed_defaults: BTreeSet<String>,
    unresolved_reasons: BTreeMap<ModuleRequest, UnresolvedModuleReason>,
    partial_stars: BTreeMap<String, PartialStar>,
    /// Share the selected require target's names across bindings in this source file.
    package_names: BTreeMap<String, Rc<BTreeSet<String>>>,
    /// Local identifiers proven to be Playwright-BDD's `createBdd` export.
    create_bdd_factories: BTreeSet<String>,
    /// Locally declared functions that may forward to a registration, resolved after imports.
    wrapper_candidates: Vec<WrapperCandidate>,
    wrapper_writes: BTreeSet<BindingKey>,
    scoped: ScopedRegistrations,
}

/// Missing star targets and known runtime names of one partially resolved ESM module.
struct PartialStar {
    targets: BTreeSet<String>,
    named_targets: BTreeMap<String, BTreeSet<String>>,
    runtime_names: BTreeSet<String>,
}

pub(super) const MISSING_PACKAGE_EXPORT: &str =
    "the selected package target does not provide a verifiable registration";

#[derive(Clone)]
struct PartialAlias {
    request: ModuleRequest,
    reason: String,
}

/// A local function that forwards its own leading parameters to `forwards_to`.
///
/// The forward is validated once, when the declaration is visited, so resolution afterwards is a
/// pure name lookup rather than a repeated syntax-tree walk.
struct WrapperCandidate {
    callee_start: usize,
    target: BindingKey,
    name: String,
}

/// Resolves a call-kind registration to its source callee text, canonical name, and framework.
pub(super) fn registration_name(
    function: Node<'_>,
    source: &[u8],
    registrations: &RegistrationNames,
) -> Option<(String, String, Framework)> {
    let (callee, registration) = registration_binding(function, source, registrations)?;
    (registration.kind == RegistrationExportKind::Call).then(|| {
        (
            callee,
            registration.canonical.clone(),
            registration.framework,
        )
    })
}

/// Resolves only registrations exported as class-method decorators.
pub(super) fn decorator_registration_name(
    function: Node<'_>,
    source: &[u8],
    registrations: &RegistrationNames,
) -> Option<(String, String, Framework)> {
    let (callee, registration) = registration_binding(function, source, registrations)?;
    (registration.kind == RegistrationExportKind::Decorator).then(|| {
        (
            callee,
            registration.canonical.clone(),
            registration.framework,
        )
    })
}

/// Looks up scoped identifier or namespace-member registration evidence, honoring configured root aliases.
fn registration_binding<'a>(
    function: Node<'_>,
    source: &[u8],
    registrations: &'a RegistrationNames,
) -> Option<(String, &'a RegistrationExport)> {
    let registration = match registration_callee(function, source)? {
        RegistrationCallee::Identifier(name) if registrations.configured.contains(name) => {
            registrations
                .scoped
                .aliases
                .get(&(name.to_owned(), registrations.scoped.root))
        }
        RegistrationCallee::Identifier(name) => registrations.scoped.alias(function, name),
        RegistrationCallee::Property { object, name } => registrations
            .scoped
            .namespace(object, node_text(object, source))?
            .get(name.as_ref()),
    }?;
    Some((node_text(function, source).to_owned(), registration))
}

/// Returns the unresolved module behind an alias, a local alias of one, or a recognized
/// registration member of an unresolved namespace, each at its nearest lexical binding.
pub(super) fn unresolved_registration_module<'a>(
    function: Node<'_>,
    source: &[u8],
    registrations: &'a RegistrationNames,
) -> Option<&'a ModuleRequest> {
    match registration_callee(function, source)? {
        RegistrationCallee::Identifier(name) => {
            registrations.scoped.unresolved_alias(function, name)
        }
        RegistrationCallee::Property { object, name } if REGISTRATIONS.contains(&name.as_ref()) => {
            registrations
                .scoped
                .unresolved_namespace(object, node_text(object, source))
                .and_then(|namespace| namespace.registration(&name))
        }
        RegistrationCallee::Property { .. } => None,
    }
}

/// Checks uncertain named exports at the call, preserving the loader and the original cause.
pub(super) fn partial_registration<'a>(
    call: Node<'_>,
    function: Node<'_>,
    source: &[u8],
    registrations: &'a RegistrationNames,
) -> Option<(&'a ModuleRequest, &'a str)> {
    let scoped = &registrations.scoped;
    let (request, reason) = match registration_callee(function, source)? {
        RegistrationCallee::Identifier(name) => {
            let alias = scoped.partial_alias(function, name, call)?;
            (&alias.request, alias.reason.as_str())
        }
        RegistrationCallee::Property { object, name } => {
            let namespace = scoped.unresolved_namespace(object, node_text(object, source))?;
            (namespace.partial(&name)?, MISSING_PACKAGE_EXPORT)
        }
    };
    let arguments = registration_arguments(call)?;
    let candidates = if request.1 == ModuleMode::Require {
        let matcher = unwrap_registration_callee(*arguments.first()?)?;
        if !matches!(matcher.kind(), "string" | "template_string" | "regex")
            || first_named_kind(matcher, "template_substitution").is_some()
        {
            return None;
        }
        match arguments.as_slice() {
            [_, _] => arguments.as_slice(),
            [_, options, _] if unwrap_registration_callee(*options)?.kind() == "object" => {
                arguments.as_slice()
            }
            _ => return None, // pattern-ok: unrelated call shapes provide no registration evidence.
        }
    } else {
        // pattern-ok: ESM feature callbacks only consider the feature and its following callback.
        arguments.get(..2)?
    };
    matches!(
        registration_handler(candidates)?.kind(),
        "arrow_function" | "function_expression"
    )
    .then_some((request, reason))
}

/// Decodes identifier, member, or static-string subscript callees after removing supported transparent wrappers.
pub(super) fn registration_callee<'tree, 'source>(
    function: Node<'tree>,
    source: &'source [u8],
) -> Option<RegistrationCallee<'tree, 'source>> {
    let function = unwrap_registration_callee(function)?;
    match function.kind() {
        "identifier" => Some(RegistrationCallee::Identifier(node_text(function, source))),
        "member_expression" => Some(RegistrationCallee::Property {
            object: unwrap_registration_callee(function.child_by_field_name("object")?)?,
            name: Cow::Borrowed(node_text(function.child_by_field_name("property")?, source)),
        }),
        "subscript_expression" => Some(RegistrationCallee::Property {
            object: unwrap_registration_callee(function.child_by_field_name("object")?)?,
            name: Cow::Owned(static_string_key(
                function.child_by_field_name("index")?,
                source,
            )?),
        }),
        _ => None,
    }
}

/// Peels parentheses and supported TypeScript expression wrappers, returning `None` for missing required children.
pub(super) fn unwrap_registration_callee(mut function: Node<'_>) -> Option<Node<'_>> {
    loop {
        function = match function.kind() {
            "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression" => function.named_child(0)?,
            "type_assertion" => {
                let last_child =
                    u32::try_from(function.named_child_count().checked_sub(1)?).ok()?;
                function.named_child(last_child)?
            }
            "instantiation_expression" => function.named_child(0)?,
            _ => return Some(function),
        };
    }
}

/// Pops the next runtime node without descending into erased declarations or skipping later siblings.
fn pop_runtime_node<'tree>(stack: &mut Vec<Node<'tree>>) -> Option<Node<'tree>> {
    std::iter::from_fn(|| stack.pop()).find(|node| node.kind() != "ambient_declaration")
}

/// Merges framework evidence from runtime module references and available static `require` calls.
pub(super) fn detect_framework(
    root: Node<'_>,
    source: &[u8],
    loader: &RequireBindings,
) -> Framework {
    let mut stack = vec![root];
    let mut framework = Framework::UNKNOWN;
    while let Some(node) = pop_runtime_node(&mut stack) {
        let runtime_module_reference = match node.kind() {
            "import_statement" => import_has_runtime_module_reference(node),
            "export_statement" => export_has_runtime_bindings(node),
            _ => false,
        };
        if runtime_module_reference && (!import_requires_loader(node) || loader.available(node)) {
            if let Some(module) = import_module(node, source) {
                framework = merge_framework(framework, framework_for_module(module));
            }
        } else if node.kind() == "call_expression"
            && call_name(node, source) == Some("require")
            && loader.available(node)
        {
            if let Some(evidence) = call_string_argument(node, source).map(framework_for_module) {
                framework = merge_framework(framework, evidence);
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
    framework
}

/// Discovers scoped registrations, factories, transparent wrappers, and unresolved imports, adding unshadowed and configured fallbacks.
pub(super) fn detect_registrations(
    root: Node<'_>,
    source: &[u8],
    framework: Framework,
    file_path: &Path,
    resolver: &mut RegistrationResolver,
    configured: &BTreeSet<String>,
    file_scopes: &FileScopes,
) -> Result<RegistrationNames> {
    let loader = &file_scopes.loader;
    let create_bdd_factories =
        collect_create_bdd_factories(root, source, file_path, resolver, loader)?;
    let mut scoped = ScopedRegistrations::new(root, file_scopes);
    for name in &create_bdd_factories {
        scoped.factories.insert((name.clone(), root.id()));
    }
    let mut discovered = RegistrationDiscovery {
        loader: Some(loader),
        create_bdd_factories,
        scoped,
        ..RegistrationDiscovery::default()
    };
    let mut effective_framework = framework;
    let mut module_paths = BTreeMap::new();
    let mut stack = vec![root];

    while let Some(node) = pop_runtime_node(&mut stack) {
        match node.kind() {
            "import_statement" if import_has_runtime_bindings(node) => {
                let module = (!import_requires_loader(node)
                    || discovered
                        .loader
                        .is_some_and(|loader| loader.available(node)))
                .then(|| import_statement_module(node, source))
                .flatten();
                let exports = match module {
                    Some(module) if is_supported_module(module) => {
                        Some(registration_exports_for_module(module))
                    }
                    Some(module) => {
                        let resolved = resolve_local_module_exports(
                            (node, source),
                            module,
                            file_path,
                            resolver,
                            &mut discovered,
                            &mut effective_framework,
                            &mut module_paths,
                        );
                        resolved?
                    }
                    _ => None,
                };
                if !is_type_only_declaration(node)
                    && exports.as_ref().is_some_and(|exports| !exports.is_empty())
                {
                    let exports = exports.unwrap_or_default();
                    collect_imports(
                        node,
                        source,
                        &exports,
                        &mut discovered.aliases,
                        &mut discovered.namespaces,
                        &mut discovered.create_bdd_factories,
                    );
                    record_import_bindings(node, source, &exports, &mut discovered.scoped);
                } else if !is_type_only_declaration(node) && exports.is_none() {
                    if let Some(module) = module {
                        collect_unresolved_imports(node, source, module, &mut discovered);
                    }
                }
                if let Some(module) = module {
                    if let Some(partial) = discovered
                        .partial_stars
                        .get(module)
                        .filter(|_| !import_requires_loader(node))
                    {
                        collect_partial_star_imports(
                            node,
                            source,
                            module,
                            partial,
                            &mut discovered.scoped,
                        );
                    }
                }
                // Every runtime import owns its local bindings, including unsupported exports
                // from an otherwise known module. Otherwise `Fixture as Given`, for example,
                // would accidentally re-enable the ambient `Given` fallback.
                collect_shadowing_imports(node, source, &mut discovered.shadowed_defaults);
            }
            "export_statement"
                if export_has_runtime_bindings(node)
                    && import_module(node, source).is_some_and(is_supported_module) =>
            {
                if let Some(module) = import_module(node, source) {
                    let available = registration_exports_for_module(module);
                    let mut aliases = RegistrationExports::new();
                    collect_exports(node, source, &available, &mut aliases);
                    for (name, registration) in aliases {
                        discovered
                            .scoped
                            .aliases
                            .insert((name.clone(), root.id()), registration.clone());
                        discovered.aliases.insert(name, registration);
                    }
                }
            }
            "variable_declarator" => {
                let collected = collect_variable_registration(
                    node,
                    source,
                    file_path,
                    resolver,
                    &mut discovered,
                    &mut effective_framework,
                    &mut module_paths,
                );
                collected?
            }
            "function_declaration" => {
                shadow_named_declaration(node, source, &mut discovered.shadowed_defaults);
                collect_wrapper_candidate(node, source, &mut discovered);
            }
            "generator_function_declaration" => {
                shadow_named_declaration(node, source, &mut discovered.shadowed_defaults)
            }
            // `import X = Y.Z` binds `X`; at the top level it shadows the ambient registration of
            // that name like any import, and an alias of a namespace member is resolved below.
            "import_alias" => collect_import_alias(node, source, &mut discovered),
            "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration" => {
                shadow_named_declaration(node, source, &mut discovered.shadowed_defaults)
            }
            "assignment_expression"
            | "augmented_assignment_expression"
            | "update_expression"
            | "for_in_statement" => {
                if let Some(left) = node
                    .child_by_field_name("left")
                    .or_else(|| node.child_by_field_name("argument"))
                {
                    collect_wrapper_writes(left, source, &mut discovered);
                }
                if node.kind() == "assignment_expression" {
                    collect_assignment(node, source, &mut discovered);
                }
            }
            _ => {}
        }
        push_named_children_reverse(node, &mut stack);
    }

    for (name, namespace, member) in &discovered.namespace_aliases {
        let local = node_text(*name, source);
        let key = discovered.scoped.key(*name, local);
        if let Some(registration) = discovered
            .scoped
            .namespace(*name, namespace)
            .and_then(|exports| exports.get(member))
            // A factory alias is not modeled: its calls are found before this pass, so the
            // registrations it produces stay unresolved and are reported by name.
            .filter(|registration| registration.kind != RegistrationExportKind::Factory)
            .cloned()
        {
            discovered
                .scoped
                .aliases
                .insert(key.clone(), registration.clone());
            // The unscoped map answers for the root only: a namespace-local alias must not stop
            // the ambient registration of the same name from applying outside the namespace.
            if key.1 == discovered.scoped.root {
                discovered.aliases.insert(local.to_owned(), registration);
            }
        }
        if let Some(value) = discovered
            .scoped
            .unresolved_namespace(*name, namespace)
            .cloned()
        {
            discovered.scoped.unresolved_member(key, &value, member);
        }
    }

    for &(local, value) in &discovered.member_reads {
        if let Some(RegistrationCallee::Property { object, name }) =
            registration_callee(value, source)
        {
            if object.kind() != "identifier" {
                continue;
            }
            if let Some(namespace) = discovered
                .scoped
                .unresolved_namespace(object, node_text(object, source))
                .filter(|namespace| namespace.require_call)
                .cloned()
            {
                let key = discovered.scoped.key(local, node_text(local, source));
                discovered.scoped.unresolved_member(key, &namespace, &name);
            }
        }
    }

    for (pattern, namespace) in &discovered.namespace_destructures {
        if let Some(module) = discovered
            .scoped
            .unresolved_namespace(*pattern, namespace)
            .cloned()
        {
            discovered
                .scoped
                .unresolved_pattern(*pattern, source, &module);
        }
        if let Some(exports) = discovered.scoped.namespace(*pattern, namespace).cloned() {
            let mut aliases = RegistrationExports::new();
            let mut factories = BTreeSet::new();
            collect_pattern_aliases(*pattern, source, &exports, &mut aliases, &mut factories);
            for (local, registration) in aliases {
                let key = discovered.scoped.key(*pattern, &local);
                discovered.scoped.aliases.insert(key, registration.clone());
                discovered.aliases.insert(local, registration);
            }
            for local in factories {
                let key = discovered.scoped.key(*pattern, &local);
                discovered.scoped.factories.insert(key);
                discovered.create_bdd_factories.insert(local);
            }
        }
    }

    for name in DEFAULT_REGISTRATIONS {
        if !discovered.shadowed_defaults.contains(name) && !discovered.aliases.contains_key(name) {
            discovered.fallback_aliases.insert(name.to_owned());
            discovered.aliases.insert(
                name.to_owned(),
                RegistrationExport {
                    canonical: name.to_owned(),
                    kind: RegistrationExportKind::Call,
                    framework: effective_framework,
                },
            );
        }
        if let Some(registration) = discovered.aliases.get(name) {
            if discovered.fallback_aliases.contains(name) {
                discovered
                    .scoped
                    .aliases
                    .insert((name.to_owned(), root.id()), registration.clone());
            }
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for (alias, target) in &discovered.assignments {
            if let Some(registration) = discovered.aliases.get(target).cloned() {
                changed |= discovered
                    .aliases
                    .insert(alias.clone(), registration)
                    .is_none();
            }
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for (local, target) in &discovered.scoped_assignments {
            let target_name = node_text(*target, source);
            let key = discovered.scoped.key(*local, node_text(*local, source));
            if let Some(registration) = discovered.scoped.alias(*target, target_name).cloned() {
                changed |= discovered
                    .scoped
                    .aliases
                    .insert(key.clone(), registration)
                    .is_none();
            }
            if let Some(module) = discovered
                .scoped
                .unresolved_alias(*target, target_name)
                .cloned()
            {
                changed |= discovered
                    .scoped
                    .unresolved_aliases
                    .insert(key.clone(), module)
                    .is_none();
            }
            // A declaration snapshots the source. Assignment expressions do not
            // establish new partial aliases.
            let Some(declaration) = target
                .parent()
                .filter(|node| node.kind() == "variable_declarator")
            else {
                continue;
            };
            let Some(alias) = discovered
                .scoped
                .partial_alias(*target, target_name, declaration)
            else {
                continue;
            };
            // CommonJS diagnostics check writes at each use. Keep the existing
            // whole-binding restriction for copies of ESM imports.
            if alias.request.1 == ModuleMode::Require
                || (!discovered.wrapper_writes.contains(&key)
                    && !discovered
                        .wrapper_writes
                        .contains(&discovered.scoped.key(*target, target_name)))
            {
                changed |= discovered
                    .scoped
                    .partial_aliases
                    .insert(key, alias.clone())
                    .is_none();
            }
        }
    }

    // Project-declared wrappers win over inference: the operator asserted these names register
    // steps, so they apply even when the body is too dynamic to analyze.
    for name in configured {
        if !discovered.aliases.contains_key(name) {
            discovered.fallback_aliases.insert(name.clone());
        }
        discovered
            .aliases
            .entry(name.clone())
            .or_insert_with(|| RegistrationExport {
                canonical: name.clone(),
                kind: RegistrationExportKind::Call,
                framework: effective_framework,
            });
        if let Some(registration) = discovered.aliases.get(name) {
            discovered
                .scoped
                .aliases
                .entry((name.clone(), root.id()))
                .or_insert_with(|| registration.clone());
        }
    }
    let forwarded_callees = resolve_wrapper_candidates(&mut discovered, source);

    Ok(RegistrationNames {
        forwarded_callees,
        module_paths,
        aliases: discovered.aliases,
        fallback_aliases: discovered.fallback_aliases,
        namespaces: discovered.namespaces,
        unresolved_reasons: discovered.unresolved_reasons,
        framework: effective_framework,
        scoped: discovered.scoped,
        configured: configured.clone(),
    })
}

/// Records a locally declared function that may be a thin step-registration wrapper.
fn collect_wrapper_candidate<'tree>(
    declaration: Node<'tree>,
    source: &[u8],
    discovered: &mut RegistrationDiscovery<'tree>,
) {
    // Registration aliases are file-scoped. Inferring a nested declaration as a global alias
    // would leak that local binding into unrelated call sites elsewhere in the source.
    let Some(parent) = declaration.parent() else {
        return;
    };
    let top_level = parent.kind() == "program"
        || (parent.kind() == "export_statement"
            && parent.parent().is_some_and(|node| node.kind() == "program"));
    // Calling an async function or generator does not guarantee that its body reaches the
    // registration call immediately. Dynamic wrappers remain available through configuration.
    if !top_level
        || node_text(declaration, source)
            .trim_start()
            .starts_with("async ")
    {
        return;
    }
    let (Some(name), Some(parameters), Some(body)) = (
        declaration.child_by_field_name("name"),
        declaration.child_by_field_name("parameters"),
        declaration.child_by_field_name("body"),
    ) else {
        return;
    };
    if name.kind() != "identifier" {
        return;
    }
    let Some(parameters) = plain_parameter_names(parameters, source) else {
        return;
    };
    if parameters.len() < 2 {
        return;
    }
    let name = node_text(name, source).to_owned();
    let Some(callee) = forwarded_callee(body, &name, &parameters, source) else {
        return;
    };
    let Some(forwards_to) = unwrap_registration_callee(callee) else {
        return;
    };
    let target = discovered
        .scoped
        .key(forwards_to, node_text(forwards_to, source));
    discovered.wrapper_candidates.push(WrapperCandidate {
        name,
        callee_start: callee.start_byte(),
        target,
    });
}

/// Returns the parameter identifiers in order, or `None` if any parameter is not a plain binding.
///
/// Destructuring, defaults, and rest parameters all break the positional correspondence the
/// wrapper rule depends on, so they disqualify the candidate rather than being guessed at.
pub(super) fn plain_parameter_names(parameters: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut cursor = parameters.walk();
    let mut names = Vec::new();
    for parameter in parameters.named_children(&mut cursor) {
        let identifier = match parameter.kind() {
            "identifier" => parameter,
            // `text: string` keeps a plain binding; only the type annotation is extra.
            "required_parameter" => parameter.child_by_field_name("pattern")?,
            _ => return None,
        };
        if identifier.kind() != "identifier" {
            return None;
        }
        names.push(node_text(identifier, source).to_owned());
    }
    Some(names)
}

/// Promotes wrappers whose forward target resolves to a known registration.
///
/// Wrappers form a forward graph, so resolving one can unlock the wrappers that call it. Walking
/// that graph from the already-known registrations visits each wrapper at most once, instead of
/// re-scanning every candidate until a fixpoint settles.
fn resolve_wrapper_candidates(
    discovered: &mut RegistrationDiscovery<'_>,
    source: &[u8],
) -> BTreeSet<usize> {
    // Writes invalidate proof across the file, including deferred writes and alias dependencies.
    let mut dependents: BTreeMap<BindingKey, Vec<BindingKey>> = BTreeMap::new();
    for (local, target) in &discovered.scoped_assignments {
        dependents
            .entry(discovered.scoped.key(*target, node_text(*target, source)))
            .or_default()
            .push(discovered.scoped.key(*local, node_text(*local, source)));
    }
    for candidate in &discovered.wrapper_candidates {
        dependents
            .entry(candidate.target.clone())
            .or_default()
            .push((candidate.name.clone(), discovered.scoped.root));
    }
    let mut uncertain = discovered.wrapper_writes.clone();
    let mut writes: Vec<_> = uncertain.iter().cloned().collect();
    while let Some(binding) = writes.pop() {
        for dependent in dependents.get(&binding).into_iter().flatten() {
            if uncertain.insert(dependent.clone()) {
                writes.push(dependent.clone());
            }
        }
    }
    let mut forwarded = BTreeSet::new();
    let mut callers: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, candidate) in discovered.wrapper_candidates.iter().enumerate() {
        callers
            .entry(candidate.target.0.as_str())
            .or_default()
            .push(index);
    }
    let mut pending: Vec<usize> = (0..discovered.wrapper_candidates.len()).collect();
    while let Some(index) = pending.pop() {
        let candidate = &discovered.wrapper_candidates[index];
        if uncertain.contains(&(candidate.name.clone(), discovered.scoped.root)) {
            continue;
        }
        if discovered
            .scoped
            .aliases
            .contains_key(&(candidate.name.clone(), discovered.scoped.root))
        {
            continue;
        }
        let Some(registration) = discovered.scoped.aliases.get(&candidate.target).cloned() else {
            continue;
        };
        forwarded.insert(candidate.callee_start);
        let name = candidate.name.clone();
        discovered
            .aliases
            .insert(name.clone(), registration.clone());
        discovered
            .scoped
            .aliases
            .insert((name.clone(), discovered.scoped.root), registration);
        // Only the wrappers that forward to the name just resolved can newly become resolvable.
        if let Some(unlocked) = callers.get(name.as_str()) {
            pending.extend(unlocked.iter().copied());
        }
    }
    forwarded
}

/// Removes nested parentheses, stopping at the innermost expression or a node without a named child.
fn unwrap_parenthesized(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let Some(inner) = node.named_child(0) else {
            break;
        };
        node = inner;
    }
    node
}

/// Returns the function a wrapper body forwards its leading parameters to, if it does exactly that.
///
/// A safely inferred wrapper has one directly executed statement. Descending into callbacks,
/// nested functions, branches, or loops would confuse code that merely contains a future or
/// conditional registration with code that registers a step when the wrapper is called.
///
/// Only an exact positional forward is accepted: argument *i* of the inner call must be parameter
/// *i* of the wrapper, for the matcher and handler positions. A wrapper that reorders, rewrites,
/// or synthesizes those arguments would make the extracted matcher and handler belong to
/// different steps.
pub(super) fn forwarded_callee<'tree>(
    body: Node<'tree>,
    name: &str,
    parameters: &[String],
    source: &[u8],
) -> Option<Node<'tree>> {
    if body.named_child_count() != 1 {
        return None;
    }
    let statement = body.named_child(0)?;
    let expression = match statement.kind() {
        "expression_statement" | "return_statement" => statement.named_child(0)?,
        _ => return None,
    };
    let call = unwrap_parenthesized(expression);
    if call.kind() != "call_expression" {
        return None;
    }
    let function = call.child_by_field_name("function")?;
    let callee = match registration_callee(function, source)? {
        RegistrationCallee::Identifier(callee) => callee,
        RegistrationCallee::Property { .. } => return None,
    };
    // A wrapper that calls itself proves nothing and would otherwise resolve to itself.
    if callee == name {
        return None;
    }
    let arguments = registration_arguments(call)?;
    let is_parameter = |argument: Option<Node<'_>>, position: usize| {
        argument.is_some_and(|argument| {
            argument.kind() == "identifier"
                && Some(node_text(argument, source)) == parameters.get(position).map(String::as_str)
        })
    };
    let matcher = arguments
        .first()
        .and_then(|matcher| unwrap_registration_callee(*matcher));
    (is_parameter(matcher, 0) && is_parameter(registration_handler(&arguments), 1))
        .then_some(function)
}

/// Returns a registration call's arguments. Comments are named nodes but not arguments.
pub(super) fn registration_arguments(call: Node<'_>) -> Option<Vec<Node<'_>>> {
    let arguments = call.child_by_field_name("arguments")?;
    let mut cursor = arguments.walk();
    let arguments = arguments
        .named_children(&mut cursor)
        .filter(|argument| argument.kind() != "comment")
        .collect();
    Some(arguments)
}

/// Selects a registration's handler: the last argument after the matcher, past an options object,
/// with parentheses and type syntax removed because they do not exist at runtime. Nothing earlier
/// stands in for an unmodeled last argument: that would compare a value that is not the handler.
pub(super) fn registration_handler<'tree>(arguments: &[Node<'tree>]) -> Option<Node<'tree>> {
    arguments
        .get(1..)?
        .iter()
        .filter_map(|argument| unwrap_registration_callee(*argument))
        .rfind(|argument| argument.kind() != "object")
}

/// A runtime binding introduced by an import clause.
pub(super) enum ImportBinding<'a> {
    /// A named specifier, carrying the exported name and the local name it binds. The local name
    /// is the alias when one is written and the exported name otherwise.
    Named { exported: &'a str, local: &'a str },
    /// A binding to the whole module: a namespace import, or TypeScript's `import x = require()`.
    Namespace(&'a str),
    /// A default import. It binds no registrations (see `collect_imports`), but it still owns its
    /// local name and names its module when a member call on it cannot be resolved.
    Default(&'a str),
}

/// Reports every runtime binding an import clause introduces.
///
/// A type-only specifier binds nothing at runtime, so it is skipped without descending into it.
/// `collect_shadowing_imports` deliberately does not share this walk: it still descends through
/// type-only specifiers, and it resolves the local name from the alias or name node rather than
/// from their text, so folding it in here would change which names it sees.
pub(super) fn for_each_import_binding(
    import: Node<'_>,
    source: &[u8],
    mut on_binding: impl FnMut(ImportBinding<'_>),
) {
    let mut stack = vec![import];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "import_specifier" => {
                if is_type_only_specifier(node) {
                    continue;
                }
                let Some(name) = node.child_by_field_name("name") else {
                    continue;
                };
                let exported = node_text(name, source);
                let local = node
                    .child_by_field_name("alias")
                    .map_or(exported, |alias| node_text(alias, source));
                on_binding(ImportBinding::Named { exported, local });
            }
            "namespace_import" | "import_require_clause" => {
                if let Some(identifier) = first_named_kind(node, "identifier") {
                    on_binding(ImportBinding::Namespace(node_text(identifier, source)));
                }
            }
            "import_clause" => {
                if let Some(identifier) = first_named_kind(node, "identifier") {
                    on_binding(ImportBinding::Default(node_text(identifier, source)));
                }
            }
            _ => {}
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Records unresolved named registrations and namespace or default bindings for source-local module diagnostics.
fn collect_unresolved_imports(
    import: Node<'_>,
    source: &[u8],
    module: &str,
    discovered: &mut RegistrationDiscovery<'_>,
) {
    let mode = ModuleMode::for_reference(import);
    for_each_import_binding(import, source, |binding| match binding {
        ImportBinding::Named { exported, local } => {
            if may_name_registration(exported) {
                let root = discovered.scoped.root;
                discovered
                    .scoped
                    .unresolved_aliases
                    .insert((local.to_owned(), root), (module.to_owned(), mode));
            }
        }
        // A member call on either names the unresolved module in its warning.
        ImportBinding::Namespace(namespace) | ImportBinding::Default(namespace) => {
            let root = discovered.scoped.root;
            discovered.scoped.unresolved_namespaces.insert(
                (namespace.to_owned(), root),
                UnresolvedNamespace {
                    request: (module.to_owned(), mode),
                    require_call: false,
                    package_names: None,
                },
            );
        }
    });
}

/// Keeps only unmatched runtime named bindings from a partial ESM star for reached-call checks.
fn collect_partial_star_imports(
    import: Node<'_>,
    source: &[u8],
    module: &str,
    partial: &PartialStar,
    scoped: &mut ScopedRegistrations,
) {
    for_each_import_binding(import, source, |binding| {
        if let ImportBinding::Named { exported, local } = binding {
            let targets: BTreeSet<_> = partial
                .targets
                .iter()
                .filter(|_| exported != "default")
                .chain(partial.named_targets.get(exported).into_iter().flatten())
                .collect();
            if !partial.runtime_names.contains(exported) && !targets.is_empty() {
                let targets = targets
                    .into_iter()
                    .map(|target| format!("`{target}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                scoped.partial_aliases.insert(
                    (local.to_owned(), scoped.root),
                    PartialAlias {
                        request: (module.to_owned(), ModuleMode::Import),
                        reason: format!("static star target {targets} could not be resolved"),
                    },
                );
            }
        }
    });
}

/// Binds an import's names to the registrations its module exports.
///
/// A default import binds no registrations. No supported package has a default export: each
/// CommonJS entry sets `__esModule`, so TypeScript and Babel interop resolve the default to
/// `undefined`, and the ES module entry exports named bindings only. A project module's
/// `export default` value is not modeled. A member call on a default import therefore reads as an
/// unresolved registration and is reported, never registered.
fn collect_imports(
    import: Node<'_>,
    source: &[u8],
    exports: &RegistrationExports,
    aliases: &mut RegistrationExports,
    namespaces: &mut BTreeMap<String, RegistrationExports>,
    create_bdd_factories: &mut BTreeSet<String>,
) {
    for_each_import_binding(import, source, |binding| match binding {
        ImportBinding::Named { exported, local } => {
            if let Some(registration) = exports.get(exported) {
                if registration.kind == RegistrationExportKind::Factory {
                    create_bdd_factories.insert(local.to_owned());
                } else {
                    aliases.insert(local.to_owned(), registration.clone());
                }
            }
        }
        ImportBinding::Namespace(namespace) => {
            namespaces.insert(namespace.to_owned(), exports.clone());
        }
        // See above: a default import binds no registrations.
        ImportBinding::Default(_) => {}
    });
}

/// Stores known runtime import aliases, factories, and namespaces at the root binding scope.
fn record_import_bindings(
    import: Node<'_>,
    source: &[u8],
    exports: &RegistrationExports,
    scoped: &mut ScopedRegistrations,
) {
    for_each_import_binding(import, source, |binding| match binding {
        ImportBinding::Named { exported, local } => {
            if let Some(registration) = exports.get(exported) {
                let key = (local.to_owned(), scoped.root);
                if registration.kind == RegistrationExportKind::Factory {
                    scoped.factories.insert(key);
                } else {
                    scoped.aliases.insert(key, registration.clone());
                }
            }
        }
        ImportBinding::Namespace(local) => {
            scoped
                .namespaces
                .insert((local.to_owned(), scoped.root), exports.clone());
        }
        ImportBinding::Default(_) => {}
    });
}

/// Records supported runtime named re-exports under their exported aliases.
fn collect_exports(
    export: Node<'_>,
    source: &[u8],
    available: &RegistrationExports,
    aliases: &mut RegistrationExports,
) {
    let mut stack = vec![export];
    while let Some(node) = stack.pop() {
        if node.kind() == "export_specifier" && !is_type_only_specifier(node) {
            let Some(name) = node.child_by_field_name("name") else {
                continue;
            };
            let original = node_text(name, source);
            if let Some(registration) = available.get(original) {
                let alias = node
                    .child_by_field_name("alias")
                    .map_or(original, |alias| node_text(alias, source));
                aliases.insert(alias.to_owned(), registration.clone());
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Records default registration names bound by runtime import forms so ambient fallbacks are suppressed.
fn collect_shadowing_imports(
    import: Node<'_>,
    source: &[u8],
    shadowed_defaults: &mut BTreeSet<String>,
) {
    let mut stack = vec![import];
    while let Some(node) = stack.pop() {
        // Every runtime import form binds a local name: a named specifier its alias or name, and a
        // default, namespace or import-equals binding its identifier.
        let local = match node.kind() {
            "import_specifier" if !is_type_only_specifier(node) => node
                .child_by_field_name("alias")
                .or_else(|| node.child_by_field_name("name")),
            "import_clause" | "namespace_import" | "import_require_clause" => {
                first_named_kind(node, "identifier")
            }
            _ => None,
        };
        if let Some(local) = local {
            let local = node_text(local, source);
            if DEFAULT_REGISTRATIONS.contains(&local) {
                shadowed_defaults.insert(local.to_owned());
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Resolves local registrations, their provenance and any source-local failure.
fn resolve_local_module_exports<'tree>(
    (node, source): (Node<'tree>, &[u8]),
    module: &str,
    file_path: &Path,
    resolver: &mut RegistrationResolver,
    discovered: &mut RegistrationDiscovery<'tree>,
    effective_framework: &mut Framework,
    module_paths: &mut BTreeMap<String, std::path::PathBuf>,
) -> Result<Option<RegistrationExports>> {
    let mode = ModuleMode::for_reference(node);
    let outcome = resolver.registration_exports_for(file_path, module, mode)?;
    if outcome.check_package_members {
        discovered
            .package_names
            .entry(module.to_owned())
            .or_insert_with(|| Rc::new(outcome.runtime_names));
    } else if mode == ModuleMode::Import
        && (!outcome.missing_star_targets.is_empty() || !outcome.missing_named_targets.is_empty())
        && outcome.resolution.as_ref().is_some_and(|resolution| {
            super::framework_callbacks::uses_callbacks(resolution.framework)
        })
    {
        discovered.partial_stars.insert(
            module.to_owned(),
            PartialStar {
                targets: outcome.missing_star_targets,
                named_targets: outcome.missing_named_targets,
                runtime_names: outcome.runtime_names,
            },
        );
    }
    if let Some(reason) = outcome.reason {
        if node.kind() == "import_statement" {
            let root = discovered.scoped.root;
            for_each_import_binding(node, source, |binding| {
                if let ImportBinding::Named { exported, local } = binding {
                    if outcome.omitted_named.contains(exported) {
                        discovered
                            .scoped
                            .unresolved_aliases
                            .insert((local.to_owned(), root), (module.to_owned(), mode));
                    }
                }
            });
        }
        discovered
            .unresolved_reasons
            .entry((module.to_owned(), mode))
            .or_insert(UnresolvedModuleReason {
                reason,
                row: node.start_position().row,
                byte_offset: node.start_byte(),
                byte_column: node.start_position().column,
            });
    }
    Ok(outcome.resolution.map(|resolution| {
        if let Some(path) = resolution
            .module_path
            .filter(|_| mode == ModuleMode::Import)
        {
            module_paths.insert(module.to_owned(), path);
        }
        *effective_framework = merge_framework(*effective_framework, resolution.framework);
        resolution.exports
    }))
}

/// Collects scoped registrations from static require or factory bindings and defers identifier alias and namespace propagation.
fn collect_variable_registration<'tree>(
    declaration: Node<'tree>,
    source: &[u8],
    file_path: &Path,
    resolver: &mut RegistrationResolver,
    discovered: &mut RegistrationDiscovery<'tree>,
    effective_framework: &mut Framework,
    module_paths: &mut BTreeMap<String, std::path::PathBuf>,
) -> Result<()> {
    // A variable_declarator always carries a name field (error recovery inserts a MISSING
    // node rather than dropping it), so the absent case is unreachable and simply yields
    // nothing; wrapping the body avoids a defensive branch no input can exercise.
    if let Some(name) = declaration.child_by_field_name("name") {
        if name.kind() == "object_pattern" {
            shadow_pattern_defaults(name, source, &mut discovered.shadowed_defaults);
        }
        let Some(value) = declaration.child_by_field_name("value") else {
            shadow_default_name(name, source, &mut discovered.shadowed_defaults);
            return Ok(());
        };

        // Only var can reinitialize the same binding. A pattern does not assign the
        // initializer itself to its names, so it can only end a previous proof.
        if declaration
            .parent()
            .is_some_and(|parent| parent.kind() == "variable_declaration")
        {
            if name.kind() == "identifier" && is_noop_function(value) {
                let key = discovered.scoped.key(name, node_text(name, source));
                discovered
                    .scoped
                    .writes
                    .entry(key)
                    .or_default()
                    .record_value(declaration, true);
            } else if !discovered.scoped.writes.is_empty() {
                let mut bindings = BTreeSet::new();
                collect_binding_names(name, source, &mut bindings);
                for binding in bindings {
                    let key = discovered.scoped.key(name, &binding);
                    if let Some(writes) = discovered.scoped.writes.get_mut(&key) {
                        // A loop can reach an earlier use again after this initializer.
                        writes.record_value(declaration, false);
                    }
                }
            }
        }

        if value.kind() == "call_expression" {
            let function = call_name(value, source);
            let create_bdd = function.is_some_and(|name| {
                value
                    .child_by_field_name("function")
                    .is_some_and(|callee| discovered.scoped.factory(callee, name))
            });
            // The exports a `require`/`createBdd` binding provides: a recognized package by name, a
            // project-local barrel resolved through the resolver — the CommonJS mirror of a local ESM
            // import — or the Playwright-BDD factory's registrations.
            let exports = if function == Some("require")
                && discovered
                    .loader
                    .is_some_and(|loader| loader.available(value))
            {
                match call_string_argument(value, source) {
                    Some(module) if is_supported_module(module) => {
                        Some(registration_exports_for_module(module))
                    }
                    Some(module) => {
                        let resolved = resolve_local_module_exports(
                            (value, source),
                            module,
                            file_path,
                            resolver,
                            discovered,
                            effective_framework,
                            module_paths,
                        )?;
                        let package_names = discovered.package_names.get(module).cloned();
                        if resolved.is_none() || package_names.is_some() {
                            let missing = UnresolvedNamespace {
                                request: (module.to_owned(), ModuleMode::Require),
                                require_call: true,
                                package_names,
                            };
                            if name.kind() == "object_pattern" {
                                discovered.scoped.unresolved_pattern(name, source, &missing);
                            } else if name.kind() == "identifier" {
                                let key = discovered.scoped.key(name, node_text(name, source));
                                discovered.scoped.unresolved_namespaces.insert(key, missing);
                            }
                        }
                        resolved
                    }
                    None => None,
                }
            } else if create_bdd {
                Some(registration_exports_for_framework(PLAYWRIGHT_BDD))
            } else {
                None
            };
            if let Some(exports) = exports.filter(|exports| !exports.is_empty()) {
                match name.kind() {
                    "object_pattern" => {
                        let mut aliases = RegistrationExports::new();
                        let mut factories = BTreeSet::new();
                        collect_pattern_aliases(
                            name,
                            source,
                            &exports,
                            &mut aliases,
                            &mut factories,
                        );
                        for (local, registration) in aliases {
                            let key = discovered.scoped.key(name, &local);
                            discovered.scoped.aliases.insert(key, registration.clone());
                            discovered.aliases.insert(local, registration);
                        }
                        for local in factories {
                            let key = discovered.scoped.key(name, &local);
                            discovered.scoped.factories.insert(key);
                            discovered.create_bdd_factories.insert(local);
                        }
                    }
                    "identifier" => {
                        let local = node_text(name, source).to_owned();
                        let key = discovered.scoped.key(name, &local);
                        discovered.scoped.namespaces.insert(key, exports.clone());
                        discovered.namespaces.insert(local, exports);
                    }
                    _ => {}
                }
            }
        } else if name.kind() == "object_pattern" && value.kind() == "identifier" {
            discovered
                .namespace_destructures
                .push((name, node_text(value, source).to_owned()));
        } else if name.kind() == "identifier" && value.kind() == "identifier" {
            discovered.assignments.push((
                node_text(name, source).to_owned(),
                node_text(value, source).to_owned(),
            ));
            discovered.scoped_assignments.push((name, value));
        } else if name.kind() == "identifier"
            && matches!(value.kind(), "member_expression" | "subscript_expression")
        {
            discovered.member_reads.push((name, value));
        }

        if name.kind() == "identifier" {
            let local = node_text(name, source);
            if DEFAULT_REGISTRATIONS.contains(&local) {
                discovered.shadowed_defaults.insert(local.to_owned());
            }
        }
    }
    Ok(())
}

/// Collects only bindings with static module evidence for Playwright-BDD's factory.
///
/// The factory name is not treated as an ambient global: unrelated libraries and local helpers
/// commonly use generic factory names, and trusting one would misattribute every destructured
/// registration it returns. ESM aliases retain that evidence through resolved local barrels;
/// CommonJS destructuring requires the exact package specifier.
fn collect_create_bdd_factories(
    root: Node<'_>,
    source: &[u8],
    file_path: &Path,
    resolver: &mut RegistrationResolver,
    loader: &RequireBindings,
) -> Result<BTreeSet<String>> {
    let mut factories = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(node) = pop_runtime_node(&mut stack) {
        match node.kind() {
            "import_statement"
                if import_has_runtime_bindings(node)
                    && (!import_requires_loader(node) || loader.available(node)) =>
            {
                let exports = match import_module(node, source) {
                    Some(module) if is_supported_module(module) => {
                        Some(registration_exports_for_module(module))
                    }
                    Some(module) => resolver
                        .registration_exports_for(
                            file_path,
                            module,
                            ModuleMode::for_reference(node),
                        )?
                        .resolution
                        .map(|resolution| resolution.exports),
                    None => None,
                };
                if let Some(exports) = exports {
                    collect_factory_import_aliases(node, source, &exports, &mut factories);
                }
            }
            "variable_declarator" if is_top_level_variable(node) => {
                let (Some(pattern), Some(value)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) else {
                    push_named_children_reverse(node, &mut stack);
                    continue;
                };
                if pattern.kind() == "object_pattern"
                    && value.kind() == "call_expression"
                    && call_name(value, source) == Some("require")
                    && loader.available(value)
                    && call_string_argument(value, source)
                        == Some(super::frameworks::PLAYWRIGHT_MODULE)
                {
                    collect_named_binding_aliases(
                        pattern,
                        source,
                        "pair_pattern",
                        "createBdd",
                        &mut factories,
                    );
                    let mut cursor = pattern.walk();
                    for binding in pattern.named_children(&mut cursor) {
                        if binding.kind() == "shorthand_property_identifier_pattern"
                            && node_text(binding, source) == "createBdd"
                        {
                            factories.insert("createBdd".to_owned());
                        }
                    }
                }
            }
            _ => {}
        }
        push_named_children_reverse(node, &mut stack);
    }
    Ok(factories)
}

/// Records runtime named imports whose resolved export kind is a registration factory.
fn collect_factory_import_aliases(
    import: Node<'_>,
    source: &[u8],
    exports: &RegistrationExports,
    factories: &mut BTreeSet<String>,
) {
    let mut stack = vec![import];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_specifier" && !is_type_only_specifier(node) {
            if let Some(name) = node.child_by_field_name("name") {
                let imported = node_text(name, source);
                if exports
                    .get(imported)
                    .is_some_and(|export| export.kind == RegistrationExportKind::Factory)
                {
                    let local = node
                        .child_by_field_name("alias")
                        .map_or(imported, |alias| node_text(alias, source));
                    factories.insert(local.to_owned());
                }
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Collects aliases for the requested binding name and node kind when the alias text contains only accepted identifier characters.
fn collect_named_binding_aliases(
    root: Node<'_>,
    source: &[u8],
    binding_kind: &str,
    expected: &str,
    aliases: &mut BTreeSet<String>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == binding_kind && !is_type_only_specifier(node) {
            if let Some(name) = node
                .child_by_field_name("name")
                .or_else(|| node.child_by_field_name("key"))
            {
                if node_text(name, source) == expected {
                    let alias = node
                        .child_by_field_name("alias")
                        .or_else(|| node.child_by_field_name("value"))
                        .map_or(expected, |alias| node_text(alias, source));
                    if alias.chars().all(is_identifier_character) {
                        aliases.insert(alias.to_owned());
                    }
                }
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Completed writes to a binding. Only a definite function replacement can silence a call.
#[derive(Default)]
struct BindingWrites {
    block: Option<usize>,
    assignments: BTreeMap<usize, bool>,
    uncertain: bool,
}

impl BindingWrites {
    /// Record the value only after the assignment has completed.
    fn record(&mut self, target: Node<'_>) {
        let Some(assignment) = target
            .parent()
            .filter(|node| node.kind() == "assignment_expression")
        else {
            self.uncertain = true;
            return;
        };
        let helper = assignment
            .child_by_field_name("right")
            .is_some_and(is_noop_function);
        self.record_value(assignment, helper);
    }

    /// Both assignments and initialized var declarations can replace the callee.
    fn record_value(&mut self, write: Node<'_>, helper: bool) {
        let Some(block) = statement_list(write) else {
            self.uncertain = true;
            return;
        };
        self.uncertain |= *self.block.get_or_insert(block) != block;
        self.assignments.insert(write.end_byte(), helper);
    }

    /// The preceding assignment must overwrite this alias on the path to this use.
    fn replaced_before(&self, usage: Node<'_>) -> bool {
        if self.uncertain
            || !self
                .assignments
                .range(..=usage.start_byte())
                .next_back()
                .is_some_and(|(_, &helper)| helper)
        {
            return false;
        }
        // A reached inner block follows the earlier write in its enclosing
        // statement list. Function bodies and instance fields can run later.
        let boundary = nearest_function_scope(usage.parent());
        std::iter::successors(usage.parent(), |node| node.parent())
            .take_while(|node| Some(*node) != boundary && node.kind() != "class_body")
            .any(|node| Some(node.id()) == self.block)
    }
}

/// A replacement can still forward a registration from its body or a parameter default.
/// Suppress diagnostics only for an empty function with plain parameter bindings.
fn is_noop_function(value: Node<'_>) -> bool {
    // fail-closed: an unknown or incomplete value cannot silence a warning.
    let Some(function) = unwrap_registration_callee(value).filter(|node| {
        matches!(
            node.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) && !node.has_error()
    }) else {
        return false;
    };
    let plain = if let Some(parameters) = function.child_by_field_name("parameters") {
        parameters
            .named_children(&mut parameters.walk())
            .all(|param| {
                matches!(param.kind(), "identifier" | "comment")
                    || (matches!(param.kind(), "required_parameter" | "optional_parameter")
                        && param
                            .child_by_field_name("pattern")
                            .is_some_and(|pattern| pattern.kind() == "identifier")
                        && param.child_by_field_name("value").is_none()
                        && param.child_by_field_name("decorator").is_none())
            })
    } else {
        function
            .child_by_field_name("parameter")
            .is_some_and(|parameter| parameter.kind() == "identifier")
    };
    plain
        && function.child_by_field_name("body").is_some_and(|body| {
            body.kind() == "statement_block"
                && body
                    .named_children(&mut body.walk())
                    .all(|node| matches!(node.kind(), "comment" | "empty_statement"))
        })
}

/// A standalone expression or declarator shares execution order with its statement list.
fn statement_list(expression: Node<'_>) -> Option<usize> {
    let statement = expression.parent().filter(|node| {
        matches!(
            node.kind(),
            "expression_statement" | "variable_declaration" | "lexical_declaration"
        )
    })?;
    statement
        .parent()
        .filter(|node| matches!(node.kind(), "program" | "statement_block"))
        .map(|node| node.id())
}

/// Records binding writes through supported assignment patterns; property writes do not replace wrapper identity.
fn collect_wrapper_writes(
    node: Node<'_>,
    source: &[u8],
    discovered: &mut RegistrationDiscovery<'_>,
) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            let key = discovered.scoped.key(node, node_text(node, source));
            discovered.wrapper_writes.insert(key.clone());
            discovered
                .scoped
                .writes
                .entry(key)
                .or_default()
                .record(node);
        }
        "pair_pattern" | "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(value) = node
                .child_by_field_name("value")
                .or_else(|| node.child_by_field_name("left"))
            {
                collect_wrapper_writes(value, source, discovered);
            }
        }
        "object_pattern" | "array_pattern" | "rest_pattern" | "parenthesized_expression" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_wrapper_writes(child, source, discovered);
            }
        }
        _ => {}
    }
}

/// Records identifier assignment aliases and marks default registration names as shadowed.
fn collect_assignment<'tree>(
    assignment: Node<'tree>,
    source: &[u8],
    discovered: &mut RegistrationDiscovery<'tree>,
) {
    let (Some(left), Some(right)) = (
        assignment.child_by_field_name("left"),
        assignment.child_by_field_name("right"),
    ) else {
        return;
    };
    if left.kind() != "identifier" {
        return;
    }
    let local = node_text(left, source);
    if DEFAULT_REGISTRATIONS.contains(&local) {
        discovered.shadowed_defaults.insert(local.to_owned());
    }
    if right.kind() == "identifier" {
        discovered
            .assignments
            .push((local.to_owned(), node_text(right, source).to_owned()));
        discovered.scoped_assignments.push((left, right));
    } else if matches!(right.kind(), "member_expression" | "subscript_expression") {
        discovered.member_reads.push((left, right));
    }
}

/// Suppresses an ambient default registration when a named declaration uses that name.
fn shadow_named_declaration(
    declaration: Node<'_>,
    source: &[u8],
    shadowed_defaults: &mut BTreeSet<String>,
) {
    if let Some(name) = declaration.child_by_field_name("name") {
        shadow_default_name(name, source, shadowed_defaults);
    }
}

/// Records a supported identifier node when its spelling matches an ambient default registration.
fn shadow_default_name(name: Node<'_>, source: &[u8], shadowed_defaults: &mut BTreeSet<String>) {
    if matches!(
        name.kind(),
        "identifier" | "type_identifier" | "shorthand_property_identifier_pattern"
    ) {
        let name = node_text(name, source);
        if DEFAULT_REGISTRATIONS.contains(&name) {
            shadowed_defaults.insert(name.to_owned());
        }
    }
}

/// Walks binding positions in a pattern, excluding property keys and default-value expressions from shadowing.
fn shadow_pattern_defaults(
    pattern: Node<'_>,
    source: &[u8],
    shadowed_defaults: &mut BTreeSet<String>,
) {
    let mut stack = vec![pattern];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                shadow_default_name(node, source, shadowed_defaults);
            }
            // The key names an object property; only the value introduces a local binding.
            "pair_pattern" => {
                if let Some(value) = node.child_by_field_name("value") {
                    stack.push(value);
                }
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = node
                    .child_by_field_name("left")
                    .or_else(|| node.named_child(0))
                {
                    stack.push(left);
                }
            }
            _ => push_named_children_reverse(node, &mut stack),
        }
    }
}

/// Returns a plain identifier callee, or `None` for member calls and other callee forms.
fn call_name<'a>(call: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let function = call.child_by_field_name("function")?;
    (function.kind() == "identifier").then(|| node_text(function, source))
}

/// Returns the first direct named child of the requested syntax kind.
fn first_named_kind<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    let mut cursor = node.walk();
    let found = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == kind);
    found
}

/// Collects known registration or factory aliases from direct object-pattern bindings with accepted identifier text.
fn collect_pattern_aliases(
    pattern: Node<'_>,
    source: &[u8],
    exports: &RegistrationExports,
    aliases: &mut RegistrationExports,
    create_bdd_factories: &mut BTreeSet<String>,
) {
    for (original, alias) in pattern_bindings(pattern, source) {
        if let Some(registration) = exports.get(original.as_ref()) {
            // A destructured factory (Playwright-BDD's `createBdd`) enters the factory path, as
            // it does for an ESM import; every other export is a call alias.
            if registration.kind == RegistrationExportKind::Factory {
                create_bdd_factories.insert(alias.to_owned());
            } else {
                aliases.insert(alias.to_owned(), registration.clone());
            }
        }
    }
}

/// The `(exported, local)` names an object pattern binds, as `{ Given }`, `{ Given: G }` or either
/// with a default value; a rest element and a nested pattern bind no name a call can start from.
fn pattern_bindings<'source>(
    pattern: Node<'_>,
    source: &'source [u8],
) -> Vec<(Cow<'source, str>, &'source str)> {
    let mut cursor = pattern.walk();
    pattern
        .named_children(&mut cursor)
        .filter_map(|child| match child.kind() {
            "shorthand_property_identifier_pattern" => Some((child, child)),
            "pair_pattern" => child
                .child_by_field_name("key")
                .zip(child.child_by_field_name("value").and_then(without_default)),
            "object_assignment_pattern" => child
                .child_by_field_name("left")
                .map(|local| (local, local)),
            _ => None, // fail-closed: a rest element's member calls report by name
        })
        .filter_map(|(key, local)| {
            let member = match key.kind() {
                "string" => Cow::Owned(static_string_key(key, source)?),
                "computed_property_name" => {
                    let value = unwrap_registration_callee(key.named_child(0)?)?;
                    Cow::Owned(static_string_key(value, source)?)
                }
                _ => Cow::Borrowed(node_text(key, source)),
            };
            Some((member, node_text(local, source)))
        })
        .filter(|(_, local)| local.chars().all(is_identifier_character))
        .collect()
}

/// Checks whether a node sits inside an ambient (`declare`) declaration, which is erased.
fn is_ambient(node: Node<'_>) -> bool {
    std::iter::successors(node.parent(), |ancestor| ancestor.parent())
        .any(|ancestor| ancestor.kind() == "ambient_declaration")
}

/// The bound target of a pattern element, without its default value (`G` for `G = fallback`).
fn without_default(element: Node<'_>) -> Option<Node<'_>> {
    if element.kind() == "assignment_pattern" {
        element.child_by_field_name("left")
    } else {
        Some(element)
    }
}

/// Records an `import X = ns.Member` binding: at the top level `X` shadows the ambient
/// registration of that name, and a namespace member is resolved once every import is known.
fn collect_import_alias<'tree>(
    alias: Node<'tree>,
    source: &[u8],
    discovered: &mut RegistrationDiscovery<'tree>,
) {
    // An import alias always names its binding first, then the entity it aliases.
    // An erased `declare namespace` binds nothing at runtime.
    let name = alias.named_child(0).filter(|_| !is_ambient(alias));
    if let Some(name) = name.filter(|_| is_module_declaration(alias)) {
        shadow_default_name(name, source, &mut discovered.shadowed_defaults);
    }
    let member = alias
        .named_child(1)
        .filter(|target| target.kind() == "nested_identifier")
        .and_then(|target| {
            target
                .child_by_field_name("object")
                .filter(|object| object.kind() == "identifier")
                .zip(target.child_by_field_name("property"))
        });
    if let Some((name, (object, property))) = name.zip(member) {
        discovered.namespace_aliases.push((
            name,
            node_text(object, source).to_owned(),
            node_text(property, source).to_owned(),
        ));
    }
}

/// Accepts alphanumeric characters, underscores, and dollar signs for alias-text filtering.
fn is_identifier_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}
