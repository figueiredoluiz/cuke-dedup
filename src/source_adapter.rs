//! Definition-source adapter contracts and extension-based routing.

mod config;
mod finalization;
mod registry_validation;
pub(crate) use config::{reading_with, AdapterKeys, AdapterSections};
pub(crate) mod columns;
pub(crate) mod semantics;
pub(crate) mod suppression;
pub use crate::framework_descriptor::{
    DiscoveredFeatures, DiscoveryInput, FeatureDiscovery, FrameworkDescriptor,
};
pub use crate::matcher::{IdentityFlags, RegexKey, TranslatedRegex};
pub use erased_serde;
pub use finalization::{
    SourceAdvisory, SourceFinalization, SourceUncertainty, UncertaintyCause, UncertaintyScope,
};
pub use registry_validation::RegistryError;
pub use semantics::{
    AnalysisPolicy, DomainSpec, HandlerScope, RegexDialect, StepMatching, StreamEvidence,
};

/// Configuration keys and their values as one source sets them, as an adapter stores them.
pub type ConfigKeys = serde_json::Map<String, serde_json::Value>;

use crate::model::{Framework, SourceLocation, StepDefinition};
use crate::resource_limits::{read_utf8, MAX_PROJECT_INPUT_BYTES};
use anyhow::{Context, Result};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::path::{Path, PathBuf};

// These diagnostics stay beside `ExtractionDiagnostic::new`: its public legacy classification
// reads them, although the built-in adapters classify theirs by kind.
pub(crate) const UNRESOLVED_REGISTRATION_DIAGNOSTIC_PREFIX: &str =
    "unresolved step-registration calls:";

/// Prefix of the diagnostic emitted when a source file cannot be parsed as valid JavaScript or
/// TypeScript. A parse failure hides every definition the file would have contributed, so it is a
/// completeness signal; `--fail-on-unparseable` promotes it to a hard error.
pub(crate) const UNPARSEABLE_SOURCE_DIAGNOSTIC_PREFIX: &str =
    "source contains JavaScript/TypeScript syntax errors";

/// A recognized registration cannot contribute a statically known matcher.
pub(crate) const UNSUPPORTED_MATCHER_DIAGNOSTIC: &str =
    "dynamic or unsupported step matcher cannot be analyzed statically";
pub(crate) const INVALID_MATCHER_DIAGNOSTIC: &str =
    "invalid JavaScript escape sequence in step matcher";

/// Parser language of a definition source: an open id that the adapter parsing the language
/// declares through [`SourceAdapter::language`]. Two values are equal when their ids are, so
/// `SourceLanguage::new("ruby")` equals [`crate::ruby::RUBY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceLanguage(&'static str);

impl SourceLanguage {
    /// A language with the given id.
    pub const fn new(id: &'static str) -> Self {
        Self(id)
    }

    /// The language id.
    pub const fn id(self) -> &'static str {
        self.0
    }
}

/// Frontend-owned reason for excluding a discovered source before extraction.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceExclusion {
    /// A compressed container prefix.
    Compressed,
    /// A binary-source prefix.
    Binary,
    /// Generated or minified source geometry.
    Minified,
}

impl SourceExclusion {
    /// Stable diagnostic label for this exclusion.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compressed => "compressed",
            Self::Binary => "binary",
            Self::Minified => "minified",
        }
    }
}

/// A discovered definition source and the language used to parse it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    /// Absolute source path.
    pub path: PathBuf,
    /// Parser language inferred from the registered extension.
    pub language: SourceLanguage,
}

/// Impact of a source-extraction diagnostic.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionDiagnosticLevel {
    /// Analysis continues, but a static-analysis limitation applies.
    Warning,
    /// The source contains a malformed step registration.
    Error,
}

/// Machine-readable effect of an extraction diagnostic, independent of its wording.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionDiagnosticKind {
    /// Compatibility mode used by [`ExtractionDiagnostic::new`]; classify legacy message prefixes.
    LegacyMessage,
    /// A source load whose target has not been included in the source graph.
    Dependency,
    /// An advisory or error that does not itself signal missing definitions.
    Other,
    /// Static extraction may have missed definitions.
    Incomplete,
    /// Source syntax could not be fully parsed; also signals incomplete extraction.
    Unparseable,
}

/// A source-localized problem encountered while extracting definitions.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionDiagnostic {
    /// Machine-readable completeness and parse status.
    pub kind: ExtractionDiagnosticKind,
    /// Diagnostic impact.
    pub level: ExtractionDiagnosticLevel,
    /// Source position of the affected matcher.
    pub location: SourceLocation,
    /// Human-readable explanation.
    pub message: String,
}

impl ExtractionDiagnostic {
    /// Creates a diagnostic with legacy message-prefix classification.
    ///
    /// New adapters should use [`Self::with_kind`] to classify diagnostics independently of text.
    pub fn new(
        level: ExtractionDiagnosticLevel,
        location: SourceLocation,
        message: impl Into<String>,
    ) -> Self {
        Self::with_kind(
            ExtractionDiagnosticKind::LegacyMessage,
            level,
            location,
            message,
        )
    }

    /// Creates an explicitly classified diagnostic without inferring its effect from its message.
    pub fn with_kind(
        kind: ExtractionDiagnosticKind,
        level: ExtractionDiagnosticLevel,
        location: SourceLocation,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            level,
            location,
            message: message.into(),
        }
    }
}

/// Whether `diagnostic` signals possibly missed definitions: kinds `Incomplete`, `Unparseable` and
/// `Dependency`. A `LegacyMessage` diagnostic is classified by its message text.
pub(crate) fn is_completeness_diagnostic(diagnostic: &ExtractionDiagnostic) -> bool {
    match diagnostic.kind {
        ExtractionDiagnosticKind::Incomplete
        | ExtractionDiagnosticKind::Unparseable
        | ExtractionDiagnosticKind::Dependency => true,
        ExtractionDiagnosticKind::Other => false,
        ExtractionDiagnosticKind::LegacyMessage => {
            diagnostic
                .message
                .starts_with(UNRESOLVED_REGISTRATION_DIAGNOSTIC_PREFIX)
                || matches!(
                    diagnostic.message.as_str(),
                    UNSUPPORTED_MATCHER_DIAGNOSTIC | INVALID_MATCHER_DIAGNOSTIC
                )
                || is_unparseable_diagnostic(diagnostic)
        }
    }
}

/// Reports a parse failure separately from other causes of incomplete extraction.
pub(crate) fn is_unparseable_diagnostic(diagnostic: &ExtractionDiagnostic) -> bool {
    match diagnostic.kind {
        ExtractionDiagnosticKind::Unparseable => true,
        ExtractionDiagnosticKind::LegacyMessage => diagnostic
            .message
            .starts_with(UNPARSEABLE_SOURCE_DIAGNOSTIC_PREFIX),
        ExtractionDiagnosticKind::Other
        | ExtractionDiagnosticKind::Incomplete
        | ExtractionDiagnosticKind::Dependency => false,
    }
}

/// The source-loading request that produced a resolved dependency.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SourceLoadRequest {
    pub(crate) method: &'static str,
    pub(crate) path: String,
}

/// The state of optional loading evidence retained with a resolved edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoadRequestEvidence {
    Unproven,
    Recorded(std::sync::Arc<SourceLoadRequest>),
    BudgetExceeded,
}

/// A statically resolved source-loading edge.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct SourceDependency {
    /// Source location of the loading call.
    pub location: SourceLocation,
    /// Canonical source included by that call.
    pub target: PathBuf,
    /// True only when discovery proves this target was not independently selected.
    pub dependency_only: bool,
    /// Optional request evidence from discovery and why collection stopped.
    pub(crate) request: LoadRequestEvidence,
}

impl PartialEq for SourceDependency {
    /// Compares the public edge identity independently of optional discovery evidence.
    fn eq(&self, other: &Self) -> bool {
        self.location == other.location
            && self.target == other.target
            && self.dependency_only == other.dependency_only
    }
}

impl Eq for SourceDependency {}

impl SourceDependency {
    /// Supplies explicit dependency-only origin evidence; unknown origins must remain false.
    pub fn with_dependency_only_target(mut self, dependency_only: bool) -> Self {
        self.dependency_only = dependency_only;
        self
    }

    /// Records a loading call and its resolved source.
    pub fn new(location: SourceLocation, target: PathBuf) -> Self {
        Self {
            location,
            target,
            dependency_only: false,
            request: LoadRequestEvidence::Unproven,
        }
    }
}

/// A source-loading call that discovery deliberately did not follow, with the reason.
///
/// Extraction keeps the call's dependency diagnostic, so analysis stays incomplete; the reason
/// replaces the generic "unresolved" wording at that location.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyGap {
    /// Source location of the loading call.
    pub location: SourceLocation,
    /// Why the target was not admitted, such as an exceeded resource limit.
    pub reason: String,
}

impl DependencyGap {
    /// Records a loading call that discovery refused to follow.
    pub fn new(location: SourceLocation, reason: impl Into<String>) -> Self {
        Self {
            location,
            reason: reason.into(),
        }
    }
}

/// Potential Ruby step invocations, separate from concrete Gherkin execution evidence.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndirectStepUsage {
    /// Statically decoded possible step texts, including deferred calls.
    pub texts: std::collections::BTreeSet<String>,
    /// An unresolved invocation prevents proving any Ruby definition unused.
    pub unknown: bool,
}

impl IndirectStepUsage {
    /// Combines source metadata; absent metadata is conservatively unknown.
    pub fn extend(&mut self, other: Option<Self>) {
        match other {
            Some(other) => {
                self.texts.extend(other.texts);
                self.unknown |= other.unknown;
            }
            None => self.unknown = true,
        }
    }
}

/// A source-declared parameter type, resolved without executing its transformer.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct SourceParameterType {
    /// Literal registry name, or unknown when static name resolution failed.
    pub name: Option<String>,
    /// Validated Rust-compatible matching expression; absent for an unresolved declaration.
    pub expression: Option<String>,
    /// Location of the declaration, used to diagnose collisions across files.
    pub location: SourceLocation,
    /// Comparison domain of the declaring source, which names it in diagnostics and takes no part
    /// in equality; the extracting adapter's domain unless [`SourceParameterType::with_domain`]
    /// sets another.
    pub domain: &'static DomainSpec,
}

impl SourceParameterType {
    /// Constructs source metadata; unresolved names or expressions must retain uncertainty.
    pub fn new(name: Option<String>, expression: Option<String>, location: SourceLocation) -> Self {
        Self {
            name,
            expression,
            location,
            domain: AnalysisPolicy::unattached().domain(),
        }
    }

    /// This declaration, attributed to `domain` in diagnostics.
    pub fn with_domain(self, domain: &'static DomainSpec) -> Self {
        Self { domain, ..self }
    }

    /// This declaration, attributed to `domain` unless its extractor already set one.
    pub(crate) fn defaulting_domain(self, domain: &'static DomainSpec) -> Self {
        if self.domain == AnalysisPolicy::unattached().domain() {
            self.with_domain(domain)
        } else {
            self
        }
    }
}

impl PartialEq for SourceParameterType {
    /// Declarations are equal when declared alike; the domain only words their diagnostics.
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.expression == other.expression
            && self.location == other.location
    }
}

impl Eq for SourceParameterType {}

/// Definitions and non-fatal diagnostics extracted from one source.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extraction {
    /// Successfully extracted definitions.
    pub definitions: Vec<StepDefinition>,
    /// Parameter declarations; merge them across every definition file, in order, with
    /// [`crate::analysis::merge_parameter_types`] before matching expressions.
    pub parameter_types: Vec<SourceParameterType>,
    /// Optional indirect usage metadata; merge across every selected Ruby source.
    pub indirect_usage: Option<IndirectStepUsage>,
    /// Problems that did not prevent extraction of the rest of the file.
    pub diagnostics: Vec<ExtractionDiagnostic>,
}

impl Extraction {
    /// Creates an extraction result from definitions and non-fatal diagnostics.
    pub fn new(definitions: Vec<StepDefinition>, diagnostics: Vec<ExtractionDiagnostic>) -> Self {
        Self {
            definitions,
            diagnostics,
            indirect_usage: None,
            parameter_types: Vec::new(),
        }
    }
}

/// Reusable state for extracting multiple definition sources in one analysis run.
///
/// Reusing a session shares bounded parser and module-resolution work across files. Create one
/// session per analysis root rather than sharing it between unrelated repositories.
#[derive(Default)]
pub struct SourceExtractionSession {
    dependencies: std::collections::BTreeMap<(PathBuf, usize, usize), SourceDependency>,
    dependency_gaps: std::collections::BTreeMap<(PathBuf, usize, usize), String>,
    root: Option<PathBuf>,
    registrations: Vec<String>,
    assertion_modules: Vec<String>,
    config: Option<crate::config::Config>,
    states: HashMap<TypeId, Box<dyn Any + Send + Sync + UnwindSafe + RefUnwindSafe>>,
    adapters: AdapterRegistry,
}

/// Per-run state an adapter keeps in a [`SourceExtractionSession`], such as caches shared across
/// files; adapters of related syntax variants can share one state type. The bounds preserve the
/// session's thread and unwind-safety guarantees.
pub trait AdapterSessionState: Any + Send + Sync + UnwindSafe + RefUnwindSafe {
    /// Builds the backend's per-run state from the session root (`None` for a default session),
    /// configured registrations and assertion modules. Infallible; called at most once per state
    /// type per session, at construction for a rooted session and on first access otherwise.
    fn initialize(
        root: Option<&Path>,
        registrations: &[String],
        assertion_modules: &[String],
    ) -> Self;

    /// Builds the backend state with the full configuration when one exists, so backends whose
    /// resolution reads additional authorized input directories can apply the same admission
    /// rules as discovery. The default forwards to [`AdapterSessionState::initialize`], so
    /// existing implementations keep compiling.
    fn initialize_with_config(
        root: Option<&Path>,
        registrations: &[String],
        assertion_modules: &[String],
        config: Option<&crate::config::Config>,
    ) -> Self
    where
        Self: Sized,
    {
        let _ = config;
        Self::initialize(root, registrations, assertion_modules)
    }
}

/// An adapter with per-run session state and optional dependency discovery. Register it with
/// [`SourceAdapterRegistration::with_session`]; read its state with
/// [`SourceExtractionSession::state`].
pub trait StatefulSourceAdapter: SourceAdapter {
    /// The session state this adapter reads.
    type State: AdapterSessionState;
    /// Adds loaded sources, resolved edges and refused-load gaps to `files`, without executing them.
    /// Called once per adapter name when a selected definition has its language; whole-graph
    /// failures go into `files.errors`. `excludes` matches root-relative paths the configuration
    /// excludes. The default does nothing.
    fn discover_dependencies(
        _config: &crate::config::Config,
        _excludes: &crate::discovery::ExcludeSet,
        _files: &mut crate::discovery::DiscoveredFiles,
    ) {
    }
}

impl SourceExtractionSession {
    /// Supplies resolved loading edges from discovery without executing dependencies.
    pub fn with_dependencies(mut self, dependencies: &[SourceDependency]) -> Self {
        self.dependencies.extend(dependencies.iter().map(|edge| {
            (
                (
                    edge.location.path.clone(),
                    edge.location.line,
                    edge.location.column,
                ),
                edge.clone(),
            )
        }));
        self
    }

    /// Finalizes all selected frontends after extraction and applies cross-file trust effects.
    ///
    /// Call this before analyzing accumulated definitions. A later source can invalidate an
    /// earlier registration; individual extraction results are provisional until this operation.
    pub fn finalize(
        &mut self,
        files: &[SourceFile],
        definitions: &mut Vec<StepDefinition>,
    ) -> Result<SourceFinalization> {
        let mut result = SourceFinalization::default();
        let mut completed = std::collections::BTreeSet::new();
        for file in files {
            let adapter = self.adapters.registered_adapter(file.language)?;
            if completed.insert(adapter.name()) {
                let finalization = adapter.finalize_session(self)?;
                result.uncertainties.extend(finalization.uncertainties);
                result.advisories.extend(finalization.advisories);
            }
        }
        result.apply_with(&self.adapters, definitions);
        Ok(result)
    }

    /// Supplies loading calls that discovery refused to follow, so their diagnostics name the cause.
    pub fn with_dependency_gaps(mut self, gaps: &[DependencyGap]) -> Self {
        self.dependency_gaps.extend(gaps.iter().map(|gap| {
            (
                (
                    gap.location.path.clone(),
                    gap.location.line,
                    gap.location.column,
                ),
                gap.reason.clone(),
            )
        }));
        self
    }

    /// The reason discovery refused to follow the loading call at `location`, if it did.
    pub fn dependency_gap(&self, location: &SourceLocation) -> Option<&str> {
        self.dependency_gaps
            .get(&(location.path.clone(), location.line, location.column))
            .map(String::as_str)
    }

    /// Whether discovery supplied a resolved edge for the loading call at `location`, matched by
    /// path, start line and start column only.
    pub fn dependency_resolved(&self, location: &SourceLocation) -> bool {
        self.dependencies
            .contains_key(&(location.path.clone(), location.line, location.column))
    }

    /// Clones of the resolved loading edges, ordered by call path, line and column.
    pub fn dependency_edges(&self) -> Vec<SourceDependency> {
        self.dependencies.values().cloned().collect()
    }

    /// Creates an extraction session whose imported modules must remain inside `root`.
    pub fn new(root: &Path) -> Self {
        Self::with_registrations(root, &[])
    }

    /// Creates a session that also treats `registrations` as step-registration function names.
    ///
    /// Use this for project-declared wrappers that static inference cannot recognize, such as a
    /// helper that builds its registration call dynamically.
    pub fn with_registrations(root: &Path, registrations: &[String]) -> Self {
        Self::with_options(root, registrations, &[])
    }

    /// Creates a session that also trusts `assertion_modules` as assertion-factory providers.
    ///
    /// Use this for a local module that re-exports `expect` from a supported assertion package, or
    /// for a runner this build does not recognize by name. Without it such a factory is untrusted
    /// and its expected values are not treated as behaviour.
    pub fn with_options(
        root: &Path,
        registrations: &[String],
        assertion_modules: &[String],
    ) -> Self {
        Self::with_adapters(
            root,
            registrations,
            assertion_modules,
            None,
            AdapterRegistry::default(),
        )
    }

    /// The stored configuration for a rooted session (`None` for a default session).
    pub(crate) fn config(&self) -> Option<&crate::config::Config> {
        self.config.as_ref()
    }

    /// Creates a session for `config`: its root, registrations, assertion modules and adapters.
    pub fn for_config(config: &crate::config::Config) -> Self {
        Self::with_adapters(
            &config.root,
            &config.registrations,
            &config.assertion_modules,
            Some(config.clone()),
            config.adapters().clone(),
        )
    }

    /// Creates a rooted session whose adapters come from `adapters`.
    fn with_adapters(
        root: &Path,
        registrations: &[String],
        assertion_modules: &[String],
        config: Option<crate::config::Config>,
        adapters: AdapterRegistry,
    ) -> Self {
        let mut session = Self {
            root: Some(root.to_owned()),
            registrations: registrations.to_vec(),
            assertion_modules: assertion_modules.to_vec(),
            config,
            adapters: adapters.clone(),
            ..Self::default()
        };
        // Preserve construction-time root resolution, including a failed canonicalization.
        adapters.initialize_session(&mut session);
        session
    }

    /// Creates the `T` state for this session unless one already exists for that type.
    pub(crate) fn initialize<T: AdapterSessionState>(&mut self) {
        self.states.entry(TypeId::of::<T>()).or_insert_with(|| {
            Box::new(T::initialize_with_config(
                self.root.as_deref(),
                &self.registrations,
                &self.assertion_modules,
                self.config.as_ref(),
            ))
        });
    }

    /// Returns this session's `T` state. A session without a root creates it on first access; a
    /// rooted session errors when `T` was not initialized at construction. Also errors when the
    /// stored value is not a `T`. [`SourceExtractionSession::for_config`] initializes, at
    /// construction, the state of every registration of the configuration's registry whose hooks
    /// belong to its adapter (see [`SourceAdapterRegistration::with_session`]); `new`,
    /// `with_registrations` and `with_options` read the built-in registry.
    pub fn state<T: AdapterSessionState>(&mut self) -> Result<&mut T> {
        // Explicit-root sessions must never establish a boundary later than construction.
        if self.root.is_none() {
            self.initialize::<T>();
        }
        self.states
            .get_mut(&TypeId::of::<T>())
            .and_then(|state| {
                let state: &mut dyn Any = state.as_mut();
                state.downcast_mut::<T>()
            })
            .with_context(|| {
                format!(
                    "source adapter state {} is uninitialized or incompatible",
                    std::any::type_name::<T>()
                )
            })
    }
}

/// Converts one supported definition-source language into the shared definition IR.
pub trait SourceAdapter: Sync + RefUnwindSafe {
    /// Stable adapter name used in diagnostics and registry inspection.
    fn name(&self) -> &'static str;

    /// Parser language produced by this adapter registration.
    fn language(&self) -> SourceLanguage;

    /// Extracts definitions from in-memory source using `file` for source locations.
    fn extract(&self, source: &str, file: &SourceFile) -> Result<Extraction>;

    /// The comparison policy this adapter attaches to the definitions it extracts; a
    /// framework-specific policy is attached per definition.
    fn analysis_policy(&self) -> AnalysisPolicy;

    /// Whether `path`, whose suffix routes to this adapter, is one of its sources. The default
    /// accepts every such path. `path` is root-relative in discovery and as stored when a
    /// definition reads back, so decide from the file name.
    fn accepts_path(&self, _path: &Path) -> bool {
        true
    }

    /// Rejects a configured registration name. `registrations` is one list and every registered
    /// adapter is consulted, so a rejection applies to all of them; the default accepts every name.
    fn validate_registration(&self, _name: &str) -> Result<()> {
        Ok(())
    }

    /// The top-level configuration keys this adapter owns, as configuration sources spell them.
    /// Registration refuses a key the core reads or prints, one another adapter claims, and an
    /// empty, dotted or repeated one; adapters of one ecosystem let one of them claim a shared key.
    fn config_keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// Reads one source's value for `key`, one of [`SourceAdapter::config_keys`], into `into`.
    /// Deserializing a typed value here keeps the source's error text; a file source reports the
    /// end of the enclosing object as the position, since the value is buffered first. The default
    /// stores the value as JSON, where an integer beyond 64 bits becomes a float.
    fn read_config_key(
        &self,
        key: &str,
        value: &mut dyn erased_serde::Deserializer<'_>,
        into: &mut ConfigKeys,
    ) -> std::result::Result<(), erased_serde::Error> {
        into.insert(key.to_owned(), erased_serde::deserialize(value)?);
        Ok(())
    }

    /// Checks the keys one configuration source set, as [`SourceAdapter::read_config_key`] stored
    /// them, and returns the section the configuration keeps and prints, holding only keys this
    /// adapter claims. One source applies, so nothing merges. The default keeps the keys as read.
    fn apply_config(&self, keys: ConfigKeys) -> Result<ConfigKeys> {
        Ok(keys)
    }

    /// Whether this frontend participates across the project when no definition globs are configured.
    fn discover_by_default(&self) -> bool {
        true
    }

    /// A conventional top-level directory for a standalone suite with classic Gherkin.
    /// Frontends may use the project root to rule out other runner selection inputs.
    fn conventional_suite_root(&self, _project: &Path) -> Option<&'static str> {
        None
    }

    /// Classifies a source using this frontend's bounded input-filter policy.
    fn inspect_source(
        &self,
        _file: &SourceFile,
        _registrations: &[String],
    ) -> Option<SourceExclusion> {
        None
    }

    /// The frameworks this adapter attributes definitions to, in precedence order. Their ids are
    /// the only ones, besides [`Framework::UNKNOWN`], that a serialized definition may carry.
    fn framework_contracts(&self) -> &'static [FrameworkContract] {
        &[]
    }

    /// Default exclude globs this adapter's ecosystem needs whatever the framework, such as a
    /// package-manager directory. Framework-specific globs belong to [`FrameworkContract`].
    fn default_excludes(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether missing source metadata or reads leave indirect step usage unknown.
    fn supports_indirect_usage(&self) -> bool {
        false
    }

    /// Prepares selected-source evidence before extraction, without executing source code.
    fn prepare_session(
        &self,
        _files: &[SourceFile],
        _session: &mut SourceExtractionSession,
    ) -> Result<()> {
        Ok(())
    }

    /// Reports frontend-owned trust effects after every selected source has been extracted.
    fn finalize_session(
        &self,
        _session: &mut SourceExtractionSession,
    ) -> Result<SourceFinalization> {
        Ok(SourceFinalization::default())
    }

    /// Extracts definitions while sharing bounded state with other files in the same run.
    fn extract_with_session(
        &self,
        source: &str,
        file: &SourceFile,
        _session: &mut SourceExtractionSession,
    ) -> Result<Extraction> {
        self.extract(source, file)
    }

    /// Reads and extracts one source file.
    fn extract_file(&self, file: &SourceFile) -> Result<Extraction> {
        let source = read_utf8(&file.path, "definition source", MAX_PROJECT_INPUT_BYTES)?;
        self.extract(&source, file)
    }

    /// Reads and extracts one source file using shared run state.
    fn extract_file_with_session(
        &self,
        file: &SourceFile,
        session: &mut SourceExtractionSession,
    ) -> Result<Extraction> {
        let source = read_utf8(&file.path, "definition source", MAX_PROJECT_INPUT_BYTES)?;
        self.extract_with_session(&source, file, session)
    }
}

type DependencyDiscovery = fn(
    &crate::config::Config,
    &crate::discovery::ExcludeSet,
    &mut crate::discovery::DiscoveredFiles,
);

/// The session hooks of a stateful registration and the adapter they were made for.
#[derive(Clone, Copy)]
struct SessionHooks {
    adapter: &'static dyn SourceAdapter,
    initialize: fn(&mut SourceExtractionSession),
    discover_dependencies: DependencyDiscovery,
}

/// A framework an adapter recognizes: its report id, the feature discovery its configuration
/// supports, the generated or report directories it writes and the comparison policy its
/// definitions carry. An adapter lists its contracts in precedence order; shared code reads them in
/// registry order and never names a framework.
pub struct FrameworkContract {
    /// The id definitions attributed to this framework carry in reports.
    pub framework: Framework,
    pub(crate) discovery: Option<FrameworkDescriptor>,
    pub(crate) excludes: &'static [&'static str],
    /// `None` keeps the adapter's [`SourceAdapter::analysis_policy`].
    pub(crate) policy: Option<AnalysisPolicy>,
}

impl FrameworkContract {
    /// A contract for `framework` with no feature discovery and no exclude globs.
    pub const fn new(framework: Framework) -> Self {
        Self {
            framework,
            discovery: None,
            excludes: &[],
            policy: None,
        }
    }

    /// This contract with `excludes` as the framework's default exclude globs.
    pub const fn with_excludes(self, excludes: &'static [&'static str]) -> Self {
        Self { excludes, ..self }
    }

    /// This contract with `discovery` as its feature discovery. Discovery runs only when the
    /// configuration names no feature patterns, over every registered contract in registry order,
    /// and the first match wins: a registry listing the built-in registrations first reaches a
    /// caller contract only when no built-in one matches.
    pub const fn with_discovery(self, discovery: FrameworkDescriptor) -> Self {
        Self {
            discovery: Some(discovery),
            ..self
        }
    }

    /// This contract with `policy` in place of the adapter's default comparison policy.
    pub const fn with_policy(self, policy: AnalysisPolicy) -> Self {
        Self {
            policy: Some(policy),
            ..self
        }
    }

    /// The comparison policy of `framework` among `contracts`, or `default` when no contract
    /// declares that framework or its contract keeps the adapter's policy.
    pub fn policy_of(
        contracts: &[Self],
        framework: Framework,
        default: AnalysisPolicy,
    ) -> AnalysisPolicy {
        contracts
            .iter()
            .find(|contract| contract.framework == framework)
            .and_then(|contract| contract.policy)
            .unwrap_or(default)
    }
}

/// One suffix-to-adapter registration.
#[non_exhaustive]
#[derive(Clone, Copy)]
pub struct SourceAdapterRegistration {
    /// Filename suffix, including the leading dot.
    pub suffix: &'static str,
    /// Adapter responsible for matching sources.
    pub adapter: &'static dyn SourceAdapter,
    hooks: Option<SessionHooks>,
}

impl SourceAdapterRegistration {
    /// Creates one suffix-to-adapter registration.
    pub const fn new(suffix: &'static str, adapter: &'static dyn SourceAdapter) -> Self {
        Self {
            suffix,
            adapter,
            hooks: None,
        }
    }

    /// Creates a registration for `adapter` carrying its session-state initializer and its
    /// [`StatefulSourceAdapter::discover_dependencies`] hook. The hooks belong to `adapter`:
    /// replacing the registration's `adapter` drops them. Objects are told apart by address and
    /// name, and zero-sized adapters of different types may share an address, so give each adapter
    /// its own name.
    pub const fn with_session<A: StatefulSourceAdapter>(
        suffix: &'static str,
        adapter: &'static A,
    ) -> Self {
        Self {
            suffix,
            adapter,
            hooks: Some(SessionHooks {
                adapter,
                initialize: SourceExtractionSession::initialize::<A::State>,
                discover_dependencies: A::discover_dependencies,
            }),
        }
    }

    /// This registration with the session hooks made for its adapter object: its own when they
    /// were, else those of the built-in registration of the same adapter, else none. Hooks follow
    /// the adapter, so a built-in adapter registered under another suffix keeps them and a
    /// replaced `adapter` drops the hooks of the one it replaced.
    fn with_owned_hooks(self) -> Self {
        let owns = |hooks: &SessionHooks| {
            std::ptr::addr_eq(hooks.adapter, self.adapter)
                && hooks.adapter.name() == self.adapter.name()
        };
        let hooks = self.hooks.filter(owns).or_else(|| {
            SOURCE_ADAPTER_REGISTRY
                .iter()
                .find_map(|builtin| builtin.hooks.filter(owns))
        });
        Self { hooks, ..self }
    }
}

/// The authoritative adapter table: one row per adapter, which declares its own language. The
/// suffix registry and the language lookup both read it, so the two routing surfaces cannot
/// drift apart.
macro_rules! register_source_adapters {
    ( $( $adapter:path : $($suffix:literal),+ );+ ; ) => {
        /// Registered definition-source suffixes in deterministic lookup order.
        pub(crate) static SOURCE_ADAPTER_REGISTRY: &[SourceAdapterRegistration] = &[
            $(
                $(
                    SourceAdapterRegistration::with_session($suffix, &$adapter),
                )+
            )+
        ];
    };
}

register_source_adapters! {
    crate::ruby::RUBY_ADAPTER : ".rb";
    crate::typescript::JAVASCRIPT_ADAPTER : ".mjs", ".cjs", ".jsx", ".js";
    crate::typescript::TYPESCRIPT_ADAPTER : ".mts", ".cts", ".ts";
    crate::typescript::TSX_ADAPTER : ".tsx";
}

/// A set of source-adapter registrations that routes paths and languages to adapters. Discovery,
/// configuration defaults and extraction sessions read the registry they are given:
/// [`crate::config::Config::load_with_adapters`] attaches one and
/// [`SourceExtractionSession::for_config`] carries it. [`AdapterRegistry::builtin`] holds the
/// adapters this crate ships; [`AdapterRegistry::new`] validates any other set.
#[derive(Clone)]
pub struct AdapterRegistry {
    registrations: std::borrow::Cow<'static, [SourceAdapterRegistration]>,
}

static BUILTIN_REGISTRY: AdapterRegistry = AdapterRegistry {
    registrations: std::borrow::Cow::Borrowed(SOURCE_ADAPTER_REGISTRY),
};

impl AdapterRegistry {
    /// The adapters this crate ships.
    pub fn builtin() -> &'static Self {
        &BUILTIN_REGISTRY
    }

    /// A registry of `registrations` in lookup order, or the first conflict among them. To extend
    /// or replace built-in adapters, start from [`AdapterRegistry::builtin`]'s
    /// [`registrations`](Self::registrations): a suffix, language or adapter name that collides
    /// with a built-in one is rejected, not overridden.
    pub fn new(
        registrations: impl IntoIterator<Item = SourceAdapterRegistration>,
    ) -> std::result::Result<Self, RegistryError> {
        let registrations: Vec<_> = registrations
            .into_iter()
            .map(SourceAdapterRegistration::with_owned_hooks)
            .collect();
        registry_validation::validate(&registrations)?;
        Ok(Self {
            registrations: std::borrow::Cow::Owned(registrations),
        })
    }

    /// The registrations in lookup order.
    pub fn registrations(&self) -> &[SourceAdapterRegistration] {
        &self.registrations
    }

    /// The registered adapter that declares `language`, or `None` when no adapter does.
    pub fn adapter_for_language(
        &self,
        language: SourceLanguage,
    ) -> Option<&'static dyn SourceAdapter> {
        self.registrations
            .iter()
            .map(|registration| registration.adapter)
            .find(|adapter| adapter.language() == language)
    }

    /// The registered adapter that declares `language`, or an error naming the language.
    pub fn registered_adapter(
        &self,
        language: SourceLanguage,
    ) -> Result<&'static dyn SourceAdapter> {
        self.adapter_for_language(language).with_context(|| {
            format!(
                "no source adapter is registered for language `{}`",
                language.0
            )
        })
    }

    /// The adapters that claim configuration keys, in registry order; an adapter several
    /// suffixes route to appears once.
    pub(crate) fn config_claimants(&self) -> Vec<&'static dyn SourceAdapter> {
        let mut claimants: Vec<&'static dyn SourceAdapter> = Vec::new();
        for adapter in self
            .registrations
            .iter()
            .map(|registration| registration.adapter)
        {
            if !adapter.config_keys().is_empty()
                && !claimants
                    .iter()
                    .any(|claimant| claimant.name() == adapter.name())
            {
                claimants.push(adapter);
            }
        }
        claimants
    }

    /// Every configuration key a registered adapter claims, in registry order. Each distinct list
    /// is built once and kept for the process, since serde reads field names as `'static`.
    pub(crate) fn config_keys(&self) -> &'static [&'static str] {
        static LISTS: std::sync::Mutex<Vec<&'static [&'static str]>> =
            std::sync::Mutex::new(Vec::new());
        let keys: Vec<&'static str> = self
            .config_claimants()
            .into_iter()
            .flat_map(|adapter| adapter.config_keys().iter().copied())
            .collect();
        let mut lists = LISTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = lists.iter().copied().find(|list| *list == keys.as_slice());
        list.unwrap_or_else(|| {
            let list: &'static [&'static str] = Box::leak(keys.into_boxed_slice());
            lists.push(list);
            list
        })
    }

    /// The claimed key spelled `key`, with the adapter that claims it.
    pub(crate) fn config_key_owner(
        &self,
        key: &str,
    ) -> Option<(&'static str, &'static dyn SourceAdapter)> {
        self.config_claimants().into_iter().find_map(|adapter| {
            adapter
                .config_keys()
                .iter()
                .find(|claimed| **claimed == key)
                .map(|claimed| (*claimed, adapter))
        })
    }

    /// The adapter registered for `path`'s suffix, when it accepts the path.
    pub fn adapter_for_path(&self, path: &Path) -> Option<&'static dyn SourceAdapter> {
        let extension = path.extension()?.to_str()?;
        self.registrations
            .iter()
            .find(|registration| extension == registration.suffix.trim_start_matches('.'))
            .map(|registration| registration.adapter)
            .filter(|adapter| adapter.accepts_path(path))
    }

    /// Rejects `name` when a registered adapter does, in registry order.
    pub(crate) fn validate_registration(&self, name: &str) -> Result<()> {
        self.registrations
            .iter()
            .try_for_each(|registration| registration.adapter.validate_registration(name))
    }

    /// The language of the adapter registered for `path`.
    pub fn language_for_path(&self, path: &Path) -> Option<SourceLanguage> {
        self.adapter_for_path(path).map(SourceAdapter::language)
    }

    /// The registered suffixes in lookup order.
    pub fn suffixes(&self) -> Vec<&'static str> {
        self.registrations
            .iter()
            .map(|registration| registration.suffix)
            .collect()
    }

    /// Comparison domain of `language`'s definitions, as its registered adapter declares it;
    /// `None` when no registered adapter declares the language.
    pub(crate) fn comparison_domain(
        &self,
        language: SourceLanguage,
    ) -> Option<&'static semantics::DomainSpec> {
        self.adapter_for_language(language)
            .map(|adapter| adapter.analysis_policy().domain())
    }

    /// The display names of the comparison domains `languages` fall in, in registry order, each
    /// once.
    pub(crate) fn domain_names(
        &self,
        languages: impl Iterator<Item = SourceLanguage>,
    ) -> Vec<&'static str> {
        let languages: Vec<_> = languages.collect();
        let mut domains = Vec::new();
        for registration in self.registrations.iter() {
            let domain = registration.adapter.analysis_policy().domain();
            if languages.contains(&registration.adapter.language()) && !domains.contains(&domain) {
                domains.push(domain);
            }
        }
        domains.iter().map(|domain| domain.display_name).collect()
    }

    /// Every registered framework contract, in registry order and then each adapter's precedence
    /// order. Adapter types serving several suffixes are read once: a repeated id is skipped.
    pub(crate) fn framework_contracts(
        &self,
    ) -> impl Iterator<Item = &'static FrameworkContract> + '_ {
        let mut seen = Vec::new();
        self.registrations
            .iter()
            .flat_map(|registration| registration.adapter.framework_contracts())
            .filter(move |contract| {
                let first = !seen.contains(&contract.framework);
                seen.push(contract.framework);
                first
            })
    }

    /// The framework `id` names: [`Framework::UNKNOWN`] or a framework a registered contract
    /// declares; `None` for any other id.
    pub fn framework(&self, id: &str) -> Option<Framework> {
        self.declared_frameworks()
            .find(|framework| framework.id() == id)
    }

    /// The policy of a definition of `framework` at `path`: its contract's policy, else its
    /// adapter's. The adapter is the one `path` routes to when that adapter declares `framework` or
    /// `framework` is [`Framework::UNKNOWN`], else the first one declaring `framework`; with
    /// neither, [`AnalysisPolicy::unattached`]. Adapters sharing one contract slice may differ in
    /// policy, so the routed adapter comes first.
    pub(crate) fn policy_for(&self, framework: Framework, path: &Path) -> AnalysisPolicy {
        let declares = |adapter: &&'static dyn SourceAdapter| {
            adapter
                .framework_contracts()
                .iter()
                .any(|contract| contract.framework == framework)
        };
        self.adapter_for_path(path)
            .filter(|adapter| framework == Framework::UNKNOWN || declares(adapter))
            .or_else(|| {
                self.registrations
                    .iter()
                    .map(|registration| registration.adapter)
                    .find(declares)
            })
            .map(|adapter| {
                FrameworkContract::policy_of(
                    adapter.framework_contracts(),
                    framework,
                    adapter.analysis_policy(),
                )
            })
            .unwrap_or(AnalysisPolicy::unattached())
    }

    /// [`Framework::UNKNOWN`] followed by every registered contract's framework.
    pub(crate) fn frameworks(&self) -> Vec<Framework> {
        self.declared_frameworks().collect()
    }

    /// [`Framework::UNKNOWN`] followed by every registered contract's framework, lazily.
    fn declared_frameworks(&self) -> impl Iterator<Item = Framework> + '_ {
        std::iter::once(Framework::UNKNOWN).chain(
            self.framework_contracts()
                .map(|contract| contract.framework),
        )
    }

    /// `core` followed by the default exclude globs every registered adapter declares, its own
    /// before its frameworks', in registry order without repeats.
    pub(crate) fn default_excludes(&self, core: &[&'static str]) -> Vec<&'static str> {
        self.collect_excludes(core, true)
    }

    /// The default exclude globs adapters declare for themselves, leaving out their frameworks',
    /// in registry order without repeats.
    pub(crate) fn adapter_excludes(&self) -> Vec<&'static str> {
        self.collect_excludes(&[], false)
    }

    /// `core`, then each adapter's own exclude globs and, when asked, its frameworks'.
    fn collect_excludes(&self, core: &[&'static str], frameworks: bool) -> Vec<&'static str> {
        let mut excludes = core.to_vec();
        for registration in self.registrations.iter() {
            let adapter = registration.adapter;
            let own = adapter.default_excludes().iter();
            let declared = adapter
                .framework_contracts()
                .iter()
                .filter(|_| frameworks)
                .flat_map(|contract| contract.excludes);
            for glob in own.chain(declared) {
                if !excludes.contains(glob) {
                    excludes.push(*glob);
                }
            }
        }
        excludes
    }

    /// Runs the session initializer of every registration on `session`.
    fn initialize_session(&self, session: &mut SourceExtractionSession) {
        for initialize in self
            .registrations
            .iter()
            .filter_map(|registration| registration.hooks.map(|hooks| hooks.initialize))
        {
            initialize(session);
        }
    }

    /// Runs each selected adapter's dependency discovery once, in registry order, then restores
    /// discovery's ordering: definitions sorted and unique by path, and no admitted file left
    /// among the skipped ones.
    pub(crate) fn discover_dependencies(
        &self,
        config: &crate::config::Config,
        excludes: &crate::discovery::ExcludeSet,
        files: &mut crate::discovery::DiscoveredFiles,
    ) {
        let mut completed = std::collections::BTreeSet::new();
        let callbacks: Vec<_> = self
            .registrations
            .iter()
            .filter(|entry| {
                files
                    .definitions
                    .iter()
                    .any(|file| file.language == entry.adapter.language())
            })
            // A registration without hooks must not claim the adapter's one run.
            .filter_map(|entry| entry.hooks.map(|hooks| (entry.adapter.name(), hooks)))
            .filter(|(name, _)| completed.insert(*name))
            .map(|(_, hooks)| hooks.discover_dependencies)
            .collect();
        for callback in callbacks {
            callback(config, excludes, files);
        }
        files
            .definitions
            .sort_by(|left, right| left.path.cmp(&right.path));
        files
            .definitions
            .dedup_by(|left, right| left.path == right.path);
        let admitted: std::collections::BTreeSet<_> =
            files.definitions.iter().map(|file| &file.path).collect();
        files
            .skipped_definitions
            .retain(|file| !admitted.contains(&file.path));
    }
}

impl Default for AdapterRegistry {
    /// The built-in registry.
    fn default() -> Self {
        Self::builtin().clone()
    }
}

impl std::fmt::Debug for AdapterRegistry {
    /// Lists each registration as its suffix and adapter name.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_map()
            .entries(
                self.registrations
                    .iter()
                    .map(|registration| (registration.suffix, registration.adapter.name())),
            )
            .finish()
    }
}

/// Returns the built-in adapter that declares `language`, or `None` when none does.
pub fn adapter_for_language(language: SourceLanguage) -> Option<&'static dyn SourceAdapter> {
    AdapterRegistry::builtin().adapter_for_language(language)
}

/// Returns the built-in adapter that declares `language`, or an error naming the language.
pub(crate) fn registered_adapter(language: SourceLanguage) -> Result<&'static dyn SourceAdapter> {
    AdapterRegistry::builtin().registered_adapter(language)
}

/// Returns the built-in adapter registered for `path`, rejecting declaration and source-map files.
pub fn adapter_for_path(path: &Path) -> Option<&'static dyn SourceAdapter> {
    AdapterRegistry::builtin().adapter_for_path(path)
}

/// Classifies a path using the built-in suffixes.
pub fn language_for_path(path: &Path) -> Option<SourceLanguage> {
    AdapterRegistry::builtin().language_for_path(path)
}

/// Returns the built-in suffixes for tooling and adapter conformance tests.
pub fn registered_suffixes() -> Vec<&'static str> {
    AdapterRegistry::builtin().suffixes()
}

#[cfg(test)]
mod tests;
