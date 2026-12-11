use super::*;
use crate::ruby::providers::test_unit;

/// A complete owner has a reusable name. Beyond the limit an owner belongs only to its body.
#[test]
fn mixin_owner_depth_has_the_same_boundary_for_lexical_and_rooted_names() {
    for depth in [MAX_NAMESPACE_SEGMENTS, MAX_NAMESPACE_SEGMENTS + 1] {
        let names = vec!["Scope"; depth];
        for body in [
            format!(
                "{}module Target; end{}",
                "module Scope; ".repeat(depth),
                "; end".repeat(depth)
            ),
            format!("module ::{}; module Target; end; end", names.join("::")),
        ] {
            let units = [test_unit(&body)];
            let graph = Graph::new(&units, &[]);
            let (owner, target) = eager_declarations(units[0].tree.root_node())
                .find(|(_, node)| {
                    node.child_by_field_name("name")
                        .is_some_and(|name| text(name, &body) == "Target")
                })
                .unwrap();
            let owner = owner.unwrap();
            match graph.namespace_owner(0, owner).unwrap() {
                NamespaceOwner::Named(path) => {
                    assert_eq!(depth, MAX_NAMESPACE_SEGMENTS);
                    assert_eq!(path, names);
                }
                NamespaceOwner::Body(unit, id) => {
                    assert_eq!(depth, MAX_NAMESPACE_SEGMENTS + 1);
                    assert_eq!((unit, id), (0, owner.id()));
                }
            }
            let parent =
                graph.declared_parent(0, target, Some(owner), &mut LexicalDeclarations::new());
            assert_eq!(
                parent.as_ref(),
                (depth == MAX_NAMESPACE_SEGMENTS).then_some(&names)
            );
        }
    }
}

/// A lexical prefix resolved only inside a qualified body cannot identify a root namespace.
#[test]
fn mixin_reopening_in_an_unanchored_body_keeps_its_lexical_identity() {
    for (scope, anchored) in [("Outer::Inner", false), ("::Outer::Inner", true)] {
        let source = format!("module Wrapper; module {scope}; module Prefix; end; class Prefix::Target; end; end; end");
        let units = [test_unit(&source)];
        let graph = Graph::new(&units, &[]);
        let (owner, child) = eager_declarations(units[0].tree.root_node())
            .find(|(_, decl)| decl.kind() == "class")
            .unwrap();
        let parent = graph.declared_parent(0, child, owner, &mut LexicalDeclarations::new());
        assert_eq!(parent, anchored.then_some(vec!["Outer", "Inner", "Prefix"]));
        let operands = BTreeMap::from([("Prefix", 0), ("Target", 1)]);
        let shadows = graph
            .mixin_shadows(&operands, &mut LexicalDeclarations::new())
            .unwrap();
        let recorded = shadows
            .local_declarations
            .get(&0)
            .is_some_and(|sites| sites.contains(&child.start_byte()));
        assert_eq!(recorded, anchored);
    }
}

/// A root-qualified leaf inside a lexical body still belongs to the root.
#[test]
fn mixin_child_names_respect_explicit_root_qualification() {
    for (name, expected) in [
        ("Child", Some(("Outer", "Child"))),
        ("::Child", None),
        ("::Outer::Child", Some(("Outer", "Child"))),
    ] {
        let source = format!("module Outer; class {name}; end; end");
        let unit = test_unit(&source);
        let (owner, declaration) = eager_declarations(unit.tree.root_node())
            .find(|(_, node)| node.kind() == "class")
            .unwrap();
        assert_eq!(declared_child(declaration, owner, &source), expected);
    }
}

/// A closed module with no load-time mixin has no proof or load snapshot to retain.
#[test]
fn mixin_proofs_require_an_eager_site() {
    for (body, eager) in [
        ("def later; extend self; end", false),
        ("extend self", true),
    ] {
        let source = format!("module Helpers; {body}; end");
        let units = [test_unit(&source)];
        let mut graph = Graph::new(&units, &[]);
        let declaration = units[0].tree.root_node().named_child(0).unwrap();
        graph.namespaces.insert("Helpers".into(), 1);
        graph
            .root_modules
            .insert("Helpers".into(), (0, declaration));
        let proof = graph.load_mixins(None);
        assert_eq!(
            proof.map(|proof| proof.sites[0].len()),
            eager.then_some(1),
            "{body}"
        );
        assert!(!graph.budget_exhausted());
    }
}
