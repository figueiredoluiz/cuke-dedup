//! Framework descriptor contract: static feature-path discovery from framework configuration.
//!
//! A descriptor names a framework and discovers its feature patterns; adapters attach descriptors
//! to their framework contracts, whose order decides precedence. Cucumber configuration reading
//! lives here because its JSON and YAML forms are language-neutral; the adapter whose contract
//! uses it passes the [`ScriptConfigReader`]s for its scripted forms.

use crate::contained_read::input::InputRoots;
use crate::contained_read::{candidate_exists, Contained, LINK_REMEDY};
use crate::resource_limits::MAX_CONFIG_INPUT_BYTES;
use anyhow::{Context, Result};
use serde_json::Value as JsonValue;
use std::path::{Path, PathBuf};
use yaml_serde::Value as YamlValue;

mod native;

const CUCUMBER_STEM: &str = "cucumber";
type StructuredPaths = fn(&str) -> Result<(LiteralProperty, bool)>;
const CUCUMBER_STRUCTURED_CONFIGS: [(&str, StructuredPaths); 3] = [
    ("cucumber.json", cucumber_json_paths),
    ("cucumber.yaml", cucumber_yaml_paths),
    ("cucumber.yml", cucumber_yaml_paths),
];
pub(crate) const CUCUMBER_DEFAULT: &str = "features/**/*.{feature,feature.md}";
const CUCUMBER_EXTENSIONS: &str = "{feature,feature.md}";

/// The discovery match `detect` returns: a descriptor's name with the features it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrameworkFeatures {
    pub(crate) patterns: Vec<String>,
    pub(crate) source: PathBuf,
    pub(crate) framework: &'static str,
    pub(crate) warnings: Vec<String>,
    pub(crate) proves_ownership: bool,
}

/// Feature patterns one configuration file, or other project evidence, yields: the glob patterns
/// relative to the project root, the file they came from, and warnings shown with the
/// configuration. Discovery normalizes each pattern as it does Cucumber `paths`: `\` becomes
/// `/`, a leading `./` and trailing `:<line>` suffixes are dropped, a directory expands to a glob
/// over feature files, and a negated (`!`) pattern is dropped with a warning. A path that exists
/// under the root is a file or a directory as it is on disk; a missing path is a directory when it
/// ends in `/` or has no extension. Empty patterns select no feature files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredFeatures {
    pub(crate) patterns: Vec<String>,
    pub(crate) source: PathBuf,
    pub(crate) warnings: Vec<String>,
    literal_default_paths: bool,
    native_literals: bool,
}

impl DiscoveredFeatures {
    /// Feature `patterns` read from `source`, with no warnings.
    pub fn new(patterns: Vec<String>, source: PathBuf) -> Self {
        Self {
            patterns,
            source,
            warnings: Vec::new(),
            literal_default_paths: false,
            native_literals: false,
        }
    }

    /// These features with `warnings` added, such as a dynamic value replaced by a default.
    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings.extend(warnings);
        self
    }

    /// The feature patterns, as the descriptor returned them.
    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// The file the patterns came from.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// The warnings shown with the configuration.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

/// What a descriptor may inspect: the project root and its parsed `package.json`.
#[derive(Clone, Copy)]
pub struct DiscoveryInput<'a> {
    pub(crate) root: &'a Path,
    pub(crate) package: Option<&'a JsonValue>,
}

impl<'a> DiscoveryInput<'a> {
    /// The input discovery passes for `root` and its parsed `package.json`.
    pub fn new(root: &'a Path, package: Option<&'a JsonValue>) -> Self {
        Self { root, package }
    }

    /// The project root.
    pub fn root(&self) -> &'a Path {
        self.root
    }

    /// The root `package.json`, or `None` when it is absent.
    pub fn package(&self) -> Option<&'a JsonValue> {
        self.package
    }

    /// Whether `package.json` lists `name` under `dependencies`, `devDependencies` or
    /// `peerDependencies`.
    pub fn has_dependency(&self, name: &str) -> bool {
        package_has_dependency(self.package, name)
    }

    /// Reads a configuration file under the shared configuration input limit. An oversized file,
    /// or one that does not resolve to a regular file under the project root, fails configuration
    /// loading instead of becoming a warning; nothing is read from a refused file.
    pub fn read(&self, path: &Path) -> Result<String> {
        read_framework_file(self.root, path)
    }
}

/// Static discovery contract for one framework. `discover` returns the feature patterns of the
/// first matching configuration file, or of other project evidence such as a `package.json`
/// dependency (with that file as `source`), `Ok(None)` when the framework does not apply to the
/// project, or an error when an existing configuration file could not be inspected. Errors
/// propagate; they are never treated as a non-match. Configuration is only ever parsed
/// statically, never imported or executed.
pub struct FrameworkDescriptor {
    pub(crate) name: &'static str,
    pub(crate) discover: FeatureDiscovery,
    pub(crate) normalize: bool,
}

/// A descriptor's discovery function.
pub type FeatureDiscovery = fn(&DiscoveryInput<'_>) -> Result<Option<DiscoveredFeatures>>;

impl FrameworkDescriptor {
    /// A descriptor reported as `name` in the feature-pattern origin, discovering with `discover`.
    /// Its patterns are normalized as described on [`DiscoveredFeatures`].
    pub const fn new(name: &'static str, discover: FeatureDiscovery) -> Self {
        Self {
            name,
            discover,
            normalize: true,
        }
    }

    /// A descriptor whose patterns lose only a leading `./`, for frameworks whose own path rules
    /// differ from Cucumber `paths`.
    pub const fn verbatim(name: &'static str, discover: FeatureDiscovery) -> Self {
        Self {
            name,
            discover,
            normalize: false,
        }
    }
}

/// A language adapter's static reader for scripted configuration files.
pub(crate) struct ScriptConfigReader {
    /// File extensions the reader parses, in discovery order.
    pub(crate) extensions: &'static [&'static str],
    /// Reads `property` from the default-profile object, else the first object defining it.
    pub(crate) read_property: fn(&str, &str, &str) -> Result<LiteralProperty>,
}

/// Classification of a configuration value: absent, not statically known, or literal strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiteralProperty {
    Missing,
    Dynamic,
    Strings(Vec<String>),
}

/// Returns the first descriptor match in the given order, propagating configuration errors.
pub(crate) fn detect<'d>(
    descriptors: impl IntoIterator<Item = &'d FrameworkDescriptor>,
    input: &DiscoveryInput<'_>,
) -> Result<Option<FrameworkFeatures>> {
    for descriptor in descriptors {
        if let Some(found) = (descriptor.discover)(input)? {
            let mut warnings = found.warnings;
            let patterns = if descriptor.normalize {
                found
                    .patterns
                    .iter()
                    .filter_map(|pattern| {
                        expand_path(
                            input.root,
                            pattern,
                            CUCUMBER_EXTENSIONS,
                            found.native_literals,
                            &mut warnings,
                        )
                    })
                    .collect()
            } else {
                found
                    .patterns
                    .iter()
                    .map(|pattern| root_relative(pattern))
                    .collect()
            };
            let proves_ownership = found.literal_default_paths && warnings.is_empty();
            return Ok(Some(FrameworkFeatures {
                patterns,
                source: found.source,
                framework: descriptor.name,
                warnings,
                proves_ownership,
            }));
        }
    }
    Ok(None)
}

/// Uses the first Cucumber configuration: structured files, then each extension of `script_readers`
/// in order.
pub(crate) fn cucumber_discovery(
    input: &DiscoveryInput<'_>,
    script_readers: &[ScriptConfigReader],
) -> Result<Option<DiscoveredFeatures>> {
    for (name, parse) in CUCUMBER_STRUCTURED_CONFIGS {
        let path = input.root.join(name);
        if candidate_exists(&path) {
            let context = || format!("failed to parse framework config {}", path.display());
            let read = |text: &str, _: &str| parse(text).with_context(context);
            return cucumber_config(input.root, &path, read).map(Some);
        }
    }
    for reader in script_readers {
        for extension in reader.extensions {
            let path = input.root.join(format!("{CUCUMBER_STEM}.{extension}"));
            if candidate_exists(&path) {
                let read = |text: &str, extension: &str| {
                    let paths = (reader.read_property)(text, extension, "paths")?;
                    Ok((paths, false))
                };
                return cucumber_config(input.root, &path, read).map(Some);
            }
        }
    }
    Ok(None)
}

/// Inspects a provider's configuration files in listed order and returns the first recognized
/// one. A file that yields no recognized configuration is a non-match, so the next filename is
/// tried; an existing file that fails to parse aborts discovery with the error.
pub(crate) fn first_matching_config(
    root: &Path,
    configs: &[&str],
    probe: impl Fn(&Path) -> Result<Option<DiscoveredFeatures>>,
) -> Result<Option<DiscoveredFeatures>> {
    for name in configs {
        let path = root.join(name);
        if !candidate_exists(&path) {
            continue;
        }
        if let Some(features) = probe(&path)? {
            return Ok(Some(features));
        }
    }
    Ok(None)
}

/// Reads a framework configuration file contained in `root` under the shared input limit.
fn read_framework_file(root: &Path, path: &Path) -> Result<String> {
    Contained::new(root, LINK_REMEDY).read_utf8(
        path,
        "framework configuration",
        MAX_CONFIG_INPUT_BYTES,
    )
}

/// Reads a configuration file contained in `root` under the shared input limit, returning its
/// text and extension.
pub(crate) fn read_config<'a>(root: &Path, path: &'a Path) -> Result<(String, &'a str)> {
    let text = read_framework_file(root, path)?;
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    Ok((text, extension))
}

/// Reports whether the package declares any supplied name in a supported dependency section.
pub(crate) fn package_has_any_dependency(package: Option<&JsonValue>, names: &[&str]) -> bool {
    names
        .iter()
        .any(|name| package_has_dependency(package, name))
}

/// Reads Cucumber paths with the file's format reader, warning before using defaults for dynamic
/// values. Literal paths are returned as written; `detect` normalizes them.
fn cucumber_config(
    root: &Path,
    path: &Path,
    read_paths: impl FnOnce(&str, &str) -> Result<(LiteralProperty, bool)>,
) -> Result<DiscoveredFeatures> {
    let (text, extension) = read_config(root, path)?;
    let (paths, default_array) = read_paths(&text, extension)?;
    let literal_default_paths = default_array
        && matches!(&paths, LiteralProperty::Strings(values) if !values.is_empty()
            && values.iter().all(|value| ownership_path(root, value)));
    let mut warnings = Vec::new();
    let patterns = match paths {
        LiteralProperty::Missing => vec![CUCUMBER_DEFAULT.to_owned()],
        LiteralProperty::Strings(paths) => paths,
        LiteralProperty::Dynamic => {
            warnings.push(format!(
                "{} uses dynamic Cucumber paths; falling back to Cucumber's default `{CUCUMBER_DEFAULT}`",
                path.display()
            ));
            vec![CUCUMBER_DEFAULT.to_owned()]
        }
    };
    Ok(DiscoveredFeatures {
        patterns,
        source: path.to_path_buf(),
        warnings,
        literal_default_paths,
        native_literals: true,
    })
}

/// Restricts exclusive ownership proof to project-relative literals and common recursive feature
/// globs. Other path expressions still go through ordinary feature discovery.
fn ownership_path(root: &Path, value: &str) -> bool {
    let relative = root_relative(value);
    let path = relative.trim_end_matches('/');
    if value.trim() != value || Path::new(path).has_root() {
        return false;
    }
    let (parents, name) = path.rsplit_once('/').unwrap_or(("", path));
    let recursive = parents == "**" || parents.ends_with("/**");
    let parents = if parents == "**" {
        ""
    } else {
        parents.strip_suffix("/**").unwrap_or(parents)
    };
    if !parents.is_empty() && !parents.split('/').all(literal_path_component) {
        return false;
    }
    if recursive {
        return matches!(
            name,
            "*.feature" | "*.feature.md" | "*.{feature,feature.md}"
        );
    }
    // Cucumber expands extensionless selections as directories. A dotted directory is not
    // equivalent to a Cucumber path expanded by our general discovery.
    literal_path_component(name)
        && (!name.contains('.')
            || ((name.ends_with(".feature") || name.ends_with(".feature.md"))
                && matches!(
                    InputRoots::new(root, &[]).checked_directory(&root.join(path)),
                    Ok(None)
                )))
}

/// A component with no glob, rerun-list, line-suffix, or platform-specific syntax.
fn literal_path_component(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// Drops initially blank inputs and negated paths, normalizes prefixes and numeric line suffixes, and
/// expands directories into globs over `extension`. A path that exists under `root` is a directory
/// or a file as it is on disk; a missing one is a directory when it ends in `/` or has no extension.
pub(crate) fn framework_pattern(
    root: &Path,
    value: &str,
    extension: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
    expand_path(root, value, extension, false, warnings)
}

/// Normalizes lexical Cucumber path forms without interpreting filesystem spelling.
fn normalized_path(value: &str, warnings: &mut Vec<String>) -> Option<String> {
    let mut value = value.trim().replace('\\', "/");
    if value.is_empty() {
        return None;
    }
    value = root_relative(&value);
    if value.is_empty() {
        value = ".".to_owned();
    }
    if value.starts_with('!') {
        warnings.push(format!(
            "negated framework path `{value}` is not a discovery input; use `exclude` in .cuke-dedup.json"
        ));
        return None;
    }
    while let Some((path, _)) = value
        .rsplit_once(':')
        .filter(|(_, line)| line.bytes().all(|byte| byte.is_ascii_digit()))
    {
        value = path.to_owned();
    }
    Some(value)
}

/// Leaves wildcards untouched. A rejected literal follows exactly the missing-path rule.
fn expand_path(
    root: &Path,
    value: &str,
    extension: &str,
    native_spelling: bool,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let value = normalized_path(value, warnings)?;
    if is_glob(&value) {
        return Some(value);
    }
    let target = native::lookup(root, &value, warnings);
    let file = match &target {
        Ok(Some(native::Target::File(_))) => true,
        Ok(Some(native::Target::Directory(_))) => false,
        Ok(None) | Err(_) => !value.ends_with('/') && has_extension(&value),
    };
    let value = native::selection(root, value, target, native_spelling, warnings);
    Some(if file {
        value
    } else {
        directory_pattern(&value, extension)
    })
}

/// Drops leading `./` segments, which discovery's root-relative matching never sees.
fn root_relative(value: &str) -> String {
    let mut value = value;
    while let Some(stripped) = value.strip_prefix("./") {
        value = stripped;
    }
    value.to_owned()
}

/// Appends a recursive glob for the requested extension, treating empty and dot paths as the current directory.
pub(crate) fn directory_pattern(path: &str, extension: &str) -> String {
    let path = path.trim_end_matches('/');
    if path.is_empty() || path == "." {
        format!("**/*.{extension}")
    } else {
        format!("{path}/**/*.{extension}")
    }
}

/// Reports whether a path contains any of the supported glob-opening characters.
fn is_glob(value: &str) -> bool {
    value
        .bytes()
        .any(|byte| matches!(byte, b'*' | b'?' | b'[' | b'{'))
}

/// Reports whether the final path component has an extension.
fn has_extension(value: &str) -> bool {
    Path::new(value).extension().is_some()
}

/// Checks dependencies, devDependencies, and peerDependencies for the requested package name.
fn package_has_dependency(package: Option<&JsonValue>, dependency: &str) -> bool {
    package.is_some_and(|package| {
        ["dependencies", "devDependencies", "peerDependencies"]
            .into_iter()
            .any(|key| {
                package
                    .get(key)
                    .and_then(JsonValue::as_object)
                    .is_some_and(|map| map.contains_key(dependency))
            })
    })
}

/// Parses JSON and classifies paths from the default profile when present, otherwise from the root.
fn cucumber_json_paths(text: &str) -> Result<(LiteralProperty, bool)> {
    let root: JsonValue = serde_json::from_str(text)?;
    let default = root.get("default");
    let paths = default.unwrap_or(&root).get("paths");
    Ok((
        json_strings(paths),
        default.is_some() && paths.is_some_and(JsonValue::is_array),
    ))
}

/// Classifies an absent JSON value, a literal string or all-string array, or an unsupported dynamic value.
fn json_strings(value: Option<&JsonValue>) -> LiteralProperty {
    match value {
        None => LiteralProperty::Missing,
        Some(JsonValue::String(value)) => LiteralProperty::Strings(vec![value.clone()]),
        Some(JsonValue::Array(values)) if values.iter().all(JsonValue::is_string) => {
            LiteralProperty::Strings(
                values
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .map(ToOwned::to_owned)
                    .collect(),
            )
        }
        Some(_) => LiteralProperty::Dynamic,
    }
}

/// Parses YAML and classifies paths from the default profile when present, otherwise from the root.
fn cucumber_yaml_paths(text: &str) -> Result<(LiteralProperty, bool)> {
    let root: YamlValue = yaml_serde::from_str(text)?;
    let default_key = YamlValue::String("default".to_owned());
    let paths_key = YamlValue::String("paths".to_owned());
    let default = root.get(&default_key);
    let paths = default.unwrap_or(&root).get(&paths_key);
    let property = match paths {
        None => LiteralProperty::Missing,
        Some(YamlValue::String(value)) => LiteralProperty::Strings(vec![value.clone()]),
        Some(YamlValue::Sequence(values))
            if values
                .iter()
                .all(|value| matches!(value, YamlValue::String(_))) =>
        {
            LiteralProperty::Strings(
                values
                    .iter()
                    .filter_map(YamlValue::as_str)
                    .map(ToOwned::to_owned)
                    .collect(),
            )
        }
        Some(_) => LiteralProperty::Dynamic,
    };
    Ok((
        property,
        default.is_some() && matches!(paths, Some(YamlValue::Sequence(_))),
    ))
}

#[cfg(test)]
mod tests;
