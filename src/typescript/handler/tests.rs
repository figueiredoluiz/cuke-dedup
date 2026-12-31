use super::*;

/// Keeps lexical identifier spelling borrowed and escapes only owned decoded property names.
#[test]
fn assertion_components_preserve_ownership_and_decoded_delimiters() {
    for (input, expected, owned) in [
        (Cow::Borrowed(""), "", false),
        (Cow::Borrowed("toBe"), "toBe", false),
        (Cow::Borrowed("界"), "界", false),
        (Cow::Borrowed(r"to\u0042e"), r"to\u0042e", false),
        (Cow::Owned(String::new()), "", true),
        (Cow::Owned("toBe".into()), "toBe", true),
        (Cow::Owned("界".into()), "界", true),
        (Cow::Owned(".".into()), r"\.", true),
        (Cow::Owned("#".into()), r"\#", true),
        (Cow::Owned(":".into()), r"\:", true),
        (Cow::Owned("\\".into()), "\\\\", true),
        (Cow::Owned("not.toBe".into()), r"not\.toBe", true),
        (Cow::Owned(r"to\u0042e".into()), r"to\\u0042e", true),
        (Cow::Owned(r"\.#:".into()), r"\\\.\#\:", true),
        (Cow::Owned("界.界".into()), r"界\.界", true),
    ] {
        let label = format!("{input:?}");
        let encoded = encode_event_component(input);
        assert_eq!(encoded, expected, "{label}");
        assert_eq!(matches!(encoded, Cow::Owned(_)), owned, "{label}");
    }
}

/// Distinct decoded names stay distinct across every short delimiter sequence and Unicode.
#[test]
fn owned_assertion_component_encoding_is_injective() {
    let mut names = vec![String::new()];
    let mut frontier = vec![String::new()];
    for _ in 0..3 {
        frontier = frontier
            .iter()
            .flat_map(|prefix| {
                ['a', '界', '\\', '.', '#', ':']
                    .into_iter()
                    .map(move |character| format!("{prefix}{character}"))
            })
            .collect();
        names.extend(frontier.iter().cloned());
    }
    assert_eq!(names.len(), 259);
    let mut decoded_by_encoding = BTreeMap::new();
    for name in names {
        let encoded = encode_event_component(Cow::Owned(name.clone())).into_owned();
        assert_eq!(
            decoded_by_encoding.insert(encoded.clone(), name.clone()),
            None,
            "distinct decoded names collided at {encoded:?}: {name:?}"
        );
    }
    assert_eq!(decoded_by_encoding.len(), 259);
}

/// Pins first-seen numbering across repeated spellings, Unicode, parameters and nested locals.
#[test]
fn identifier_numbering_preserves_first_seen_bindings() {
    for (source, expected) in [
        (
            "function z(a, z) { var a; let 界; let b; }",
            vec!["z", "a", "界", "b"],
        ),
        (
            "function z({key: a = outside()}, [b, ...c]: Kind) { const d = other(); }",
            vec!["z", "a", "b", "c", "d"],
        ),
        (
            "function z(a) { let b; { let a; let c; } }",
            vec!["z", "a", "b", "c"],
        ),
        ("function* z(a) { let b; yield a; }", vec!["z", "a", "b"]),
    ] {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
        let handler = tree.root_node().named_child(0).unwrap();
        let expected: BTreeMap<_, _> = expected
            .into_iter()
            .enumerate()
            .map(|(i, name)| (name.to_owned(), format!("v{i}")))
            .collect();
        assert_eq!(
            declared_identifiers(handler, source.as_bytes()),
            expected,
            "{source}"
        );
    }
}

/// Measures only identifier membership, with setup outside timing and exact ordering controls.
#[test]
#[ignore = "run explicitly without competing test workloads"]
fn identifier_membership_growth_stays_below_quadratic() {
    let mut timings = Vec::new();
    for size in [4_000, 16_000] {
        let names: Vec<_> = (0..size).map(|i| format!("name_{i:05}")).collect();
        let mut best = std::time::Duration::MAX;
        for _ in 0..5 {
            let mut output = Default::default();
            let start = std::time::Instant::now();
            for name in &names {
                push_identifier(&mut output, name);
            }
            best = best.min(start.elapsed());
            assert_eq!(output.into_iter().collect::<Vec<_>>(), names);
        }
        eprintln!("{size} identifiers: {best:?}");
        timings.push(best.as_secs_f64());
    }
    let growth = timings[1] / timings[0];
    assert!(growth < 9.0, "fourfold identifier input grew {growth:.2}x");
}
