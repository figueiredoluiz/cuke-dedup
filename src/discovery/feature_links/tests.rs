use super::*;
use std::{fs, io};

/// Containment refusals and metadata errors retain their distinct omission diagnostics.
#[test]
fn feature_link_probe_classifies_containment_and_metadata_failures() {
    let directory = tempfile::tempdir().unwrap();
    let base = canonical_platform_path(directory.path()).unwrap();
    let root = base.join("project");
    fs::create_dir(&root).unwrap();
    let inside = root.join("inside.feature");
    let outside = base.join("outside.feature");
    fs::write(&inside, "inside").unwrap();
    fs::write(&outside, "outside").unwrap();
    let reader = Contained::new(&root, LINK_REMEDY);

    let metadata = reader.open(&inside, "feature file").unwrap().metadata();
    let admitted = classify_target_metadata(metadata.map_err(Into::into));
    assert!(matches!(admitted, FeatureTarget::Regular(metadata) if metadata.len() == 6));

    let error = reader.open(&outside, "feature file").unwrap_err();
    assert!(matches!(
        classify_target_metadata(Err(error)),
        FeatureTarget::Omitted(LinkOmission::External)
    ));

    let error = io::Error::from(io::ErrorKind::PermissionDenied);
    assert!(matches!(
        classify_target_metadata(Err(error.into())),
        FeatureTarget::Omitted(LinkOmission::Unresolved)
    ));
}

/// An unresolved owner retains omission evidence while an independent conventional suite stays complete.
#[test]
fn feature_link_omission_is_retained_for_unresolved_ownership() {
    let path = Path::new("alias.feature");
    let mut provisional = FeatureLinks::default();
    provisional.omit(LinkOmission::Unresolved, path);
    let mut links = FeatureLinks::default();
    links.include_omissions(&provisional, FeatureOwner::Framework);

    for (owner, expected) in [
        (FeatureOwner::Framework, Some((1, path))),
        (FeatureOwner::Conventional, None),
        (FeatureOwner::Unresolved, Some((1, path))),
    ] {
        let scoped = links.scoped(owner);
        assert_eq!(scoped.unresolved(), expected);
        assert_eq!(scoped.incomplete(), expected.is_some());
    }
}
