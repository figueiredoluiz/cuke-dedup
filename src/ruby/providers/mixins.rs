//! Load-time composition between suite-owned Ruby declarations.

use super::{Graph, Node, Position};
use crate::contained_read::input::InputRoots;
use crate::resource_limits::{WorkBudget, MAX_DEPENDENCY_CANDIDATE_PROBES};
use crate::ruby::dependencies::{current_load_target, static_load_request};
use crate::ruby::{bindings::semantic_children, load_phase, protected_method, text};
use crate::source_adapter::{LoadRequestEvidence, SourceLoadRequest};
use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// A prepared eager request whose runtime identity is needed through finalization.
pub(super) struct MixinLoad {
    caller: Arc<Path>,
    request: Arc<SourceLoadRequest>,
    target: Arc<Path>,
}

impl MixinLoad {
    /// Checks that the request still resolves to its prepared canonical target. Without
    /// authorized roots the prepared identity cannot be rechecked, so the load fails closed.
    pub(super) fn current(&self, roots: Option<&InputRoots<'_>>, probes: &mut WorkBudget) -> bool {
        // fail-closed: a load without authorized roots cannot revalidate its target.
        let Some(roots) = roots else {
            return false;
        };
        current_load_target(roots, &self.request, &self.target, &self.caller, probes)
            .is_ok_and(|matches| matches)
    }
}

pub(super) struct MixinProof {
    pub(super) sites: Vec<BTreeSet<usize>>,
    pub(super) superclasses: Vec<BTreeSet<usize>>,
    pub(super) constants: Vec<BTreeSet<usize>>,
    pub(super) local_declarations: BTreeMap<usize, BTreeSet<usize>>,
    pub(super) paths: Vec<Arc<Path>>,
    pub(super) loads: Vec<MixinLoad>,
}

/// Identity shared by reopenings whose complete lexical path is known.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum NamespaceOwner<'a> {
    Named(Vec<&'a str>),
    Body(usize, usize),
}

const MAX_NAMESPACE_SEGMENTS: usize = 64;
// Charge a full bounded owner key plus position and table storage before retaining a declaration.
const NAMESPACE_ENTRY_BYTES: usize = 2 * MAX_NAMESPACE_SEGMENTS * size_of::<&str>() + 256;

type ShadowSites = BTreeMap<(usize, usize), Vec<Position>>;

#[derive(Default)]
pub(super) struct MixinShadows {
    pub(super) sites: ShadowSites,
    local_declarations: BTreeMap<usize, BTreeSet<usize>>,
}

impl<'a> Graph<'a> {
    /// Proves mixin calls for a closed suite with fully resolved load-time dependencies.
    pub(super) fn load_mixins(&self, roots: Option<&InputRoots<'_>>) -> Option<MixinProof> {
        if self.begin_proof_pass()
            || self.units.iter().any(|input| {
                !input.mixin_encoding_supported
                    || self.charge_proof_work(
                        input
                            .original_source()
                            .len()
                            .saturating_add(input.tree.root_node().descendant_count()),
                    )
            })
        {
            return None;
        }
        let superclasses = self.struct_superclasses()?;
        let constants = if self.constant_shapes_closed(&superclasses) {
            self.load_constants()?
        } else {
            vec![BTreeSet::new(); self.units.len()]
        };
        let operands = self.mixin_operands()?;
        let mut lexical_declarations = LexicalDeclarations::new();
        let shadows = self.mixin_shadows(&operands, &mut lexical_declarations)?;
        let mut result = Vec::with_capacity(self.units.len());
        for (unit, input) in self.units.iter().enumerate() {
            let root = input.tree.root_node();
            let declarations = semantic_children(root);
            if self.charge_proof_work(declarations.len()) {
                return None;
            }
            let mut sites = BTreeSet::new();
            for declaration in declarations {
                if !self.fresh_root(declaration, &input.source) {
                    continue;
                }
                let Some(body) = plain_body(declaration, &input.source, Some(&constants[unit]))
                else {
                    continue;
                };
                if self.charge_proof_work(body.len()) {
                    return None;
                }
                let mut ancestor_constants = BTreeSet::new();
                for call in body {
                    if self.local_mixin(
                        unit,
                        declaration,
                        call,
                        &operands,
                        &shadows.sites,
                        &mut ancestor_constants,
                    ) {
                        sites.insert(call.start_byte());
                    }
                }
            }
            if self.budget_exhausted()
                || !load_phase::closed_statements(
                    root,
                    &input.source,
                    Some(&sites),
                    Some(&superclasses[unit]),
                    Some(&constants[unit]),
                )
                || !load_phase::mixin_eager_calls_supported(root, &input.source, |work| {
                    !self.charge_proof_work(work)
                })
                || !load_phase::mixin_syntax_supported(input.original_source(), root, |work| {
                    !self.charge_proof_work(work)
                })
            {
                return None;
            }
            result.push(sites);
        }
        if result.iter().all(BTreeSet::is_empty)
            && superclasses.iter().all(BTreeSet::is_empty)
            && constants.iter().all(BTreeSet::is_empty)
        {
            return None;
        }
        self.check_declaration_kinds(&mut lexical_declarations, &shadows.local_declarations)?;
        // Every edge shares its caller and target with the prepared file snapshots.
        let paths: Vec<_> = self
            .units
            .iter()
            .map(|unit| Arc::from(unit.canonical_path.as_path()))
            .collect();
        Some(MixinProof {
            sites: result,
            superclasses,
            constants,
            local_declarations: shadows.local_declarations,
            loads: self.current_mixin_loads(roots, &paths)?,
            paths,
        })
    }

    /// Proves constructor identities without expanding inherited value or handler authority.
    fn struct_superclasses(&self) -> Option<Vec<BTreeSet<usize>>> {
        let mut result = vec![BTreeSet::new(); self.units.len()];
        let candidates: Vec<_> = self
            .classes
            .iter()
            .flat_map(|(key, declarations)| {
                declarations.iter().filter_map(move |&(unit, declaration)| {
                    load_phase::struct_receiver(declaration, &self.units[unit].source)
                        .map(|receiver| (key, unit, declaration, receiver))
                })
            })
            .collect();
        if candidates.is_empty() {
            return Some(result);
        }
        let bindings = self.struct_bindings()?;
        for (key, unit, declaration, receiver) in candidates {
            if self.charge_proof_work(key.len()) {
                return None;
            }
            if self.struct_identity(key, &bindings, receiver, unit) {
                result[unit].insert(declaration.start_byte());
            }
        }
        Some(result)
    }

    /// Identity cannot come from a shadowed builtin or an ambiguously declared subclass.
    fn struct_identity(
        &self,
        key: &str,
        bindings: &BTreeMap<&str, usize>,
        receiver: Node<'_>,
        unit: usize,
    ) -> bool {
        key.rsplit("::")
            .next()
            .is_some_and(|leaf| bindings.get(leaf) == Some(&1))
            && self.reference(receiver, unit).as_deref() == Some("Struct")
            && !self.namespaces.contains_key("Struct")
            && !self.definitions.contains_key("Struct")
    }

    /// Indexes conflicting leaves conservatively without a new qualified-name resolver.
    fn struct_bindings(&self) -> Option<BTreeMap<&str, usize>> {
        // Leaf uniqueness also rejects differently qualified spellings of one reopened owner.
        let mut bindings = BTreeMap::<_, usize>::new();
        for (key, count) in self
            .namespaces
            .iter()
            .map(|(key, count)| (key, *count))
            .chain(self.definitions.keys().map(|key| (key, 1)))
        {
            if self.charge_proof_work(key.len()) || !self.admit_shadow_entries(1) {
                return None;
            }
            let leaf = key.rsplit("::").next()?;
            *bindings.entry(leaf).or_default() += count;
        }
        Some(bindings)
    }

    /// Validates and retains the exact top-level requests used by the graph.
    fn current_mixin_loads(
        &self,
        roots: Option<&InputRoots<'_>>,
        paths: &[Arc<Path>],
    ) -> Option<Vec<MixinLoad>> {
        let mut edges = BTreeMap::new();
        for edge in self.edges {
            if let (Some(&from), Some(&to)) = (
                self.unit_ids.get(&edge.location.path),
                self.unit_ids.get(&edge.target),
            ) {
                if paths[to].as_ref() != edge.target.as_path() {
                    return None;
                }
                let position = (from, edge.location.line, edge.location.column);
                if self.charge_proof_work(1) || edges.insert(position, (to, edge)).is_some() {
                    return None;
                }
            }
        }
        let mut loads = Vec::new();
        let mut probes = WorkBudget::new(MAX_DEPENDENCY_CANDIDATE_PROBES);
        for (unit, input) in self.units.iter().enumerate() {
            for call in load_phase::load_requires(input.tree.root_node(), &input.source) {
                if self.charge_proof_work(1) {
                    return None;
                }
                let (target, edge) = edges.remove(&self.position(unit, call, false))?;
                let (method, path) = static_load_request(call, &input.source)?;
                let request = match &edge.request {
                    LoadRequestEvidence::Unproven => return None, // fail-closed: no load identity.
                    LoadRequestEvidence::BudgetExceeded => {
                        self.mixin_request_budget_exceeded.set(true);
                        return None;
                    }
                    LoadRequestEvidence::Recorded(request) => request,
                };
                if request.method != method || request.path != path {
                    return None;
                }
                let load = MixinLoad {
                    caller: Arc::clone(&paths[unit]),
                    request: Arc::clone(request),
                    target: Arc::clone(&paths[target]),
                };
                if !load.current(roots, &mut probes) {
                    return None;
                }
                loads.push(load);
            }
        }
        edges.is_empty().then_some(loads)
    }

    /// Indexes each allowable operand once, including a module that extends itself.
    fn mixin_operands(&self) -> Option<BTreeMap<&str, usize>> {
        let mut operands = BTreeMap::new();
        for (name, (unit, declaration)) in &self.root_modules {
            let source = &self.units[*unit].source;
            if !self.fresh_root(*declaration, source) {
                continue;
            }
            let Some(body) = plain_body(*declaration, source, None) else {
                continue;
            };
            if self.charge_proof_work(body.len().saturating_add(1)) {
                return None;
            }
            if body.into_iter().all(|statement| {
                statement.kind() == "method"
                    || mixin_operand(statement, source)
                        .is_some_and(|(op, arg)| op == "extend" && arg.kind() == "self")
            }) {
                operands.insert(name.as_str(), operands.len());
            }
        }
        Some(operands)
    }

    /// Recognizes an unconditional declaration of a new, unaliased root class or module.
    fn fresh_root(&self, declaration: Node<'_>, source: &str) -> bool {
        // fail-closed: unnamed declarations do not establish a root constant.
        let Some(name) = declaration.child_by_field_name("name") else {
            return false;
        };
        if !matches!(declaration.kind(), "class" | "module")
            || declaration.child_by_field_name("superclass").is_some()
        {
            return false;
        }
        // The Ruby grammar admits a constant or scoped name on a class or module.
        let spelled = text(name, source);
        let key = if name.kind() == "constant" {
            spelled
        } else {
            // fail-closed: only an explicitly rooted name is independent of its lexical scope.
            let Some(rooted) = spelled.strip_prefix("::") else {
                return false;
            };
            rooted
        };
        load_phase::fresh_path(key, false)
            && self.namespaces.get(key) == Some(&1)
            && !self.definitions.contains_key(key)
    }

    /// Resolves only direct mixin syntax whose operand and receiving declaration are proven.
    fn local_mixin(
        &self,
        unit: usize,
        receiver: Node<'_>,
        call: Node<'_>,
        operands: &BTreeMap<&str, usize>,
        shadows: &ShadowSites,
        ancestor_constants: &mut BTreeSet<usize>,
    ) -> bool {
        let source = &self.units[unit].source;
        // fail-closed: unrecognized calls stay outside the load-phase proof.
        let Some((operation, argument)) = mixin_operand(call, source) else {
            return false;
        };
        if argument.kind() == "self" {
            return operation == "extend" && receiver.kind() == "module";
        }
        let name = match argument.kind() {
            "constant" => Some(argument),
            "scope_resolution" if argument.child_by_field_name("scope").is_none() => {
                argument.child_by_field_name("name")
            }
            _ => None, // fail-closed: no proof for dynamic or nested operands.
        };
        // fail-closed: an unproven operand cannot acquire mixin trust.
        let Some(name) = name else { return false };
        let key = text(name, source);
        // fail-closed: only known suite-owned module operands are eligible.
        let Some(&operand) = operands.get(key) else {
            return false;
        };
        if (argument.kind() == "constant" && ancestor_constants.contains(&operand))
            // This result is only retained after all eager edges and load-phase calls are checked.
            || !self.namespace_available_with_inheritance(key, unit, call, true)
        {
            return false;
        }
        if matches!(operation, "include" | "prepend") {
            for ((owner, child), sites) in shadows.range((operand, 0)..) {
                if *owner != operand {
                    break;
                }
                if self.charge_proof_work(sites.len()) {
                    return false;
                }
                if sites.iter().all(|&start| {
                    self.available_with_inheritance(
                        start,
                        self.position(unit, receiver, true),
                        &mut BTreeSet::new(),
                        true,
                    )
                }) {
                    continue;
                }
                ancestor_constants.insert(*child);
            }
        }
        true
    }
}

/// Visits namespace declarations in eager top-level and class/module statement lists.
pub(super) fn eager_declarations(
    root: Node<'_>,
) -> impl Iterator<Item = (Option<Node<'_>>, Node<'_>)> {
    let mut pending: Vec<_> = semantic_children(root)
        .into_iter()
        .map(|node| (None, node))
        .collect();
    std::iter::from_fn(move || {
        while let Some((owner, node)) = pending.pop() {
            if !matches!(node.kind(), "class" | "module") {
                continue;
            }
            if let Some(body) = node.child_by_field_name("body") {
                pending.extend(
                    semantic_children(body)
                        .into_iter()
                        .map(|child| (Some(node), child)),
                );
            }
            return Some((owner, node));
        }
        None
    })
}

/// Gives the last parent and leaf names a declaration can use without relying on a root lookup.
fn declared_child<'a>(
    declaration: Node<'_>,
    owner: Option<Node<'_>>,
    source: &'a str,
) -> Option<(&'a str, &'a str)> {
    let name = declaration.child_by_field_name("name")?;
    let spelling = text(name, source).trim_start_matches("::");
    if let Some((parent, leaf)) = spelling.rsplit_once("::") {
        return Some((parent.rsplit("::").next()?, leaf));
    }
    if name.kind() != "constant" {
        return None;
    }
    let parent = owner?.child_by_field_name("name")?;
    Some((text(parent, source).rsplit("::").next()?, spelling))
}

pub(super) type LexicalDeclarations<'a> = BTreeMap<(usize, usize), BTreeMap<&'a str, usize>>;
type DeclarationParents<'a> = BTreeSet<Option<Vec<&'a str>>>;

struct Reopening<'a> {
    is_class: bool,
    site: (usize, usize),
    parents: Vec<Vec<&'a str>>,
}

impl<'a> Graph<'a> {
    /// Charges index entries before retaining them and records a refused allocation.
    pub(super) fn admit_shadow_entries(&self, count: usize) -> bool {
        let mut budget = self.mixin_metadata.get();
        let exceeded = budget.charge(NAMESPACE_ENTRY_BYTES.saturating_mul(count));
        self.mixin_metadata.set(budget);
        !exceeded
    }

    /// Builds the established lexical owner of a plain or explicitly rooted class or module.
    fn namespace_owner(&self, unit: usize, declaration: Node<'_>) -> Option<NamespaceOwner<'a>> {
        let source = &self.units[unit].source;
        let mut segments = Vec::new();
        for scope in std::iter::successors(Some(declaration), Node::parent)
            .filter(|scope| matches!(scope.kind(), "class" | "module"))
        {
            let name = scope.child_by_field_name("name")?;
            let spelling = text(name, source);
            if self.charge_proof_work(spelling.len().saturating_add(1)) {
                return None;
            }
            if name.kind() == "constant" {
                segments.push(spelling);
            } else if spelling.starts_with("::")
                || scope
                    .parent()
                    .is_some_and(|parent| parent.kind() == "program")
            {
                segments.extend(
                    spelling
                        .trim_start_matches("::")
                        .rsplit("::")
                        .take(MAX_NAMESPACE_SEGMENTS + 1 - segments.len()),
                );
                break;
            } else {
                return Some(NamespaceOwner::Body(unit, declaration.id()));
            }
            if segments.len() > MAX_NAMESPACE_SEGMENTS {
                return Some(NamespaceOwner::Body(unit, declaration.id()));
            }
        }
        if segments.len() > MAX_NAMESPACE_SEGMENTS {
            return Some(NamespaceOwner::Body(unit, declaration.id()));
        }
        segments.reverse();
        Some(NamespaceOwner::Named(segments))
    }

    /// Resolves a qualified child's parent from root syntax or an earlier direct lexical binding.
    fn qualified_owner(
        &self,
        unit: usize,
        declaration: Node<'_>,
        lexical: Option<Node<'_>>,
        prefix: &'a str,
        lexical_declarations: &mut LexicalDeclarations<'a>,
    ) -> Option<NamespaceOwner<'a>> {
        if self.charge_proof_work(prefix.len()) {
            return None;
        }
        let mut segments = if let Some(scope) = lexical {
            let first = prefix.split("::").next()?;
            let earlier = self.lexical_declarations(unit, scope, lexical_declarations)?;
            if earlier
                .get(first)
                .is_none_or(|&start| start >= declaration.start_byte())
            {
                return None;
            }
            // fail-closed: an unknown lexical parent cannot establish qualified ownership.
            let NamespaceOwner::Named(segments) = self.namespace_owner(unit, scope)? else {
                return None;
            };
            segments
        } else {
            Vec::new()
        };
        segments.extend(
            prefix
                .split("::")
                .take(MAX_NAMESPACE_SEGMENTS + 1 - segments.len()),
        );
        // Extraction still requires all intermediate prefixes to exist.
        (segments.len() <= MAX_NAMESPACE_SEGMENTS).then_some(NamespaceOwner::Named(segments))
    }

    /// Indexes each direct plain declaration's earliest site in this lexical body once.
    fn lexical_declarations<'index>(
        &self,
        unit: usize,
        owner: Node<'_>,
        index: &'index mut LexicalDeclarations<'a>,
    ) -> Option<&'index BTreeMap<&'a str, usize>> {
        let declarations = match index.entry((unit, owner.id())) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                if !self.admit_shadow_entries(1) {
                    return None;
                }
                let body = owner.child_by_field_name("body")?;
                let mut cursor = body.walk();
                let mut declarations = BTreeMap::new();
                for statement in body.named_children(&mut cursor) {
                    if self.charge_proof_work(1) {
                        return None;
                    }
                    let Some(name) = statement.child_by_field_name("name").filter(|name| {
                        matches!(statement.kind(), "class" | "module") && name.kind() == "constant"
                    }) else {
                        continue;
                    };
                    let name = text(name, &self.units[unit].source);
                    if self.charge_proof_work(name.len()) {
                        return None;
                    }
                    if let Entry::Vacant(first) = declarations.entry(name) {
                        if !self.admit_shadow_entries(1) {
                            return None;
                        }
                        first.insert(statement.start_byte());
                    }
                }
                entry.insert(declarations)
            }
        };
        Some(declarations)
    }

    /// Indexes only load-time declarations that can shadow an admitted mixin operand.
    pub(super) fn mixin_shadows(
        &self,
        operands: &BTreeMap<&str, usize>,
        lexical_declarations: &mut LexicalDeclarations<'a>,
    ) -> Option<MixinShadows> {
        let mut local = BTreeMap::<_, Vec<Position>>::new();
        let mut candidates = Vec::new();
        for (unit, input) in self.units.iter().enumerate() {
            let source = &input.source;
            for (owner, declaration) in eager_declarations(input.tree.root_node()) {
                if self.charge_proof_work(1) {
                    return None;
                }
                let name = declaration.child_by_field_name("name")?;
                let spelling = text(name, source);
                if name.kind() == "constant" {
                    if let Some(scope) = owner.filter(|_| operands.contains_key(spelling)) {
                        if !self.admit_shadow_entries(1) {
                            return None;
                        }
                        local
                            .entry((self.namespace_owner(unit, scope)?, spelling))
                            .or_default()
                            .push(self.position(unit, declaration, false));
                    }
                    continue;
                }
                let absolute = spelling.starts_with("::");
                let spelling = spelling.trim_start_matches("::");
                if let Some((prefix, child)) = spelling
                    .rsplit_once("::")
                    .filter(|(_, child)| operands.contains_key(child))
                {
                    let lexical = owner.filter(|_| !absolute);
                    let owner = self.qualified_owner(
                        unit,
                        declaration,
                        lexical,
                        prefix,
                        lexical_declarations,
                    );
                    if self.budget_exhausted() || !self.mixin_metadata.get().fits(0) {
                        return None;
                    }
                    if let Some(owner) = owner {
                        if !self.admit_shadow_entries(1) {
                            return None;
                        }
                        local.entry((owner, child)).or_default().push(self.position(
                            unit,
                            declaration,
                            false,
                        ));
                    }
                }
                if let Some((first, remainder)) = spelling.split_once("::") {
                    if let Some(&root) = operands.get(first) {
                        let child = remainder.split("::").next()?;
                        let shadow = operands.get(child).copied();
                        let local_declaration = (!absolute
                            && owner.is_some()
                            && remainder == child
                            && declaration.child_by_field_name("body").is_none())
                        .then_some(child);
                        if shadow.is_some() || local_declaration.is_some() {
                            if !self.admit_shadow_entries(1) {
                                return None;
                            }
                            candidates.push((
                                unit,
                                declaration,
                                first,
                                root,
                                shadow,
                                absolute,
                                local_declaration,
                            ));
                        }
                    }
                }
            }
        }
        let mut shadows = MixinShadows::default();
        let mut reopenings = BTreeMap::new();
        for (unit, declaration, first, root, shadow, absolute, local_declaration) in candidates {
            if self.budget_exhausted() {
                return None;
            }
            let use_site = self.position(unit, declaration, false);
            let mut possible_parents = local_declaration.map(|_| Vec::new());
            let local_owner = !absolute
                && std::iter::successors(declaration.parent(), Node::parent)
                    .filter(|scope| matches!(scope.kind(), "class" | "module"))
                    .take(MAX_NAMESPACE_SEGMENTS)
                    .any(|scope| {
                        if self.charge_proof_work(1) {
                            return false;
                        }
                        // fail-closed: budget exhaustion prevents any owner proof.
                        let Some(owner) = self.namespace_owner(unit, scope) else {
                            return false;
                        };
                        match &owner {
                            NamespaceOwner::Named(path) => {
                                if let Some(parents) = &mut possible_parents {
                                    let mut parent = path.clone();
                                    parent.push(first);
                                    parents.push(parent);
                                }
                            }
                            NamespaceOwner::Body(..) => possible_parents = None,
                        }
                        local.get(&(owner, first)).is_some_and(|declarations| {
                            !self.charge_proof_work(declarations.len())
                                && declarations.iter().any(|&earlier| {
                                    self.available_with_inheritance(
                                        use_site,
                                        earlier,
                                        &mut BTreeSet::new(),
                                        true,
                                    )
                                })
                        })
                    });
            if !local_owner {
                if let Some(child) = shadow {
                    shadows
                        .sites
                        .entry((root, child))
                        .or_default()
                        .push(use_site);
                }
            } else if let (Some(leaf), Some(parents)) = (local_declaration, possible_parents) {
                if !self.admit_shadow_entries(parents.len()) {
                    return None;
                }
                reopenings
                    .entry((first, leaf))
                    .or_insert_with(Vec::new)
                    .push(Reopening {
                        is_class: declaration.kind() == "class",
                        site: (unit, declaration.start_byte()),
                        parents,
                    });
            }
        }
        if self.budget_exhausted() {
            return None;
        }
        shadows.local_declarations =
            self.compatible_reopenings(reopenings, lexical_declarations)?;
        Some(shadows)
    }

    /// Finds the declaration's full parent when its lexical prefix is established.
    fn declared_parent(
        &self,
        unit: usize,
        declaration: Node<'_>,
        owner: Option<Node<'_>>,
        lexical_declarations: &mut LexicalDeclarations<'a>,
    ) -> Option<Vec<&'a str>> {
        let name = declaration.child_by_field_name("name")?;
        let parent = if name.kind() == "constant" {
            match owner {
                Some(owner) => self.namespace_owner(unit, owner)?,
                None => return Some(Vec::new()),
            }
        } else {
            let spelling = text(name, &self.units[unit].source);
            let absolute = spelling.starts_with("::");
            let Some((prefix, _)) = spelling.trim_start_matches("::").rsplit_once("::") else {
                return absolute.then(Vec::new);
            };
            self.qualified_owner(
                unit,
                declaration,
                owner.filter(|_| !absolute),
                prefix,
                lexical_declarations,
            )?
        };
        match parent {
            NamespaceOwner::Named(segments) => Some(segments),
            NamespaceOwner::Body(..) => None,
        }
    }

    /// Indexes declarations whose complete path follows lexical nesting or a root anchor.
    fn anchored_namespaces(&self) -> Option<BTreeMap<Vec<&'a str>, Vec<Position>>> {
        let mut sites = BTreeMap::<_, Vec<_>>::new();
        for (unit, input) in self.units.iter().enumerate() {
            for (_, declaration) in eager_declarations(input.tree.root_node()) {
                if let NamespaceOwner::Named(path) = self.namespace_owner(unit, declaration)? {
                    if !self.admit_shadow_entries(1) {
                        return None; // fail-closed: the complete index must fit the proof budget.
                    }
                    sites
                        .entry(path)
                        .or_default()
                        .push(self.position(unit, declaration, false));
                }
            }
        }
        Some(sites)
    }

    /// Refuses eager declarations that can give the same constant conflicting class/module kinds.
    fn check_declaration_kinds(
        &self,
        lexical_declarations: &mut LexicalDeclarations<'a>,
        compatible_reopenings: &BTreeMap<usize, BTreeSet<usize>>,
    ) -> Option<()> {
        let mut kinds = BTreeMap::<(Option<&str>, &str), [DeclarationParents<'a>; 2]>::new();
        let anchored = std::cell::OnceCell::new();
        for (unit, input) in self.units.iter().enumerate() {
            for (owner, declaration) in eager_declarations(input.tree.root_node()) {
                if compatible_reopenings
                    .get(&unit)
                    .is_some_and(|sites| sites.contains(&declaration.start_byte()))
                {
                    // The reopening proof already checked all possible parents against this suite.
                    continue;
                }
                let name = declaration.child_by_field_name("name")?;
                let spelling = text(name, &input.source);
                if self.charge_proof_work(spelling.len().saturating_add(1)) {
                    return None;
                }
                let name = spelling.trim_start_matches("::");
                let (prefix, leaf) = name.rsplit_once("::").unwrap_or(("", name));
                let parent = self.declared_parent(unit, declaration, owner, lexical_declarations);
                // File-local extraction may have attributed an intermediate member to a namesake.
                if self.units.len() > 1 && prefix.contains("::") {
                    let use_site = self.position(unit, declaration, false);
                    let earlier = parent.as_ref().and_then(|path| {
                        anchored
                            .get_or_init(|| self.anchored_namespaces())
                            .as_ref()?
                            .get(path)
                    });
                    if !earlier.is_some_and(|sites| {
                        sites.iter().any(|&site| {
                            !self.charge_proof_work(1)
                                && self.available_with_inheritance(
                                    use_site,
                                    site,
                                    &mut BTreeSet::new(),
                                    true,
                                )
                        })
                    }) {
                        return None;
                    }
                }
                if self.budget_exhausted() || !self.mixin_metadata.get().fits(0) {
                    return None;
                }
                let parent_suffix = match &parent {
                    Some(segments) => segments.last().copied(),
                    None => {
                        declared_child(declaration, owner, &input.source).map(|(parent, _)| parent)
                    }
                };
                let [classes, modules] = kinds.entry((parent_suffix, leaf)).or_default();
                let (own, opposite) = if declaration.kind() == "class" {
                    (classes, modules)
                } else {
                    (modules, classes)
                };
                if !opposite.is_empty()
                    && (parent.is_none() || opposite.contains(&None) || opposite.contains(&parent))
                {
                    return None;
                }
                if !own.contains(&parent) {
                    if !self.admit_shadow_entries(1) {
                        return None;
                    }
                    own.insert(parent);
                }
            }
        }
        Some(())
    }

    /// Rejects cross-file exemptions with a possible kind conflict in the same full namespace.
    fn compatible_reopenings(
        &self,
        mut reopenings: BTreeMap<(&'a str, &'a str), Vec<Reopening<'a>>>,
        lexical_declarations: &mut LexicalDeclarations<'a>,
    ) -> Option<BTreeMap<usize, BTreeSet<usize>>> {
        if !reopenings.is_empty() {
            for (unit, input) in self.units.iter().enumerate() {
                for (owner, declaration) in eager_declarations(input.tree.root_node()) {
                    if self.charge_proof_work(1) {
                        return None;
                    }
                    let Some(key @ (parent, leaf)) =
                        declared_child(declaration, owner, &input.source)
                    else {
                        continue;
                    };
                    if self.charge_proof_work(parent.len() + leaf.len()) {
                        return None;
                    }
                    let Some(candidates) = reopenings.get_mut(&key) else {
                        continue;
                    };
                    if self.charge_proof_work(candidates.len()) {
                        return None;
                    }
                    let is_class = declaration.kind() == "class";
                    if candidates
                        .iter()
                        .all(|candidate| candidate.is_class == is_class)
                    {
                        continue;
                    }
                    let parent =
                        self.declared_parent(unit, declaration, owner, lexical_declarations);
                    if self.budget_exhausted() || !self.mixin_metadata.get().fits(0) {
                        return None;
                    }
                    let comparison_bytes = parent.as_ref().map_or(0, |segments| {
                        segments.iter().map(|name| name.len()).sum::<usize>()
                    });
                    candidates.retain(|candidate| {
                        candidate.is_class == is_class
                            || (parent.as_ref().is_some_and(|parent| {
                                !self.charge_proof_work(
                                    comparison_bytes.saturating_mul(candidate.parents.len()),
                                ) && !candidate.parents.contains(parent)
                            }))
                    });
                    if self.budget_exhausted() {
                        return None;
                    }
                }
            }
        }
        let mut sites = BTreeMap::<_, BTreeSet<_>>::new();
        for reopening in reopenings.into_values().flatten() {
            let (unit, start) = reopening.site;
            sites.entry(unit).or_default().insert(start);
        }
        Some(sites)
    }
}

/// Allows ordinary methods, direct calls and separately proven constant statements.
/// A caller must prove every call; operands keep their original method-only contract.
fn plain_body<'a>(
    declaration: Node<'a>,
    source: &str,
    constants: Option<&BTreeSet<usize>>,
) -> Option<Vec<Node<'a>>> {
    let statements = declaration
        .child_by_field_name("body")
        .map(semantic_children)
        .unwrap_or_default();
    statements
        .iter()
        .all(|statement| match statement.kind() {
            "call" => true,
            "assignment" | "constant" | "scope_resolution" => {
                constants.is_some_and(|sites| sites.contains(&statement.start_byte()))
            }
            "method" => statement
                .child_by_field_name("name")
                .is_some_and(|name| ordinary_method(text(name, source))),
            _ => false, // fail-closed: singleton methods, nested owners and dynamic effects are unproven.
        })
        .then_some(statements)
}

/// Whether installing a method leaves registrar, mixin dispatch and load-time callbacks intact.
fn ordinary_method(name: &str) -> bool {
    !protected_method(name)
        && !matches!(
            name,
            "include"
                | "extend"
                | "prepend"
                | "included"
                | "extended"
                | "prepended"
                | "append_features"
                | "extend_object"
                | "prepend_features"
                | "method_added"
                | "method_removed"
                | "method_undefined"
                | "singleton_method_added"
                | "singleton_method_removed"
                | "singleton_method_undefined"
                | "const_added"
                | "const_missing"
                | "inherited"
        )
}

/// Checks whether a direct root declaration body contains a candidate for the mixin pass.
pub(super) fn candidate_mixin_call(call: Node<'_>, source: &str) -> bool {
    call.kind() == "call"
        && call.parent().is_some_and(|body| {
            body.kind() == "body_statement"
                && body.parent().is_some_and(|owner| {
                    matches!(owner.kind(), "class" | "module")
                        && owner.parent().is_some_and(|root| root.kind() == "program")
                })
        })
        && mixin_operand(call, source).is_some()
}

/// Returns the operation and a single operand of a direct blockless mixin call.
fn mixin_operand<'a>(call: Node<'a>, source: &'a str) -> Option<(&'a str, Node<'a>)> {
    let name = text(call.child_by_field_name("method")?, source);
    if call.kind() != "call"
        || !matches!(name, "include" | "extend" | "prepend")
        || call.child_by_field_name("receiver").is_some()
        || call.child_by_field_name("block").is_some()
    {
        return None;
    }
    match semantic_children(call.child_by_field_name("arguments")?).as_slice() {
        [argument] => Some((name, *argument)),
        _ => None, // fail-closed: no proof for any other operand count.
    }
}

#[cfg(test)]
mod tests;
