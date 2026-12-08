use super::*;

/// Compares the bounded byte reader with the upstream path reader in isolation.
#[test]
fn malformed_utf8_ignore_lines_match_the_crate_parser() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".gitignore");
    let feature = dir.path().join("x.feature");
    let cases: [(&[u8], Option<&str>, bool); 7] = [
        (b"\xFFbad\nx.feature", Some("x.feature"), false),
        (
            b"x.feature\r\n\xFFbad\r\n!x.feature",
            Some("!x.feature"),
            false,
        ),
        (
            b"x.feature\n\xFFbad\nx.feature\n\xFFbad",
            Some("x.feature"),
            true,
        ),
        (
            b"\xEF\xBB\xBFx.feature\r\n\xFFbad",
            Some("x.feature"),
            false,
        ),
        (b"\xFFbad\n\xEF\xBB\xBFx.feature", None, false),
        (b"\xFFbad\n{a\nx.feature", Some("x.feature"), true),
        (b"\xFFbad", None, false),
    ];
    for (bytes, expected_rule, expected_error) in cases {
        std::fs::write(&path, bytes).unwrap();
        let mut builder = GitignoreBuilder::new(dir.path());
        let upstream_error = builder.add(&path).is_some_and(|error| !error.is_io());
        let upstream = builder.build().unwrap();
        let mut surfaced = Surfaced::default();
        let actual = matcher(dir.path(), &path, bytes, &mut surfaced);
        for (rules, error) in [(&upstream, upstream_error), (&actual, surfaced.0)] {
            let matched = rules.matched(&feature, false);
            assert_eq!(
                matched.inner().map(|glob| glob.original()),
                expected_rule,
                "{bytes:?}"
            );
            assert_eq!(error, expected_error, "{bytes:?}");
            assert!(rules.matched(dir.path().join("z.feature"), false).is_none());
        }
    }
}
