use super::assertions::RequireBindings;
use super::ast::{
    call_string_argument, export_has_runtime_bindings, import_has_runtime_bindings, import_module,
    import_requires_loader, is_star_export, is_top_level_variable, is_type_only_declaration,
    is_type_only_specifier, may_access_dynamic_exports, push_named_children_reverse,
    push_runtime_named_children_reverse, string_literal,
};
use super::frameworks::{
    framework_for_module, is_supported_module, may_name_registration,
    registration_exports_for_framework, registration_exports_for_module, RegistrationExports,
};
use super::node_text;
use super::project_resolution::{
    ecmascript_language, is_io_failure, KeptFailure, ModuleMode, ProjectResolution,
};
use crate::model::Framework;
use crate::resource_limits::{
    read_utf8, InputLimitExceeded, WorkBudget, MAX_PROJECT_INPUT_BYTES, MAX_REGISTRATION_MODULES,
    MAX_REGISTRATION_MODULE_BYTES, MAX_REGISTRATION_RESOLUTION_STATES,
};
use crate::typescript::frameworks::{FRAMEWORK_CONTRACTS, PLAYWRIGHT_BDD};
use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tree_sitter::{Node, Parser};

mod commonjs;
mod export_values;
use export_values::{ExportScope, ExportValue};

/// What a module's export statements declare, gathered in one walk.
#[derive(Default)]
struct ExportFacts {
    /// `(local, exported)` pairs, resolved against local registrations once the walk ends.
    direct_export_names: Vec<DirectExportName>,
    reexports: Vec<Reexport>,
    /// Runtime names shadow a star even when their local value is not a registration.
    explicit_runtime_names: BTreeSet<String>,
    /// Unknown runtime forms or mutable writes cannot prove a star-derived absence.
    star_omission_uncertain: bool,
    /// Set when a CommonJS `module.exports`/`exports.x` assignment uses a form the analyzer cannot
    /// turn into an export, so the file resolves to *fewer* registrations than it really has. The
    /// caller reports the file incomplete rather than treating the partial result as authoritative.
    incomplete: bool,
}

/// A local export name and whether its runtime edge cannot be replaced by a later write.
struct DirectExportName {
    local: String,
    exported: String,
    omission_stable: bool,
}

impl DirectExportName {
    /// An ESM runtime export or directly exported local cannot be replaced by a later CommonJS write.
    fn stable(local: String, exported: String) -> Self {
        Self {
            local,
            exported,
            omission_stable: true,
        }
    }

    /// A directly exported local retains its own name.
    fn stable_local(name: &str) -> Self {
        Self::stable(name.to_owned(), name.to_owned())
    }
}

const MAX_REEXPORT_DEPTH: usize = 16;

#[derive(Debug, Clone, Default)]
struct Reexport {
    mode: ModuleMode,
    module: String,
    specifiers: Vec<(String, String)>,
    star: bool,
    /// Exact omission requires a stable ESM edge or a final proved CommonJS named write.
    omission_stable: bool,
    excluded_names: BTreeSet<String>,
    object_forward: bool,
    effectful: bool,
    ordered_copy: bool,
}

#[derive(Debug, Clone)]
enum ModuleFacts {
    GitPlaceholder,
    Parsed {
        reexports: Vec<Reexport>,
        direct_exports: RegistrationExports,
        /// Original local name for each directly exported registration.
        direct_binding_names: BTreeMap<String, String>,
        explicit_runtime_names: BTreeSet<String>,
        /// Names whose local value or resolved re-export exists at runtime.
        proven_runtime_names: BTreeSet<String>,
        /// Local helpers exclude package diagnostics without affecting star resolution.
        commonjs_helpers: Arc<BTreeSet<String>>,
        star_omission_uncertain: bool,
        framework: Framework,
        /// A CommonJS export assignment used a form the analyzer does not model, so the resolved
        /// exports may be a subset of what the module registers.
        exports_incomplete: bool,
        native_namespace: bool,
        authority_packages: BTreeSet<String>,
    },
}

/// Identity of a modeled binding, independent of its export alias.
#[derive(Clone, Debug, Eq, PartialEq)]
enum BindingOrigin {
    Package(String, String),
    Local(PathBuf, String),
    /// A CommonJS property identified by its stable module slot and key, never a registration.
    Helper(usize, String),
}

/// Export object identity is independent of the callbacks currently visible on it.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum ModuleIdentity {
    Local(Arc<Path>),
    Namespace(Arc<Path>),
    Package(String),
    PackageNamespace(String),
    /// A mutation through an unproved object can affect any retained module alias.
    Unknown,
}

/// Resolution caches and work. The module limit counts both stored load outcomes.
struct ResolutionState {
    index_links: Option<std::sync::Arc<crate::modes::IndexLinks>>,
    active: BTreeSet<PathBuf>,
    exports: BTreeMap<(PathBuf, usize), ResolvedExports>,
    modules: BTreeMap<PathBuf, Option<(usize, ModuleFacts)>>,
    /// Static load failures, kept separately from the module slots used in depth evidence.
    failed_modules: BTreeMap<PathBuf, KeptFailure>,
    /// Byte refusals are reusable but were never admitted as modules.
    refused_module_bytes: BTreeSet<PathBuf>,
    module_bytes: WorkBudget,
    resolutions_started: WorkBudget,
}

impl Default for ResolutionState {
    /// Empty caches with the release byte and resolution-state limits.
    fn default() -> Self {
        Self {
            index_links: None,
            active: BTreeSet::new(),
            exports: BTreeMap::new(),
            modules: BTreeMap::new(),
            failed_modules: BTreeMap::new(),
            refused_module_bytes: BTreeSet::new(),
            module_bytes: WorkBudget::new(MAX_REGISTRATION_MODULE_BYTES),
            resolutions_started: WorkBudget::new(MAX_REGISTRATION_RESOLUTION_STATES),
        }
    }
}

/// Evidence needed to reuse a partial result under a different chain of importing modules.
#[derive(Clone, Debug)]
struct DepthCutoff {
    /// One edge that exceeded the limit. A static resolution error has no target.
    target: Option<Arc<Path>>,
    /// Stable module slots on partial branches. Complete acyclic branches need no ancestry check.
    modules: [u64; MAX_REGISTRATION_MODULES.div_ceil(64)],
}

impl DepthCutoff {
    /// A cached branch stays valid if none of its inspected partial modules or its witness is active.
    fn reusable(&self, state: &ResolutionState) -> bool {
        state.active.iter().all(|path| {
            let inspected = state.modules.get(path).and_then(Option::as_ref);
            self.target.as_deref() != Some(path.as_path())
                && !inspected
                    .is_some_and(|(slot, _)| self.modules[slot / 64] & (1 << (slot % 64)) != 0)
        })
    }

    /// Propagates every partial branch's inspected slots and keeps one cutoff to justify the warning.
    fn merge(mut self: Box<Self>, slot: usize, current: &mut Option<Box<Self>>) {
        if let Some(previous) = current {
            for (seen, other) in previous.modules.iter_mut().zip(self.modules) {
                *seen |= other;
            }
        } else {
            self.modules[slot / 64] |= 1 << (slot % 64);
            *current = Some(self);
        }
    }
}

/// Diagnostic evidence for a CommonJS property. Neither case grants registration authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommonjsMember {
    Helper,
    MissingForward,
}

/// A back edge may hide a named export, even when sibling registrations resolved.
#[derive(Clone, Debug, Default)]
struct CycleGaps {
    /// Star routes back to modules still being evaluated.
    active: BTreeSet<Arc<Path>>,
    /// Names selected across a cut edge, translated into this module's namespace.
    names: BTreeSet<String>,
}

impl CycleGaps {
    /// A proven local helper on the active module cannot hide a registration.
    fn may_hide(&self, name: &str, state: &ResolutionState) -> bool {
        self.active.iter().any(|path| {
            !matches!(state.modules.get(path.as_ref()),
                Some(Some((_, ModuleFacts::Parsed { proven_runtime_names, direct_exports, .. })))
                if proven_runtime_names.contains(name) && !direct_exports.contains_key(name))
        })
    }

    /// A star alone loses no alias. A named edge narrows uncertainty to its own output.
    fn follow(&mut self, edge: &Reexport, child: &ResolvedExports, state: &ResolutionState) {
        if edge.star {
            self.active.extend(child.cycle.active.iter().cloned());
            self.names.extend(
                child
                    .cycle
                    .names
                    .iter()
                    .filter(|name| {
                        (edge.ordered_copy || name.as_str() != "default")
                            && !edge.excluded_names.contains(*name)
                    })
                    .cloned(),
            );
        }
        for (imported, exported) in &edge.specifiers {
            if child.cycle.names.contains(imported)
                || (child.cycle.may_hide(imported, state)
                    && !child.runtime_names.contains(imported)
                    && !child
                        .exports
                        .as_ref()
                        .is_some_and(|exports| exports.contains_key(imported)))
            {
                self.names.insert(exported.clone());
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ResolvedExports {
    object_identities: Arc<BTreeSet<ModuleIdentity>>,
    effects: Arc<BTreeSet<ModuleIdentity>>,
    authority_sources: Arc<BTreeSet<ModuleIdentity>>,
    exports: Option<RegistrationExports>,
    /// Original bindings of modeled exports; equal metadata alone is not identity.
    explicit_bindings: BTreeMap<String, BindingOrigin>,
    /// Runtime names, including inert exports, which defeat a missing-star candidate.
    runtime_names: BTreeSet<String>,
    commonjs_members: Arc<BTreeMap<String, CommonjsMember>>,
    /// Names whose star routes cannot identify one runtime binding.
    ambiguous_star_names: BTreeSet<String>,
    /// Static star edges that could not supply any inspected runtime exports.
    missing_star_targets: BTreeSet<String>,
    /// Parent export names whose named child route could contain an uninspected runtime value.
    missing_named_targets: BTreeMap<String, BTreeSet<String>>,
    omitted_named: BTreeSet<String>,
    framework: Framework,
    cacheable: bool,
    unmodeled_commonjs: bool,
    star_omission_uncertain: bool,
    omitted_link: bool,
    cycle: CycleGaps,
    depth_cutoff: Option<Box<DepthCutoff>>,
}

impl ResolvedExports {
    /// Follow the same named writes and copy exclusions as the ordered CommonJS exports.
    fn forward_members(
        &self,
        edge: &Reexport,
        unknown_keys: bool,
        prior_runtime: &BTreeSet<String>,
        into: &mut BTreeMap<String, CommonjsMember>,
    ) {
        if edge.star {
            // An unknown spread can overwrite any earlier property. Later explicit writes
            // are already excluded from this edge. Keep ESM runtime proof independent.
            if unknown_keys {
                into.retain(|name, _| edge.excluded_names.contains(name));
                for name in prior_runtime.difference(&edge.excluded_names) {
                    into.insert(name.clone(), CommonjsMember::MissingForward);
                }
            }
            for name in self.runtime_names.difference(&edge.excluded_names) {
                into.remove(name);
            }
            for name in self.missing_named_targets.keys() {
                if !edge.excluded_names.contains(name) {
                    into.insert(name.clone(), CommonjsMember::MissingForward);
                }
            }
            for (name, evidence) in self.commonjs_members.iter() {
                if !edge.excluded_names.contains(name) {
                    into.insert(name.clone(), *evidence);
                }
            }
        }
        for (imported, exported) in &edge.specifiers {
            if let Some(evidence) = self.commonjs_members.get(imported) {
                into.insert(exported.clone(), *evidence);
            } else if self.missing_named_targets.contains_key(imported)
                || (!self.missing_star_targets.is_empty() && !self.runtime_names.contains(imported))
            {
                into.insert(exported.clone(), CommonjsMember::MissingForward);
            }
        }
    }

    /// Empty result for an unresolved module with no known limitation.
    fn empty() -> Self {
        Self {
            exports: None,
            object_identities: Arc::default(),
            effects: Arc::default(),
            authority_sources: Arc::default(),
            explicit_bindings: BTreeMap::new(),
            runtime_names: BTreeSet::new(),
            commonjs_members: Arc::default(),
            ambiguous_star_names: BTreeSet::new(),
            missing_star_targets: BTreeSet::new(),
            missing_named_targets: BTreeMap::new(),
            omitted_named: BTreeSet::new(),
            framework: Framework::UNKNOWN,
            cacheable: true,
            unmodeled_commonjs: false,
            star_omission_uncertain: false,
            omitted_link: false,
            cycle: CycleGaps::default(),
            depth_cutoff: None,
        }
    }

    /// Records an uninspected frontier edge without opening another registration source.
    fn cutoff(target: Option<PathBuf>) -> Self {
        Self {
            depth_cutoff: Some(Box::new(DepthCutoff {
                target: target.map(Arc::from),
                modules: [0; MAX_REGISTRATION_MODULES.div_ceil(64)],
            })),
            ..Self::empty()
        }
    }

    /// Describes each limit that made the resolved registration set partial.
    fn reason(&self) -> Option<String> {
        let mut reasons = Vec::new();
        if self.omitted_link {
            reasons.push("Git link placeholder cannot supply a registration module".to_owned());
        }
        if self.unmodeled_commonjs {
            reasons.push("some exports use a CommonJS form the analyzer does not model".to_owned());
        }
        if !self.cycle.names.is_empty() && self.framework != Framework::UNKNOWN {
            reasons.push(
                "registration resolution encountered an unresolved cyclic re-export".to_owned(),
            );
        }
        if self.depth_cutoff.is_some() {
            reasons.push(format!("registration resolution reached the {MAX_REEXPORT_DEPTH}-module re-export depth limit"));
        }
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }
}

#[derive(Debug)]
pub(super) struct RegistrationResolution {
    pub(super) module_path: Option<PathBuf>,
    pub(super) exports: RegistrationExports,
    pub(super) framework: Framework,
}

/// Outcome of resolving one import specifier to its registration exports.
///
/// A specifier that cannot be resolved statically is a recall limitation, not an analyzer
/// failure: the importing file simply contributes no registration aliases. `reason` carries the
/// static-resolution failure so the caller can explain *why* in a source-localized diagnostic
/// rather than aborting the run.
#[derive(Debug, Default)]
pub(super) struct RegistrationOutcome {
    pub(super) check_package_members: bool,
    pub(super) object_identities: Arc<BTreeSet<ModuleIdentity>>,
    pub(super) effects: Arc<BTreeSet<ModuleIdentity>>,
    pub(super) authority_sources: Arc<BTreeSet<ModuleIdentity>>,
    pub(super) resolution: Option<RegistrationResolution>,
    pub(super) reason: Option<String>,
    pub(super) runtime_names: BTreeSet<String>,
    pub(super) missing_star_targets: BTreeSet<String>,
    pub(super) missing_named_targets: BTreeMap<String, BTreeSet<String>>,
    pub(super) omitted_link: bool,
    pub(super) omitted_named: BTreeSet<String>,
    pub(super) resource_limit: Option<ResolutionResourceLimit>,
}

#[derive(Default)]
pub(super) struct RegistrationResolver {
    project: ProjectResolution,
    state: ResolutionState,
}

impl RegistrationResolver {
    /// Creates a resolver with a canonical analysis boundary when the root exists.
    pub(super) fn for_root(root: &Path) -> Self {
        Self {
            project: ProjectResolution::for_root(root),
            state: ResolutionState::default(),
        }
    }

    /// Binds this fresh resolution cache to the current comparison snapshot.
    pub(super) fn set_index_links(
        &mut self,
        links: Option<std::sync::Arc<crate::modes::IndexLinks>>,
    ) {
        self.state.index_links = links;
    }

    /// Resolves registration exports, reporting static limitations as reasons and propagating filesystem failures.
    pub(super) fn registration_exports_for(
        &mut self,
        importer: &Path,
        specifier: &str,
        mode: ModuleMode,
    ) -> Result<RegistrationOutcome> {
        let outcome: Result<RegistrationOutcome> = (|| {
            let Some(boundary) = self.project.boundary_for(importer)? else {
                return Ok(RegistrationOutcome::default());
            };
            let lookup = self
                .project
                .resolve_for(importer, specifier, &boundary, mode)?;
            let Some(path) = lookup.path else {
                return Ok(RegistrationOutcome {
                    check_package_members: lookup.package_target && mode == ModuleMode::Require,
                    ..RegistrationOutcome::default()
                });
            };
            let resolved =
                resolve_path_exports(&path, &boundary, &mut self.project, &mut self.state, 0)?;
            let reason = resolved.reason();
            let mut runtime_names = resolved.runtime_names;
            let check_package_members = lookup.package_target
                && mode == ModuleMode::Require
                && (resolved
                    .exports
                    .as_ref()
                    .is_none_or(|exports| !exports.is_empty())
                    || resolved
                        .commonjs_members
                        .values()
                        .any(|member| *member == CommonjsMember::MissingForward)
                    || !resolved.missing_named_targets.is_empty()
                    || !resolved.missing_star_targets.is_empty());
            if check_package_members {
                for (name, member) in resolved.commonjs_members.iter() {
                    match member {
                        CommonjsMember::Helper => {
                            runtime_names.insert(name.clone());
                        }
                        CommonjsMember::MissingForward => {
                            runtime_names.remove(name);
                        }
                    }
                }
            }
            Ok(RegistrationOutcome {
                check_package_members,
                object_identities: resolved.object_identities,
                effects: resolved.effects,
                authority_sources: resolved.authority_sources,
                resolution: resolved.exports.map(|exports| RegistrationResolution {
                    module_path: Some(path),
                    exports,
                    framework: resolved.framework,
                }),
                reason,
                runtime_names,
                missing_star_targets: resolved.missing_star_targets,
                missing_named_targets: resolved.missing_named_targets,
                omitted_link: resolved.omitted_link,
                omitted_named: resolved.omitted_named,
                resource_limit: None,
            })
        })();
        match outcome {
            // A module the filesystem refused to hand over is an operational failure, exactly as
            // it is for a definition source: the analyzer could not read input it was told to
            // read, and silently continuing would understate the corpus. Other refusal keeps a
            // warning and unknown effects: the unread required module may mutate any framework object.
            Err(error) if !is_io_failure(&error) => Ok(RegistrationOutcome {
                check_package_members: false,
                object_identities: Arc::default(),
                effects: Arc::new(BTreeSet::from([ModuleIdentity::Unknown])),
                authority_sources: Arc::default(),
                resolution: None,
                reason: Some(format!("{error:#}")),
                runtime_names: BTreeSet::new(),
                missing_star_targets: BTreeSet::new(),
                missing_named_targets: BTreeMap::new(),
                omitted_link: false,
                omitted_named: BTreeSet::new(),
                resource_limit: resource_limit(&error),
            }),
            result => result,
        }
    }
}

/// Resolves and caches exports by remaining depth, stopping cycles and the re-export depth limit.
fn resolve_edge(
    importer: &Path,
    specifier: &str,
    mode: ModuleMode,
    boundary: &Path,
    project: &mut ProjectResolution,
    state: &mut ResolutionState,
    depth: usize,
) -> Result<(Option<super::SourceLanguage>, ResolvedExports)> {
    let at_limit = depth >= MAX_REEXPORT_DEPTH;
    let path = match project
        .resolve_for(importer, specifier, boundary, mode)
        .map(|lookup| lookup.path)
    {
        Ok(Some(path)) => path,
        Ok(None) => {
            let mut missing = ResolvedExports::empty();
            missing.missing_star_targets.insert(specifier.to_owned());
            return Ok((None, missing));
        }
        // At the frontier a static resolution failure still leaves known sibling exports usable.
        Err(error) if at_limit && !is_io_failure(&error) => {
            return Ok((None, ResolvedExports::cutoff(None)))
        }
        Err(error) => return Err(error),
    };
    let language = ecmascript_language(&path);
    resolve_path_exports(&path, boundary, project, state, depth)
        .map(|resolved| (language, resolved))
}

/// Reads exports for the already-resolved path, avoiding a second filesystem lookup.
fn resolve_path_exports(
    path: &Path,
    boundary: &Path,
    project: &mut ProjectResolution,
    state: &mut ResolutionState,
    depth: usize,
) -> Result<ResolvedExports> {
    if state.active.contains(path) {
        return Ok(ResolvedExports {
            cacheable: false,
            cycle: CycleGaps {
                active: BTreeSet::from([Arc::from(path)]),
                names: BTreeSet::new(),
            },
            ..ResolvedExports::empty()
        });
    }
    if depth >= MAX_REEXPORT_DEPTH {
        return Ok(ResolvedExports::cutoff(Some(path.to_owned())));
    }
    let cache_key = (path.to_owned(), MAX_REEXPORT_DEPTH - depth);
    if let Some(resolved) = state.exports.get(&cache_key) {
        if resolved
            .depth_cutoff
            .as_ref()
            .is_none_or(|cutoff| cutoff.reusable(state))
        {
            return Ok(resolved.clone());
        }
    }
    state.active.insert(path.to_owned());
    let resolved = resolve_active_exports(path, boundary, project, state, depth);
    // Resolution failures are converted to source-local diagnostics by the caller. Always clear
    // the active-path marker before propagating one, or a later independent import is mistaken
    // for a cycle and silently loses registrations.
    state.active.remove(path);
    let resolved = resolved?;
    if resolved.cacheable {
        state.exports.insert(cache_key, resolved.clone());
    }
    Ok(resolved)
}

/// Charges one resolution state and merges direct and re-exported registrations, framework evidence, and incompleteness.
fn resolve_active_exports(
    path: &Path,
    boundary: &Path,
    project: &mut ProjectResolution,
    state: &mut ResolutionState,
    depth: usize,
) -> Result<ResolvedExports> {
    if !state.resolutions_started.admit(1) {
        return Err(GlobalResolutionLimit::States(state.resolutions_started.limit()).into());
    }

    let Some((slot, module)) = load_module(path, state)? else {
        return Ok(ResolvedExports::empty());
    };
    let ModuleFacts::Parsed {
        reexports,
        direct_exports: mut exports,
        direct_binding_names,
        explicit_runtime_names,
        proven_runtime_names,
        commonjs_helpers,
        mut star_omission_uncertain,
        mut framework,
        exports_incomplete: mut unmodeled_commonjs,
        native_namespace,
        authority_packages,
    } = module
    else {
        return Ok(ResolvedExports {
            object_identities: Arc::new(BTreeSet::from([ModuleIdentity::Local(Arc::from(path))])),
            omitted_link: true,
            ..ResolvedExports::empty()
        });
    };
    let identity = if native_namespace {
        ModuleIdentity::Namespace(Arc::from(path))
    } else {
        ModuleIdentity::Local(Arc::from(path))
    };
    let mut object_identities = BTreeSet::from([identity]);
    let mut authority_sources = authority_packages
        .into_iter()
        .map(ModuleIdentity::Package)
        .collect::<BTreeSet<_>>();
    let mut effects = BTreeSet::new();
    let mut cacheable = true;
    let mut omitted_link = false;
    let mut omitted_named = BTreeSet::new();
    let mut star_omissions = BTreeSet::new();
    let mut runtime_names = proven_runtime_names;
    runtime_names.extend(exports.keys().cloned());
    let mut proven_explicit_runtime_names = runtime_names.clone();
    let mut missing_star_targets = BTreeSet::new();
    let mut commonjs_members = commonjs_helpers
        .iter()
        .map(|name| (name.clone(), CommonjsMember::Helper))
        .collect();
    let mut missing_named_targets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut names_from_partial_stars = BTreeSet::new();
    let mut names_from_complete_stars = BTreeSet::new();
    let mut explicit_bindings = direct_binding_names
        .into_iter()
        .map(|(exported, local)| (exported, BindingOrigin::Local(path.to_owned(), local)))
        .collect::<BTreeMap<_, _>>();
    let mut ambiguous_star_names = BTreeSet::new();
    let mut star_edges = Vec::new();
    let mut partial_star_edges = 0usize;
    let stable_star_count = reexports
        .iter()
        .filter(|reexport| reexport.star && reexport.omission_stable)
        .count();
    star_omission_uncertain |= stable_star_count > 1;
    let mut cycle = CycleGaps::default();
    let mut depth_cutoff = None;
    for reexport in reexports {
        let export_edge =
            reexport.star || !reexport.specifiers.is_empty() || reexport.omission_stable;
        let (
            mut available,
            available_framework,
            direct_placeholder,
            child_omissions,
            mut child_runtime_names,
            child_ambiguous_star_names,
            child_missing_targets,
            child_explicit_bindings,
            child_missing_named_targets,
            child_same_language,
            child_object_identities,
            child_effects,
            child_authority_sources,
            child_copy_uncertain,
        ) = if is_supported_module(&reexport.module) {
            let available = registration_exports_for_module(&reexport.module);
            let runtime_names = available.keys().cloned().collect();
            let bindings = available
                .keys()
                .map(|name| {
                    (
                        name.clone(),
                        BindingOrigin::Package(reexport.module.clone(), name.clone()),
                    )
                })
                .collect();
            (
                available,
                framework_for_module(&reexport.module),
                false,
                BTreeSet::new(),
                runtime_names,
                BTreeSet::new(),
                BTreeSet::new(),
                bindings,
                BTreeMap::new(),
                true,
                Arc::new(BTreeSet::from([ModuleIdentity::Package(
                    reexport.module.clone(),
                )])),
                Arc::default(),
                Arc::new(BTreeSet::from([ModuleIdentity::Package(
                    reexport.module.clone(),
                )])),
                false,
            )
        } else {
            let (child_language, resolved) = resolve_edge(
                path,
                &reexport.module,
                reexport.mode,
                boundary,
                project,
                state,
                depth + 1,
            )?;
            // fail-closed: a star does not transfer absence proof between grammars.
            star_omission_uncertain |= reexport.star && child_language != ecmascript_language(path);
            let direct_placeholder = resolved.omitted_link && resolved.exports.is_none();
            cacheable &= resolved.cacheable;
            let unknown_keys = resolved.unmodeled_commonjs
                || resolved.omitted_link
                || resolved.depth_cutoff.is_some()
                || !resolved.missing_star_targets.is_empty();
            // Authority still requires a complete copy. A named gap only masks that key in diagnostics.
            let copy_uncertain = unknown_keys || !resolved.missing_named_targets.is_empty();
            if reexport.ordered_copy {
                resolved.forward_members(
                    &reexport,
                    unknown_keys,
                    &runtime_names,
                    &mut commonjs_members,
                );
            }
            omitted_link |= resolved.omitted_link;
            if export_edge {
                if reexport.ordered_copy && reexport.star {
                    // A copied helper identifier can overwrite a gap without a runtime_names entry.
                    for (name, member) in resolved.commonjs_members.iter() {
                        if *member == CommonjsMember::Helper
                            && !reexport.excluded_names.contains(name)
                        {
                            cycle.names.remove(name);
                        }
                    }
                    for name in resolved.cycle.names.difference(&reexport.excluded_names) {
                        proven_explicit_runtime_names.remove(name);
                    }
                }
                cycle.follow(&reexport, &resolved, state);
                unmodeled_commonjs |= resolved.unmodeled_commonjs;
                star_omission_uncertain |=
                    resolved.star_omission_uncertain || resolved.depth_cutoff.is_some();
            }
            if let Some(child) = resolved.depth_cutoff {
                child.merge(slot, &mut depth_cutoff);
            }
            (
                resolved.exports.unwrap_or_default(),
                resolved.framework,
                direct_placeholder,
                resolved.omitted_named,
                resolved.runtime_names,
                resolved.ambiguous_star_names,
                resolved.missing_star_targets,
                resolved.explicit_bindings,
                resolved.missing_named_targets,
                child_language == ecmascript_language(path),
                resolved.object_identities,
                resolved.effects,
                resolved.authority_sources,
                copy_uncertain,
            )
        };
        if reexport.object_forward {
            object_identities.extend(child_object_identities.iter().cloned());
        }
        effects.extend(child_effects.iter().cloned());
        if reexport.effectful {
            effects.extend(child_object_identities.iter().cloned());
        }
        if !export_edge {
            continue;
        }
        authority_sources.extend(child_authority_sources.iter().cloned());
        authority_sources.extend(child_object_identities.iter().cloned());
        available.retain(|name, _| !reexport.excluded_names.contains(name));
        child_runtime_names.retain(|name| !reexport.excluded_names.contains(name));
        framework = merge_framework(framework, available_framework);
        for (imported, exported) in &reexport.specifiers {
            if reexport.omission_stable && child_ambiguous_star_names.contains(imported) {
                ambiguous_star_names.insert(exported.clone());
            }
            if reexport.omission_stable {
                if let Some(origin @ BindingOrigin::Helper(..)) =
                    child_explicit_bindings.get(imported)
                {
                    explicit_bindings.insert(exported.clone(), origin.clone());
                    proven_explicit_runtime_names.insert(exported.clone());
                    continue;
                }
            }
            if let Some(canonical) = available.get(imported) {
                exports.insert(exported.clone(), canonical.clone());
                explicit_bindings.remove(exported);
                explicit_bindings.extend(
                    child_explicit_bindings
                        .get(imported)
                        .map(|origin| (exported.clone(), origin.clone())),
                );
            } else if reexport.omission_stable
                && (child_omissions.contains(imported)
                    || (direct_placeholder && may_name_registration(imported)))
            {
                omitted_named.insert(exported.clone());
            }
            if child_runtime_names.contains(imported) {
                runtime_names.insert(exported.clone());
                proven_explicit_runtime_names.insert(exported.clone());
            }
            if reexport.omission_stable
                && child_same_language
                && !available.contains_key(imported)
                && !child_runtime_names.contains(imported)
            {
                let targets = missing_named_targets.entry(exported.clone()).or_default();
                if imported != "default" {
                    targets.extend(child_missing_targets.iter().cloned());
                }
                targets.extend(
                    child_missing_named_targets
                        .get(imported)
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
            }
        }
        if reexport.ordered_copy && reexport.star {
            if child_copy_uncertain {
                // fail-closed: unknown copied keys may replace every previous CommonJS slot.
                exports.retain(|name, _| explicit_runtime_names.contains(name));
                omitted_named.retain(|name| explicit_runtime_names.contains(name));
                explicit_bindings.retain(|name, _| exports.contains_key(name));
            }
            missing_star_targets.extend(child_missing_targets);
            for name in &child_runtime_names {
                exports.remove(name);
                explicit_bindings.remove(name);
                omitted_named.remove(name);
                missing_named_targets.remove(name);
                cycle.names.remove(name);
            }
            runtime_names.extend(child_runtime_names);
            explicit_bindings.extend(
                child_explicit_bindings
                    .into_iter()
                    .filter(|(name, _)| available.contains_key(name)),
            );
            exports.extend(available);
            continue;
        }
        if reexport.star {
            if reexport.omission_stable && child_same_language {
                for (name, targets) in child_missing_named_targets {
                    if name != "default" {
                        missing_named_targets
                            .entry(name)
                            .or_default()
                            .extend(targets);
                    }
                }
            }
            let mut edge_names: BTreeSet<_> = child_runtime_names
                .iter()
                .filter(|name| name.as_str() != "default")
                .cloned()
                .collect();
            edge_names.extend(
                available
                    .keys()
                    .filter(|name| name.as_str() != "default")
                    .cloned(),
            );
            if reexport.omission_stable {
                // Helper-only properties participate in the same supplier check as registrations.
                for (name, origin) in &child_explicit_bindings {
                    if matches!(origin, BindingOrigin::Helper(..))
                        && name != "default"
                        && !explicit_runtime_names.contains(name)
                        && !reexport.excluded_names.contains(name)
                    {
                        edge_names.insert(name.clone());
                        explicit_bindings.insert(name.clone(), origin.clone());
                    }
                }
                edge_names.extend(child_ambiguous_star_names.iter().cloned());
                ambiguous_star_names.extend(child_ambiguous_star_names);
            }
            let partial = reexport.omission_stable && !child_missing_targets.is_empty();
            if partial {
                partial_star_edges += 1;
                names_from_partial_stars.extend(edge_names.iter().cloned());
            } else if reexport.omission_stable {
                names_from_complete_stars.extend(edge_names.iter().cloned());
            }
            runtime_names.extend(
                child_runtime_names
                    .into_iter()
                    .filter(|name| name != "default"),
            );
            missing_star_targets.extend(child_missing_targets);
            if reexport.omission_stable && stable_star_count == 1 {
                star_omissions.extend(child_omissions.into_iter().filter(|name| name != "default"));
            }
            // Explicit ESM names win regardless of the source order of star declarations.
            for (name, canonical) in available {
                if explicit_runtime_names.contains(&name) {
                    continue;
                }
                explicit_bindings.remove(&name);
                explicit_bindings.extend(
                    child_explicit_bindings
                        .get(&name)
                        .map(|origin| (name.clone(), origin.clone())),
                );
                exports.insert(name, canonical);
            }
            // CommonJS copies overwrite in source order; only ESM stars can become ambiguous.
            if reexport.omission_stable {
                star_edges.push((partial, child_explicit_bindings, edge_names));
            }
        }
    }
    // A complete star's binding can conflict with another complete supplier, and an ambiguous
    // child remains ambiguous through further stars. An explicit parent name still wins.
    let mut conflicting = names_from_complete_stars;
    if partial_star_edges > 1 {
        conflicting.extend(names_from_partial_stars);
    }
    conflicting.extend(ambiguous_star_names.iter().cloned());
    for name in conflicting {
        let suppliers = star_edges
            .iter()
            .filter(|(_, _, names)| names.contains(&name))
            .count();
        if partial_star_edges > 0 || suppliers > 1 || ambiguous_star_names.contains(&name) {
            let mut common_binding = None;
            let same_explicit_binding = star_edges.iter().all(|(partial, bindings, names)| {
                if !partial && !names.contains(&name) {
                    return true;
                }
                let Some(binding) = bindings.get(&name) else {
                    return false;
                };
                if let Some(existing) = &common_binding {
                    *existing == binding
                } else {
                    common_binding = Some(binding);
                    true
                }
            }) && common_binding.is_some();
            if !proven_explicit_runtime_names.contains(&name)
                && (ambiguous_star_names.contains(&name) || !same_explicit_binding)
            {
                exports.remove(&name);
                runtime_names.remove(&name);
                explicit_bindings.remove(&name);
                ambiguous_star_names.insert(name);
            }
        }
    }
    ambiguous_star_names.retain(|name| !proven_explicit_runtime_names.contains(name));
    if !star_omission_uncertain && !unmodeled_commonjs {
        star_omissions
            .retain(|name| !explicit_runtime_names.contains(name) && !exports.contains_key(name));
        omitted_named.extend(star_omissions);
    }
    // A star cannot prove a name supplied by a competing uninspected named route.
    // Only a direct or explicit named runtime export wins over that uncertainty.
    cycle.active.remove(path);
    cycle
        .names
        .retain(|name| !proven_explicit_runtime_names.contains(name));
    for name in missing_named_targets.keys().chain(&cycle.names) {
        if !proven_explicit_runtime_names.contains(name) {
            exports.remove(name);
            runtime_names.remove(name);
            explicit_bindings.remove(name);
        }
    }
    if !effects.is_empty() {
        // fail-closed: stale package metadata cannot restore CommonJS authority after a dependency mutation.
        exports.retain(|name, _| explicit_runtime_names.contains(name));
        unmodeled_commonjs = true;
    }
    omitted_named.retain(|name| !exports.contains_key(name));
    // A cyclic copy overwrites the earlier helper too. Do not reconstruct its binding below.
    commonjs_members
        .retain(|name, member| *member != CommonjsMember::Helper || !cycle.names.contains(name));
    // Publish helper evidence only after competing stars and named overrides have been resolved.
    explicit_bindings.retain(|name, origin| {
        if matches!(origin, BindingOrigin::Helper(..)) {
            commonjs_members.insert(name.clone(), CommonjsMember::Helper);
            true
        } else {
            exports.contains_key(name)
        }
    });
    for (name, member) in &commonjs_members {
        if *member == CommonjsMember::Helper && !exports.contains_key(name) {
            explicit_bindings
                .entry(name.clone())
                .or_insert_with(|| BindingOrigin::Helper(slot, name.clone()));
        }
    }
    missing_named_targets.retain(|name, targets| {
        !targets.is_empty() && !runtime_names.contains(name) && !exports.contains_key(name)
    });
    Ok(ResolvedExports {
        object_identities: Arc::new(object_identities),
        effects: Arc::new(effects),
        authority_sources: Arc::new(authority_sources),
        exports: Some(exports),
        explicit_bindings,
        runtime_names,
        commonjs_members: Arc::new(commonjs_members),
        ambiguous_star_names,
        missing_star_targets,
        missing_named_targets,
        omitted_named,
        framework,
        cacheable,
        unmodeled_commonjs,
        star_omission_uncertain,
        omitted_link,
        cycle,
        depth_cutoff,
    })
}

/// Combines framework evidence: the input earlier in contract precedence wins, and the result is
/// unknown only when neither input is a contract framework.
pub(super) fn merge_framework(current: Framework, evidence: Framework) -> Framework {
    [current, evidence]
        .into_iter()
        .filter_map(|framework| {
            FRAMEWORK_CONTRACTS
                .iter()
                .position(|contract| contract.framework == framework)
                .map(|rank| (rank, framework))
        })
        .min_by_key(|(rank, _)| *rank)
        .map_or(Framework::UNKNOWN, |(_, framework)| framework)
}

/// Caches module facts, or the failure to read them, within the module count limit.
fn load_module(path: &Path, state: &mut ResolutionState) -> Result<Option<(usize, ModuleFacts)>> {
    if let Some(module) = state.modules.get(path) {
        return Ok(module.clone());
    }
    if let Some(failure) = state.failed_modules.get(path) {
        return Err(failure.error());
    }
    if state.refused_module_bytes.contains(path) {
        return Err(ModuleByteLimit(state.module_bytes.limit()).into());
    }
    if state
        .modules
        .len()
        .saturating_add(state.failed_modules.len())
        >= MAX_REGISTRATION_MODULES
    {
        return Err(GlobalResolutionLimit::Modules(MAX_REGISTRATION_MODULES).into());
    }
    let module = read_module(path, state).inspect_err(|error| {
        if error.is::<ModuleByteLimit>() {
            if state.refused_module_bytes.len() < MAX_REGISTRATION_MODULES {
                state.refused_module_bytes.insert(path.to_owned());
            }
        } else if let Some(failure) = KeptFailure::new(error) {
            state.failed_modules.insert(path.to_owned(), failure);
        }
    })?;
    let module = module.map(|facts| (state.modules.len(), facts));
    state.modules.insert(path.to_owned(), module.clone());
    Ok(module)
}

/// A global module or state budget refused additional resolution work.
#[derive(Debug)]
enum GlobalResolutionLimit {
    Modules(usize),
    States(usize),
}

impl std::fmt::Display for GlobalResolutionLimit {
    /// Preserves the source-localized module and resolution-state diagnostics.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Modules(limit) => write!(
                formatter,
                "registration module graph exceeds the {limit}-module resolution limit"
            ),
            Self::States(limit) => write!(
                formatter,
                "registration module graph exceeds the {limit}-state resolution limit"
            ),
        }
    }
}

impl std::error::Error for GlobalResolutionLimit {}

/// Distinguishes a global stop from a source-specific byte refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ResolutionResourceLimit {
    Global,
    ModuleBytes,
}

/// Classifies only typed work refusals; source-specific parse failures remain independent.
fn resource_limit(error: &anyhow::Error) -> Option<ResolutionResourceLimit> {
    if error.is::<GlobalResolutionLimit>() {
        Some(ResolutionResourceLimit::Global)
    } else if error.is::<ModuleByteLimit>() || error.is::<InputLimitExceeded>() {
        Some(ResolutionResourceLimit::ModuleBytes)
    } else {
        None
    }
}

/// A source refused before its bytes were admitted to the registration module graph.
#[derive(Debug)]
struct ModuleByteLimit(usize);

impl std::fmt::Display for ModuleByteLimit {
    /// Reports the aggregate module-byte allowance.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "registration module graph exceeds the {}-byte aggregate resolution limit",
            self.0
        )
    }
}

impl std::error::Error for ModuleByteLimit {}

/// Reads module facts within the byte limit, rejecting syntax-recovered exports.
fn read_module(path: &Path, state: &mut ResolutionState) -> Result<Option<ModuleFacts>> {
    if let Some(links) = &state.index_links {
        if links.matches(path)? {
            return Ok(Some(ModuleFacts::GitPlaceholder));
        }
    }
    let limit = MAX_PROJECT_INPUT_BYTES.min(state.module_bytes.remaining() as u64);
    let source = read_utf8(path, "registration module", limit).map_err(|error| {
        if limit == MAX_PROJECT_INPUT_BYTES {
            return error;
        }
        match error.downcast::<InputLimitExceeded>() {
            Ok(refusal) => refusal.for_limit(MAX_PROJECT_INPUT_BYTES).map_or_else(
                || ModuleByteLimit(state.module_bytes.limit()).into(),
                Into::into,
            ),
            Err(error) => error,
        }
    })?;
    // The reader applies the remaining allowance before returning the source.
    state.module_bytes.charge(source.len());
    let module = if let Some(tree) = parse_module(&source, path) {
        if tree.root_node().has_error() {
            bail!(
                "registration module {} contains JavaScript/TypeScript syntax errors; refusing recovered exports",
                path.display()
            );
        }
        let language = ecmascript_language(path);
        let tsx_runtime_walk = language == Some(super::TSX);
        // fail-closed: other TypeScript suffixes need separate proof.
        let stable_star_proof = language == Some(super::JAVASCRIPT)
            || tsx_runtime_walk
            || (language == Some(super::TYPESCRIPT)
                && path
                    .extension()
                    .is_some_and(|suffix| suffix == "ts" || suffix == "mts" || suffix == "cts"));
        Some(collect_module_facts(
            &tree,
            &source,
            stable_star_proof,
            tsx_runtime_walk,
        ))
    } else {
        None
    };
    Ok(module)
}

/// Records ESM runtime names that take precedence over a star without treating inert values as registrations.
fn collect_explicit_runtime_names(export: Node<'_>, source: &[u8], facts: &mut ExportFacts) {
    let mut cursor = export.walk();
    let children: Vec<_> = export.named_children(&mut cursor).collect();
    if let Some(clause) = children
        .iter()
        .find(|child| child.kind() == "export_clause")
    {
        collect_export_clause_names(*clause, source, facts);
        return;
    }
    if let Some(namespace) = children
        .iter()
        .find(|child| child.kind() == "namespace_export")
    {
        record_runtime_name(namespace.named_child(0), source, facts);
        return;
    }
    if is_star_export(export) || export.child_by_field_name("source").is_some() {
        return;
    }
    let mut cursor = export.walk();
    if export
        .children(&mut cursor)
        .any(|child| child.kind() == "default")
    {
        return;
    }
    if let Some(declaration) = export.child_by_field_name("declaration") {
        collect_declaration_names(declaration, source, facts);
    } else {
        facts.star_omission_uncertain = true;
    }
}

/// Records a single proven runtime name or blocks star absence when the grammar omits it.
fn record_runtime_name(name: Option<Node<'_>>, source: &[u8], facts: &mut ExportFacts) {
    if let Some(name) = name.and_then(|name| static_export_name(name, source)) {
        facts.explicit_runtime_names.insert(name.to_owned());
    } else {
        facts.star_omission_uncertain = true;
    }
}

/// Returns an export name only when its source spelling is statically exact.
fn static_export_name<'a>(name: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    match name.kind() {
        "identifier" | "property_identifier" | "type_identifier" => {
            Some(node_text(name, source)).filter(|value| !value.contains('\\'))
        }
        "string" => string_literal(name, source).filter(|value| !value.contains('\\')),
        _ => None,
    }
}

/// Collects named export specifiers while ignoring erased type-only specifiers.
fn collect_export_clause_names(clause: Node<'_>, source: &[u8], facts: &mut ExportFacts) {
    let mut cursor = clause.walk();
    for specifier in clause.named_children(&mut cursor) {
        if specifier.kind() != "export_specifier" || is_type_only_specifier(specifier) {
            continue;
        }
        record_runtime_name(
            specifier
                .child_by_field_name("alias")
                .or_else(|| specifier.child_by_field_name("name")),
            source,
            facts,
        );
    }
}

/// Collects direct runtime declarations without treating erased or unsupported forms as named exports.
fn collect_declaration_names(declaration: Node<'_>, source: &[u8], facts: &mut ExportFacts) {
    match declaration.kind() {
        "interface_declaration" | "type_alias_declaration" | "ambient_declaration" => {}
        "lexical_declaration" | "variable_declaration" => {
            collect_variable_export_names(declaration, source, facts);
        }
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration"
        | "enum_declaration"
        | "internal_module"
        | "module" => {
            record_runtime_name(declaration.child_by_field_name("name"), source, facts);
        }
        _ => facts.star_omission_uncertain = true,
    }
}

/// A destructured or unknown variable declaration cannot prove a star-derived name absent.
fn collect_variable_export_names(declaration: Node<'_>, source: &[u8], facts: &mut ExportFacts) {
    let mut cursor = declaration.walk();
    for declarator in declaration.named_children(&mut cursor) {
        if declarator.kind() != "variable_declarator" {
            continue;
        }
        match declarator.child_by_field_name("name") {
            Some(name) if name.kind() == "identifier" => {
                record_runtime_name(Some(name), source, facts);
            }
            _ => facts.star_omission_uncertain = true,
        }
    }
}

/// Collects top-level value declarations; erased declarations and imports need separate proof.
fn collect_runtime_declaration_names(
    declaration: Node<'_>,
    source: &[u8],
    names: &mut BTreeSet<String>,
) {
    match declaration.kind() {
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = declaration.walk();
            for declarator in declaration
                .named_children(&mut cursor)
                .filter(|node| node.kind() == "variable_declarator")
            {
                if let Some(name) = declarator
                    .child_by_field_name("name")
                    .filter(|name| name.kind() == "identifier")
                {
                    names.insert(node_text(name, source).to_owned());
                }
            }
        }
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => {
            names.extend(
                declaration
                    .child_by_field_name("name")
                    .map(|name| node_text(name, source).to_owned()),
            );
        }
        "enum_declaration" => names.extend(runtime_enum_name(declaration, source)),
        "internal_module" | "module" => names.extend(runtime_namespace_name(declaration, source)),
        _ => {}
    }
}

/// An ordinary enum emits a value; a const enum is erased by the supported TypeScript emitter.
fn runtime_enum_name(declaration: Node<'_>, source: &[u8]) -> Option<String> {
    let mut cursor = declaration.walk();
    if declaration
        .children(&mut cursor)
        .any(|child| child.kind() == "const")
    {
        return None;
    }
    declaration
        .child_by_field_name("name")
        .map(|name| node_text(name, source).to_owned())
}

/// Proves only identifier-named namespaces with an emitted direct value in their body.
fn runtime_namespace_name(declaration: Node<'_>, source: &[u8]) -> Option<String> {
    let name = declaration
        .child_by_field_name("name")
        .filter(|name| name.kind() == "identifier")
        .and_then(|name| static_export_name(name, source))?;
    let body = declaration.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let emits = body
        .named_children(&mut cursor)
        .any(|member| namespace_member_emits(member, source));
    emits.then(|| name.to_owned())
}

/// Nested and unmodeled namespace statements remain uncertain instead of granting runtime proof.
fn namespace_member_emits(member: Node<'_>, source: &[u8]) -> bool {
    let declaration = if member.kind() == "export_statement" {
        member.child_by_field_name("declaration").unwrap_or(member)
    } else {
        member
    };
    if matches!(declaration.kind(), "internal_module" | "module") {
        return false;
    }
    let mut names = BTreeSet::new();
    collect_runtime_declaration_names(declaration, source, &mut names);
    !names.is_empty()
}

/// Finds local value declarations that can back an unmarked export clause.
fn local_runtime_names(root: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut locals = BTreeSet::new();
    let mut cursor = root.walk();
    for statement in root.named_children(&mut cursor) {
        let declaration = match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            "expression_statement" => statement
                .named_child(0)
                .filter(|child| matches!(child.kind(), "internal_module" | "module")),
            _ => Some(statement),
        };
        if let Some(declaration) = declaration {
            collect_runtime_declaration_names(declaration, source, &mut locals);
        }
    }
    locals
}

/// A local export clause is a runtime override only if its source is a local value declaration.
fn collect_proven_export_clause(
    export: Node<'_>,
    source: &[u8],
    locals: &BTreeSet<String>,
    proven: &mut BTreeSet<String>,
) {
    if import_module(export, source).is_some() {
        return;
    }
    let mut cursor = export.walk();
    let clause = export
        .named_children(&mut cursor)
        .find(|child| child.kind() == "export_clause");
    let Some(clause) = clause else { return };
    let mut cursor = clause.walk();
    for specifier in clause
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "export_specifier" && !is_type_only_specifier(*child))
    {
        let local = specifier
            .child_by_field_name("name")
            .and_then(|name| static_export_name(name, source));
        if let Some(local) = local.filter(|name| locals.contains(*name)) {
            let exported = specifier
                .child_by_field_name("alias")
                .map_or(Some(local), |alias| static_export_name(alias, source));
            if let Some(exported) = exported {
                proven.insert(exported.to_owned());
            }
        }
    }
}

/// Proves a native default value without treating erased declarations or unknown identifiers as values.
fn proven_native_default(export: Node<'_>, source: &[u8], locals: &BTreeSet<String>) -> bool {
    let mut cursor = export.walk();
    if !export
        .children(&mut cursor)
        .any(|child| child.kind() == "default")
    {
        return false;
    }
    if let Some(value) = export.child_by_field_name("value") {
        return super::registrations::unwrap_registration_callee(value).is_some_and(|value| {
            value.kind() != "identifier" || locals.contains(node_text(value, source))
        });
    }
    export
        .child_by_field_name("declaration")
        .is_some_and(|declaration| {
            let mut names = BTreeSet::new();
            collect_runtime_declaration_names(declaration, source, &mut names);
            !names.is_empty()
        })
}

/// Proves explicit ESM names from local values; named source re-exports are proved during resolution.
fn collect_proven_runtime_exports(
    root: Node<'_>,
    source: &[u8],
    explicit_runtime_names: &BTreeSet<String>,
) -> BTreeSet<String> {
    let locals = local_runtime_names(root, source);
    let mut proven = BTreeSet::new();
    let mut cursor = root.walk();
    for export in root
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "export_statement" && !is_type_only_declaration(*node))
    {
        if proven_native_default(export, source, &locals) {
            proven.insert("default".to_owned());
        }
        if let Some(declaration) = export.child_by_field_name("declaration") {
            let mut declared = BTreeSet::new();
            collect_runtime_declaration_names(declaration, source, &mut declared);
            proven.extend(
                declared
                    .into_iter()
                    .filter(|name| explicit_runtime_names.contains(name)),
            );
        } else {
            collect_proven_export_clause(export, source, &locals, &mut proven);
        }
    }
    proven
}

/// Collects supported local registrations and ESM/CommonJS export edges, retaining unmodeled-export incompleteness.
fn collect_module_facts(
    tree: &tree_sitter::Tree,
    source: &str,
    stable_star_proof: bool,
    tsx_runtime_walk: bool,
) -> ModuleFacts {
    let source = source.as_bytes();
    let scope = ExportScope::new(tree.root_node(), source);
    let mut create_bdd_aliases = BTreeSet::new();
    let mut local_registrations = RegistrationExports::new();
    let mut imported_bindings = BTreeMap::new();
    let mut star_omission_unprovable = !stable_star_proof;
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if is_erased_export_capability_syntax(node) {
            continue;
        }
        star_omission_unprovable |= may_access_dynamic_exports(node, source);
        match node.kind() {
            "import_statement"
                if import_has_runtime_bindings(node)
                    && (!import_requires_loader(node) || scope.loader.available(node)) =>
            {
                if let Some(module) = import_module(node, source) {
                    collect_imported_binding_origins(node, source, module, &mut imported_bindings);
                    if is_supported_module(module) {
                        let available = registration_exports_for_module(module);
                        collect_imported_registrations(
                            node,
                            source,
                            &available,
                            &mut local_registrations,
                        );
                    }
                    collect_factory_aliases(
                        node,
                        source,
                        &registration_exports_for_module(module),
                        &mut create_bdd_aliases,
                    );
                }
            }
            "variable_declarator" if is_top_level_variable(node) => {
                collect_commonjs_imports(
                    node,
                    source,
                    &mut create_bdd_aliases,
                    &mut local_registrations,
                    &scope.loader,
                );
            }
            _ => {}
        }
        if tsx_runtime_walk {
            push_runtime_named_children_reverse(node, source, &mut stack);
        } else {
            push_named_children_reverse(node, &mut stack);
        }
    }

    let mut facts = ExportFacts {
        star_omission_uncertain: star_omission_unprovable,
        ..ExportFacts::default()
    };
    let mut commonjs = commonjs::OrderedExports::new(&scope);
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if is_erased_export_capability_syntax(node) {
            continue;
        }
        commonjs.observe(node, source, &scope);
        match node.kind() {
            "variable_declarator" if is_top_level_variable(node) => {
                collect_create_bdd_bindings(
                    node,
                    source,
                    &create_bdd_aliases,
                    &mut local_registrations,
                    &mut facts.direct_export_names,
                );
            }
            "export_statement" if !is_type_only_declaration(node) => {
                collect_explicit_runtime_names(node, source, &mut facts);
                if let Some(module) = import_module(node, source) {
                    let specifiers = export_specifiers(node, source);
                    let star = is_star_export(node);
                    let mut cursor = node.walk();
                    let runtime_clause = node
                        .named_children(&mut cursor)
                        .any(|child| child.kind() == "export_clause")
                        && export_has_runtime_bindings(node);
                    // An undecodable runtime name still depends on its source module.
                    if star || runtime_clause {
                        facts.reexports.push(Reexport {
                            module: module.to_owned(),
                            specifiers,
                            star,
                            omission_stable: true,
                            ..Reexport::default()
                        });
                    }
                } else {
                    facts.direct_export_names.extend(
                        export_specifiers(node, source)
                            .into_iter()
                            .map(|(local, exported)| DirectExportName::stable(local, exported)),
                    );
                }
            }
            _ => {}
        }
        push_named_children_reverse(node, &mut stack);
    }

    let authority_packages = scope
        .module_dependencies()
        .iter()
        .map(|(module, _)| module)
        .chain(imported_bindings.values().map(|(module, _)| module))
        .filter(|module| is_supported_module(module))
        .cloned()
        .collect();
    let native_namespace = facts.reexports.iter().any(|edge| edge.omission_stable)
        || !facts.explicit_runtime_names.is_empty();
    let native_namespace = native_namespace && !commonjs.mutable_record();
    let (commonjs_runtime_names, mut commonjs_helpers) = commonjs.finish(&mut facts, &scope);
    facts.reexports.extend(
        scope
            .module_dependencies()
            .iter()
            .map(|(module, mode)| Reexport {
                mode: *mode,
                module: module.clone(),
                ..Reexport::default()
            }),
    );
    let mut direct_exports = RegistrationExports::new();
    let mut direct_binding_names = BTreeMap::new();
    let ExportFacts {
        direct_export_names,
        mut reexports,
        explicit_runtime_names,
        star_omission_uncertain,
        incomplete: mut exports_incomplete,
    } = facts;
    let mut proven_runtime_names =
        collect_proven_runtime_exports(tree.root_node(), source, &explicit_runtime_names);
    proven_runtime_names.extend(commonjs_runtime_names);
    for DirectExportName {
        local,
        exported,
        omission_stable,
    } in direct_export_names
    {
        let registration = local_registrations.get(&local);
        if let Some(registration) = registration {
            direct_exports.insert(exported.clone(), registration.clone());
            direct_binding_names.insert(exported.clone(), local.clone());
        }
        if registration.is_none() || omission_stable {
            if let Some((module, imported)) = imported_bindings.get(&local) {
                // A stable local export of a package import also retains its original binding identity.
                reexports.push(Reexport {
                    module: module.clone(),
                    specifiers: vec![(imported.clone(), exported)],
                    star: false,
                    omission_stable,
                    ..Reexport::default()
                });
            } else if registration.is_none() && scope.rejected_loader_dependencies.contains(&local)
            {
                exports_incomplete = true;
            } else if !omission_stable
                && registration.is_none()
                && scope.is_local_helper(&local, source)
            {
                commonjs_helpers.insert(exported);
            }
        }
    }
    let framework = direct_exports
        .values()
        .fold(Framework::UNKNOWN, |current, export| {
            merge_framework(current, export.framework)
        });
    ModuleFacts::Parsed {
        reexports,
        direct_exports,
        direct_binding_names,
        explicit_runtime_names,
        proven_runtime_names,
        commonjs_helpers: Arc::new(commonjs_helpers),
        star_omission_uncertain,
        framework,
        exports_incomplete,
        native_namespace,
        authority_packages,
    }
}

/// Excludes erased TypeScript syntax without hiding runtime CommonJS export effects.
fn is_erased_export_capability_syntax(node: Node<'_>) -> bool {
    is_erased_assertion_type(node)
        || match node.kind() {
            "ambient_declaration"
            | "implements_clause"
            | "interface_declaration"
            | "type_alias_declaration"
            | "type_annotation"
            | "type_arguments"
            | "type_identifier"
            | "type_parameters" => true,
            "import_statement" | "export_statement" => is_type_only_declaration(node),
            "import_specifier" | "export_specifier" => is_type_only_specifier(node),
            _ => false,
        }
}

/// Identifies only the type child of a well-formed assertion, leaving its runtime value visible.
fn is_erased_assertion_type(node: Node<'_>) -> bool {
    let Some(parent) = node
        .parent()
        .filter(|parent| matches!(parent.kind(), "as_expression" | "satisfies_expression"))
    else {
        return false;
    };
    let mut cursor = parent.walk();
    let mut children = parent.named_children(&mut cursor);
    let _runtime_expression = children.next();
    children
        .next()
        .is_some_and(|erased_type| erased_type.id() == node.id())
        && children.next().is_none()
}

/// An augmented CommonJS write can replace an export but cannot prove a stable name.
fn collect_augmented_commonjs_export_assignment(
    node: Node<'_>,
    source: &[u8],
    facts: &mut ExportFacts,
) {
    if matches!(export_position(node), ExportPosition::InsideCallable) {
        return;
    }
    if node
        .child_by_field_name("left")
        .and_then(|left| commonjs_export_target(left, source))
        .is_some()
    {
        facts.incomplete = true;
        facts.star_omission_uncertain = true;
    }
}

/// Records a CommonJS `module.exports = …` or `exports.<name> = …` assignment as exports.
///
/// Only a value that could hide a registration sets incompleteness; see `export_values`. An inert
/// value (`exports.helper = () => {}`, `module.exports = class Page {}`) cannot, and is left
/// silent, so an ordinary CommonJS module does not warn.
fn collect_commonjs_export_assignment<'a>(
    node: Node<'a>,
    source: &'a [u8],
    scope: &ExportScope<'a>,
    facts: &mut ExportFacts,
) {
    // A well-formed assignment always has both sides; a partial one from error recovery matches
    // nothing below, so no separate guard is needed.
    let target = node
        .child_by_field_name("left")
        .and_then(|left| commonjs_export_target(left, source));
    match export_position(node) {
        // Not a module export: `module`/`exports` inside a callable are ordinary names.
        ExportPosition::InsideCallable => return,
        // A conditional export cannot be resolved, but if it touches the exports object a
        // registration may be hidden behind it, so the module fails closed.
        ExportPosition::ModuleConditional => {
            if target.is_some() {
                facts.incomplete = true;
                facts.star_omission_uncertain = true;
            }
            return;
        }
        ExportPosition::ModuleBody => facts.star_omission_uncertain |= target.is_some(),
    }
    let right = node.child_by_field_name("right");
    match (target, right) {
        (Some(CommonjsExportTarget::All), Some(right)) => {
            collect_commonjs_object_exports(right, source, scope, facts);
        }
        // A bracket export names something the analyzer cannot resolve; fail closed.
        (Some(CommonjsExportTarget::Opaque), _) => facts.incomplete = true,
        (Some(CommonjsExportTarget::Named(name)), Some(right)) => {
            collect_commonjs_named_export(name, right, source, scope, facts);
        }
        _ => {}
    }
}

/// Records one final named value without granting authority to opaque expressions.
fn collect_commonjs_named_export<'a>(
    name: &str,
    right: Node<'a>,
    source: &'a [u8],
    scope: &ExportScope<'a>,
    facts: &mut ExportFacts,
) {
    if let Some((module, imported)) = required_member(right, source, &scope.loader) {
        // `exports.step = require('./a').step`
        facts.reexports.push(Reexport {
            module: module.to_owned(),
            mode: ModuleMode::Require,
            specifiers: vec![(imported.to_owned(), name.to_owned())],
            star: false,
            omission_stable: false,
            ..Reexport::default()
        });
    } else if require_specifier(right, source, &scope.loader).is_some() {
        // `exports.steps = require('./a')` assigns the whole module object to one name; the
        // analyzer does not model namespace-member registration, so it may hide steps.
        facts.incomplete = true;
    } else if right.kind() == "identifier" {
        // `exports.Given = Given` re-exports a local binding; resolves against
        // `local_registrations`, contributing nothing when the local is not a registration.
        facts.direct_export_names.push(DirectExportName {
            local: node_text(right, source).to_owned(),
            exported: name.to_owned(),
            omission_stable: false,
        });
    } else if !matches!(scope.classify(right, source), ExportValue::Inert) {
        // `exports.Given = makeGiven()`, `= cucumber.Given`, or `= { Given }` can carry a
        // registration the analyzer cannot resolve, so it fails closed rather than dropping
        // it silently. An inert value exports nothing and stays quiet.
        facts.incomplete = true;
    }
}

/// Records the value on the right of `module.exports = …`.
fn collect_commonjs_object_exports<'a>(
    right: Node<'a>,
    source: &'a [u8],
    scope: &ExportScope<'a>,
    facts: &mut ExportFacts,
) {
    let right = match if right.kind() == "object" {
        ExportValue::Object(right)
    } else {
        scope.classify(right, source)
    } {
        // `module.exports = require('./a')`, directly or through a `const`.
        ExportValue::Module(module) => {
            facts.reexports.push(Reexport {
                module: module.to_owned(),
                mode: ModuleMode::Require,
                specifiers: Vec::new(),
                star: true,
                omission_stable: false,
                object_forward: true,

                ..Reexport::default()
            });
            return;
        }
        // `module.exports = class Page {}`, a plain helper function, a literal.
        ExportValue::Inert => return,
        // An object literal, directly or through an unmutated `const`.
        ExportValue::Object(object) => object,
        // A factory call, an instance, a mutated or reassigned binding, or any other form the
        // analyzer cannot introspect can hide registrations.
        ExportValue::Opaque => {
            facts.incomplete = true;
            return;
        }
    };
    let mut cursor = right.walk();
    for property in right.named_children(&mut cursor) {
        match property.kind() {
            "comment" => {}
            "shorthand_property_identifier" => {
                let name = node_text(property, source);
                commonjs::remove_name(facts, name);
                facts.direct_export_names.push(DirectExportName {
                    local: name.to_owned(),
                    exported: name.to_owned(),
                    omission_stable: false,
                });
            }
            "pair" => {
                let exported = property
                    .child_by_field_name("key")
                    .and_then(|key| property_name(key, source));
                let value = property.child_by_field_name("value");
                if let (Some(exported), Some(value)) = (exported, value) {
                    commonjs::remove_name(facts, exported);
                    if value.kind() == "identifier" {
                        facts.direct_export_names.push(DirectExportName {
                            local: node_text(value, source).to_owned(),
                            exported: exported.to_owned(),
                            omission_stable: false,
                        });
                    } else if scope.is_inert(value, source) {
                        facts.explicit_runtime_names.insert(exported.to_owned());
                    } else {
                        // `Given: makeGiven()` and other values that are not inert are containers
                        // the analyzer cannot introspect.
                        facts.incomplete = true;
                    }
                } else {
                    // A computed key, or a malformed pair, is a form the analyzer cannot model.
                    facts.incomplete = true;
                }
            }
            "spread_element" => {
                if let Some(module) = property.named_child(0).and_then(|argument| {
                    match scope.classify(argument, source) {
                        ExportValue::Module(module) => Some(module),
                        _ => None, // fail-closed: an unresolved spread cannot supply an export edge.
                    }
                }) {
                    facts.reexports.push(Reexport {
                        module: module.to_owned(),
                        mode: ModuleMode::Require,
                        specifiers: Vec::new(),
                        star: true,
                        omission_stable: false,
                        ..Reexport::default()
                    });
                } else {
                    facts.incomplete = true;
                }
            }
            // A method that never refers to a registration is inert; see `export_values`.
            "method_definition" if scope.is_inert(property, source) => {
                if let Some(name) = property
                    .child_by_field_name("name")
                    .and_then(|key| property_name(key, source))
                {
                    commonjs::remove_name(facts, name);
                    facts.explicit_runtime_names.insert(name.to_owned());
                }
            }
            // Any other method, or an unmodeled property form, can carry a registration.
            _ => facts.incomplete = true,
        }
    }
}

/// A module-scope call or construction receiving exports or the module may change exported names.
fn mark_export_object_exposure(node: Node<'_>, source: &[u8], facts: &mut ExportFacts) {
    let has_export_argument = node
        .child_by_field_name("arguments")
        .is_some_and(|arguments| {
            let mut cursor = arguments.walk();
            let mut children = arguments.named_children(&mut cursor);
            children.any(|argument| is_export_object_argument(argument, source))
        });
    if !has_export_argument {
        return;
    }
    match export_object_call_position(node, source) {
        ExportPosition::InsideCallable => {}
        ExportPosition::ModuleBody => facts.star_omission_uncertain = true,
        ExportPosition::ModuleConditional => {
            facts.star_omission_uncertain = true;
            facts.incomplete = true;
        }
    }
}

/// Classifies an export-object call by its actual module-load execution path.
fn export_object_call_position(mut node: Node<'_>, source: &[u8]) -> ExportPosition {
    let mut conditional = false;
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "arrow_function" | "function_expression" => {
                let Some(invocation) = immediate_invocation(parent, source) else {
                    return ExportPosition::InsideCallable;
                };
                node = invocation;
                continue;
            }
            "function_declaration"
            | "generator_function_declaration"
            | "generator_function"
            | "method_definition"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class" => return ExportPosition::InsideCallable,
            _ => conditional |= is_conditional_exposure_ancestor(parent, node),
        }
        node = parent;
    }
    if conditional {
        ExportPosition::ModuleConditional
    } else {
        ExportPosition::ModuleBody
    }
}

/// A direct call or construction executes an expression callable without a separate call graph.
fn immediate_invocation<'tree>(mut callable: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    while let Some(wrapper) = callable
        .parent()
        .filter(|parent| parent.kind() == "parenthesized_expression")
    {
        callable = wrapper;
    }
    let invoked_value = call_or_apply_member(callable, source).unwrap_or(callable);
    let invocation = invoked_value.parent()?;
    let field = match invocation.kind() {
        "call_expression" => "function",
        "new_expression" => "constructor",
        _ => return None, // fail-closed: other parents do not prove direct execution.
    };
    (invocation.child_by_field_name(field) == Some(invoked_value)).then_some(invocation)
}

/// Returns only a direct `.call` or `.apply` member of this function value.
fn call_or_apply_member<'tree>(callable: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    let member = callable.parent()?;
    if member.kind() != "member_expression"
        || member.child_by_field_name("object") != Some(callable)
    {
        return None; // fail-closed: this helper handles only direct .call/.apply members.
    }
    let property = member.child_by_field_name("property")?;
    (property.kind() == "property_identifier"
        && matches!(node_text(property, source), "call" | "apply"))
    .then_some(member)
}

/// Ancestors that can skip an exposure even when the enclosing module executes.
fn is_conditional_exposure_ancestor(node: Node<'_>, child: Node<'_>) -> bool {
    match node.kind() {
        "if_statement" | "ternary_expression" | "while_statement" => {
            node.child_by_field_name("condition") != Some(child)
        }
        "for_statement" => {
            node.child_by_field_name("initializer") != Some(child)
                && node.child_by_field_name("condition") != Some(child)
        }
        "switch_statement" | "for_in_statement" | "for_of_statement" | "do_statement"
        | "try_statement" | "catch_clause" | "finally_clause" | "with_statement" => true,
        "binary_expression" => {
            node.child_by_field_name("operator")
                .is_some_and(|operator| matches!(operator.kind(), "&&" | "||" | "??"))
                && node.child_by_field_name("right") == Some(child)
        }
        _ => false, // pattern-ok: other ancestor shapes do not themselves skip execution.
    }
}

/// Recognizes the export object itself, without treating a property value as the whole object.
fn is_export_object_argument(mut node: Node<'_>, source: &[u8]) -> bool {
    while let Some(inner) = node
        .named_child(0)
        .filter(|_| node.kind() == "parenthesized_expression")
    {
        node = inner;
    }
    (node.kind() == "identifier" && matches!(node_text(node, source), "exports" | "module"))
        || is_module_exports(node, source)
}

/// Records `Object.assign(module.exports, require('./a'), { … })` as re-exports.
fn collect_object_assign_exports<'a>(
    node: Node<'a>,
    source: &'a [u8],
    scope: &ExportScope<'a>,
    facts: &mut ExportFacts,
) {
    // An `Object.assign` call always carries an argument list; the absent case matches nothing.
    let arguments = (call_member(node, source) == Some(("Object", "assign")))
        .then(|| node.child_by_field_name("arguments"))
        .flatten();
    let Some(arguments) = arguments else {
        return;
    };
    let mut cursor = arguments.walk();
    let mut arguments = arguments.named_children(&mut cursor);
    // The first argument is the assignment target; it must be `module.exports` for this to be an
    // export merge rather than an unrelated `Object.assign`.
    let is_export_merge = arguments.next().is_some_and(|target| {
        matches!(
            commonjs_export_target(target, source),
            Some(CommonjsExportTarget::All)
        )
    });
    if !is_export_merge {
        return;
    }
    match export_position(node) {
        // A merge inside a callable does not touch the module record.
        ExportPosition::InsideCallable => return,
        // A conditional merge into `module.exports` may hide registrations; fail closed.
        ExportPosition::ModuleConditional => {
            facts.incomplete = true;
            facts.star_omission_uncertain = true;
            return;
        }
        ExportPosition::ModuleBody => {}
    }
    facts.star_omission_uncertain = true;
    for argument in arguments {
        let previous_edges = facts.reexports.len();
        collect_commonjs_object_exports(argument, source, scope, facts);
        for edge in facts.reexports.iter_mut().skip(previous_edges) {
            edge.object_forward = false;
        }
    }
}

enum CommonjsExportTarget<'a> {
    All,
    Named(&'a str),
    /// An `exports`/`module.exports` target the analyzer recognizes but cannot name — a bracket
    /// access such as `exports[name]` or `module.exports['Given']`. It touches the exports object,
    /// so a registration behind it must fail closed rather than being silently dropped.
    Opaque,
}

/// Where an assignment or call sits relative to the module record.
enum ExportPosition {
    /// A direct statement of the program body: a real, unconditional CommonJS export.
    ModuleBody,
    /// Module scope but under control flow — an `if`, loop, `try`, or bare block — so whether it
    /// runs cannot be known statically. An export here cannot be resolved but must not vanish.
    ModuleConditional,
    /// Inside a function or class, where `module`/`exports` are ordinary names rather than the
    /// module record, so an assignment to them is not a module export at all.
    InsideCallable,
}

/// Classifies where `node` sits: a direct module-body statement, module scope under control flow, or
/// inside a function or class.
fn export_position(node: Node<'_>) -> ExportPosition {
    // A callable or class anywhere above means `module`/`exports` here are ordinary names bound in
    // that scope, not the module record.
    let mut current = node;
    while let Some(parent) = current.parent() {
        if matches!(
            parent.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "function_expression"
                | "generator_function"
                | "arrow_function"
                | "method_definition"
                | "class_declaration"
                | "abstract_class_declaration"
                | "class"
        ) {
            return ExportPosition::InsideCallable;
        }
        current = parent;
    }
    // At module scope: a direct body statement (`program → expression_statement → node`) is an
    // unconditional export; anything reached through control flow — an `if`, loop, `try`, or bare
    // block — is conditional.
    let direct_body = node.parent().is_some_and(|statement| {
        statement.kind() == "expression_statement"
            && statement
                .parent()
                .is_some_and(|parent| parent.kind() == "program")
    });
    if direct_body {
        ExportPosition::ModuleBody
    } else {
        ExportPosition::ModuleConditional
    }
}

/// Recognizes an assignment's left-hand side as a CommonJS export target: `module.exports` (→ `All`),
/// `exports.<name>` / `module.exports.<name>` (→ `Named`), or a bracket access on either (→ `Opaque`,
/// which fails closed).
fn commonjs_export_target<'a>(
    node: Node<'_>,
    source: &'a [u8],
) -> Option<CommonjsExportTarget<'a>> {
    match node.kind() {
        "member_expression" => {
            let object = node.child_by_field_name("object")?;
            let name = node
                .child_by_field_name("property")
                .filter(|property| property.kind() == "property_identifier")
                .map(|property| node_text(property, source))?;
            match object.kind() {
                // `module.exports = …` / `exports.name = …`
                "identifier" => match (node_text(object, source), name) {
                    ("module", "exports") => Some(CommonjsExportTarget::All),
                    ("exports", _) => Some(CommonjsExportTarget::Named(name)),
                    _ => None,
                },
                // `module.exports.name = …` names a single export off the module object.
                "member_expression" if is_module_exports(object, source) => {
                    Some(CommonjsExportTarget::Named(name))
                }
                _ => None,
            }
        }
        // `exports[…] = …` / `module.exports[…] = …`. A static key could be modeled, but the
        // documented contract only requires the form to fail closed, so every bracket export is
        // opaque and marks the module incomplete.
        "subscript_expression" => {
            let object = node.child_by_field_name("object")?;
            let targets_exports = (object.kind() == "identifier"
                && node_text(object, source) == "exports")
                || is_module_exports(object, source);
            targets_exports.then_some(CommonjsExportTarget::Opaque)
        }
        _ => None,
    }
}

/// Whether `node` is exactly the member expression `module.exports`.
fn is_module_exports(node: Node<'_>, source: &[u8]) -> bool {
    node.kind() == "member_expression"
        && node.child_by_field_name("object").is_some_and(|object| {
            object.kind() == "identifier" && node_text(object, source) == "module"
        })
        && node
            .child_by_field_name("property")
            .is_some_and(|property| node_text(property, source) == "exports")
}

/// Returns the specifier of a `require('…')` call, unwrapping transparent wrappers.
pub(super) fn require_specifier<'a>(
    node: Node<'_>,
    source: &'a [u8],
    loader: &RequireBindings,
) -> Option<&'a str> {
    (call_identifier(node, source) == Some("require") && loader.available(node))
        .then(|| call_string_argument(node, source))
        .flatten()
}

/// Returns `(module, member)` for `require('…').member`.
fn required_member<'a>(
    node: Node<'_>,
    source: &'a [u8],
    loader: &RequireBindings,
) -> Option<(&'a str, &'a str)> {
    if node.kind() != "member_expression" {
        return None;
    }
    let module = require_specifier(node.child_by_field_name("object")?, source, loader)?;
    let property = node.child_by_field_name("property")?;
    (property.kind() == "property_identifier").then(|| (module, node_text(property, source)))
}

/// Returns the `(object, property)` identifiers of a plain `object.property(...)` call.
fn call_member<'a>(call: Node<'_>, source: &'a [u8]) -> Option<(&'a str, &'a str)> {
    let function = call.child_by_field_name("function")?;
    if function.kind() != "member_expression" {
        return None;
    }
    let object = function.child_by_field_name("object")?;
    let property = function.child_by_field_name("property")?;
    (object.kind() == "identifier" && property.kind() == "property_identifier")
        .then(|| (node_text(object, source), node_text(property, source)))
}

/// Returns the static name of an object-literal property key.
fn property_name<'a>(key: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    match key.kind() {
        "property_identifier" => Some(node_text(key, source)),
        "string" => string_literal(key, source),
        _ => None,
    }
}

/// Records runtime named imports whose exported names resolve to supported registrations.
fn collect_imported_registrations(
    import: Node<'_>,
    source: &[u8],
    available: &RegistrationExports,
    local_registrations: &mut RegistrationExports,
) {
    let mut stack = vec![import];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_specifier" && !is_type_only_specifier(node) {
            if let Some(name) = node.child_by_field_name("name") {
                let imported = node_text(name, source);
                if let Some(registration) = available.get(imported) {
                    let local = node
                        .child_by_field_name("alias")
                        .map_or(imported, |alias| node_text(alias, source));
                    local_registrations.insert(local.to_owned(), registration.clone());
                }
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Records runtime named-import provenance so later local exports can become re-export edges.
fn collect_imported_binding_origins(
    import: Node<'_>,
    source: &[u8],
    module: &str,
    origins: &mut BTreeMap<String, (String, String)>,
) {
    let mut stack = vec![import];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_specifier" && !is_type_only_specifier(node) {
            if let Some(name) = node.child_by_field_name("name") {
                let imported = node_text(name, source);
                let local = node
                    .child_by_field_name("alias")
                    .map_or(imported, |alias| node_text(alias, source));
                origins.insert(local.to_owned(), (module.to_owned(), imported.to_owned()));
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Records runtime named imports that resolve to registration factories, honoring local aliases.
fn collect_factory_aliases(
    import: Node<'_>,
    source: &[u8],
    available: &RegistrationExports,
    aliases: &mut BTreeSet<String>,
) {
    let mut stack = vec![import];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_specifier" && !is_type_only_specifier(node) {
            if let Some(name) = node.child_by_field_name("name") {
                let imported = node_text(name, source);
                if available.get(imported).is_some_and(|export| {
                    export.kind == super::frameworks::RegistrationExportKind::Factory
                }) {
                    let local = node
                        .child_by_field_name("alias")
                        .map_or(imported, |alias| node_text(alias, source));
                    aliases.insert(local.to_owned());
                }
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
}

/// Collects supported destructured registrations and Playwright factories from an available static `require` call.
fn collect_commonjs_imports(
    declarator: Node<'_>,
    source: &[u8],
    create_bdd_aliases: &mut BTreeSet<String>,
    local_registrations: &mut RegistrationExports,
    loader: &RequireBindings,
) {
    let (Some(pattern), Some(value)) = (
        declarator.child_by_field_name("name"),
        declarator.child_by_field_name("value"),
    ) else {
        return;
    };
    if pattern.kind() != "object_pattern"
        || call_identifier(value, source) != Some("require")
        || !loader.available(value)
    {
        return;
    }
    let Some(module) = call_string_argument(value, source) else {
        return;
    };
    if is_supported_module(module) {
        collect_pattern_registrations(
            pattern,
            source,
            &registration_exports_for_module(module),
            local_registrations,
        );
    }
    if module == super::frameworks::PLAYWRIGHT_MODULE {
        collect_pattern_alias(pattern, source, "createBdd", create_bdd_aliases);
    }
}

/// Copies known registrations into supported direct object-pattern bindings.
fn collect_pattern_registrations(
    pattern: Node<'_>,
    source: &[u8],
    available: &RegistrationExports,
    local_registrations: &mut RegistrationExports,
) {
    let mut cursor = pattern.walk();
    for binding in pattern.named_children(&mut cursor) {
        let (imported, local) = pattern_binding(binding, source);
        if let (Some(imported), Some(local)) = (imported, local) {
            if let Some(registration) = available.get(imported) {
                local_registrations.insert(local.to_owned(), registration.clone());
            }
        }
    }
}

/// Records direct object-pattern bindings whose imported name matches the requested export.
fn collect_pattern_alias(
    pattern: Node<'_>,
    source: &[u8],
    expected: &str,
    aliases: &mut BTreeSet<String>,
) {
    let mut cursor = pattern.walk();
    for binding in pattern.named_children(&mut cursor) {
        let (imported, local) = pattern_binding(binding, source);
        if imported == Some(expected) {
            if let Some(local) = local {
                aliases.insert(local.to_owned());
            }
        }
    }
}

/// Returns imported and local names for a shorthand or identifier-valued pair, or no names for unsupported patterns.
fn pattern_binding<'a>(binding: Node<'_>, source: &'a [u8]) -> (Option<&'a str>, Option<&'a str>) {
    match binding.kind() {
        "shorthand_property_identifier_pattern" => {
            let name = node_text(binding, source);
            (Some(name), Some(name))
        }
        "pair_pattern" => {
            let key = binding.child_by_field_name("key");
            let value = binding.child_by_field_name("value");
            match (key, value) {
                (Some(key), Some(value)) if value.kind() == "identifier" => {
                    (Some(node_text(key, source)), Some(node_text(value, source)))
                }
                _ => (None, None),
            }
        }
        _ => (None, None),
    }
}

/// Records destructured Playwright factory registrations and their names when the declaration is directly exported.
fn collect_create_bdd_bindings(
    declarator: Node<'_>,
    source: &[u8],
    create_bdd_aliases: &BTreeSet<String>,
    local_registrations: &mut RegistrationExports,
    direct_export_names: &mut Vec<DirectExportName>,
) {
    let (Some(pattern), Some(value)) = (
        declarator.child_by_field_name("name"),
        declarator.child_by_field_name("value"),
    ) else {
        return;
    };
    if pattern.kind() != "object_pattern"
        || call_identifier(value, source).is_none_or(|name| !create_bdd_aliases.contains(name))
    {
        return;
    }

    let directly_exported = is_directly_exported_variable(declarator);
    let available = registration_exports_for_framework(PLAYWRIGHT_BDD);
    let mut cursor = pattern.walk();
    for binding in pattern.named_children(&mut cursor) {
        let (registration, local) = match binding.kind() {
            "shorthand_property_identifier_pattern" => {
                let name = node_text(binding, source);
                (name, name)
            }
            "pair_pattern" => {
                let (Some(key), Some(value)) = (
                    binding.child_by_field_name("key"),
                    binding.child_by_field_name("value"),
                ) else {
                    continue;
                };
                if value.kind() != "identifier" {
                    continue;
                }
                (node_text(key, source), node_text(value, source))
            }
            _ => continue,
        };
        if let Some(registration) = available.get(registration) {
            local_registrations.insert(local.to_owned(), registration.clone());
            if directly_exported {
                direct_export_names.push(DirectExportName::stable_local(local));
            }
        }
    }
}

/// Returns an identifier callee after peeling supported transparent wrappers from the call and callee.
fn call_identifier<'a>(mut call: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    while matches!(
        call.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
    ) {
        call = call.named_child(0)?;
    }
    if call.kind() != "call_expression" {
        return None;
    }
    let mut function = call.child_by_field_name("function")?;
    while matches!(
        function.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
            | "instantiation_expression"
    ) {
        function = function.named_child(0)?;
    }
    (function.kind() == "identifier").then(|| node_text(function, source))
}

/// Checks whether a declarator belongs to a declaration immediately inside an export statement.
fn is_directly_exported_variable(declarator: Node<'_>) -> bool {
    declarator
        .parent()
        .and_then(|declaration| declaration.parent())
        .is_some_and(|parent| parent.kind() == "export_statement")
}

/// Parses a supported source language, returning `None` when language selection, grammar setup, or parsing fails.
fn parse_module(source: &str, path: &Path) -> Option<tree_sitter::Tree> {
    let language = ecmascript_language(path)?;
    let mut parser = Parser::new();
    parser.set_language(&super::grammar(language)?).ok()?;
    parser.parse(source, None)
}

/// Collects runtime export-specifier name pairs, preserving aliases and skipping type-only specifiers.
fn export_specifiers(export: Node<'_>, source: &[u8]) -> Vec<(String, String)> {
    let mut specifiers = Vec::new();
    let mut stack = vec![export];
    while let Some(node) = stack.pop() {
        if node.kind() == "export_specifier" && !is_type_only_specifier(node) {
            if let Some(imported) = node
                .child_by_field_name("name")
                .and_then(|name| static_export_name(name, source))
            {
                let exported = node
                    .child_by_field_name("alias")
                    .map_or(Some(imported), |alias| static_export_name(alias, source));
                let Some(exported) = exported else {
                    continue;
                };
                specifiers.push((imported.to_owned(), exported.to_owned()));
            }
        }
        push_named_children_reverse(node, &mut stack);
    }
    specifiers
}

#[cfg(test)]
mod tests;
