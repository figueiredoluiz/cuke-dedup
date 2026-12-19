#[cfg(unix)]
use super::*;
#[cfg(unix)]
use crate::config::ConfigOverrides;

/// A replaced output entry must not receive staged bytes after validation.
#[cfg(unix)]
#[test]
fn staged_emission_rejects_replaced_destination_with_context() {
    let project = tempfile::tempdir().unwrap();
    let config = Config::load(project.path(), ConfigOverrides::default()).unwrap();
    let destination = config.root.join("fingerprints.jsonl");
    let displaced = config.root.join("original-fingerprints.jsonl");
    std::fs::write(&destination, "original").unwrap();

    let sink = EmitSink::open(
        &config,
        &CheckOptions::default(),
        &destination,
        "fingerprint file",
        None,
    )
    .unwrap()
    .fill(|output| {
        output.write_all(b"staged")?;
        Ok(())
    })
    .unwrap();
    std::fs::rename(&destination, &displaced).unwrap();
    std::fs::write(&destination, "replacement").unwrap();

    let error = sink.publish().unwrap_err();
    assert!(format!("{error:#}").contains("failed to write fingerprint file"));
    assert_eq!(std::fs::read(&destination).unwrap(), b"replacement");
    assert_eq!(std::fs::read(&displaced).unwrap(), b"original");
}
