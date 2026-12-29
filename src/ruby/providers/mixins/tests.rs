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

/// Constructor proof exhaustion is sticky and cannot publish a partial set of safe classes.
#[test]
fn ruby_struct_helpers_refuse_exhausted_proof_work() {
    let units = [test_unit(
        "class Shape < Struct.new(:name); end\nclass Other < ::Struct.new(:age); end\n",
    )];
    let prepared = || {
        let mut graph = Graph::new(&units, &[]);
        for declaration in semantic_children(units[0].tree.root_node()) {
            let name = text(
                declaration.child_by_field_name("name").unwrap(),
                &units[0].source,
            );
            graph.namespaces.insert(name.to_owned(), 1);
            graph
                .classes
                .insert(name.to_owned(), vec![(0, declaration)]);
        }
        graph
    };
    let full = prepared();
    assert_eq!(full.load_mixins(None).unwrap().superclasses[0].len(), 2);
    let work = full.budget.get().spent().1;
    for (limit, prior) in (0..=work).map(|limit| (limit, false)).chain([(work, true)]) {
        let expected = limit == work && !prior;
        let graph = prepared();
        graph.set_proof_limit(limit);
        assert_eq!(
            graph.charge_proof_work(if prior { limit + 1 } else { 0 }),
            prior
        );
        let proof = graph.load_mixins(None);
        assert_eq!(graph.budget_exhausted(), !expected, "{limit}, {prior}");
        assert_eq!(
            proof.as_ref().map(|proof| proof.superclasses[0].len()),
            expected.then_some(2),
            "{limit}, {prior}"
        );
    }
    let refused = prepared();
    refused.mixin_metadata.set(WorkBudget::new(0));
    assert!(refused.load_mixins(None).is_none());
    assert!(!refused.mixin_metadata.get().fits(0));
}

/// Literal syntax alone cannot prove an unmodified builtin or a uniquely declared subclass.
#[test]
fn ruby_struct_helpers_require_unambiguous_constructor_bindings() {
    for (binding, expected) in [
        (None, true),
        (Some("Struct"), false),
        (Some("Other::Shape"), false),
    ] {
        let units = [test_unit("class Shape < Struct.new(:name); end")];
        let mut graph = Graph::new(&units, &[]);
        let class = units[0].tree.root_node().named_child(0).unwrap();
        graph.classes.insert("Shape".to_owned(), vec![(0, class)]);
        graph.namespaces.insert("Shape".to_owned(), 1);
        if let Some(binding) = binding {
            graph.namespaces.insert(binding.to_owned(), 1);
        }
        let proof = graph.struct_superclasses().unwrap();
        assert_eq!(proof[0].contains(&class.start_byte()), expected);
        assert!(!graph.budget_exhausted());
    }
}

/// Builds the namespace/value graph shared by constant budget boundary checks.
fn constant_statement_graph<'a>(units: &'a [super::super::Unit]) -> Graph<'a> {
    use crate::ruby::providers::{qualified, Definition};
    let mut graph = Graph::new(units, &[]);
    let root = units[0].tree.root_node();
    let owner = semantic_children(root)
        .into_iter()
        .find(|node| node.kind() == "module")
        .unwrap();
    graph.namespaces.insert("Local".into(), 1);
    graph.root_modules.insert("Local".into(), (0, owner));
    for assignment in crate::ruby::descendants(root)
        .into_iter()
        .filter(|node| node.kind() == "assignment")
    {
        let key = qualified(
            assignment.child_by_field_name("left").unwrap(),
            &units[0].source,
        )
        .unwrap();
        graph.definitions.insert(
            key,
            vec![Definition {
                unit: 0,
                assignment,
                value: assignment.child_by_field_name("right").unwrap(),
            }],
        );
    }
    graph
}

const CONSTANT_STATEMENTS: &str =
    "VALUE = 1\nmodule Local; MEMBER = VALUE; MEMBER; end\nLocal::MEMBER\nLocal\n";

/// Constant facts share sticky work refusal and cannot survive a partial pass.
#[test]
fn ruby_constant_statements_refuse_exhausted_proof_work() {
    let units = [test_unit(CONSTANT_STATEMENTS)];
    let prepared = || constant_statement_graph(&units);
    let full = prepared();
    let count = full.load_mixins(None).unwrap().constants[0].len();
    assert_eq!(count, 5);
    let work = full.budget.get().spent().1;
    for (limit, prior) in (0..=work).map(|limit| (limit, false)).chain([(work, true)]) {
        let graph = prepared();
        graph.set_proof_limit(limit);
        assert_eq!(
            graph.charge_proof_work(if prior { limit + 1 } else { 0 }),
            prior
        );
        let expected = limit == work && !prior;
        let proof = graph.load_mixins(None);
        assert_eq!(
            proof.map(|proof| proof.constants[0].len()),
            expected.then_some(count),
            "{limit}, {prior}"
        );
        assert_eq!(graph.budget_exhausted(), !expected);
    }
}

/// Metadata refusal before and after retaining a statement must discard every constant fact.
#[test]
fn ruby_constant_statements_refuse_partial_metadata() {
    let units = [test_unit(CONSTANT_STATEMENTS)];
    let full = constant_statement_graph(&units);
    assert_eq!(full.load_mixins(None).unwrap().constants[0].len(), 5);
    let metadata = full.mixin_metadata.get().spent();
    for (limit, prior) in [0, NAMESPACE_ENTRY_BYTES, metadata - 1, metadata]
        .into_iter()
        .map(|limit| (limit, false))
        .chain([(metadata, true)])
    {
        let graph = constant_statement_graph(&units);
        let mut budget = WorkBudget::new(limit);
        assert_eq!(budget.charge(if prior { limit + 1 } else { 0 }), prior);
        graph.mixin_metadata.set(budget);
        let expected = limit == metadata && !prior;
        let proof = graph.load_mixins(None);
        assert_eq!(
            proof.map(|proof| proof.constants[0].len()),
            expected.then_some(5),
            "{limit}, {prior}"
        );
        assert_eq!(graph.mixin_metadata.get().fits(0), expected);
    }
}

/// Only eager plain declarations in the supported lexical scope can become constant candidates.
#[test]
fn ruby_load_constant_candidates_require_eager_plain_scope() {
    for (source, expected) in [
        ("VALUE = 1", true),
        ("module Local; VALUE = 1; end", true),
        ("class Helper; VALUE = 1; end", true),
        ("VALUE ||= 1", false),
        ("if false; class Helper; VALUE = 1; end; end", false),
        ("later do; class Helper; VALUE = 1; end; end", false),
        ("module Outer::Inner; VALUE = 1; end", false),
        ("class Helper < Base; VALUE = 1; end", false),
        ("VALUE = Gem::Version.new('1.2')", true),
        ("module Local; VALUE = ::Gem::Version.new('1.2'); end", true),
        ("module Local; VALUE = Gem::Version.new('1.2'); end", false),
        ("VALUE = UnknownGem::Version.new('1.2')", false),
    ] {
        let input = test_unit(source);
        let assignment = crate::ruby::descendants(input.tree.root_node())
            .into_iter()
            .find(|node| matches!(node.kind(), "assignment" | "operator_assignment"))
            .unwrap();
        assert_eq!(
            crate::ruby::providers::constants::candidate(assignment, source),
            expected,
            "{source}"
        );
    }
}
