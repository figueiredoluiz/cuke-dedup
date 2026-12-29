//! Configuration loading and precedence.

use crate::contained_read::{candidate_exists, Contained, CONFIG_REMEDY, LINK_REMEDY};
use crate::framework_registry;
use crate::model::{Rule, Severity};
use crate::resource_limits::{
    is_fatal_input_error, read_utf8, MAX_CANDIDATE_COMPARISONS, MAX_CONFIG_INPUT_BYTES,
    MAX_STRUCTURAL_CLASS_COMPARISONS, MAX_SUPPRESSION_REASON_CHARS,
};
use crate::source_adapter::{AdapterKeys, AdapterRegistry};
use anyhow::{bail, Context, Result};
use globset::Glob;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

/// Build output of any toolchain; adapters add their ecosystem's and frameworks' globs after it.
const CORE_EXCLUDES: [&str; 1] = ["**/target/**"];

/// The directories `--no-default-excludes` help names: every adapter's own, then the core's.
pub(crate) fn excluded_directories(adapters: &AdapterRegistry) -> Vec<&'static str> {
    adapters
        .adapter_excludes()
        .into_iter()
        .chain(CORE_EXCLUDES)
        .map(|glob| glob.trim_start_matches("**/").trim_end_matches("/**"))
        .collect()
}

/// The default exclude globs: the core's, then every adapter's in `adapters`, without repeats.
fn default_excludes(adapters: &AdapterRegistry) -> impl Iterator<Item = String> {
    adapters
        .default_excludes(&CORE_EXCLUDES)
        .into_iter()
        .map(ToString::to_string)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
/// Destination format selected for analysis output.
#[non_exhaustive]
pub enum ReporterKind {
    /// Human-readable output written to the supplied terminal stream.
    Terminal,
    /// Versioned machine-readable JSON output.
    Json,
    /// Compact JSON Lines output written to stdout for streaming consumers.
    Jsonl,
    /// Self-contained interactive HTML output.
    Html,
    /// SARIF 2.1.0 output for GitHub code scanning and other compatible tools.
    Sarif,
}

/// Keeps each of the finite reporter formats once, in first-selected order.
pub(crate) fn unique_reporters(reporters: &[ReporterKind]) -> Vec<ReporterKind> {
    let mut unique = Vec::new();
    for reporter in reporters {
        if !unique.contains(reporter) {
            unique.push(*reporter);
        }
    }
    unique
}

impl FromStr for ReporterKind {
    type Err = String;

    /// Parses a lowercase reporter name; any other text is an `unknown reporter` error.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "terminal" => Ok(Self::Terminal),
            "json" => Ok(Self::Json),
            "jsonl" => Ok(Self::Jsonl),
            "html" => Ok(Self::Html),
            "sarif" => Ok(Self::Sarif),
            _ => Err(format!("unknown reporter `{value}`")),
        }
    }
}

/// The top-level configuration keys the core reads or prints: `Config`'s serialized fields, which
/// `check-docs-parity.mjs` compares with this list and with `RawConfig`. No adapter may claim one,
/// or its section would print a second value under the same name.
pub(crate) const CORE_CONFIG_KEYS: [&str; 25] = [
    "root",
    "definitions",
    "features",
    "featurePatternOrigin",
    "configWarnings",
    "configSource",
    "exclude",
    "excludeDefaults",
    "includeHidden",
    "reporters",
    "output",
    "threshold",
    "nearDuplicateHandlerSimilarity",
    "requireFeatures",
    "requireDefinitions",
    "failOnIncomplete",
    "failOnUnparseable",
    "registrations",
    "assertionModules",
    "parameterTypes",
    "maxCandidateComparisons",
    "maxStructuralClassComparisons",
    "noMetrics",
    "rules",
    "suppressions",
];
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawConfig {
    #[serde(flatten)]
    frontend: crate::source_adapter::AdapterKeys,
    #[serde(default)]
    definitions: Option<Vec<String>>,
    #[serde(default)]
    features: Option<Vec<String>>,
    #[serde(default)]
    exclude: Option<Vec<String>>,
    #[serde(default)]
    exclude_defaults: Option<bool>,
    #[serde(default)]
    include_hidden: Option<bool>,
    #[serde(default)]
    reporters: Option<Vec<ReporterKind>>,
    #[serde(default)]
    output: Option<PathBuf>,
    #[serde(default)]
    threshold: Option<f64>,
    #[serde(default)]
    near_duplicate_handler_similarity: Option<f64>,
    #[serde(default)]
    require_features: Option<bool>,
    #[serde(default)]
    require_definitions: Option<bool>,
    #[serde(default)]
    fail_on_incomplete: Option<bool>,
    #[serde(default)]
    fail_on_unparseable: Option<bool>,
    #[serde(default)]
    registrations: Option<Vec<String>>,
    #[serde(default)]
    assertion_modules: Option<Vec<String>>,
    #[serde(default)]
    parameter_types: Option<BTreeMap<String, String>>,
    #[serde(default)]
    max_candidate_comparisons: Option<usize>,
    #[serde(default)]
    max_structural_class_comparisons: Option<usize>,
    #[serde(default)]
    no_metrics: Option<bool>,
    #[serde(default)]
    rules: Option<BTreeMap<String, Severity>>,
    #[serde(default)]
    suppressions: Option<Vec<SuppressionConfig>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PackageJson {
    #[serde(default)]
    cuke_dedup: Option<RawConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// A configuration entry that suppresses matching findings for a documented reason.
pub struct SuppressionConfig {
    /// Rule to suppress.
    pub rule: Rule,
    /// Human-readable justification recorded with suppressed findings.
    pub reason: String,
    #[serde(default)]
    /// Optional glob selecting source paths.
    pub path: Option<String>,
    #[serde(default)]
    /// Optional exact matcher selecting step definitions.
    pub matcher: Option<String>,
}

#[derive(Debug, Clone, Default)]
/// Command-line or embedding overrides applied after file-based configuration.
pub struct ConfigOverrides {
    /// Explicit JSON configuration file, bypassing automatic config-file discovery.
    pub config_file: Option<PathBuf>,
    /// Replacement definition-source globs.
    pub definitions: Option<Vec<String>>,
    /// Replacement feature-file globs.
    pub features: Option<Vec<String>>,
    /// Replacement custom exclusion globs.
    pub exclude: Option<Vec<String>>,
    /// Whether built-in generated-directory exclusions remain enabled.
    pub exclude_defaults: Option<bool>,
    /// Whether discovery descends into dot-directories.
    pub include_hidden: Option<bool>,
    /// Replacement reporter selection.
    pub reporters: Option<Vec<ReporterKind>>,
    /// Replacement report output directory.
    pub output: Option<PathBuf>,
    /// Maximum percentage of definitions allowed in active duplication errors.
    pub threshold: Option<f64>,
    /// Whether a run with no discovered feature files is an operational failure.
    pub require_features: Option<bool>,
    /// Whether machine reports omit runtime measurements.
    pub no_metrics: Option<bool>,
    /// Per-rule severity overrides.
    pub rules: BTreeMap<Rule, Severity>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CliConfigOverrides {
    pub(crate) require_definitions: Option<bool>,
    /// Whether bounded or incomplete analysis is an operational failure.
    pub(crate) fail_on_incomplete: Option<bool>,
    /// Whether an unparseable source file is an operational failure rather than tolerated.
    pub(crate) fail_on_unparseable: Option<bool>,
    pub(crate) max_candidate_comparisons: Option<usize>,
    pub(crate) max_structural_class_comparisons: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
/// Fully resolved and validated analyzer configuration.
pub struct Config {
    #[serde(flatten)]
    frontend: crate::source_adapter::AdapterSections,
    #[serde(skip)]
    adapters: AdapterRegistry,
    /// Canonical repository root being analyzed.
    pub root: PathBuf,
    /// Original project root when a reference snapshot supplies the analysis root.
    #[serde(skip)]
    reference_source_root: Option<PathBuf>,
    /// Whether the current run selected an inferred conventional scope alongside its framework.
    #[serde(skip)]
    reference_mixed_selection: bool,
    /// The operator-supplied analysis root spelling before canonicalization.
    #[serde(skip)]
    requested_root: Option<PathBuf>,
    /// Globs selecting definition sources, or an empty list for automatic discovery.
    pub definitions: Vec<String>,
    /// Globs selecting classic Gherkin or Gherkin Markdown feature files.
    pub features: Vec<String>,
    /// Human-readable origin of the effective feature globs.
    pub feature_pattern_origin: String,
    /// Non-fatal diagnostics produced while inspecting framework configuration.
    pub config_warnings: Vec<String>,
    /// Standalone or package configuration source selected below CLI overrides.
    pub config_source: String,
    /// Globs excluded from discovery.
    pub exclude: Vec<String>,
    /// Whether built-in generated-directory exclusions are active.
    pub exclude_defaults: bool,
    /// Whether discovery descends into dot-directories.
    pub include_hidden: bool,
    /// Report formats emitted by the analyzer.
    pub reporters: Vec<ReporterKind>,
    /// Directory for file-based reports.
    pub output: PathBuf,
    /// Maximum percentage of definitions allowed in active duplication errors.
    pub threshold: f64,
    /// Minimum handler similarity (0.5–1.0) for a `near-duplicate-step` finding. Raising it demands
    /// more handler evidence, suppressing systematically-named steps whose handlers differ.
    pub near_duplicate_handler_similarity: f64,
    /// Whether finding no feature files is an operational failure.
    pub require_features: bool,
    /// Whether extracting no step definitions is an operational failure.
    pub require_definitions: bool,
    /// Whether an incomplete corpus or truncated analysis is an operational failure.
    pub fail_on_incomplete: bool,
    /// Whether a source file that cannot be parsed is an operational failure rather than a
    /// tolerated, reported incompleteness.
    pub fail_on_unparseable: bool,
    /// Additional local function names that register step definitions.
    pub registrations: Vec<String>,
    /// Additional module specifiers whose `expect` export is a trusted assertion factory.
    pub assertion_modules: Vec<String>,
    /// Project-defined Cucumber Expression parameter types and their regular expressions.
    pub parameter_types: BTreeMap<String, String>,
    /// Maximum unique definition pairs retained for analysis.
    pub max_candidate_comparisons: usize,
    /// Maximum structural candidate proposals considered from one handler class.
    pub max_structural_class_comparisons: usize,
    /// Whether machine reports omit runtime measurements for reproducibility.
    pub no_metrics: bool,
    /// Effective severity for each analysis rule.
    pub rules: BTreeMap<Rule, Severity>,
    /// Explicit, reason-bearing finding suppressions.
    pub suppressions: Vec<SuppressionConfig>,
    #[serde(skip)]
    custom_exclude: Vec<String>,
    #[serde(skip)]
    output_from_project_config: bool,
    #[serde(skip)]
    explicit_config_file: bool,
    #[serde(skip)]
    pub(crate) mixed_feature_selection: MixedFeatureSelection,
    #[serde(skip)]
    pub(crate) mixed_candidate_allowance: Option<usize>,
    /// Per-fixture weighted scan allowance, before any mixed scope split.
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) matcher_scan_bytes: Option<usize>,
    /// Per-fixture construction and storage allowances for static overlap.
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) witness_limits: Option<(usize, usize)>,
    /// Private to the current changed-file scan and shared by all source readers.
    #[serde(skip)]
    pub(crate) index_links: Option<std::sync::Arc<crate::modes::IndexLinks>>,
}

/// Whether automatic analysis can assign a feature to a configured framework.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum MixedFeatureSelection {
    #[default]
    Disabled,
    Unproven,
    Framework,
}

impl Config {
    /// Checks a selected source against the live comparison's Git snapshot.
    pub(crate) fn is_placeholder(&self, path: &Path) -> Result<bool> {
        self.index_links
            .as_ref()
            .map_or(Ok(false), |links| links.matches(path))
    }

    /// Uses the current policy with a historical source root.
    pub(crate) fn with_reference_root(&self, root: PathBuf, mixed: bool) -> Self {
        let mut config = self.clone();
        config.reference_source_root = Some(std::mem::replace(&mut config.root, root.clone()));
        config.reference_mixed_selection = mixed;
        config.requested_root = Some(root);
        config.index_links = None;
        config
    }

    /// Keeps a previously selected scope when its historical features are explicitly omitted.
    pub(crate) fn retains_reference_suite(&self) -> bool {
        self.reference_source_root.is_some() && self.reference_mixed_selection
    }

    /// The original project root when analyzing a reference snapshot.
    pub(crate) fn reference_source_root(&self) -> Option<&Path> {
        self.reference_source_root.as_deref()
    }

    /// The requested analysis root spelling that canonicalized to the selected root.
    pub(crate) fn requested_root(&self) -> Option<&Path> {
        self.requested_root.as_deref()
    }

    /// Whether the operator explicitly selected the configuration source.
    pub(crate) fn has_explicit_config_file(&self) -> bool {
        self.explicit_config_file
    }

    /// The configuration section adapter `name` keeps: the keys it claims, as it applied them
    /// from the configuration source, or with none when no source set them. `None` for a name that
    /// claims no keys.
    pub fn adapter_config(&self, name: &str) -> Option<&crate::source_adapter::ConfigKeys> {
        self.frontend.get(name)
    }

    /// Loads framework, package, and standalone configuration beneath `root`, then applies
    /// `overrides` in precedence order.
    pub fn load(root: &Path, overrides: ConfigOverrides) -> Result<Self> {
        Self::load_with_adapters(root, overrides, AdapterRegistry::default())
    }

    /// Like [`Config::load`], routing definition sources, default excludes and framework
    /// detection through `adapters`.
    pub fn load_with_adapters(
        root: &Path,
        overrides: ConfigOverrides,
        adapters: AdapterRegistry,
    ) -> Result<Self> {
        Self::load_internal(
            root,
            overrides,
            CliConfigOverrides::default(),
            adapters,
            false,
        )
    }

    /// Like [`Config::load`], also applying CLI-only overrides after `overrides` and before
    /// validation.
    pub(crate) fn load_for_cli(
        root: &Path,
        overrides: ConfigOverrides,
        cli_overrides: CliConfigOverrides,
    ) -> Result<Self> {
        Self::load_internal(
            root,
            overrides,
            cli_overrides,
            AdapterRegistry::default(),
            true,
        )
    }

    /// Loads the configuration for `root` with the given overrides, resolving `root` to its
    /// canonical, platform-normalized form first.
    fn load_internal(
        root: &Path,
        overrides: ConfigOverrides,
        cli_overrides: CliConfigOverrides,
        adapters: AdapterRegistry,
        enable_mixed: bool,
    ) -> Result<Self> {
        let requested_root = root.to_owned();
        let root = canonical_platform_path(root).with_context(|| {
            format!(
                "cannot access target directory {}",
                requested_root.display()
            )
        })?;
        if !root.is_dir() {
            bail!("target {} is not a directory", root.display());
        }

        let package_path = root.join("package.json");
        let (package_config, package_json) = if candidate_exists(&package_path) {
            let text = Contained::new(&root, LINK_REMEDY).read_utf8(
                &package_path,
                "package configuration",
                MAX_CONFIG_INPUT_BYTES,
            )?;
            // serde_json's default recursion limit remains enabled for untrusted config input.
            let value = serde_json::from_str::<serde_json::Value>(&text)
                .with_context(|| format!("failed to parse {}", package_path.display()))?;
            let package = crate::source_adapter::reading_with(&adapters, || {
                serde_json::from_value::<PackageJson>(value.clone())
            })
            .with_context(|| format!("failed to parse {}", package_path.display()))?;
            (package.cuke_dedup, Some(value))
        } else {
            (None, None)
        };

        let explicit_config = overrides.config_file.as_ref().map(|path| {
            if path.is_absolute() {
                path.clone()
            } else {
                root.join(path)
            }
        });
        let mut config_warnings = Vec::new();
        let explicit_config_file = explicit_config.is_some();
        let (standalone_config, standalone_path) = if let Some(path) = explicit_config {
            let text = read_utf8(&path, CONFIG_KIND, MAX_CONFIG_INPUT_BYTES)?;
            (Some(parse_raw_config(&text, &path, &adapters)?), Some(path))
        } else {
            discover_config_file(&root, &adapters, &mut config_warnings)?
        };

        let package_config = if standalone_config.is_none() {
            package_config
        } else {
            None
        };
        let source_applies = package_config.is_some() || standalone_config.is_some();

        let has_explicit_features = overrides.features.is_some()
            || standalone_config
                .as_ref()
                .is_some_and(|config| config.features.is_some())
            || package_config
                .as_ref()
                .is_some_and(|config| config.features.is_some());
        let mut config = Self::defaults(root, adapters);
        config.explicit_config_file = explicit_config_file;
        config.config_warnings = config_warnings;
        config.requested_root = Some(requested_root);
        if !has_explicit_features {
            if enable_mixed {
                config.mixed_feature_selection = MixedFeatureSelection::Unproven;
            }
            match framework_registry::detect(&config.adapters, &config.root, package_json.as_ref())
            {
                Ok(Some(framework)) => {
                    if enable_mixed && framework.proves_ownership {
                        config.mixed_feature_selection = MixedFeatureSelection::Framework;
                    }
                    config.features = framework.patterns;
                    config.feature_pattern_origin = format!(
                        "{} configuration {}",
                        framework.framework,
                        framework
                            .source
                            .strip_prefix(&config.root)
                            .unwrap_or(&framework.source)
                            .display()
                    );
                    config.config_warnings.extend(framework.warnings);
                }
                Ok(None) => {}
                Err(error) if is_fatal_input_error(&error) => return Err(error),
                Err(error) => config.config_warnings.push(format!(
                    "could not inspect framework configuration ({error:#}); using built-in feature patterns"
                )),
            }
        }
        if let Some(raw) = package_config {
            let replaces_features = raw.features.is_some();
            config.apply_raw(raw, "package.json#cukeDedup")?;
            config.config_source = "package.json#cukeDedup".to_owned();
            if replaces_features {
                config.feature_pattern_origin = "package.json#cukeDedup".to_owned();
            }
        }
        if let Some(raw) = standalone_config {
            let replaces_features = raw.features.is_some();
            let source = standalone_path
                .as_ref()
                .map(|path| config_source_name(path, &config.root))
                .unwrap_or_else(|| ".cuke-dedup.json".to_owned());
            config.apply_raw(raw, &source)?;
            config.config_source = source;
            if replaces_features {
                config.feature_pattern_origin = config.config_source.clone();
            }
        }
        if !source_applies {
            // Every claiming adapter applies once: with no keys when no source sets any.
            let empty = AdapterKeys::default();
            config.frontend.apply(&config.adapters, empty)?;
        }
        let cli_replaces_features = overrides.features.is_some();
        config.apply_overrides(overrides);
        if let Some(value) = cli_overrides.require_definitions {
            config.require_definitions = value;
        }
        if let Some(value) = cli_overrides.fail_on_incomplete {
            config.fail_on_incomplete = value;
        }
        if let Some(value) = cli_overrides.fail_on_unparseable {
            config.fail_on_unparseable = value;
        }
        if let Some(value) = cli_overrides.max_candidate_comparisons {
            config.max_candidate_comparisons = value;
        }
        if let Some(value) = cli_overrides.max_structural_class_comparisons {
            config.max_structural_class_comparisons = value;
        }
        if cli_replaces_features {
            config.feature_pattern_origin = "--features".to_owned();
        }
        config.reporters = unique_reporters(&config.reporters);
        config.validate()?;
        Ok(config)
    }

    /// Built-in configuration for `root`: terminal reporter, default excludes, zero threshold, and
    /// the default severity for each rule.
    fn defaults(root: PathBuf, adapters: AdapterRegistry) -> Self {
        let rules = [
            (Rule::DuplicateMatcher, Severity::Error),
            (Rule::NormalizedMatcher, Severity::Error),
            (Rule::AmbiguousStep, Severity::Error),
            (Rule::OverlappingMatcher, Severity::Warning),
            (Rule::DuplicateHandler, Severity::Error),
            (Rule::NearDuplicateStep, Severity::Warning),
            (Rule::ParameterizationCandidate, Severity::Warning),
            (Rule::UnusedDefinition, Severity::Warning),
        ]
        .into_iter()
        .collect();
        Self {
            frontend: Default::default(),
            // `apply_overrides` always rebuilds the excludes from `adapters`.
            exclude: Vec::new(),
            adapters,
            root,
            reference_source_root: None,
            reference_mixed_selection: false,
            requested_root: None,
            definitions: Vec::new(),
            features: vec!["**/*.{feature,feature.md}".to_owned()],
            feature_pattern_origin: "built-in defaults".to_owned(),
            config_warnings: Vec::new(),
            config_source: "built-in defaults".to_owned(),
            exclude_defaults: true,
            include_hidden: false,
            reporters: vec![ReporterKind::Terminal],
            output: PathBuf::from("reports/cuke-dedup"),
            threshold: 0.0,
            near_duplicate_handler_similarity: 0.70,
            require_features: false,
            require_definitions: false,
            fail_on_incomplete: false,
            fail_on_unparseable: false,
            registrations: Vec::new(),
            assertion_modules: Vec::new(),
            parameter_types: BTreeMap::new(),
            max_candidate_comparisons: MAX_CANDIDATE_COMPARISONS,
            max_structural_class_comparisons: MAX_STRUCTURAL_CLASS_COMPARISONS,
            no_metrics: false,
            rules,
            suppressions: Vec::new(),
            custom_exclude: Vec::new(),
            output_from_project_config: false,
            explicit_config_file: false,
            mixed_feature_selection: MixedFeatureSelection::Disabled,
            mixed_candidate_allowance: None,
            #[cfg(test)]
            matcher_scan_bytes: None,
            #[cfg(test)]
            witness_limits: None,
            index_links: None,
        }
    }

    /// Replaces each field `raw` sets and merges its rule severities into the current map; fails on
    /// an unknown rule name or a frontend key conflict, naming `source` for the latter. A set
    /// `output` is marked for project-output containment checks.
    fn apply_raw(&mut self, raw: RawConfig, source: &str) -> Result<()> {
        self.frontend
            .apply(&self.adapters, raw.frontend)
            .with_context(|| format!("invalid configuration in {source}"))?;
        if let Some(value) = raw.definitions {
            self.definitions = value;
        }
        if let Some(value) = raw.features {
            self.features = value;
        }
        if let Some(value) = raw.exclude_defaults {
            self.exclude_defaults = value;
        }
        if let Some(value) = raw.include_hidden {
            self.include_hidden = value;
        }
        if let Some(value) = raw.exclude {
            self.custom_exclude = value;
        }
        self.rebuild_excludes();
        if let Some(value) = raw.reporters {
            self.reporters = value;
        }
        if let Some(value) = raw.output {
            self.output = value;
            self.output_from_project_config = true;
        }
        if let Some(value) = raw.threshold {
            self.threshold = value;
        }
        if let Some(value) = raw.near_duplicate_handler_similarity {
            self.near_duplicate_handler_similarity = value;
        }
        if let Some(value) = raw.require_features {
            self.require_features = value;
        }
        if let Some(value) = raw.require_definitions {
            self.require_definitions = value;
        }
        if let Some(value) = raw.fail_on_incomplete {
            self.fail_on_incomplete = value;
        }
        if let Some(value) = raw.fail_on_unparseable {
            self.fail_on_unparseable = value;
        }
        if let Some(value) = raw.registrations {
            self.registrations = value;
        }
        if let Some(value) = raw.assertion_modules {
            self.assertion_modules = value;
        }
        if let Some(value) = raw.parameter_types {
            self.parameter_types = value;
        }
        if let Some(value) = raw.max_candidate_comparisons {
            self.max_candidate_comparisons = value;
        }
        if let Some(value) = raw.max_structural_class_comparisons {
            self.max_structural_class_comparisons = value;
        }
        if let Some(value) = raw.no_metrics {
            self.no_metrics = value;
        }
        if let Some(value) = raw.rules {
            for (name, severity) in value {
                let rule = name.parse::<Rule>().map_err(anyhow::Error::msg)?;
                self.rules.insert(rule, severity);
            }
        }
        if let Some(value) = raw.suppressions {
            self.suppressions = value;
        }
        Ok(())
    }

    /// Replaces each field `overrides` sets and merges its rule severities; an `output` override
    /// clears the project-output containment check. `config_file` is not read here.
    fn apply_overrides(&mut self, overrides: ConfigOverrides) {
        if let Some(value) = overrides.definitions {
            self.definitions = value;
        }
        if let Some(value) = overrides.features {
            self.features = value;
        }
        if let Some(value) = overrides.exclude_defaults {
            self.exclude_defaults = value;
        }
        if let Some(value) = overrides.include_hidden {
            self.include_hidden = value;
        }
        if let Some(value) = overrides.exclude {
            self.custom_exclude = value;
        }
        self.rebuild_excludes();
        if let Some(value) = overrides.reporters {
            self.reporters = value;
        }
        if let Some(value) = overrides.output {
            self.output = value;
            self.output_from_project_config = false;
        }
        if let Some(value) = overrides.threshold {
            self.threshold = value;
        }
        if let Some(value) = overrides.require_features {
            self.require_features = value;
        }
        if let Some(value) = overrides.no_metrics {
            self.no_metrics = value;
        }
        self.rules.extend(overrides.rules);
    }

    /// The source adapters this configuration routes definition sources to.
    pub fn adapters(&self) -> &AdapterRegistry {
        &self.adapters
    }

    /// Recomputes `exclude` as the default globs, when enabled, followed by the custom globs.
    fn rebuild_excludes(&mut self) {
        self.exclude.clear();
        if self.exclude_defaults {
            self.exclude.extend(default_excludes(&self.adapters));
        }
        self.exclude.extend(self.custom_exclude.iter().cloned());
    }

    /// Rejects invalid settings: no reporter, terminal with jsonl, out-of-range threshold or
    /// similarity, bad parameter types, assertion modules, registrations or analysis limits, a
    /// project-config output outside the root, and suppressions without a valid selector or reason.
    fn validate(&self) -> Result<()> {
        if self.reporters.is_empty() {
            bail!("at least one reporter must be configured");
        }
        if self.reporters.contains(&ReporterKind::Terminal)
            && self.reporters.contains(&ReporterKind::Jsonl)
        {
            bail!("terminal and jsonl reporters cannot share stdout; select only one of them");
        }
        if !self.threshold.is_finite() || !(0.0..=100.0).contains(&self.threshold) {
            bail!("threshold must be a finite percentage from 0 through 100");
        }
        // A range check also rejects NaN (`contains` is false for it); config files cannot express a
        // non-finite value, so no separate `is_finite` guard is reachable here.
        if !(0.5..=1.0).contains(&self.near_duplicate_handler_similarity) {
            bail!("nearDuplicateHandlerSimilarity must be a value from 0.5 through 1.0");
        }
        for (name, pattern) in &self.parameter_types {
            if name.is_empty() || name.contains(['{', '}']) {
                bail!("parameter type `{name}` must not be empty or contain braces");
            }
            crate::resource_limits::compile_regex(pattern).with_context(|| {
                format!("invalid regular expression for parameter type `{name}`")
            })?;
        }
        for module in &self.assertion_modules {
            // A specifier is matched exactly against the import text, so surrounding whitespace or
            // an empty entry would silently never match and quietly disable the setting.
            if module.is_empty() || module.trim() != module {
                bail!("assertion module `{module}` must be a module specifier without surrounding whitespace");
            }
        }
        for name in &self.registrations {
            self.adapters.validate_registration(name)?;
        }
        self.validate_analysis_limits()?;
        if self.output_from_project_config {
            validate_project_output(&self.root, &self.output)?;
        }
        for suppression in &self.suppressions {
            if suppression.reason.trim().is_empty() {
                bail!(
                    "suppression for {} must include a non-empty reason",
                    suppression.rule
                );
            }
            if suppression.reason.chars().count() > MAX_SUPPRESSION_REASON_CHARS {
                bail!(
                    "suppression reason for {} exceeds the {}-character limit",
                    suppression.rule,
                    MAX_SUPPRESSION_REASON_CHARS
                );
            }
            if suppression.path.is_none() && suppression.matcher.is_none() {
                bail!(
                    "suppression for {} must select a path or matcher",
                    suppression.rule
                );
            }
            if let Some(pattern) = &suppression.path {
                Glob::new(pattern).with_context(|| {
                    format!(
                        "invalid suppression path glob `{pattern}` for {}",
                        suppression.rule
                    )
                })?;
            }
        }
        Ok(())
    }

    /// Requires both comparison budgets to be nonzero and within their hard safety limits.
    pub(crate) fn validate_analysis_limits(&self) -> Result<()> {
        if self.max_candidate_comparisons == 0 {
            bail!("maxCandidateComparisons must be greater than zero");
        }
        if self.max_candidate_comparisons > MAX_CANDIDATE_COMPARISONS {
            bail!(
                "maxCandidateComparisons must not exceed the hard safety limit of {MAX_CANDIDATE_COMPARISONS}"
            );
        }
        if self.max_structural_class_comparisons == 0 {
            bail!("maxStructuralClassComparisons must be greater than zero");
        }
        if self.max_structural_class_comparisons > MAX_STRUCTURAL_CLASS_COMPARISONS {
            bail!(
                "maxStructuralClassComparisons must not exceed the hard safety limit of {MAX_STRUCTURAL_CLASS_COMPARISONS}"
            );
        }
        Ok(())
    }

    /// Reports whether the CLI is analyzing independent conventional and configured suites.
    pub(crate) fn mixed_analysis(&self) -> bool {
        self.mixed_candidate_allowance.is_some()
    }

    /// Returns the remaining combined comparison budget for this suite.
    pub(crate) fn candidate_allowance(&self) -> usize {
        self.mixed_candidate_allowance
            .unwrap_or(self.max_candidate_comparisons)
    }

    /// Divides independent safety allowances across the two mixed scopes.
    pub(crate) fn analysis_allowance(&self, limit: usize) -> usize {
        if self.mixed_analysis() {
            limit / 2
        } else {
            limit
        }
    }

    /// The corresponding share for counters that use 64-bit work units.
    pub(crate) fn analysis_work_allowance(&self, limit: u64) -> u64 {
        if self.mixed_analysis() {
            limit / 2
        } else {
            limit
        }
    }

    /// Returns the configured severity for `rule`, defaulting to [`Severity::Off`].
    pub fn severity(&self, rule: Rule) -> Severity {
        self.rules.get(&rule).copied().unwrap_or(Severity::Off)
    }

    /// Resolves a report filename against the configured output directory.
    pub fn output_path(&self, filename: &str) -> PathBuf {
        if self.output.is_absolute() {
            self.output.join(filename)
        } else {
            self.root.join(&self.output).join(filename)
        }
    }
}

/// Rejects a project-config `output` that is absolute, has a root, prefix or `..` component, or
/// whose nearest existing ancestor canonicalizes outside `root`.
fn validate_project_output(root: &Path, output: &Path) -> Result<()> {
    if output.is_absolute()
        || output.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!(
            "project configuration output `{}` must stay beneath the analyzed root; use --output for an operator-controlled path",
            output.display()
        );
    }

    let candidate = root.join(output);
    let mut existing_ancestor = candidate.as_path();
    while !existing_ancestor.exists() {
        existing_ancestor = existing_ancestor.parent().ok_or_else(|| {
            anyhow::anyhow!(
                "could not resolve project configuration output `{}`",
                output.display()
            )
        })?;
    }
    let canonical_ancestor =
        normalize_platform_path(existing_ancestor.canonicalize().with_context(|| {
            format!(
                "failed to validate project configuration output {}",
                candidate.display()
            )
        })?);
    if !canonical_ancestor.starts_with(root) {
        bail!(
            "project configuration output `{}` resolves outside the analyzed root; use --output for an operator-controlled path",
            output.display()
        );
    }
    Ok(())
}

/// `path` without the Windows verbatim prefix, so it compares with `Config::root` and strips to
/// a relative display path; unchanged on other platforms.
pub(crate) fn normalize_platform_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(plain) = strip_verbatim_prefix(&path) {
            return plain;
        }
    }
    path
}

/// `path` without its `\\?\X:` or `\\?\UNC\server\share` verbatim prefix, rebuilt from its
/// components without any `OsStr` to `str` conversion. `None` keeps the verbatim form.
#[cfg(windows)]
fn strip_verbatim_prefix(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsStr;
    use std::path::Prefix;
    let mut components = path.components();
    let prefix = match components.next() {
        Some(Component::Prefix(prefix)) => prefix,
        _ => return None, // fail-closed: a path without a prefix has nothing to strip
    };
    let drive;
    let (lead, head) = match prefix.kind() {
        Prefix::VerbatimDisk(letter) => {
            drive = format!("{}:", char::from(letter));
            ("", vec![OsStr::new(&drive)])
        }
        Prefix::VerbatimUNC(server, share) => (r"\\", vec![server, share]),
        _ => return None, // fail-closed: device, volume and non-verbatim prefixes keep their form
    };
    let rest: Vec<_> = components.collect();
    let suffix_len = path.as_os_str().len() - prefix.as_os_str().len();
    plain_verbatim_path(lead, &head, &rest, suffix_len)
}

/// The plain form `lead` + `head` + `\` + the `Normal` names of `rest` when it names the same
/// file: every name passes `plain_name`, and its length equals the head plus `suffix_len` (the
/// verbatim length after the prefix), which holds only when `rest` is one root followed by
/// `\`-separated names, so no `.`, `..`, empty or trailing component was dropped. An empty suffix
/// is a UNC share root (`\\server\share`); a drive has none, since plain `C:` names its current
/// directory. Length is not
/// limited: std re-adds the verbatim prefix to long paths, and a limit would leave a long path
/// verbatim under a plain `Config::root`, failing containment. `None` keeps the verbatim form.
#[cfg(any(windows, test))]
fn plain_verbatim_path(
    lead: &str,
    head: &[&std::ffi::OsStr],
    rest: &[Component<'_>],
    suffix_len: usize,
) -> Option<PathBuf> {
    let names: Vec<_> = rest
        .iter()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(*name),
            _ => None, // fail-closed: the length check rejects any dropped component but the root
        })
        .collect();
    let mut plain = std::ffi::OsString::from(lead);
    plain.push(join_with_separator(head));
    let head_len = plain.len();
    if suffix_len > 0 {
        plain.push(r"\");
        plain.push(join_with_separator(&names));
    }
    (plain.len() == head_len + suffix_len
        && (suffix_len > 0 || !lead.is_empty())
        && head.iter().all(|name| plain_name(name))
        && names
            .iter()
            .all(|name| plain_name(name) && plain_chars(name)))
    .then(|| plain.into())
}

/// `parts` joined with `\`, built without the unstable `OsStr` slice `join`.
#[cfg(any(windows, test))]
fn join_with_separator(parts: &[&std::ffi::OsStr]) -> std::ffi::OsString {
    let mut joined = std::ffi::OsString::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            joined.push(r"\");
        }
        joined.push(part);
    }
    joined
}

/// Whether `name` holds no character Win32 rejects or reinterprets: the reserved `<>:"|?*`
/// (`:` starts a stream name) and control characters below U+0020. Checked on the `names` only;
/// the head is a drive or server name the verbatim form already validated.
#[cfg(any(windows, test))]
pub(crate) fn plain_chars(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes()
        .iter()
        .all(|&byte| byte >= 0x20 && !br#"<>:"|?*"#.contains(&byte))
}

/// Whether Win32 keeps `name` unchanged in a plain path: not a DOS device name (superscript
/// aliases and console handles included), no trailing dot or space, no `/`. Device checks run on
/// the encoded bytes, so names that are not valid Unicode are checked too; `plain_chars` covers
/// the remaining characters.
#[cfg(any(windows, test))]
pub(crate) fn plain_name(name: &std::ffi::OsStr) -> bool {
    file_component_name(name, false)
}

/// Checks a single Windows file component under ordinary or extended-length path semantics.
#[cfg(any(windows, test))]
pub(crate) fn file_component_name(name: &std::ffi::OsStr, verbatim: bool) -> bool {
    // Reserved names from "Naming Files, Paths, and Namespaces", and the console handles from
    // "CreateFileW".
    const RESERVED: [&[u8]; 32] = [
        b"CON",
        b"CONIN$",
        b"CONOUT$",
        b"PRN",
        b"AUX",
        b"NUL",
        b"COM0",
        b"COM1",
        b"COM2",
        b"COM3",
        b"COM4",
        b"COM5",
        b"COM6",
        b"COM7",
        b"COM8",
        b"COM9",
        "COM¹".as_bytes(),
        "COM²".as_bytes(),
        "COM³".as_bytes(),
        b"LPT0",
        b"LPT1",
        b"LPT2",
        b"LPT3",
        b"LPT4",
        b"LPT5",
        b"LPT6",
        b"LPT7",
        b"LPT8",
        b"LPT9",
        "LPT¹".as_bytes(),
        "LPT²".as_bytes(),
        "LPT³".as_bytes(),
    ];
    let bytes = name.as_encoded_bytes();
    let stem = bytes
        .split(|&byte| byte == b'.')
        .next()
        .unwrap_or_default()
        .trim_ascii_end();
    let device = RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved));
    (verbatim || (!bytes.ends_with(b".") && !bytes.ends_with(b" ")))
        && !bytes.contains(&b'/')
        && !device
}

/// `path` canonicalized and normalized like `Config::root`, so paths reached through the
/// filesystem compare with, and strip to relative paths under, the analysis root on every platform.
pub(crate) fn canonical_platform_path(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize().map(normalize_platform_path)
}

/// The diagnostic name of a standalone configuration file.
const CONFIG_KIND: &str = "CukeDedup configuration";

/// Parses standalone config text read from `path`, with `adapters` claiming their keys; unknown
/// keys fail.
fn parse_raw_config(text: &str, path: &Path, adapters: &AdapterRegistry) -> Result<RawConfig> {
    // serde_json's default recursion limit remains enabled for untrusted config input.
    crate::source_adapter::reading_with(adapters, || serde_json::from_str::<RawConfig>(text))
        .with_context(|| format!("failed to parse {}", path.display()))
}

/// Returns the first candidate config file under `root` that parses. A parse or read failure is
/// pushed to `warnings` and the next candidate is tried, except fatal input errors, which stop
/// discovery without trying later candidates.
fn discover_config_file(
    root: &Path,
    adapters: &AdapterRegistry,
    warnings: &mut Vec<String>,
) -> Result<(Option<RawConfig>, Option<PathBuf>)> {
    const CANDIDATES: [&str; 4] = [
        ".cuke-dedup.json",
        ".config/cuke-dedup.json",
        ".config/.cuke-dedup.json",
        "cuke-dedup.config.json",
    ];
    for candidate in CANDIDATES {
        let path = root.join(candidate);
        if !candidate_exists(&path) {
            continue;
        }
        let read = Contained::new(root, CONFIG_REMEDY)
            .read_utf8(&path, CONFIG_KIND, MAX_CONFIG_INPUT_BYTES)
            .and_then(|text| parse_raw_config(&text, &path, adapters));
        match read {
            Ok(config) => return Ok((Some(config), Some(path))),
            Err(error) if is_fatal_input_error(&error) => return Err(error),
            Err(error) => warnings.push(format!(
                "could not load auto-discovered config {} ({error:#}); trying the next configuration source",
                path.display()
            )),
        }
    }
    Ok((None, None))
}

/// `path` relative to `root` when beneath it, otherwise as given, with `\` replaced by `/`.
fn config_source_name(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests;
