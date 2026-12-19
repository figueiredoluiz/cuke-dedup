use super::*;
use crate::config::ConfigOverrides;

/// Absolute baseline destinations stay absolute while relative ones use the analysis root.
#[test]
fn baseline_destination_spelling_preserves_absolute_and_relative_paths() {
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let config = Config::load(project.path(), ConfigOverrides::default()).unwrap();
    let absolute = outside.path().join("baseline.json");

    assert_eq!(baseline_path(&config, &absolute), absolute);
    assert_eq!(
        baseline_path(&config, Path::new("baseline.json")),
        config.root.join("baseline.json")
    );
}
