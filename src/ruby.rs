//! Conservative extraction of direct Cucumber-Ruby registrations.

pub(crate) mod semantics;

use crate::contained_read::input::trusted_checkout_alias;
use crate::model::{Framework, MatcherKind, SourceLocation, StepDefinition};
use crate::resource_limits::{WorkBudget, MAX_DEPENDENCY_CANDIDATE_PROBES};
use crate::source_adapter::columns::ColumnIndex;
use crate::source_adapter::suppression::InlineSuppressions;
use crate::source_adapter::{
    AdapterSessionState, Extraction, ExtractionDiagnostic, ExtractionDiagnosticKind as Kind,
    ExtractionDiagnosticLevel as Level, SourceAdapter, SourceExtractionSession, SourceFile,
    SourceFinalization, SourceLanguage, SourceUncertainty, StatefulSourceAdapter, UncertaintyCause,
    UncertaintyScope,
};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use tree_sitter::Node;

/// Direct Cucumber-Ruby block registrations, the framework Ruby definitions are attributed to.
pub(crate) const CUCUMBER_RUBY: Framework = Framework::new("cucumber-ruby");
/// Ruby Cucumber sources, selected explicitly by definition globs.
pub const RUBY: SourceLanguage = SourceLanguage::new("ruby");
/// Every framework this adapter attributes definitions to; a named static so its address is unique.
static FRAMEWORK_CONTRACTS: [crate::source_adapter::FrameworkContract; 1] =
    [crate::source_adapter::FrameworkContract::new(CUCUMBER_RUBY)];

mod assertions;
mod bindings;
pub(crate) mod config;
pub use config::load_paths;
mod dependencies;
mod handler;
mod load_phase;
mod ownership;
mod parameters;
mod providers;
mod registration_aliases;
mod registration_wrappers;
mod source_capture;
mod step_keywords;

pub(crate) struct RubyAdapter;
pub(crate) static RUBY_ADAPTER: RubyAdapter = RubyAdapter;
pub(crate) struct RubySession {
    effects: ownership::RegistrationEffects,
    providers: providers::Providers,
    assertions: assertions::AssertionProviders,
    assertion_modules: Vec<String>,
    assertion_module_probe_failure: Option<String>,
    /// Set when provider proofs are unavailable because the selection exceeds the proof budget.
    proof_sources_exceeded: bool,
    /// Ruby files prepared for the session and those actually extracted; a prepared file that was
    /// never extracted (unreadable, or skipped by a caller) still loads, so the suite is open.
    prepared: std::collections::BTreeSet<PathBuf>,
    extracted: std::collections::BTreeSet<PathBuf>,
    /// Project root that suite-wide warnings print source locations against.
    root: Option<PathBuf>,
}
impl AdapterSessionState for RubySession {
    /// Resolves configured Ruby provider paths with the same rule discovery applies to loads.
    fn initialize(root: Option<&Path>, _: &[String], assertion_modules: &[String]) -> Self {
        Self::with_assertion_probe_limit(
            root,
            assertion_modules,
            MAX_DEPENDENCY_CANDIDATE_PROBES,
            &[],
            &[],
            None,
        )
    }

    /// Provider aliases resolve under the same additional input directories and verified
    /// project spelling as discovery.
    fn initialize_with_config(
        root: Option<&Path>,
        _: &[String],
        assertion_modules: &[String],
        config: Option<&crate::config::Config>,
    ) -> Self {
        // Provider resolution is the only consumer of the configured roots and the verified
        // project spelling, and the shared session initializer runs for every adapter, so a
        // run without assertion modules skips both canonicalization walks entirely.
        let resolve_providers = !assertion_modules.is_empty();
        let roots = config
            .filter(|_| resolve_providers)
            .map(dependencies::authorized_load_roots)
            .unwrap_or_default();
        let (libraries, library_aliases): (Vec<_>, Vec<_>) = roots.into_iter().unzip();
        let project_alias = config.filter(|_| resolve_providers).and_then(|config| {
            crate::contained_read::input::trusted_checkout_alias(
                config.requested_root()?,
                &config.root,
                &config.root,
            )
        });
        Self::with_assertion_probe_limit(
            root,
            assertion_modules,
            MAX_DEPENDENCY_CANDIDATE_PROBES,
            &libraries,
            &library_aliases,
            project_alias.as_deref(),
        )
    }
}

impl RubySession {
    /// Initializes the session with an independent allowance for configured assertion aliases.
    fn with_assertion_probe_limit(
        root: Option<&Path>,
        assertion_modules: &[String],
        candidate_limit: usize,
        libraries: &[PathBuf],
        library_aliases: &[Option<PathBuf>],
        project_alias: Option<&Path>,
    ) -> Self {
        let (configured, assertion_module_probe_failure) = match configured_assertion_modules(
            root,
            assertion_modules,
            candidate_limit,
            libraries,
            library_aliases,
            project_alias,
        ) {
            Ok(configured) => (configured, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        Self {
            effects: Default::default(),
            providers: Default::default(),
            assertions: Default::default(),
            assertion_modules: configured,
            assertion_module_probe_failure,
            proof_sources_exceeded: false,
            prepared: Default::default(),
            extracted: Default::default(),
            root: root.map(Path::to_path_buf),
        }
    }
}
/// Resolves all configured aliases or refuses the assertion-provider configuration as a whole.
fn configured_assertion_modules(
    root: Option<&Path>,
    names: &[String],
    candidate_limit: usize,
    libraries: &[PathBuf],
    library_aliases: &[Option<PathBuf>],
    project_alias: Option<&Path>,
) -> Result<Vec<String>> {
    let mut configured = names.to_vec();
    if let Some(root) = root.filter(|_| !names.is_empty()) {
        let Ok(base) = crate::config::canonical_platform_path(&root.join(".")) else {
            return Ok(configured); // fail-closed: only the original configured names are known.
        };
        // A session root supplied through a symlink keeps its verified spelling for providers.
        let project_alias: Option<PathBuf> = match project_alias {
            Some(alias) => Some(alias.to_path_buf()),
            None => trusted_checkout_alias(root, &base, &base),
        };
        let mut probes = WorkBudget::new(candidate_limit);
        for module in names {
            if let Some(path) = dependencies::configured_provider_path(
                &base,
                module,
                &mut probes,
                libraries,
                library_aliases,
                project_alias.as_deref(),
            )? {
                configured.push(path.to_string_lossy().into_owned());
            }
        }
    }
    Ok(configured)
}

/// The owned discovery-root material a mixin recheck needs: the canonical project root, the
/// admitted load directories with their verified spellings, and the project checkout alias.
type MixinRecheckInputs = (
    std::path::PathBuf,
    Vec<std::path::PathBuf>,
    Vec<Option<std::path::PathBuf>>,
    Option<std::path::PathBuf>,
);

/// The owned discovery-root material a mixin recheck needs, rebuilt from the session's stored
/// configuration. `None` for a session-less run keeps the conservative no-trust default.
fn mixin_recheck_inputs(session: &SourceExtractionSession) -> Option<MixinRecheckInputs> {
    let config = session.config()?;
    let (libraries, library_aliases): (Vec<_>, Vec<_>) =
        dependencies::authorized_load_roots(config)
            .into_iter()
            .unzip();
    // fail-closed: an unresolvable root cannot recheck any mixin load, so trust degrades to
    // withdrawn instead of failing suites that never declared a mixin.
    let root = crate::config::canonical_platform_path(&config.root).ok()?;
    let alias = config.requested_root().and_then(|requested| {
        crate::contained_read::input::trusted_checkout_alias(requested, &root, &root)
    });
    Some((root, libraries, library_aliases, alias))
}

/// Borrows the discovery-root material to build the roots a mixin recheck resolves against.
fn mixin_recheck_roots<'a>(
    inputs: Option<&'a MixinRecheckInputs>,
) -> Option<crate::contained_read::input::InputRoots<'a>> {
    let (root, libraries, library_aliases, alias) = inputs?;
    Some(dependencies::source_roots(
        root,
        alias.as_deref(),
        libraries,
        library_aliases,
    ))
}

impl StatefulSourceAdapter for RubyAdapter {
    type State = RubySession;
    /// Expand selected Ruby files through the bounded local dependency resolver.
    fn discover_dependencies(
        config: &crate::config::Config,
        excludes: &crate::discovery::ExcludeSet,
        files: &mut crate::discovery::DiscoveredFiles,
    ) {
        dependencies::resolve(config, excludes, files);
    }
}

impl SourceAdapter for RubyAdapter {
    /// Return the adapter identifier for Cucumber Ruby.
    fn name(&self) -> &'static str {
        "cucumber-ruby"
    }
    /// Identify extracted definitions as Ruby source.
    fn language(&self) -> SourceLanguage {
        RUBY
    }
    /// Extract a standalone file and retain unknown usage when dependency diagnostics remain.
    fn extract(&self, source: &str, file: &SourceFile) -> Result<Extraction> {
        let (mut extraction, _) = extract(source, file)?;
        mark_unresolved_dependency_usage(&mut extraction);
        Ok(extraction)
    }
    /// Keep Ruby out of project-wide automatic discovery and suffix-agnostic explicit globs.
    fn discover_by_default(&self) -> bool {
        false
    }
    /// Cucumber's default feature tree holds steps and support files when runner inputs stay conventional.
    fn conventional_suite_root(&self, project: &Path) -> Option<&'static str> {
        // A profile can replace the load list. Vendored runner plugins can add to it.
        let other_inputs = [
            "cucumber.yml",
            "cucumber.yaml",
            ".config/cucumber.yml",
            ".config/cucumber.yaml",
            "config/cucumber.yml",
            "config/cucumber.yaml",
            "vendor/gems",
            "vendor/plugins",
        ];
        other_inputs
            .iter()
            .all(|path| !crate::contained_read::candidate_exists(&project.join(path)))
            .then_some("features")
    }
    /// Declares Cucumber-Ruby as the one framework Ruby definitions are attributed to.
    fn framework_contracts(&self) -> &'static [crate::source_adapter::FrameworkContract] {
        &FRAMEWORK_CONTRACTS
    }
    /// Declares the Ruby comparison policy.
    fn analysis_policy(&self) -> crate::source_adapter::AnalysisPolicy {
        semantics::policy()
    }
    /// Owns the `ruby` section and its `rubyLoadPaths` alias.
    fn config_keys(&self) -> &'static [&'static str] {
        &config::CONFIG_KEYS
    }
    /// Reads a Ruby key with its typed reader.
    fn read_config_key(
        &self,
        key: &str,
        value: &mut dyn erased_serde::Deserializer<'_>,
        into: &mut crate::source_adapter::ConfigKeys,
    ) -> std::result::Result<(), erased_serde::Error> {
        config::read_key(key, value, into)
    }
    /// Rejects a source that sets both load-path keys and keeps the paths it sets.
    fn apply_config(
        &self,
        keys: crate::source_adapter::ConfigKeys,
    ) -> Result<crate::source_adapter::ConfigKeys> {
        config::apply_keys(keys)
    }
    /// Enable accounting for Ruby step delegation and unresolved dynamic usage.
    fn supports_indirect_usage(&self) -> bool {
        true
    }
    /// Loads provider and assertion proofs, recording when the selection exceeds their budget.
    fn prepare_session(
        &self,
        files: &[SourceFile],
        session: &mut SourceExtractionSession,
    ) -> Result<()> {
        let source_budget = (
            crate::resource_limits::MAX_REGISTRATION_MODULES,
            crate::resource_limits::MAX_REGISTRATION_MODULE_BYTES,
        );
        let (units, exceeded) = match providers::load_proof_sources(files, source_budget)? {
            providers::ProofSources::Loaded(units) => (Some(units), false),
            providers::ProofSources::OverBudget => (None, true),
            providers::ProofSources::Untrusted => (None, false),
        };
        let edges = session.dependency_edges();
        let mixin_inputs = mixin_recheck_inputs(session);
        let state = session.state::<RubySession>()?;
        state.proof_sources_exceeded = exceeded;
        state.prepared = files
            .iter()
            .filter(|file| file.language == RUBY)
            .map(|file| file.path.clone())
            .collect();
        if let Some(units) = units {
            let roots = mixin_recheck_roots(mixin_inputs.as_ref());
            let (providers, assertions) = providers::Providers::from_units_with_assertions(
                &units,
                &edges,
                &state.assertion_modules,
                roots.as_ref(),
            );
            state.providers = providers;
            state.assertions = assertions;
        } else {
            state.providers = Default::default();
            state.assertions = if state.assertion_modules.is_empty() {
                Default::default()
            } else {
                assertions::AssertionProviders::unavailable()
            };
        }
        Ok(())
    }
    /// Reports suite-wide Ruby uncertainties, naming the proof limit when it caused them.
    fn finalize_session(
        &self,
        session: &mut SourceExtractionSession,
    ) -> Result<SourceFinalization> {
        let mut result = SourceFinalization::default();
        let mixin_inputs = mixin_recheck_inputs(session);
        let state = session.state::<RubySession>()?;
        result
            .advisories
            .extend_from_slice(state.assertions.advisories());
        let limit = state
            .proof_sources_exceeded
            .then(proof_limit_reason)
            .unwrap_or_default();
        if let Some(reason) = &state.assertion_module_probe_failure {
            result.uncertainties.push(SourceUncertainty::new(
                UncertaintyScope::Registry(RUBY),
                UncertaintyCause::Source,
                format!("Ruby assertion-provider provenance is incomplete: {reason}"),
            ));
        } else if state.assertions.incomplete() {
            result.uncertainties.push(SourceUncertainty::new(
                UncertaintyScope::Registry(RUBY),
                UncertaintyCause::Source,
                format!("Ruby assertion-provider provenance is incomplete{limit}"),
            ));
        }
        let mixin_roots = mixin_recheck_roots(mixin_inputs.as_ref());
        if !state.prepared.is_subset(&state.extracted)
            || !state.providers.mixin_snapshot_current(mixin_roots.as_ref())
        {
            state.effects.open_load_phase();
            if state.providers.mixins_require_matching_sources() {
                state.effects.invalidate(None);
            }
        }
        let escaped = state.effects.escaped_effect().map(|(site, kind)| {
            let (construct, risk) = match kind {
                ownership::ContainedKind::Call => ("call", "that may redefine the DSL or dispatch dynamically can run during load"),
                ownership::ContainedKind::QualifiedDeclaration => ("qualified declaration", "may dispatch dynamically during namespace lookup"),
            };
            format!(
                "Ruby {construct} at {}:{}:{} {risk} because the suite's load-time code is not closed",
                site.path.display(),
                site.line,
                site.column
            )
        });
        let first = state
            .effects
            .withdrawal_site()
            .map(|(location, shape)| {
                format!(
                    "; withdrawn by {shape} at {}",
                    location.display(state.root.as_deref().unwrap_or(Path::new("")))
                )
            })
            .unwrap_or_default();
        let cause = escaped
            .as_ref()
            .map(|reason| format!("; {reason}"))
            .unwrap_or_default();
        let cause = format!("{first}{cause}");
        let invalidated = state.effects.invalidated() || escaped.is_some();
        if let Some(limit) = state.providers.proof_limit() {
            let reason = format!("Ruby registration source proof exceeded its {limit} limit");
            result.uncertainties.push(SourceUncertainty::new(
                UncertaintyScope::Registry(RUBY),
                if invalidated {
                    UncertaintyCause::Registration
                } else {
                    UncertaintyCause::Source
                },
                if invalidated {
                    format!("{reason}; DSL redefinition or metaprogramming also prevents trusted registration extraction{cause}")
                } else {
                    reason
                },
            ));
        } else if invalidated {
            result.uncertainties.push(SourceUncertainty::new(
                UncertaintyScope::Registry(RUBY),
                UncertaintyCause::Registration,
                format!("Ruby DSL redefinition or metaprogramming prevents trusted registration extraction across the selected suite{limit}{cause}"),
            ));
        }
        Ok(result)
    }
    /// Extracts one file, keeping dependency diagnostics for unfollowed loads and their reasons.
    fn extract_with_session(
        &self,
        source: &str,
        file: &SourceFile,
        session: &mut SourceExtractionSession,
    ) -> Result<Extraction> {
        source_capture::record(source);
        let raw_source = source;
        let prepared = prepare_nuls(raw_source);
        let source = prepared.as_ref();
        let assertions = session
            .state::<RubySession>()?
            .assertions
            .get(&file.path, source);
        let providers = &session.state::<RubySession>()?.providers;
        let proof = providers
            .get(&file.path, source)
            .filter(|proof| proof.matches_mixin_source(raw_source));
        let mixin_source_changed = providers.mixins_require_matching_sources() && proof.is_none();
        let (mut extraction, mut invalidated) =
            extract_with_proof(source, file, proof, assertions.as_ref(), true)?;
        extraction.diagnostics.retain(|diagnostic| {
            diagnostic.kind != Kind::Dependency
                || !session.dependency_resolved(&diagnostic.location)
        });
        for diagnostic in &mut extraction.diagnostics {
            if let Some(reason) = (diagnostic.kind == Kind::Dependency)
                .then(|| session.dependency_gap(&diagnostic.location))
                .flatten()
            {
                diagnostic.message = format!("Ruby source dependency was not followed: {reason}");
            }
        }
        mark_unresolved_dependency_usage(&mut extraction);
        // An unresolved top-level load runs unanalyzed code during load, so the suite's load phase
        // is not closed. Loads inside handlers or methods run only when those do.
        if extraction.diagnostics.iter().any(|diagnostic| {
            diagnostic.kind == Kind::Dependency && invalidated.load_require(&diagnostic.location)
        }) {
            invalidated.open_load_phase();
        }
        let state = session.state::<RubySession>()?;
        if mixin_source_changed {
            invalidated.open_load_phase();
            invalidated.invalidate(None);
        }
        state.extracted.insert(file.path.clone());
        state.effects.extend(invalidated);
        Ok(extraction)
    }
}

/// Names the construct whose evidence withdrew registration trust, as the suite warning prints it.
fn cause_shape(node: Node<'_>, source: &str) -> String {
    let field = |name| {
        node.child_by_field_name(name)
            .map_or_else(|| "?".to_owned(), |child| shape_text(text(child, source)))
    };
    match node.kind() {
        "call" => format!("`{}` call", field("method")),
        "method" => format!("`def {}`", field("name")),
        "singleton_method" => format!("`def {}.{}`", field("object"), field("name")),
        "class" | "module" => format!("`{} {}`", node.kind(), field("name")),
        "singleton_class" => format!("`class << {}`", field("value")),
        "constant" | "scope_resolution" => format!("constant `{}`", shape_text(text(node, source))),
        // fail-closed: any other cause prints its own bounded source text.
        _ => format!("`{}`", shape_text(text(node, source))),
    }
}

/// Source text on one line and at most `SHAPE_CHARS` characters, so the warning stays one line.
fn shape_text(source: &str) -> String {
    const SHAPE_CHARS: usize = 60;
    let line = source.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let head: String = chars.by_ref().take(SHAPE_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// The clause naming the provider-proof budget, appended to a suite-wide uncertainty.
fn proof_limit_reason() -> String {
    format!(
        ": provider proofs are unavailable because the selected and loaded Ruby files exceed the {}-file / {} proof limit",
        dependencies::grouped(crate::resource_limits::MAX_REGISTRATION_MODULES),
        dependencies::byte_limit(crate::resource_limits::MAX_REGISTRATION_MODULE_BYTES)
    )
}

/// Mark indirect usage unknown when unresolved dependencies may delegate to local steps.
fn mark_unresolved_dependency_usage(extraction: &mut Extraction) {
    if extraction
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == Kind::Dependency)
    {
        // Unknown providers may delegate to any local step. Only resolved source edges can
        // discharge this uncertainty, without clearing independent dynamic usage signals.
        extraction
            .indirect_usage
            .get_or_insert_with(Default::default)
            .unknown = true;
    }
}

/// Extracts one source without a session; no call is contained without suite finalization.
fn extract(
    source: &str,
    file: &SourceFile,
) -> Result<(Extraction, ownership::RegistrationEffects)> {
    source_capture::record(source);
    // Without a session nothing finalizes the suite, so no call can be contained.
    let prepared = prepare_nuls(source);
    extract_with_proof(prepared.as_ref(), file, None, None, false)
}

/// Match Ruby's lexical NUL boundary without executing the source. NUL inside a Ruby comment is
/// ignored; NUL inside literal data is retained; executable interpolation stops the source.
fn prepare_nuls(source: &str) -> std::borrow::Cow<'_, str> {
    if !source.contains('\0') {
        return std::borrow::Cow::Borrowed(source);
    }
    // A space has the same byte width and lets tree-sitter classify comments and quoted data
    // without its special NUL error recovery changing the enclosing lexical node.
    let probe = source.replace('\0', " ");
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_ruby::LANGUAGE.into())
        .expect("statically linked Ruby grammar is compatible with tree-sitter");
    let tree = parser
        .parse(&probe, None)
        .expect("Ruby parser with no timeout or cancellation returns a tree");
    let mut prepared = source.to_owned();
    for (byte, _) in source.match_indices('\0') {
        let mut node = tree.root_node().descendant_for_byte_range(byte, byte + 1);
        let mut kind = None;
        while let Some(current) = node {
            if matches!(
                current.kind(),
                "comment"
                    | "string"
                    | "delimited_symbol"
                    | "bare_string"
                    | "bare_symbol"
                    | "string_array"
                    | "symbol_array"
                    | "regex"
                    | "heredoc_body"
                    | "interpolation"
            ) {
                kind = Some(current.kind());
                break;
            }
            node = current.parent();
        }
        match kind {
            Some("comment") => prepared.replace_range(byte..byte + 1, " "),
            // tree-sitter rejects NUL inside bare array elements. Keep their one-byte extent and
            // token boundary; array values are opaque to registration extraction.
            Some("bare_string" | "bare_symbol" | "string_array" | "symbol_array") => {
                prepared.replace_range(byte..byte + 1, "x");
            }
            Some("string" | "delimited_symbol" | "regex" | "heredoc_body") => {}
            _ => {
                prepared.truncate(byte);
                break;
            }
        }
    }
    std::borrow::Cow::Owned(prepared)
}

/// Extracts registrations using source-owned provider and assertion evidence.
fn extract_with_proof(
    source: &str,
    file: &SourceFile,
    proof: Option<&providers::Proof>,
    assertions: Option<&assertions::AssertionBindings>,
    finalized: bool,
) -> Result<(Extraction, ownership::RegistrationEffects)> {
    if file.language != RUBY {
        bail!(
            "cucumber-ruby adapter cannot parse `{}` source {}",
            file.language.id(),
            file.path.display()
        );
    }
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_ruby::LANGUAGE.into())?;
    let tree = parser
        .parse(source, None)
        .context("Ruby parser produced no tree")?;
    let root = tree.root_node();
    // One scope per file: every handler reads the same file-level bindings.
    let file_scope = bindings::RootScope::new(root, source);
    let syntax_error = syntax_error(root, source);
    let syntax_valid = syntax_error.is_none();
    let proof = proof.filter(|_| syntax_valid);
    let assertions = assertions.filter(|_| syntax_valid);
    let nodes = descendants(root);
    let lines: Vec<_> = source.lines().collect();
    let suppressions = InlineSuppressions::new("#", &lines, file);
    let columns = ColumnIndex::new(source);
    let mut aliases = if syntax_valid {
        registration_aliases::RegistrationAliases::collect(root, source)
    } else {
        Default::default()
    };
    if let Some(proof) = proof {
        aliases.extend_provider(root, proof);
    }
    let wrappers = if syntax_valid {
        registration_wrappers::RegistrationWrappers::collect(root, source, &aliases)
    } else {
        Default::default()
    };
    let mut result = Extraction {
        indirect_usage: Some(indirect_usage(&nodes, source, &aliases, proof)),
        ..Extraction::default()
    };
    if let Some(cause) = syntax_error {
        result.diagnostics.push(diagnostic(
            columns.location(file, cause, source),
            Kind::Unparseable,
            "Ruby source contains syntax errors; extraction is incomplete",
        ));
    }
    result.parameter_types = parameters::collect(&nodes, source, &columns, file);
    let mut effects = ownership::RegistrationEffects::collect(
        &|node| columns.location(file, node, source),
        finalized,
        root,
        source,
        &aliases,
        &wrappers,
        proof,
    );
    // Declarations need not arrive in source order; only the earliest can be the first cause.
    if let Some(declaration) = result
        .parameter_types
        .iter()
        .filter(|declaration| parameters::invalidates_registry(declaration))
        .min_by_key(|declaration| (declaration.location.line, declaration.location.column))
    {
        effects.invalidate(nodes.iter().copied().find(|node| {
            node.kind() == "call" && columns.location(file, *node, source) == declaration.location
        }));
    }
    let replaced = effects.invalidated();
    if replaced {
        let located = effects
            .invalidation_site()
            .and_then(|(start, end)| root.descendant_for_byte_range(start, end));
        let cause = located.unwrap_or(root);
        effects.locate_withdrawal(located.map(|node| {
            (
                columns.location(file, node, source),
                cause_shape(node, source),
            )
        }));
        result.diagnostics.push(diagnostic(
            columns.location(file, cause, source),
            Kind::Incomplete,
            "Ruby registration ownership or executable source effects are unresolved",
        ));
    }
    for (node, name) in named_calls(&nodes, source) {
        if proof.is_some_and(|p| p.unresolved_calls.contains(&node.start_byte())) {
            result
                .indirect_usage
                .get_or_insert_with(Default::default)
                .unknown = true;
            result.diagnostics.push(diagnostic(
                columns.location(file, node, source),
                Kind::Incomplete,
                "Ruby constant provider callable has unresolved registration provenance",
            ));
        }
        if wrappers.forwarding(node)
            || proof.is_some_and(|p| p.forwarding.contains(&node.start_byte()))
        {
            continue;
        }
        let alias = aliases.registration(node);
        let name = alias
            .or_else(|| wrappers.registration(node))
            .unwrap_or(name);
        // A loader call without operands loads nothing (Ruby raises ArgumentError), so it can
        // neither resolve nor leave a dependency unresolved.
        if matches!(name, "require" | "require_relative" | "load" | "autoload")
            && has_operands(node)
        {
            result.diagnostics.push(diagnostic(
                columns.location(file, node, source),
                Kind::Dependency,
                "Ruby source dependency is unresolved",
            ));
        }
        if let Some(receiver) = node
            .child_by_field_name("receiver")
            .filter(|_| alias.is_none())
        {
            // Any receiver may evaluate to main (`def me = self`, a local rebound through `binding`
            // or `binding_of_caller`), whose DSL registers.
            if registration(name) && may_register(node, source) {
                let message = if is_self_receiver(receiver) {
                    "Ruby self-qualified registration is outside direct-call extraction support"
                } else {
                    "Ruby registration through a receiver is not resolved; definitions may be missing"
                };
                result.diagnostics.push(diagnostic(
                    columns.location(file, node, source),
                    Kind::Incomplete,
                    message,
                ));
            }
            continue;
        }
        if matches!(
            name,
            "eval" | "send" | "public_send" | "define_method" | "alias_method"
        ) {
            result.diagnostics.push(diagnostic(columns.location(file, node, source), Kind::Incomplete,
                    "Ruby dependency, dynamic dispatch or parameter type is not resolved; definitions may be missing"));
        }
        if name == "ParameterType"
            && result.parameter_types.iter().any(|declaration| {
                declaration.location == columns.location(file, node, source)
                    && (declaration.expression.is_none()
                        || parameters::invalidates_registry(declaration))
            })
        {
            result.diagnostics.push(diagnostic(
                columns.location(file, node, source),
                Kind::Incomplete,
                "Ruby parameter type declaration is not statically resolved",
            ));
        }
        if !registration(name) {
            continue;
        }
        if node
            .parent()
            .is_some_and(|parent| parent.kind() != "program")
            && !may_register(node, source)
            && node.child_by_field_name("block").is_none()
        {
            // A call without a possible handler cannot add a step. An attached block still
            // indicates an attempted registration with potentially unsupported arguments.
            continue;
        }
        if replaced
            || (node
                .parent()
                .is_none_or(|parent| parent.kind() != "program")
                && !proof.is_some_and(|p| p.executed.contains(&node.start_byte())))
        {
            result.diagnostics.push(diagnostic(
                columns.location(file, node, source),
                Kind::Incomplete,
                "Ruby registration is redefined or not a direct top-level call",
            ));
            continue;
        }
        let Some((matcher, matcher_kind, flags, block)) = registration_parts(
            node,
            source,
            proof.is_some_and(|p| p.handlers.contains_key(&node.start_byte())),
        ) else {
            result.diagnostics.push(diagnostic(
                columns.location(file, node, source),
                Kind::Incomplete,
                "Ruby registration requires a static matcher and a statically resolved handler",
            ));
            continue;
        };
        let translated_regex = if matcher_kind == MatcherKind::RegularExpression {
            match regex_translation(&matcher, &flags) {
                Ok(translated) => Some(translated),
                Err(RegexConversionError::Unsupported) => {
                    result.diagnostics.push(diagnostic(
                        columns.location(file, node, source),
                        Kind::Incomplete,
                        "Ruby regular expression is outside the supported static matching subset",
                    ));
                    None
                }
                Err(RegexConversionError::CompiledTooBig) => {
                    result.diagnostics.push(diagnostic(
                        columns.location(file, node, source),
                        Kind::Incomplete,
                        "Ruby regular expression exceeds the regex resource limit",
                    ));
                    None
                }
                // Shared matcher compilation reports the raw-pattern limit at its location.
                Err(RegexConversionError::PatternTooLong) => None,
            }
        } else {
            None
        };
        let handler = proof
            .and_then(|p| p.handlers.get(&node.start_byte()))
            .cloned()
            .unwrap_or_else(|| handler::fingerprint(block, &file_scope, source, assertions));
        if !handler.comparable
            && !proof.is_some_and(|proof| proof.comparison_rejections.contains(&node.start_byte()))
            && !assertions.is_some_and(|assertions| {
                assertions.rejected_comparison(block, &file_scope, source)
            })
        {
            result.diagnostics.push(
                proof
                    .and_then(|proof| proof.handler_diagnostics.get(&node.start_byte()))
                    .cloned()
                    .unwrap_or_else(|| {
                        handler::comparison_diagnostic(
                            block,
                            &file_scope,
                            source,
                            assertions,
                            file,
                            &columns,
                            handler::UNRESOLVED_CONTEXT,
                        )
                    }),
            );
        }
        // Translation preserves Ruby capture arity. Flags have their own comparison partition,
        // so the key carries the translated body without its flag group.
        let analysis_policy = crate::source_adapter::FrameworkContract::policy_of(
            &FRAMEWORK_CONTRACTS,
            CUCUMBER_RUBY,
            semantics::policy(),
        );
        let comparison = analysis_policy.normalized_matcher(
            matcher_kind,
            &matcher,
            &flags,
            translated_regex.as_ref(),
        );
        result.definitions.push(StepDefinition {
            normalized_matcher: comparison,
            matcher,
            matcher_kind,
            matcher_flags: flags,
            handler,
            framework: CUCUMBER_RUBY,
            analysis_policy,
            registration: name.to_owned(),
            location: columns.location(file, node, source),
            inline_suppressions: suppressions
                .at(node.start_position().row, &mut result.diagnostics),
        });
    }
    result
        .definitions
        .sort_by_key(|item| (item.location.line, item.location.column));
    result
        .diagnostics
        .sort_by_key(|item| (item.location.line, item.location.column));
    Ok((result, effects))
}

/// What an argument evaluates to, as far as Cucumber-Ruby's registrar can tell: a step pattern
/// (String or Regexp), a handler (Symbol or Proc), `nil`/`false`, another known type, or a value
/// only runtime decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArgumentValue {
    Pattern,
    Handler,
    Falsy,
    Other,
    Unknown,
}

/// The value class of one argument node. Every `argument_list` expression kind of tree-sitter-ruby
/// not listed here is `Unknown`; the listed classes were checked with `ruby -e`.
fn argument_value(node: Node<'_>, source: &str) -> ArgumentValue {
    match node.kind() {
        // `(a; b)` is the last statement, `()` is nil.
        "parenthesized_statements" => bindings::semantic_children(node)
            .last()
            .map_or(ArgumentValue::Falsy, |last| argument_value(*last, source)),
        "assignment" => node
            .child_by_field_name("right")
            .map_or(ArgumentValue::Unknown, |right| {
                argument_value(right, source)
            }),
        "string" | "chained_string" | "character" | "regex" => ArgumentValue::Pattern,
        // A backtick heredoc calls the redefinable backtick method.
        "heredoc_beginning" if !text(node, source).contains('`') => ArgumentValue::Pattern,
        // `def` returns its name as a Symbol.
        "simple_symbol" | "delimited_symbol" | "lambda" | "method" | "singleton_method" => {
            ArgumentValue::Handler
        }
        // `x in pattern` (`test_pattern`) is `true` or `false`. Neither is a pattern or a handler,
        // and only `false` leaves the block as the handler, so the union is the `Falsy` class.
        "nil" | "false" | "test_pattern" => ArgumentValue::Falsy,
        "true" | "integer" | "float" | "rational" | "complex" | "array" | "string_array"
        | "symbol_array" | "hash" | "range" => ArgumentValue::Other,
        // A sign written directly before a number is part of the literal; `- 1` is a call.
        "unary"
            if node.child_by_field_name("operand").is_some_and(|operand| {
                matches!(operand.kind(), "integer" | "float" | "rational" | "complex")
                    && node.child(0).is_some_and(|sign| {
                        matches!(sign.kind(), "-" | "+") && sign.end_byte() == operand.start_byte()
                    })
            }) =>
        {
            ArgumentValue::Other
        }
        // tree-sitter parses these reserved keywords as identifiers; Ruby never binds them.
        "identifier" => match text(node, source) {
            "__FILE__" => ArgumentValue::Pattern,
            "__LINE__" | "__ENCODING__" => ArgumentValue::Other,
            _ => ArgumentValue::Unknown, // fail-closed: a local or method may hold anything.
        },
        _ => ArgumentValue::Unknown, // fail-closed: runtime decides the value.
    }
}

/// Whether a `**` operand is a literal empty Hash (`Some(true)`), a literal non-empty one
/// (`Some(false)`), or unknown. Parentheses are transparent, and a literal Hash is non-empty when it
/// has a pair or a non-empty nested `**` literal. `**nil` passes nothing, which "unknown" already
/// allows.
fn literal_hash_empty(node: Node<'_>) -> Option<bool> {
    let node = bindings::unparenthesized(node);
    match node.kind() {
        "hash" => {
            let mut empty = Some(true);
            for entry in bindings::semantic_children(node) {
                empty = if entry.kind() == "hash_splat_argument" {
                    either_non_empty(empty, entry.named_child(0).and_then(literal_hash_empty))
                } else {
                    Some(false) // a pair
                };
            }
            empty
        }
        _ => None, // fail-closed: runtime decides whether the Hash is empty.
    }
}

/// Whether an expression is `nil` by its syntax: `nil`, `()`, or parentheses whose last statement
/// is one of those (`(1; nil)`).
fn evaluates_to_nil(node: Node<'_>) -> bool {
    match node.kind() {
        "nil" => true,
        "parenthesized_statements" => bindings::semantic_children(node)
            .last()
            .is_none_or(|last| evaluates_to_nil(*last)),
        _ => false, // fail-closed: any other operand may be non-nil, so it may pass a block.
    }
}

/// Combines two emptiness answers: non-empty if either is, unknown if either is, else empty.
fn either_non_empty(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None, // fail-closed: either side may be non-empty at runtime.
    }
}

/// One positional argument: a known value, zero or one known value, or a splat or `...`
/// supplying any number of values.
#[derive(Clone, Copy)]
enum Positional {
    Fixed(ArgumentValue),
    /// Zero or one value of a known class, as an unknown `**hash` entry adds nothing or a Hash.
    Optional(ArgumentValue),
    Variadic,
}

/// Whether a step-keyword call can register. Cucumber-Ruby keywords take
/// `(pattern, symbol = nil, options = {}, &proc)`: the pattern must be a String or Regexp, and
/// `symbol || proc` must be a Symbol or a Proc. Keyword pairs and a non-empty `**hash` are one
/// trailing Hash argument; each splat or `...` supplies any number of arguments, so every
/// argument list within three arguments is tried, and the call can register when one of them
/// has a possible pattern and either a possible handler second or, with that argument absent,
/// `nil` or `false`, a possible block.
fn may_register(call: Node<'_>, source: &str) -> bool {
    let arguments = call
        .child_by_field_name("arguments")
        .map(bindings::semantic_children)
        .unwrap_or_default();
    let mut positional = Vec::new();
    // `None`: no keyword Hash; `Some(false)`: maybe one; `Some(true)`: always one.
    let mut keywords: Option<bool> = None;
    let mut block = call.child_by_field_name("block").is_some();
    for argument in &arguments {
        match argument.kind() {
            "pair" => keywords = Some(true),
            "hash_splat_argument" => match argument.named_child(0).and_then(literal_hash_empty) {
                Some(true) => {}
                Some(false) => keywords = Some(true),
                None => keywords = Some(keywords.unwrap_or(false)),
            },
            "block_argument" => {
                block |= argument
                    .named_child(0)
                    .is_none_or(|value| !evaluates_to_nil(value));
            }
            "forward_argument" => {
                block = true;
                keywords = Some(keywords.unwrap_or(false));
                positional.push(Positional::Variadic);
            }
            "splat_argument" => match argument.named_child(0).map(bindings::unparenthesized) {
                Some(value) if evaluates_to_nil(value) => {}
                // A literal array supplies its elements; its keyword pairs are one trailing Hash.
                Some(value) if value.kind() == "array" => {
                    let mut hash = Some(true);
                    for element in bindings::semantic_children(value) {
                        match element.kind() {
                            "pair" => hash = Some(false),
                            "hash_splat_argument" => {
                                hash = either_non_empty(
                                    hash,
                                    element.named_child(0).and_then(literal_hash_empty),
                                );
                            }
                            "splat_argument" => positional.push(Positional::Variadic),
                            _ => {
                                positional.push(Positional::Fixed(argument_value(element, source)))
                            }
                        }
                    }
                    match hash {
                        Some(true) => {}
                        Some(false) => positional.push(Positional::Fixed(ArgumentValue::Other)),
                        // A Hash that may be empty is zero or one more argument, never another value.
                        None => positional.push(Positional::Optional(ArgumentValue::Other)),
                    }
                }
                _ => positional.push(Positional::Variadic),
            },
            _ => positional.push(Positional::Fixed(argument_value(*argument, source))),
        }
    }
    // Distinct argument lists within the three-argument cap; `None` is a value a splat supplied.
    let mut expansions: Vec<Vec<Option<ArgumentValue>>> = vec![Vec::new()];
    for item in &positional {
        let mut next: Vec<Vec<Option<ArgumentValue>>> = Vec::new();
        for prefix in &expansions {
            let choices: Vec<Vec<Option<ArgumentValue>>> = match item {
                Positional::Fixed(value) => vec![vec![Some(*value)]],
                Positional::Optional(value) => vec![Vec::new(), vec![Some(*value)]],
                Positional::Variadic => (0..=3).map(|width| vec![None; width]).collect(),
            };
            for choice in choices {
                let mut slots = prefix.clone();
                slots.extend(choice);
                if slots.len() <= 3 && !next.contains(&slots) {
                    next.push(slots);
                }
            }
        }
        expansions = next;
    }
    let hashes: &[bool] = match keywords {
        None => &[false],
        Some(false) => &[false, true],
        Some(true) => &[true],
    };
    expansions.iter().any(|slots| {
        hashes.iter().any(|&hash| {
            let mut slots = slots.clone();
            if hash {
                slots.push(Some(ArgumentValue::Other));
            }
            let pattern = slots.first().is_some_and(|first| {
                matches!(
                    first,
                    None | Some(ArgumentValue::Pattern | ArgumentValue::Unknown)
                )
            });
            let proc = match slots.get(1) {
                Some(None | Some(ArgumentValue::Handler | ArgumentValue::Unknown)) => true,
                Some(Some(ArgumentValue::Pattern | ArgumentValue::Other)) => false,
                // `nil`, `false` or absent: the block is the handler.
                Some(Some(ArgumentValue::Falsy)) | None => block,
            };
            slots.len() <= 3 && pattern && proc
        })
    })
}

/// Whether a call passes any argument, ignoring comments inside the parentheses.
fn has_operands(call: Node<'_>) -> bool {
    call.child_by_field_name("arguments")
        .is_some_and(|arguments| {
            // A block argument passes no operand either: `load(&blk)` still raises.
            bindings::semantic_children(arguments)
                .iter()
                .any(|argument| argument.kind() != "block_argument")
        })
}

/// Recognize self after unwrapping the final value of parenthesized statements.
fn is_self_receiver(mut node: Node<'_>) -> bool {
    while node.kind() == "parenthesized_statements" {
        let mut cursor = node.walk();
        let Some(value) = node
            .named_children(&mut cursor)
            .filter(|n| n.kind() != "comment")
            .last()
        else {
            return false;
        };
        node = value;
    }
    node.kind() == "self"
}

/// Yield call nodes paired with their source-spelled method names.
fn named_calls<'a>(
    nodes: &'a [Node<'a>],
    source: &'a str,
) -> impl Iterator<Item = (Node<'a>, &'a str)> {
    nodes.iter().copied().filter_map(move |node| {
        if node.kind() != "call" {
            return None;
        }
        let method = node.child_by_field_name("method")?;
        Some((node, text(method, source)))
    })
}

/// Collect literal self step calls and mark unresolved delegation or reflection as unknown.
fn indirect_usage(
    nodes: &[Node<'_>],
    source: &str,
    aliases: &registration_aliases::RegistrationAliases,
    proof: Option<&providers::Proof>,
) -> crate::source_adapter::IndirectStepUsage {
    let mut usage = crate::source_adapter::IndirectStepUsage {
        unknown: nodes.iter().any(|n| {
            n.has_error()
                || matches!(n.kind(), "method" | "singleton_method")
                    && n.child_by_field_name("name")
                        .is_some_and(|name| matches!(text(name, source), "step" | "steps"))
        }),
        ..Default::default()
    };
    for (node, name) in named_calls(nodes, source) {
        if aliases.capture(node)
            || proof.is_some_and(|p| p.isolated_calls.contains(&node.start_byte()))
        {
            continue;
        }
        if matches!(
            name,
            "send"
                | "public_send"
                | "__send__"
                | "method"
                | "public_method"
                | "eval"
                | "instance_eval"
                | "class_eval"
                | "module_eval"
        ) {
            usage.unknown = true;
        }
        if !matches!(name, "step" | "steps") {
            continue;
        }
        let argument = node
            .child_by_field_name("arguments")
            .and_then(|args| args.named_child(0));
        let literal = argument
            .filter(|arg| {
                arg.kind() == "string"
                    && !descendants(*arg)
                        .iter()
                        .any(|n| n.kind() == "interpolation")
            })
            .and_then(|arg| literal_string(text(arg, source)));
        if name == "step"
            && node
                .child_by_field_name("receiver")
                .is_none_or(|receiver| receiver.kind() == "self")
        {
            if let Some(value) = literal {
                usage.texts.insert(value);
                continue;
            }
        }
        usage.unknown = true;
    }
    usage
}

/// Decode a simple symbol or non-interpolated string into a method name.
fn static_method_name(node: Node<'_>, source: &str) -> Option<String> {
    match node.kind() {
        "simple_symbol" => text(node, source).strip_prefix(':').map(str::to_owned),
        "string"
            if !descendants(node)
                .iter()
                .any(|n| n.kind() == "interpolation") =>
        {
            literal_string(text(node, source))
        }
        _ => None,
    }
}

/// Recognize calls that define, alias, or remove methods.
fn method_table_mutator(name: &str) -> bool {
    matches!(
        name,
        "define_method"
            | "define_singleton_method"
            | "alias_method"
            | "undef_method"
            | "remove_method"
    )
}

/// Method names whose redefinition or table mutation can redirect registration or deferral.
fn protected_method(name: &str) -> bool {
    deferring_dsl_method(name)
        || method_table_mutator(name)
        || matches!(
            name,
            "ParameterType"
                | "World"
                | "lambda"
                | "proc"
                | "method"
                | "public_method"
                | "call"
                | "to_proc"
                | "method_missing"
                | "require"
                | "require_relative"
                | "autoload"
                | "send"
                | "public_send"
                | "__send__"
                | "step"
                | "steps"
        )
}

/// Detect calls that may replace protected DSL methods, treating unknown dispatch conservatively.
fn may_replace_dsl(node: Node<'_>, source: &str) -> bool {
    let Some(method) = node.child_by_field_name("method") else {
        return false;
    };
    let mut name = text(method, source).to_owned();
    let mut cursor = node.walk();
    let args: Vec<_> = node
        .child_by_field_name("arguments")
        .map(|args| args.named_children(&mut cursor).collect())
        .unwrap_or_default();
    let mut args = args.into_iter();
    let mut dispatched = false;
    while matches!(name.as_str(), "send" | "public_send" | "__send__") {
        dispatched = true;
        let Some(target) = args.next().and_then(|arg| static_method_name(arg, source)) else {
            return true;
        };
        name = target;
    }
    if matches!(name.as_str(), "undef_method" | "remove_method") {
        return args.any(|arg| {
            static_method_name(arg, source).is_none_or(|target| protected_method(&target))
        });
    }
    if method_table_mutator(name.as_str()) {
        return args
            .next()
            .and_then(|arg| static_method_name(arg, source))
            .is_none_or(|target| protected_method(&target));
    }
    (dispatched && protected_method(&name))
        || matches!(
            name.as_str(),
            "autoload"
                | "eval"
                | "class_eval"
                | "module_eval"
                | "instance_eval"
                | "method"
                | "public_method"
                | "include"
                | "extend"
                | "prepend"
                | "const_get"
                | "const_set"
                | "remove_const"
        )
}

/// Whether `node` sits in a block that runs only during scenarios: a step handler, a scenario hook
/// block, or a `ParameterType` transformer.
fn inside_deferred_body(
    node: Node<'_>,
    source: &str,
    aliases: &registration_aliases::RegistrationAliases,
    wrappers: &registration_wrappers::RegistrationWrappers,
) -> bool {
    let mut parent = node.parent();
    while let Some(block) = parent {
        parent = block.parent();
        if !matches!(block.kind(), "block" | "do_block") {
            continue;
        }
        let Some(call) = block.parent() else { continue };
        if call.kind() == "call" && call.child_by_field_name("block") == Some(block) {
            let method = call.child_by_field_name("method").map(|n| text(n, source));
            // Step handlers and scenario hook blocks run only during scenarios.
            if call.parent().is_some_and(|p| p.kind() == "program")
                && (aliases.registration(call).is_some()
                    || wrappers.registration(call).is_some()
                    || (call.child_by_field_name("receiver").is_none()
                        && method.is_some_and(deferring_dsl_method)))
            {
                return true;
            }
            if call.child_by_field_name("receiver").is_some()
                || call
                    .child_by_field_name("arguments")
                    .is_some_and(|a| a.named_child_count() != 0)
                || !matches!(method, Some("lambda" | "proc"))
            {
                continue;
            }
        } else if call.kind() != "lambda" {
            continue;
        }
        let Some(pair) = call.parent().filter(|p| p.kind() == "pair") else {
            continue;
        };
        if pair.child_by_field_name("value") != Some(call)
            || !pair.child_by_field_name("key").is_some_and(|key| {
                key.kind() == "hash_key_symbol" && text(key, source) == "transformer"
            })
        {
            continue;
        }
        let registration = pair
            .parent()
            .filter(|p| p.kind() == "argument_list")
            .and_then(|p| p.parent());
        if registration.is_some_and(|r| {
            r.kind() == "call"
                && r.parent().is_some_and(|p| p.kind() == "program")
                && r.child_by_field_name("receiver").is_none()
                && r.child_by_field_name("method")
                    .is_some_and(|m| text(m, source) == "ParameterType")
        }) {
            return true;
        }
    }
    false
}

/// Cucumber-Ruby aliases every dialect's step keywords onto `register_rb_step_definition`
/// regardless of the feature-file language, so each one is a registrar in every step file.
/// DSL methods whose block runs only during scenarios: step keywords and scenario hooks. The same
/// names are protected against redefinition, so a block is deferred only while its method is the
/// runner's own.
fn deferring_dsl_method(name: &str) -> bool {
    registration(name) || load_phase::scenario_hook(name)
}

/// Recognize the internal registrar and supported localized step keywords.
fn registration(name: &str) -> bool {
    name == "register_rb_step_definition"
        || step_keywords::STEP_KEYWORDS.binary_search(&name).is_ok()
}

/// Borrow the source slice covered by a syntax node.
fn text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

/// Collect the root and its named descendants with an iterative traversal.
fn descendants(root: Node<'_>) -> Vec<Node<'_>> {
    let mut result = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        result.push(node);
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    result
}

/// Returns the first syntax boundary Ruby rejects but tree-sitter may recover through.
fn syntax_error<'a>(root: Node<'a>, source: &str) -> Option<Node<'a>> {
    let mut nodes = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        nodes.push(node);
        let mut cursor = node.walk();
        pending.extend(node.children(&mut cursor));
    }
    let supplemental: Vec<_> = nodes
        .iter()
        .copied()
        .filter(|node| {
            (node.kind() == "identifier"
                && node.parent() == Some(root)
                && text(*node, source) == "end")
                || (node.kind() == "escape_sequence" && invalid_unicode_escape(text(*node, source)))
                || (node.kind() == "method_parameters"
                    && bindings::invalid_method_parameter(*node, source))
                || (matches!(node.kind(), "method" | "singleton_method")
                    && invalid_endless_setter(*node, source))
                || (node.kind() == "regex"
                    && !descendants(*node)
                        .iter()
                        .any(|part| part.kind() == "interpolation")
                    && regex_literal(text(*node, source)).is_some_and(|(pattern, flags)| {
                        empty_character_class(&pattern, flags.contains('x'))
                    }))
        })
        .collect();
    nodes
        .into_iter()
        .filter(|node| node.is_error() || node.is_missing())
        .chain(supplemental.iter().copied())
        .min_by_key(|node| (node.start_byte(), node.end_byte()))
}

/// Ruby's endless form cannot define a named setter or an indexed setter.
fn invalid_endless_setter(method: Node<'_>, source: &str) -> bool {
    if !method
        .child_by_field_name("name")
        .is_some_and(|name| name.kind() == "setter" || text(name, source) == "[]=")
    {
        return false;
    }
    let mut cursor = method.walk();
    let endless = method
        .children(&mut cursor)
        .any(|child| child.kind() == "=");
    endless
}

/// Whether a regex literal opens a character class with an unescaped `]`, which Ruby 4.0's parser
/// rejects as empty; `Regexp.new` and older parsers read the bracket as a member. `[^]` keeps it a
/// member. Escapes are consumed whole, so `\c[` and `\C-[` hold no bracket. Comments are skipped:
/// `(?#...)` up to an unescaped `)`, and `#` to end of line in extended mode, which the `x` flag or
/// an inline `(?x)` or `(?x:...)` option group switches on. A backslash before a newline is a line
/// continuation that Ruby removes first, so `[\<newline>]` is empty.
fn empty_character_class(pattern: &str, extended: bool) -> bool {
    // A source CRLF reads as LF, as in Ruby, so `\` before CRLF is a continuation too.
    let pattern = pattern.replace("\r\n", "\n");
    let mut joined = String::with_capacity(pattern.len());
    let mut raw = pattern.chars().peekable();
    while let Some(ch) = raw.next() {
        if ch == '\\' && raw.next_if_eq(&'\n').is_some() {
            continue;
        }
        joined.push(ch);
        if ch == '\\' {
            joined.extend(raw.next());
        }
    }
    let mut chars = joined.chars().peekable();
    let (mut class_depth, mut extended, mut groups) = (0usize, extended, Vec::new());
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => skip_escape(&mut chars),
            '[' => {
                class_depth += 1;
                let negated = chars.next_if_eq(&'^').is_some();
                if chars.next_if_eq(&']').is_some() && !negated {
                    return true;
                }
            }
            ']' if class_depth > 0 => class_depth -= 1,
            _ if class_depth > 0 => {} // fail-closed: in a class only `\`, `[`, `]` matter
            '#' if extended => {
                chars.by_ref().find(|&c| c == '\n');
            }
            '(' if chars.next_if_eq(&'?').is_some() => {
                if chars.next_if_eq(&'#').is_some() {
                    while let Some(c) = chars.next().filter(|&c| c != ')') {
                        if c == '\\' {
                            chars.next();
                        }
                    }
                    continue;
                }
                let mut on = true;
                let mut scoped = extended;
                while let Some(flag) =
                    chars.next_if(|c| matches!(c, 'i' | 'm' | 'x' | 'a' | 'd' | 'u' | '-'))
                {
                    match flag {
                        '-' => on = false,
                        'x' => scoped = on,
                        _ => {} // fail-closed: i, m, a, d, u leave extended mode as is
                    }
                }
                if chars.next_if_eq(&')').is_some() {
                    extended = scoped;
                } else {
                    groups.push(extended);
                    if chars.next_if_eq(&':').is_some() {
                        extended = scoped;
                    }
                }
            }
            '(' => groups.push(extended),
            ')' => extended = groups.pop().unwrap_or(extended),
            _ => {} // fail-closed: other characters open no class or comment
        }
    }
    false
}

/// Consumes the escape after a backslash. A control or meta escape (`\cX`, `\C-X`, `\M-X`) takes
/// its operand, which may itself be an escape; a chain is consumed iteratively.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    loop {
        let operand = match chars.next() {
            Some('c') => true,
            Some('C' | 'M') => chars.next_if_eq(&'-').is_some(),
            _ => false, // fail-closed: other escapes stand for one character
        };
        if !(operand && chars.next() == Some('\\')) {
            break;
        }
    }
}

/// Rejects Unicode escapes whose contents are not Ruby Unicode scalar values.
fn invalid_unicode_escape(raw: &str) -> bool {
    let Some(raw) = raw.strip_prefix("\\u") else {
        return false;
    };
    let mut chars = raw.chars().peekable();
    unicode_escape(&mut chars).is_none() || chars.next().is_some()
}

/// Extract a literal matcher and inline or resolved block handler from a supported registration.
fn registration_parts<'a>(
    node: Node<'a>,
    source: &str,
    resolved_handler: bool,
) -> Option<(String, MatcherKind, String, Node<'a>)> {
    let args = node.child_by_field_name("arguments")?;
    if args.named_child_count() != 1
        && !(resolved_handler
            && args.named_child_count() == 2
            && node.child_by_field_name("block").is_none()
            && args
                .named_child(1)
                .is_some_and(|n| n.kind() == "block_argument"))
    {
        return None;
    }
    let matcher = args.named_child(0)?;
    let block = node
        .child_by_field_name("block")
        .or_else(|| resolved_handler.then(|| args.named_child(1)).flatten())?;
    if matcher.has_error() || block.has_error() {
        return None;
    }
    if descendants(matcher)
        .iter()
        .any(|node| node.kind() == "interpolation")
    {
        return None;
    }
    let raw = text(matcher, source);
    match matcher.kind() {
        "string" => Some((
            literal_string(raw)?,
            MatcherKind::CucumberExpression,
            String::new(),
            block,
        )),
        "regex" => {
            let (pattern, flags) = regex_literal(raw)?;
            Some((pattern, MatcherKind::RegularExpression, flags, block))
        }
        _ => None,
    }
}

/// Split a `/…/` or `%r<delimiter>…` Ruby regex literal into a pattern and sorted unique flags.
///
/// Bracket delimiters `() [] {} <>` nest by depth, any other ASCII punctuation delimiter ends at
/// its next occurrence, and a backslash escapes the following character. As in Ruby, the backslash
/// of an escaped non-bracket delimiter is dropped unless that character is regex syntax
/// (`$ * + . ? ^ | ) ] } >`), so `%r-[a\-z]-` is the range `[a-z]`. A `\` delimiter never closes
/// because the escape wins, so it stays unrecognized.
fn regex_literal(raw: &str) -> Option<(String, String)> {
    let (open, body) = raw.strip_prefix('/').map(|body| ('/', body)).or_else(|| {
        let rest = raw.strip_prefix("%r")?;
        let open = rest.chars().next().filter(char::is_ascii_punctuation)?;
        Some((open, &rest[open.len_utf8()..]))
    })?;
    let close = match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        other => other,
    };
    let nests = open != close;
    let drops_escape = !nests && !"$*+.?^|)]}>".contains(close);
    // Ruby reads CRLF as LF. Keep the original byte indexes to locate the closing delimiter.
    let mut chars = body
        .char_indices()
        .filter(|(offset, ch)| *ch != '\r' || body.as_bytes().get(offset + 1) != Some(&b'\n'));
    let mut pattern = String::new();
    let mut depth = 0usize;
    while let Some((index, ch)) = chars.next() {
        if ch == '\\' {
            let (_, escaped) = chars.next()?;
            if escaped == '\n' {
                continue;
            }
            if !(drops_escape && escaped == close) {
                pattern.push(ch);
            }
            pattern.push(escaped);
        } else if ch == close && depth == 0 {
            let flags = &body[index + close.len_utf8()..];
            let flags = flags.chars().collect::<std::collections::BTreeSet<_>>();
            return Some((pattern, flags.into_iter().collect()));
        } else {
            if nests && ch == close {
                depth -= 1;
            } else if nests && ch == open {
                depth += 1;
            }
            pattern.push(ch);
        }
    }
    None
}

/// Decode a plain `'…'` or `"…"` literal to the bytes Ruby builds; None for other literal forms, malformed or unmodeled escapes, and values that are not valid UTF-8.
fn literal_string(raw: &str) -> Option<String> {
    let quote = raw.chars().next()?;
    if raw.len() < 2 || !matches!(quote, '\'' | '"') || !raw.ends_with(quote) {
        return None;
    }
    // Ruby's lexer reads a source CRLF as LF, including after a backslash.
    let mut body = std::borrow::Cow::Borrowed(&raw[1..raw.len() - 1]);
    if body.contains("\r\n") {
        body = body.replace("\r\n", "\n").into();
    }
    let mut chars = body.chars().peekable();
    let mut value = Vec::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            push_char(&mut value, ch);
            continue;
        }
        let escaped = chars.next()?;
        if quote == '"' {
            double_quoted_escape(escaped, &mut chars, &mut value)?;
        } else {
            if !matches!(escaped, '\\' | '\'') {
                value.push(b'\\');
            }
            push_char(&mut value, escaped);
        }
    }
    String::from_utf8(value).ok()
}

/// Append the UTF-8 bytes of one character.
fn push_char(value: &mut Vec<u8>, ch: char) {
    value.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
}

/// Append the bytes of one double-quoted escape, whose backslash is consumed; None when unmodeled or malformed.
fn double_quoted_escape(
    escaped: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    value: &mut Vec<u8>,
) -> Option<()> {
    let byte = match escaped {
        // Backslash-newline continues the line and adds nothing.
        '\n' => return Some(()),
        'n' => b'\n',
        'r' => b'\r',
        't' => b'\t',
        'a' => 0x07,
        'b' => 0x08,
        'e' => 0x1b,
        'f' => 0x0c,
        's' => b' ',
        'v' => 0x0b,
        'u' => {
            value.extend_from_slice(unicode_escape(chars)?.as_bytes());
            return Some(());
        }
        // Up to three octal digits; Ruby keeps the low eight bits (`"\400"` is NUL).
        '0'..='7' => {
            let mut code = escaped as u32 - '0' as u32;
            for digit in std::iter::from_fn(|| chars.next_if(|c| matches!(c, '0'..='7'))).take(2) {
                code = code * 8 + (digit as u32 - '0' as u32);
            }
            (code & 0xff) as u8
        }
        // One or two hex digits; none is a Ruby syntax error.
        'x' => {
            let digits: String = std::iter::from_fn(|| chars.next_if(char::is_ascii_hexdigit))
                .take(2)
                .collect();
            u8::from_str_radix(&digits, 16).ok()?
        }
        // fail-closed: control and meta escapes (`\cX`, `\C-X`, `\M-X`, `\M-\C-X`) build bytes by
        // bit arithmetic over a following escape; they stay undecoded and the matcher indeterminate.
        'c' | 'C' | 'M' => return None,
        other => {
            // Any other escape yields the escaped character itself.
            push_char(value, other);
            return Some(());
        }
    };
    value.push(byte);
    Some(())
}

/// Decodes Unicode scalar escapes; Ruby does not use UTF-16 surrogate pairs.
fn unicode_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    let braced = chars.peek() == Some(&'{');
    let mut digits = String::new();
    if braced {
        chars.next();
        loop {
            let ch = chars.next()?;
            if ch == '}' {
                break;
            }
            if ch == '\n' {
                return None;
            }
            digits.push(ch);
        }
    } else {
        for _ in 0..4 {
            digits.push(chars.next()?);
        }
        if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
    }
    let mut decoded = String::new();
    for scalar in digits.split_ascii_whitespace() {
        if scalar.len() > 6 || !scalar.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        decoded.push(char::from_u32(u32::from_str_radix(scalar, 16).ok()?)?);
    }
    Some(decoded)
}

/// Full Unicode folds can consume multiple literal ASCII letters in Ruby, unlike Rust regex.
fn compatible_ignorecase_literal(pattern: &str) -> bool {
    let folded = pattern.to_ascii_lowercase();
    pattern.is_ascii()
        && !pattern.chars().any(|c| r"\.[](){}*+?|".contains(c))
        && !["ss", "ff", "fi", "fl", "st"]
            .iter()
            .any(|fold| folded.contains(fold))
}

/// Ruby line anchors are multiline by default; unsupported constructs never reach JS conversion.
pub(crate) fn regex_expression(pattern: &str, flags: &str) -> Option<String> {
    regex_translation(pattern, flags)
        .ok()
        .map(|translated| translated.expression())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegexConversionError {
    PatternTooLong,
    CompiledTooBig,
    Unsupported,
}

/// Translate the supported Ruby regex subset and compile-check it under shared resource limits.
fn regex_translation(
    pattern: &str,
    flags: &str,
) -> Result<crate::matcher::TranslatedRegex, RegexConversionError> {
    let translated = regex_syntax_translation(pattern, flags, RegexPurpose::Matcher)?;
    match crate::resource_limits::compile_regex(&translated.expression()) {
        Ok(_) => Ok(translated),
        Err(regex::Error::CompiledTooBig(_)) => Err(RegexConversionError::CompiledTooBig),
        Err(_) => Err(RegexConversionError::Unsupported),
    }
}

/// Executable patterns expand Ruby's ASCII sets. Syntax checks preserve token kinds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RegexPurpose {
    Matcher,
    MixinSyntax,
}

/// Translates the shared grammar without expanding it into a compiled matching program.
fn regex_syntax_translation(
    pattern: &str,
    flags: &str,
    purpose: RegexPurpose,
) -> Result<crate::matcher::TranslatedRegex, RegexConversionError> {
    if pattern.len() > crate::resource_limits::MAX_REGEX_PATTERN_BYTES {
        return Err(RegexConversionError::PatternTooLong);
    }
    if flags
        .chars()
        .any(|flag| !matches!(flag, 'm' | 'i' | 'u' | 'n'))
        || (flags.contains('n') && (!pattern.is_ascii() || flags.contains('u')))
        || (flags.contains('i') && !compatible_ignorecase_literal(pattern))
        || pattern.contains("[[:")
        || pattern.contains("&&")
        || ["++", "*+", "?+", "}+"]
            .iter()
            .any(|operator| pattern.contains(operator))
    {
        return Err(RegexConversionError::Unsupported);
    }
    let mut result = String::from(if flags.contains('m') { "(?ms:" } else { "(?m:" });
    if flags.contains('i') {
        result.insert(2, 'i');
    }
    let group_prefix_len = result.len();
    let repeat_limit = match purpose {
        RegexPurpose::Matcher => u32::MAX,
        RegexPurpose::MixinSyntax => 100_000,
    };
    let mut chars = pattern.chars().peekable();
    let mut class_depth = 0;
    let mut first_class_member = false;
    let mut class_negated = false;
    let mut capture_names = std::collections::BTreeSet::new();
    let mut ordinary_captures = Vec::new();
    while let Some(ch) = chars.next() {
        let in_class = class_depth > 0;
        if ch == '{' && !in_class {
            if let Some(bound) = repetition_bound(&mut chars, repeat_limit)
                .ok_or(RegexConversionError::Unsupported)?
            {
                result.push('{');
                result.push_str(&bound);
                result.push('}');
            } else {
                result.push_str(r"\{");
            }
            continue;
        }
        if ch == '}' && !in_class {
            result.push_str(r"\}");
            continue;
        }
        if ch == '[' {
            if in_class && purpose == RegexPurpose::MixinSyntax {
                // The Ruby and Rust grammars differ on nested class range endpoints.
                return Err(RegexConversionError::Unsupported);
            }
            class_depth += 1;
            first_class_member = true;
            class_negated = false;
        } else if in_class {
            if ch == ']' && !first_class_member {
                class_depth -= 1;
            } else if ch == '^' && first_class_member && !class_negated {
                class_negated = true;
            } else {
                first_class_member = false;
            }
        }

        if ch == '(' && !in_class {
            if chars.peek() != Some(&'?') {
                ordinary_captures.push(result.len() + 1);
            } else {
                chars.next();
                match chars.next().ok_or(RegexConversionError::Unsupported)? {
                    ':' => result.push_str("(?:"),
                    'm' if chars.next() == Some(':') => result.push_str("(?s:"),
                    delimiter @ ('<' | '\'') => {
                        let end = if delimiter == '<' { '>' } else { '\'' };
                        let mut name = String::new();
                        loop {
                            let member = chars.next().ok_or(RegexConversionError::Unsupported)?;
                            if member == end {
                                break;
                            }
                            if !(member.is_ascii_alphabetic()
                                || member == '_'
                                || (!name.is_empty() && member.is_ascii_digit()))
                            {
                                return Err(RegexConversionError::Unsupported);
                            }
                            name.push(member);
                        }
                        if name.is_empty() || !capture_names.insert(name) {
                            return Err(RegexConversionError::Unsupported);
                        }
                        result.push('(');
                    }
                    _ => return Err(RegexConversionError::Unsupported),
                }
                continue;
            }
        }
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        let escaped = chars.next().ok_or(RegexConversionError::Unsupported)?;
        match escaped {
            'd' | 'D' | 'w' | 'W' | 's' | 'S' if purpose == RegexPurpose::MixinSyntax => {
                result.push('\\');
                result.push(escaped);
            }
            'd' => result.push_str("[0-9]"),
            'D' => result.push_str("[^0-9]"),
            'w' => result.push_str("[A-Za-z0-9_]"),
            'W' => result.push_str("[^A-Za-z0-9_]"),
            's' => result.push_str(r"[ \t\r\n\x0c\x0b]"),
            'S' => result.push_str(r"[^ \t\r\n\x0c\x0b]"),
            'A' | 'z' | 'n' | 'r' | 't' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']'
            | '{' | '}' | '^' | '$' | '|' => {
                result.push('\\');
                result.push(escaped);
            }
            c if c.is_ascii_punctuation() || c == ' ' => {
                result.push_str(&regex::escape(&c.to_string()));
            }
            _ => return Err(RegexConversionError::Unsupported),
        }
    }
    // Ruby suppresses ordinary captures whenever the expression has a named capture.
    // Copy each segment once: inserting at every offset is quadratic for large patterns.
    if !capture_names.is_empty() {
        let mut rewritten = String::with_capacity(result.len() + ordinary_captures.len() * 2);
        let mut start = 0;
        for position in ordinary_captures {
            rewritten.push_str(&result[start..position]);
            rewritten.push_str("?:");
            start = position;
        }
        rewritten.push_str(&result[start..]);
        result = rewritten;
    }
    // The prefix is the outer flag group; the expression wrapper closes it for consumers.
    Ok(crate::matcher::TranslatedRegex::new(
        &result[2..group_prefix_len - 1],
        &result[group_prefix_len..],
    ))
}

// Consume only Ruby repetition syntax. Other braces are literal; excessively long numeric
// bounds stay unsupported rather than spending unbounded work or treating a bound as text.
/// Parse a bounded repetition after an opening brace; distinguish literal braces from overlong bounds.
fn repetition_bound(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    limit: u32,
) -> Option<Option<String>> {
    let mut probe = chars.clone();
    let mut bound = String::new();
    let mut count = 0_u32;
    let mut commas = 0;
    while let Some(ch) = probe.peek().copied() {
        if ch == '}' {
            let parts: Vec<_> = bound.split(',').collect();
            let valid = match parts.as_slice() {
                [count] => !count.is_empty(),
                [minimum, maximum] => !minimum.is_empty() || !maximum.is_empty(),
                _ => false,
            };
            if !valid {
                return Some(None);
            }
            probe.next();
            *chars = probe;
            if bound.starts_with(',') {
                bound.insert(0, '0');
            }
            return Some(Some(bound));
        }
        // Onigmo checks the lower and upper numbers even if later syntax makes the braces literal.
        if ch == ',' {
            commas += 1;
            count = 0;
        } else if let Some(digit) = ch.to_digit(10) {
            if commas <= 1 {
                count = count.saturating_mul(10).saturating_add(digit);
                if count > limit {
                    return None;
                }
            }
        } else {
            return Some(None);
        }
        if bound.len() >= 32 {
            return None;
        }
        bound.push(ch);
        probe.next();
    }
    Some(None)
}

/// Creates an extraction warning at `location`.
fn diagnostic(location: SourceLocation, kind: Kind, message: &str) -> ExtractionDiagnostic {
    ExtractionDiagnostic::with_kind(kind, Level::Warning, location, message)
}

#[cfg(test)]
mod tests;
