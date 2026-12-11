use super::*;

impl Graph<'_> {
    /// Replaces the shared work limit the release build fixes at the assertion-resolution limit.
    pub(super) fn set_proof_limit(&self, limit: usize) {
        self.with_budget(|budget| budget.set_limit(limit));
    }
}

/// Verify isolated constructor proofs require a closed class owner and non-escaping ordinary method use.
#[test]
fn isolated_owner_shapes_retain_only_closed_constructor_proofs() {
    for (declaration, use_site, expected) in [
        ("class Local; def run; end; end", "instance.run", true),
        (
            "class self::Local; def run; end; end",
            "instance.run",
            false,
        ),
        (
            "class Local < Parent; def run; end; end",
            "instance.run",
            false,
        ),
        (
            "module Outer; class Local; def run; end; end; end",
            "instance.run",
            false,
        ),
        ("class Local; def run; end; end", "instance.()", false),
        ("class Local; def run; end; end", "escape(instance)", false),
    ] {
        let units = [test_unit(&format!(
            "{declaration}; instance = Local.new; {use_site}"
        ))];
        assert!(!units[0].tree.root_node().has_error());
        let mut result = Providers::default();
        Graph::new(&units, &[]).isolated_instances(&mut result);
        assert_eq!(
            result
                .0
                .values()
                .any(|proof| !proof.isolated_constants.is_empty()),
            expected,
            "{declaration}; {use_site}"
        );
    }
}

/// Verify ambiguous or protected namespaces cannot supply forwarding proofs.
#[test]
fn forwarders_reject_ambiguous_and_protected_namespace_inventories() {
    let units = [test_unit("module Forward; def self.register(pattern, &handler); REGISTER.call(pattern, &handler); end; end")];
    let owner = descendants(units[0].tree.root_node())
        .into_iter()
        .find(|n| n.kind() == "module")
        .unwrap();
    for (count, protected) in [(2, false), (1, true)] {
        let mut graph = Graph::new(&units, &[]);
        graph.namespaces.insert("Forward".into(), count);
        if protected {
            graph.protected_modules.insert(owner.id());
        }
        graph.collect_forwarders();
        assert!(graph.forwarders.is_empty());
    }
}

/// Verify dynamically named namespaces cannot supply forwarding proofs.
#[test]
fn forwarders_reject_dynamic_namespace_names() {
    let units = [test_unit("module self::Forward; def self.register(pattern, &handler); REGISTER.call(pattern, &handler); end; end")];
    assert!(!units[0].tree.root_node().has_error());
    let mut graph = Graph::new(&units, &[]);
    graph.collect_forwarders();
    assert!(graph.forwarders.is_empty());
}

/// Verify shorthand registration-alias dispatch does not gain exported provider trust.
#[test]
fn registration_alias_shorthand_dispatch_does_not_gain_export_trust() {
    let source = "register = method(:Given); register.('pattern') { work() }";
    let units = [test_unit(source)];
    assert!(!units[0].tree.root_node().has_error());
    let nodes = descendants(units[0].tree.root_node());
    let references = identifier_references(&nodes, source);
    let mut result = Providers::default();
    Graph::new(&units, &[]).local_export_aliases(
        0,
        &nodes,
        &references,
        &mut BTreeSet::new(),
        &mut result,
    );
    assert!(result.0.is_empty());
}

/// Verify exhausted optional proof budgets withdraw indirect definitions while preserving direct findings and reporting uncertainty.
#[test]
fn exhausted_optional_budget_withdraws_proofs_and_retains_direct_findings() {
    use crate::model::Rule;
    use crate::source_adapter::{SourceAdapter, SourceExtractionSession};

    let config_root = tempfile::tempdir().unwrap();
    let config = crate::config::Config::load(
        config_root.path(),
        crate::config::ConfigOverrides::default(),
    )
    .unwrap();
    for (source, optional) in [
        ("def handler; perform(); end; Given('optional one', &method(:handler)); Then('optional two', &method(:handler))", true),
        ("Given('direct') { work() }; Then('direct') { work() }", false),
    ] {
        let units = [test_unit(source)];
        let size = descendants(units[0].tree.root_node()).len();
        let mut exhausted = false;
        let mut complete = false;
        for limit in (0..=size * 20).step_by((size / 4).max(1)) {
            let graph = Graph::new(&units, &[]);
            graph.set_proof_limit(limit);
            let (providers, assertions) = Providers::collect_proofs(&units, &[], None, graph);
            let incomplete = providers.proof_limit().is_some();
            exhausted |= incomplete;
            complete |= !incomplete;
            if incomplete { assert!(providers.0.is_empty()); }
            let mut session = SourceExtractionSession::default();
            let state = session.state::<super::super::RubySession>().unwrap();
            state.providers = providers;
            state.assertions = assertions;
            let extraction = super::super::RubyAdapter.extract_with_session(source, &units[0].file, &mut session).unwrap();
            assert_eq!(extraction.definitions.len(), if optional && incomplete { 0 } else { 2 }, "limit {limit}: {source}");
            let result = crate::analysis::analyze_with_step_usage(
                extraction.definitions, vec![], &config,
                &extraction.indirect_usage.unwrap_or_default(),
            ).unwrap().result;
            assert_eq!(result.findings.iter().any(|f| f.rule == Rule::DuplicateMatcher), !optional);
            assert_eq!(result.findings.iter().any(|f| f.rule == Rule::DuplicateHandler), optional && !incomplete, "limit {limit}: {source}");
            let finalized = super::super::RubyAdapter.finalize_session(&mut session).unwrap();
            assert_eq!(finalized.uncertainties.iter().any(|u| u.message.contains("work limit")), incomplete);
        }
        assert!(exhausted && complete);
    }
}

/// Verify closed execution stops at prior or partial exhaustion and completes both callbacks when budget permits.
#[test]
fn closed_execution_stops_after_prior_or_partial_budget_exhaustion() {
    let source = "first = -> { Given('first') { work() } }; first.call; second = -> { Then('second') { work() } }; second.call";
    let units = [test_unit(source)];
    let nodes = descendants(units[0].tree.root_node());
    let first_body = nodes
        .iter()
        .find(|n| n.kind() == "lambda")
        .unwrap()
        .child_by_field_name("body")
        .unwrap();
    for prior in [false, true] {
        let graph = Graph::new(&units, &[]);
        graph.set_proof_limit(
            nodes.len() * 2
                + 2
                + descendants(first_body).len()
                + descendants(first_body)
                    .iter()
                    .find(|n| matches!(n.kind(), "block" | "do_block"))
                    .map(|n| descendants(*n).len())
                    .unwrap(),
        );
        // A pass charged past any limit latches exhaustion that the next pass inherits.
        assert_eq!(
            graph.charge_proof_work(if prior { usize::MAX } else { 0 }),
            prior
        );
        let mut result = Providers::default();
        graph.closed_execution(&mut result);
        assert!(graph.budget_exhausted());
        assert_eq!(
            result.0.values().map(|p| p.executed.len()).sum::<usize>(),
            usize::from(!prior)
        );
    }
    let graph = Graph::new(&units, &[]);
    let mut result = Providers::default();
    graph.closed_execution(&mut result);
    assert!(!graph.budget_exhausted());
    assert_eq!(
        result.0.values().map(|p| p.executed.len()).sum::<usize>(),
        2
    );
}

/// The mixin pass discards all sites after prior or partial work exhaustion.
#[test]
fn ruby_local_mixins_respect_the_proof_budget() {
    let source =
        "module First; extend self; end\nmodule Second; extend self; end\nGiven('step') { work() }";
    let units = [test_unit(source)];
    let complete_work = 28 + source.len() + units[0].tree.root_node().descendant_count();
    for (limit, prior) in (0..=complete_work)
        .map(|limit| (limit, false))
        .chain([(complete_work, true)])
    {
        let complete = limit == complete_work && !prior;
        let mut graph = Graph::new(&units, &[]);
        graph.set_proof_limit(limit);
        for declaration in super::super::bindings::semantic_children(units[0].tree.root_node()) {
            if declaration.kind() == "module" {
                let key = text(declaration.child_by_field_name("name").unwrap(), source);
                graph.namespaces.insert(key.to_owned(), 1);
                graph.root_modules.insert(key.to_owned(), (0, declaration));
            }
        }
        assert_eq!(
            graph.charge_proof_work(if prior { limit + 1 } else { 0 }),
            prior
        );
        let proof = graph.load_mixins(None);
        assert_eq!(graph.budget_exhausted(), !complete, "{limit}, {prior}");
        assert_eq!(
            proof
                .as_ref()
                .map(|proof| proof.sites.iter().map(BTreeSet::len).sum::<usize>()),
            complete.then_some(2),
            "{limit}, {prior}"
        );
    }
}

/// A small index allowance refuses relevant declarations and ignores unrelated names entirely.
#[test]
fn ruby_local_mixins_bound_the_shadow_index() {
    let units = [test_unit(
        "class Carrier::Child; end; class Other::Child; end",
    )];
    for (names, limit, expected) in [
        (&["Absent"][..], 0, Some(0)),
        (&["Carrier"][..], 0, Some(0)),
        (&["Carrier", "Child"][..], 0, None),
        (&["Carrier", "Child"][..], 8192, Some(1)),
    ] {
        let graph = Graph::new(&units, &[]);
        graph.mixin_metadata.set(WorkBudget::new(limit));
        let operands = names
            .iter()
            .enumerate()
            .map(|(id, &name)| (name, id))
            .collect();
        let shadows = graph.mixin_shadows(&operands, &mut BTreeMap::new());
        assert_eq!(
            shadows.as_ref().map(|shadows| shadows.sites.len()),
            expected,
            "{names:?}, {limit}"
        );
    }
}

/// Qualified owner parsing spends work before comparing long enclosing names.
#[test]
fn ruby_mixin_namespace_parsing_is_bounded() {
    let parent = "Namespace".repeat(128);
    let units = [test_unit(&format!(
        "module {parent}::Owner; module Prefix; end; module Prefix::Carrier; end; end"
    ))];
    let operands = BTreeMap::from([("Carrier", 0)]);
    for (limit, complete) in [(64, false), (8192, true)] {
        let graph = Graph::new(&units, &[]);
        graph.set_proof_limit(limit);
        assert_eq!(
            graph
                .mixin_shadows(&operands, &mut BTreeMap::new())
                .is_some(),
            complete,
            "{limit}"
        );
        assert_eq!(graph.budget_exhausted(), !complete, "{limit}");
    }
}

/// Every partial shadow-index budget must withdraw the complete result, including reopening sites.
#[test]
fn ruby_mixin_reopenings_are_atomic_at_work_and_storage_boundaries() {
    let source = "module Sandbox; module Group; end; module Group::Carrier; end; module Group; class Carrier::Target; end; end; end; module Other; module Carrier; module Target; end; end; end; class ::Carrier::Target; end; module Extra; class Carrier::Unindexed; end; class Carrier::Another; end; end";
    let units = [test_unit(source)];
    let operands = BTreeMap::from([("Carrier", 0), ("Target", 1)]);
    let root_child = source.find("class ::Carrier::Target").unwrap();
    // Sweep work units and retained entries separately, including the first complete result.
    for storage in [false, true] {
        let mut exhausted = false;
        let mut complete = false;
        for allowance in 0..=1024 {
            let graph = Graph::new(&units, &[]);
            if storage {
                graph.mixin_metadata.set(WorkBudget::new(allowance * 256));
            } else {
                graph.set_proof_limit(allowance);
            }
            match graph.mixin_shadows(&operands, &mut BTreeMap::new()) {
                None => {
                    assert!(graph.budget_exhausted() || !graph.mixin_metadata.get().fits(0));
                    exhausted = true;
                }
                Some(shadows) => {
                    assert_eq!(shadows.sites[&(0, 1)], [(0, 1, root_child + 1)]);
                    complete = true;
                    break;
                }
            }
        }
        assert!(exhausted && complete, "storage={storage}");
    }
}

/// Every eager call must have a unique, current target under the configured roots.
#[test]
fn ruby_mixin_load_edges_need_unique_authorized_targets() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::write(
        root.join("helper.rb"),
        "module Helper; end; module Child; end; module Helper::Child; end",
    )
    .unwrap();
    std::fs::write(
        root.join("steps.rb"),
        "require_relative 'helper'\nclass Receiver; include Helper; end\nGiven('step') { work() }",
    )
    .unwrap();
    let config = crate::config::Config::load(
        &root,
        crate::config::ConfigOverrides {
            definitions: Some(vec!["steps.rb".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let selected = crate::discovery::discover(&config).unwrap();
    assert_eq!(selected.dependencies.len(), 1);
    let units = load_units(&selected.definitions, (2, 1024))
        .unwrap()
        .unwrap();
    let roots = super::super::dependencies::source_roots(&config.root, None, &[], &[]);
    let edge = &selected.dependencies[0];
    for (count, authorized, expected) in [(1, true, true), (1, false, false), (2, true, false)] {
        let edges = vec![edge.clone(); count];
        let proof = Providers::from_units(&units, &edges, authorized.then_some(&roots)).unwrap();
        assert_eq!(proof.proof_limit(), None);
        assert_eq!(proof.mixins_require_matching_sources(), expected);
        if expected {
            assert_eq!(proof.2.unwrap().len(), 1);
        }
    }
    let mut outside = edge.clone();
    outside.location.path = root.join("unselected.rb");
    let edges = [edge.clone(), outside];
    let mut complete = false;
    for limit in 0..=4096 {
        let graph = Graph::new(&units, &edges);
        graph.set_proof_limit(limit);
        let (providers, _) = Providers::collect_proofs(&units, &[], Some(&roots), graph);
        if providers.proof_limit().is_some() {
            assert!(!providers.mixins_require_matching_sources());
            continue;
        }
        assert_eq!(providers.2.as_ref().map(Vec::len), Some(1));
        complete = true;
        break;
    }
    assert!(complete);
}

/// Cross-file proof requires every intermediate owner, a consistent kind and a complete budget.
#[test]
fn ruby_mixin_qualified_owners_require_complete_evidence() {
    let source = "module Local; extend self; end; module Parent; module Child; end; end; module Parent::Child::Member; end; Given('step') { work() }";
    for (other, compatible) in [
        ("# An independently selected file has no provider.", true),
        ("class Parent::Child::Member; end", false),
    ] {
        let mut helper = test_unit(other);
        helper.file.path = "helper.rb".into();
        helper.canonical_path = helper.file.path.clone();
        let units = [test_unit(source), helper];
        for storage in [false, true] {
            let mut saw_limit = false;
            let mut finished = false;
            for allowance in 0..=4096 {
                let graph = Graph::new(&units, &[]);
                if storage {
                    graph.mixin_metadata.set(WorkBudget::new(allowance * 256));
                } else {
                    graph.set_proof_limit(allowance);
                }
                let (providers, _) = Providers::collect_proofs(&units, &[], None, graph);
                if providers.proof_limit().is_some() {
                    assert!(!providers.mixins_require_matching_sources());
                    saw_limit = true;
                    continue;
                }
                assert_eq!(
                    providers.mixins_require_matching_sources(),
                    compatible,
                    "{other}"
                );
                if compatible {
                    for input in &units {
                        let proof = &providers.0[&input.file.path];
                        assert_eq!(proof.source, input.source);
                        assert!(proof.mixin_snapshot.is_some());
                        assert_eq!(
                            proof.load_mixins.len(),
                            usize::from(input.file.path == units[0].file.path)
                        );
                    }
                }
                finished = true;
                break;
            }
            assert!(saw_limit && finished, "storage={storage}, {other}");
        }
    }
}

/// Repeated queries share a cursor-built index of a body's earlier lexical declarations.
#[test]
fn ruby_mixin_lexical_declarations_are_indexed_once() {
    let noise = (0..90)
        .map(|index| format!("module Noise{index}; end; "))
        .collect::<String>();
    let qualified = "module Prefix::Carrier; end; ".repeat(90);
    let units = [test_unit(&format!(
        "module Outer; module Prefix; end; {noise}{qualified} end"
    ))];
    let operands = BTreeMap::from([("Carrier", 0)]);
    let graph = Graph::new(&units, &[]);
    graph.set_proof_limit(4800);
    assert!(graph
        .mixin_shadows(&operands, &mut BTreeMap::new())
        .is_some());
    assert!(!graph.budget_exhausted());
}

/// Only the diagnostic that would survive collection and merge needs a source location.
#[test]
fn ruby_mixins_allocate_only_the_first_contained_location() {
    use crate::model::SourceLocation;
    use crate::ruby::{
        ownership::RegistrationEffects, registration_aliases::RegistrationAliases,
        registration_wrappers::RegistrationWrappers,
    };
    use std::cell::Cell;

    let unit = test_unit("module Local; extend self; extend self; end");
    let root = unit.tree.root_node();
    let calls: Vec<_> = crate::ruby::descendants(root)
        .into_iter()
        .filter(|node| node.kind() == "call")
        .map(|node| node.start_byte())
        .collect();
    assert_eq!(calls.len(), 2);
    let proof = Proof {
        load_mixins: calls.iter().copied().collect(),
        ..Proof::default()
    };
    let allocated = Cell::new(0);
    let collect = |name: &str| {
        RegistrationEffects::collect(
            &|node| {
                allocated.set(allocated.get() + 1);
                SourceLocation::new(name, 1, node.start_byte() + 1, 1, node.end_byte() + 1)
            },
            true,
            root,
            &unit.source,
            &RegistrationAliases::default(),
            &RegistrationWrappers::default(),
            Some(&proof),
        )
    };
    let first = collect("first.rb");
    assert!(first.escaped_effect().is_none());
    assert_eq!(allocated.get(), 1);
    let mut suite = RegistrationEffects::default();
    suite.extend(first);
    suite.extend(collect("second.rb"));
    suite.open_load_phase();
    let (location, _) = suite.escaped_effect().unwrap();
    assert_eq!(location.path, Path::new("first.rb"));
    assert_eq!(location.column, calls[0] + 1);
}

/// Cycle detection follows canonical edge callers even when preparation uses a selected alias.
#[test]
fn ruby_local_mixins_refuse_cycles_through_selected_aliases() {
    use crate::config::{Config, ConfigOverrides};
    use crate::discovery::discover;

    let root = tempfile::tempdir().unwrap();
    let subdir = root.path().join("subdir");
    std::fs::create_dir(&subdir).unwrap();
    let helper = subdir.join("../helper.rb");
    let steps = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    std::fs::write(root.path().join("steps.rb"), steps).unwrap();
    let config = Config::load(
        root.path(),
        ConfigOverrides {
            definitions: Some(vec!["steps.rb".into()]),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    for (helper_source, acyclic) in [
        ("module LocalHelper; end", true),
        ("require_relative 'steps'\nmodule LocalHelper; end", false),
    ] {
        std::fs::write(&helper, helper_source).unwrap();
        let mut files = discover(&config).unwrap();
        assert_eq!(files.dependencies.len(), if acyclic { 1 } else { 2 });
        files
            .definitions
            .iter_mut()
            .find(|file| file.path.ends_with("helper.rb"))
            .unwrap()
            .path = helper.clone();
        let units = load_units(
            &files.definitions,
            (MAX_REGISTRATION_MODULES, MAX_REGISTRATION_MODULE_BYTES),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            source_graph_acyclic(
                units
                    .iter()
                    .map(|unit| (unit.file.path.as_path(), unit.canonical_path.as_path())),
                &files.dependencies,
            ),
            acyclic,
            "{helper_source}",
        );
        let entry = &units
            .iter()
            .find(|unit| unit.file.path.ends_with("steps.rb"))
            .unwrap()
            .file
            .path;
        let canonical_root = crate::config::canonical_platform_path(root.path()).unwrap();
        let providers = Providers::from_units(
            &units,
            &files.dependencies,
            Some(&crate::contained_read::input::InputRoots::new(
                &canonical_root,
                &[],
            )),
        )
        .unwrap();
        assert_eq!(
            providers
                .get(entry, steps)
                .map_or(0, |proof| proof.load_mixins.len()),
            usize::from(acyclic),
            "{helper_source}",
        );
    }
}

/// Optional mixin work cannot erase completed registration proofs.
#[test]
fn ruby_local_mixins_preserve_independent_provider_proofs() {
    let declarations = "module Carrier; end; ".repeat(90);
    let reopenings = "class Carrier::Target; end; ".repeat(90);
    for (body, exhausted) in [
        ("", false),
        ("def helper; include Carrier; end;", false),
        ("class Receiver; include Carrier; end;", true),
    ] {
        let source = format!(
            "module Carrier; end; module Sandbox; {declarations}{reopenings} end; REGISTER = method(:Given); REGISTER.call('step') {{ work() }}; {body}"
        );
        let units = [test_unit(&source)];
        let graph = Graph::new(&units, &[]);
        graph.set_proof_limit(4800);
        let (providers, _) = Providers::collect_proofs(&units, &[], None, graph);
        let proof = providers.get(&units[0].file.path, &source).expect(body);
        assert_eq!(proof.calls.len(), 1, "{body}");
        assert_eq!(providers.proof_limit().is_some(), exhausted, "{body}");
        assert!(proof.load_mixins.is_empty(), "{body}");
    }
}

/// Exhaustion while resolving a mixin load propagates through the public finalization diagnostic.
#[test]
fn ruby_local_mixins_report_exhausted_load_resolution() {
    use crate::config::{Config, ConfigOverrides};
    use crate::discovery::discover;
    use crate::source_adapter::{SourceAdapter, SourceExtractionSession};

    let root = tempfile::tempdir().unwrap();
    let source = "require_relative 'helper'\nclass Receiver; include LocalHelper; end\nGiven('same') { first() }; Then('same') { second() }";
    std::fs::write(root.path().join("steps.rb"), source).unwrap();
    let config = Config::load(
        root.path(),
        ConfigOverrides {
            definitions: Some(vec!["*.rb".into()]),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    let adapter = super::super::RubyAdapter;
    for (spent, children, limit) in [
        (0, 0, None),
        (1024, 0, Some("work")),
        (0, 8000, Some("mixin metadata byte")),
    ] {
        let declarations = "module LocalHelper; end; ".repeat(children);
        let helper = format!("module LocalHelper; end; module Storage; {declarations} end");
        std::fs::write(root.path().join("helper.rb"), helper).unwrap();
        let files = discover(&config).unwrap();
        assert_eq!(files.dependencies.len(), 1);
        let units = load_units(&files.definitions, (2, 1 << 20))
            .unwrap()
            .unwrap();
        let canonical_root = crate::config::canonical_platform_path(root.path()).unwrap();
        let roots = crate::contained_read::input::InputRoots::new(&canonical_root, &[]);
        let graph = Graph::new(&units, &files.dependencies);
        if children == 0 {
            graph.set_proof_limit(1024);
        }
        assert!(!graph.charge_load_work(spent));
        let (providers, assertions) = Providers::collect_proofs(&units, &[], Some(&roots), graph);
        for path in providers
            .0
            .values()
            .filter_map(|proof| proof.mixin_snapshot.as_ref().map(|snapshot| &snapshot.path))
        {
            assert_eq!(
                Arc::strong_count(path),
                2,
                "one snapshot and one edge share the path"
            );
        }
        let mut session =
            SourceExtractionSession::for_config(&config).with_dependencies(&files.dependencies);
        let state = session.state::<super::super::RubySession>().unwrap();
        state.providers = providers;
        state.assertions = assertions;
        let mut definitions = Vec::new();
        for input in &units {
            definitions.extend(
                adapter
                    .extract_with_session(&input.source, &input.file, &mut session)
                    .unwrap()
                    .definitions,
            );
        }
        let result = session
            .finalize(&files.definitions, &mut definitions)
            .unwrap();
        assert_eq!(
            definitions.len(),
            if limit.is_some() { 0 } else { 2 },
            "{result:?}"
        );
        if let Some(limit) = limit {
            let description = format!("source proof exceeded its {limit} limit");
            assert!(
                result
                    .uncertainties
                    .iter()
                    .any(|issue| issue.message.contains(&description)),
                "{result:?}"
            );
        } else {
            assert!(result.uncertainties.is_empty(), "{result:?}");
        }
    }
}

/// Verify proof passes retain exhaustion and load-work accounting while refusing optional proofs.
#[test]
fn optional_passes_share_exhaustion_without_resetting_load_work() {
    let source = "module Local; def self.safe; end; end; register = method(:Given); register.call('step') { work() }";
    let units = [test_unit(source)];
    let graph = Graph::new(&units, &[]);
    graph.set_proof_limit(2);
    assert!(!graph.charge_proof_work(1));
    assert!(!graph.charge_load_work(1));
    assert!(!graph.budget_exhausted());
    assert!(graph.charge_proof_work(2));
    assert!(graph.begin_proof_pass());
    assert_eq!(graph.budget.get().spent(), (1, 0));
    assert!(graph.budget_exhausted());
    let nodes = descendants(units[0].tree.root_node());
    let references = identifier_references(&nodes, source);
    let mut result = Providers::default();
    graph.isolated_instances(&mut result);
    graph.isolated_namespaces(&mut result);
    graph.local_export_aliases(0, &nodes, &references, &mut BTreeSet::new(), &mut result);
    assert!(result.0.is_empty());
}

/// Verify constructors used before class initialization do not gain isolated-instance proofs.
#[test]
fn isolated_constructor_requires_preceding_class_initialization() {
    let units = [test_unit(
        "instance = Local.new; class Local; def run; end; end; instance.run",
    )];
    let mut result = Providers::default();
    Graph::new(&units, &[]).isolated_instances(&mut result);
    assert!(result.0.is_empty());
}

/// Exercises every optional collector at both exhausted and completed work limits.
#[test]
fn optional_proof_collectors_fail_closed_at_each_work_boundary() {
    let source = "def handler; work(); end; callable = proc { work() }; Given('one', &method(:handler)); Then('two', &callable); register = method(:Given); register.call('three') { work() }; module Local; def self.safe; end; end; Local.safe; factory = -> { Given('four') { work() }; Then('five') { work() } }; factory.call; class LocalInstance; def safe; end; end; instance = LocalInstance.new; instance.safe # binding";
    let units = [test_unit(source)];
    let nodes = descendants(units[0].tree.root_node());
    let references = identifier_references(&nodes, source);
    let assertions = super::super::assertions::AssertionProviders::default();
    let mut exhausted = [false; 5];
    let mut completed = [false; 5];
    for limit in 0..nodes.len() * 4 {
        for collector in 0..5 {
            let graph = Graph::new(&units, &[]);
            graph.set_proof_limit(limit);
            let mut result = Providers::default();
            match collector {
                0 => graph.named_handlers(&mut result, Some(&assertions)),
                1 => graph.isolated_namespaces(&mut result),
                2 => graph.local_export_aliases(
                    0,
                    &nodes,
                    &references,
                    &mut BTreeSet::new(),
                    &mut result,
                ),
                3 => graph.closed_execution(&mut result),
                _ => graph.isolated_instances(&mut result),
            }
            exhausted[collector] |= graph.budget_exhausted();
            completed[collector] |= !graph.budget_exhausted();
            if limit == 0 {
                assert!(
                    result.0.is_empty(),
                    "collector {collector} gained trust without work"
                );
            }
            if !graph.budget_exhausted() {
                let proof = &result.0[&units[0].file.path];
                assert_eq!(
                    match collector {
                        0 => proof.handlers.len(),
                        1 => proof.isolated_constants.len(),
                        2 => proof.calls.len(),
                        3 => proof.executed.len(),
                        _ => proof.isolated_constants.len(),
                    },
                    if matches!(collector, 0 | 1 | 3) { 2 } else { 1 }
                );
            }
        }
    }
    assert_eq!(exhausted, [true; 5]);
    assert_eq!(completed, [true; 5]);
}

/// Counts the growing inherited visited sets against the load-work allowance.
#[test]
fn inherited_ruby_load_resolution_charges_each_visited_set_copy() {
    for (limit, trusted) in [(6, false), (12, true)] {
        let mut graph = Graph::new(&[], &[]);
        graph.set_proof_limit(limit);
        for dependency in 1..=3 {
            let caller = (dependency - 1, 10, 1);
            graph.incoming.insert(dependency, vec![(caller, true)]);
            graph.loads.insert(caller);
        }
        assert_eq!(
            graph.available_with_inheritance((3, 1, 1), (0, 1, 1), &mut BTreeSet::new(), true),
            trusted,
            "{limit}"
        );
        assert_eq!(graph.budget_exhausted(), !trusted, "{limit}");
    }
}

/// Verify load-proof exhaustion leaves no cached authority and dependency-only targets require explicit marking.
#[test]
fn load_proof_work_exhaustion_withdraws_optional_trust() {
    let graph = Graph::new(&[], &[]);
    let limit = crate::resource_limits::MAX_ASSERTION_RESOLUTION_WORK;
    assert!(!graph.charge_load_work(limit));
    assert!(!graph.available((0, 1, 1), (1, 1, 1), &mut BTreeSet::new()));
    assert_eq!(graph.budget.get().spent(), (limit + 1, 0));
    assert!(graph.available_proofs.borrow().is_empty());
    assert!(graph.budget_exhausted());
    let edge = SourceDependency::new(
        crate::model::SourceLocation::new(PathBuf::from("entry.rb"), 1, 1, 1, 1),
        PathBuf::from("consumer.rb"),
    );
    assert!(!edge.dependency_only);
    assert!(edge.with_dependency_only_target(true).dependency_only);
}

/// Verify exhausted load proofs report session uncertainty without losing direct definitions unless later effects invalidate them.
#[test]
fn exhausted_load_proof_reports_incompleteness_without_losing_direct_definitions() {
    use crate::source_adapter::{SourceAdapter, SourceExtractionSession};
    let file = SourceFile {
        path: PathBuf::from("steps.rb"),
        language: crate::ruby::RUBY,
    };
    let mut session = SourceExtractionSession::default();
    session
        .state::<super::super::RubySession>()
        .unwrap()
        .providers = Providers(BTreeMap::new(), Some("work"), None);
    let result = super::super::RubyAdapter
        .extract_with_session(
            "Given('first') { work() }; Then('second') { work() }",
            &file,
            &mut session,
        )
        .unwrap();
    assert_eq!(result.definitions.len(), 2);
    assert!(!result
        .diagnostics
        .iter()
        .any(|d| d.message.contains("work limit")));
    let neighbor = SourceFile {
        path: PathBuf::from("neighbor.rb"),
        language: crate::ruby::RUBY,
    };
    let result = super::super::RubyAdapter
        .extract_with_session("Given('neighbor') { work() }", &neighbor, &mut session)
        .unwrap();
    assert_eq!(result.definitions.len(), 1);
    assert!(!result
        .diagnostics
        .iter()
        .any(|d| d.message.contains("work limit")));
    let finalized = super::super::RubyAdapter
        .finalize_session(&mut session)
        .unwrap();
    assert_eq!(finalized.uncertainties.len(), 1);
    assert!(finalized.uncertainties[0].message.contains("work limit"));
    session
        .state::<super::super::RubySession>()
        .unwrap()
        .effects
        .invalidate(None);
    let finalized = super::super::RubyAdapter
        .finalize_session(&mut session)
        .unwrap();
    let mut definitions = result.definitions;
    finalized.apply(&mut definitions);
    assert!(definitions.is_empty());
    assert_eq!(finalized.uncertainties.len(), 1);
}

/// Provider proofs need a resolvable edge, are absent on cycles and respect file and byte budgets.
#[test]
fn optional_provider_proofs_respect_both_resource_limits() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("alias")).unwrap();
    let provider = "ROOT_GIVEN = method(:Given); module Provider; GIVEN = ::ROOT_GIVEN; end";
    let consumer =
        "require_relative 'provider'; register = Provider::GIVEN; register.call('same') { work() }";
    let files: Vec<_> = [("provider.rb", provider), ("entry.rb", consumer)]
        .into_iter()
        .map(|(name, source)| {
            let path = dir.path().join("alias").join("..").join(name);
            std::fs::write(&path, source).unwrap();
            SourceFile {
                path,
                language: crate::ruby::RUBY,
            }
        })
        .collect();
    let edges = [SourceDependency::new(
        crate::model::SourceLocation::new(files[1].path.clone(), 1, 1, 1, 28),
        crate::config::canonical_platform_path(&files[0].path).unwrap(),
    )];
    let bytes = provider.len() + consumer.len();
    let positive = Providers::collect_with_budget(&files, &edges, (2, bytes)).unwrap();
    assert_eq!(
        positive.get(&files[1].path, consumer).unwrap().calls.len(),
        1
    );
    let mut unavailable = edges.clone();
    unavailable[0].target = dir.path().join("absent.rb");
    assert!(!Providers::collect(&files, &unavailable)
        .unwrap()
        .get(&files[1].path, consumer)
        .is_some_and(|p| !p.calls.is_empty()));
    let mut cycle = edges.to_vec();
    cycle.push(SourceDependency::new(
        edges[0].location.clone(),
        crate::config::canonical_platform_path(&files[1].path).unwrap(),
    ));
    assert!(Providers::collect(&files, &cycle).unwrap().0.is_empty());
    for budget in [(1, bytes), (2, bytes - 1)] {
        assert!(Providers::collect_with_budget(&files, &edges, budget)
            .unwrap()
            .0
            .is_empty());
    }
}

/// Verify a provider unlinked during reading withdraws optional proofs rather than retaining an unusable snapshot.
#[cfg(unix)]
#[test]
fn provider_path_disappearing_during_read_withdraws_optional_proofs() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let file = SourceFile {
        path: root.path().join("steps.rb"),
        language: crate::ruby::RUBY,
    };
    assert!(std::process::Command::new("mkfifo")
        .arg(&file.path)
        .status()
        .unwrap()
        .success());
    let path = file.path.clone();
    // Opening pairs the writer and reader; unlink before sending bytes makes the later
    // canonicalization failure deterministic, without sleeps or filesystem racing.
    let writer = std::thread::spawn(move || {
        let mut pipe = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        pipe.write_all(b"Given('one') { work() }").unwrap();
    });
    let actual = load_units(&[file], (1, 1024)).unwrap();
    writer.join().unwrap();
    assert!(actual.is_none());
}
