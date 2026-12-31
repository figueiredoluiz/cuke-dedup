# Embedding with an adapter registry

Use `Config::load_with_adapters` to carry a caller registry through configuration and discovery. This guide follows the API in this checkout; use a matching dependency when building your host application. The [crate API reference](../src/lib.rs) describes compatibility and registry-scoped entry points.

For development against a neighbouring checkout, add this dependency to the host's `Cargo.toml`, adjusting the path:

```toml
[dependencies]
cuke-dedup = { path = "../cuke-dedup" }
```

## Select sources through your registry

This program retains the built-in registrations and adds `.rbx` as another suffix for the existing Ruby adapter. Those files use Ruby syntax and semantics. Copying the registration preserves its session hooks; changing its suffix keeps the same adapter identity.

```rust
use cuke_dedup::{
    config::{Config, ConfigOverrides},
    discovery,
    source_adapter::AdapterRegistry,
};
use std::{error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let directory = std::env::args_os()
        .nth(1)
        .ok_or("expected a project directory")?;
    let builtin = AdapterRegistry::builtin();
    let mut alias = *builtin
        .registrations()
        .iter()
        .find(|entry| entry.suffix == ".rb")
        .ok_or("Ruby registration is unavailable")?;
    alias.suffix = ".rbx";
    let adapters = AdapterRegistry::new(
        builtin.registrations().iter().copied().chain([alias]),
    )?;
    let overrides = ConfigOverrides {
        definitions: Some(vec!["**/*.rbx".into()]),
        features: Some(vec!["**/*.feature".into()]),
        ..ConfigOverrides::default()
    };
    let config = Config::load_with_adapters(Path::new(&directory), overrides, adapters)?;
    let files = discovery::discover(&config)?;
    if !files.errors.is_empty() {
        return Err(files.errors.join("\n").into());
    }
    println!(
        "definition sources={}; feature files={}",
        files.definitions.len(), files.features.len()
    );
    Ok(())
}
```

Run the program with the project directory as its argument. A project containing `steps.rbx` and `example.feature` selects one definition source and one feature file. This example stops at discovery; also surface unmatched patterns and dependency gaps when deciding whether your host has the intended inputs.

To add your own adapter, construct its `SourceAdapterRegistration` and include it in `AdapterRegistry::new`. Register a stateful adapter with `SourceAdapterRegistration::with_session`. Duplicate suffixes, language owners and other registry conflicts return an error; remove a conflicting registration explicitly when replacing it. Caller registrations affect your embedding process, rather than installing an adapter into the CLI binary.

## Continue through extraction and analysis

- Route lookups through `config.adapters()`. The free `adapter_for_path` and `adapter_for_language` functions use the built-in registry.
- Create `SourceExtractionSession::for_config(&config)` and attach the discovered dependencies and dependency gaps with `with_dependencies` and `with_dependency_gaps`. Sessions created with `new`, `with_registrations` or `with_options` use built-ins.
- Call each selected adapter's `prepare_session` before extracting its files with `extract_file_with_session`. Extract every prepared source, then call `session.finalize` before analyzing the definitions; finalization can withdraw definitions and return uncertainties.
- Preserve extraction diagnostics, indirect step usage and finalization uncertainties in your host's analysis, completeness and exit policy. Discovering files or obtaining findings alone does not establish a complete corpus. See [incomplete corpora](discovery/incomplete-corpora.md) for the CLI's distinction.
- Read caller framework IDs back through `AdapterRegistry::framework`, `FrameworkSeed` or `RegistrySeed` with that registry. Plain `Deserialize` uses built-in registrations.

The [public API integration tests](../tests/public_api.rs) exercise a caller adapter through configuration, discovery, extraction, finalization and final findings, plus stateful dependency hooks and registry-scoped serialization. For implementing a new language or framework, use the [language support checklist](adding-a-language.md) and [adapter contracts](development.md#language-adapters-and-parity).
