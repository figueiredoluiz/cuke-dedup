use super::*;
use crate::config::{CliConfigOverrides, ConfigOverrides};
use crate::source_adapter::SourceFile;
use crate::typescript::JAVASCRIPT;

/// Existing conventional or mixed definitions cannot be reassigned by another suite selection.
#[test]
fn mixed_selection_rejects_preselected_conventional_domains() {
    for languages in [vec![crate::ruby::RUBY], vec![JAVASCRIPT, crate::ruby::RUBY]] {
        let directory = tempfile::tempdir().unwrap();
        let config = Config::load_for_cli(
            directory.path(),
            ConfigOverrides::default(),
            CliConfigOverrides::default(),
        )
        .unwrap();
        let root = config.root.join("features");
        std::fs::create_dir(&root).unwrap();
        let mut candidate = ConventionalCandidate::new(&config).unwrap();
        candidate.observe_directory(&root);
        assert!(candidate.observe_feature(&root.join("candidate.feature"), false));
        let mut files = DiscoveredFiles {
            definitions: languages
                .into_iter()
                .enumerate()
                .map(|(index, language)| SourceFile {
                    path: config.root.join(format!("selected-{index}")),
                    language,
                })
                .collect(),
            skipped_definitions: vec![SourceFile {
                path: root.join("steps.rb"),
                language: crate::ruby::RUBY,
            }],
            ..Default::default()
        };
        let original = files.clone();
        let budget = DiscoveryBudget::default();
        assert!(!candidate.select(&config, &budget, &mut files).unwrap());
        assert_eq!(files, original);
        assert_eq!(budget.spent(), [0; 4]);
    }
}
