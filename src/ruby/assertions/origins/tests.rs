use super::*;
use crate::source_adapter::SourceFile;

/// Checks work exhaustion, dependency context, and configured-origin controls.
#[test]
fn origin_work_limits_never_publish_partial_authority() {
    let root = tempfile::tempdir().unwrap();
    let sources = [
        ("provider.rb", "module Assertions; def self.expect(actual); actual; end; end"),
        ("fixture.rb", "require_relative 'provider'; module Fixture; EXPECT = Assertions.method(:expect); end"),
        ("steps.rb", "require_relative 'fixture'; check = Fixture::EXPECT; Given('same') { check.call(value).to_be(1) }"),
    ];
    let files: Vec<_> = sources
        .iter()
        .map(|(name, source)| {
            let path = root.path().join(name);
            std::fs::write(&path, source).unwrap();
            SourceFile {
                path,
                language: crate::ruby::RUBY,
            }
        })
        .collect();
    let units = super::super::super::providers::load_units(&files, (3, 4096))
        .unwrap()
        .unwrap();
    let edges: Vec<_> = [1, 2]
        .into_iter()
        .map(|index| {
            let unit = &units[index];
            SourceDependency::new(
                unit.columns.location(
                    &unit.file,
                    unit.tree.root_node().named_child(0).unwrap(),
                    &unit.source,
                ),
                units[index - 1].canonical_path.clone(),
            )
        })
        .collect();
    let mut exhausted = false;
    let mut complete_from = None;
    for budget in 0..4000 {
        match Origins::collect(&units, &edges, &["provider".into()], None, budget) {
            None => exhausted = true,
            Some(origins) => {
                complete_from.get_or_insert(budget);
                assert_eq!(origins[&files[2].path].factories.len(), 1);
            }
        }
    }
    assert!(exhausted);
    // The first complete budget is the total charge on this graph, so a dropped or moved
    // charge shifts it.
    assert_eq!(complete_from, Some(3148));
    let absolute = units[0].canonical_path.to_string_lossy().into_owned();
    let origins = Origins::collect(&units, &edges, &[absolute], None, usize::MAX).unwrap();
    assert!(origins[&files[2].path]
        .factories
        .values()
        .all(|factory| factory.trusted));
    let mut missing_call = edges[1].clone();
    missing_call.location.line = 999;
    missing_call.target = units[0].canonical_path.clone();
    let contexts = preceding_context(
        1,
        &units,
        &[edges[1].clone(), missing_call],
        &BTreeMap::new(),
        0,
        &mut WorkBudget::new(usize::MAX),
    )
    .unwrap();
    assert!(contexts.0.is_empty() && contexts.1.is_empty());
    std::fs::write(&files[1].path, "later { require_relative 'provider' }").unwrap();
    let nested = super::super::super::providers::load_units(&files, (3, 4096))
        .unwrap()
        .unwrap();
    let call = descendants(nested[1].tree.root_node())
        .into_iter()
        .find(|node| {
            node.child_by_field_name("method")
                .is_some_and(|method| text(method, &nested[1].source) == "require_relative")
        })
        .unwrap();
    let nested_edge = SourceDependency::new(
        nested[1]
            .columns
            .location(&nested[1].file, call, &nested[1].source),
        nested[0].canonical_path.clone(),
    );
    assert!(preceding_context(
        0,
        &nested,
        &[nested_edge],
        &BTreeMap::new(),
        0,
        &mut WorkBudget::new(usize::MAX)
    )
    .is_none());
    for (depth, budget) in [(32, usize::MAX), (0, 0), (0, 8)] {
        let mut work = WorkBudget::new(budget);
        assert!(preceding_context(1, &units, &edges, &BTreeMap::new(), depth, &mut work).is_none());
        if depth == 32 {
            // The depth cut still charges its visit, so a deep chain cannot hide work.
            assert_eq!(work.spent(), units.len() + edges.len());
        }
    }
    let node = units[2].tree.root_node().named_child(1).unwrap();
    assert!(resolve(
        node,
        &units[2].source,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &units,
        32
    )
    .is_none());
}

mod constructor_budget {
    use super::*;
    use crate::model::{Rule, SourceLocation, StepDefinition};
    use crate::ruby::providers::Unit;
    use crate::source_adapter::SourceExtractionSession;

    type Findings = Vec<(Rule, usize, Vec<usize>)>;
    type Outcome = ((bool, bool), usize, usize, Findings);

    /// Writes one owned source or configuration file.
    fn ruby_write(root: &Path, name: &str, source: impl AsRef<[u8]>) {
        std::fs::write(root.join(name), source).unwrap();
    }

    /// Creates closed constructors, opposing assertions and independent direct handlers.
    fn ruby_constructor_fixture(
        extra: usize,
        conflicting: bool,
        constructors: usize,
    ) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        ruby_write(
            root.path(),
            "provider.rb",
            "module Assertions; def self.expect(actual); actual; end; end\n",
        );
        let second = if conflicting { 2 } else { 1 };
        let setup: String = (0..constructors).map(|index| format!(
            "class BoundChecks{index}\n def initialize(check); @check = check; end\n def run(value); @check.call(value); end\nend\nbound{index} = BoundChecks{index}.new(check)\n"
        )).collect();
        ruby_write(root.path(), "steps.rb", format!(
            "require_relative 'provider'\ncheck = Assertions.method(:expect)\n{setup}Then('target first') {{ check.call(value).to_be(1) }}\nThen('target second') {{ check.call(value).to_be({second}) }}\nThen('direct first') {{ plain() }}\nThen('direct second') {{ plain() }}\n"
        ));
        for index in 0..extra {
            ruby_write(
                root.path(),
                &format!("unrelated{index}.rb"),
                "0\n".repeat(16),
            );
        }
        ruby_write(
            root.path(),
            ".cuke-dedup.json",
            r#"{"threshold":100,"rules":{"unused-definition":"off"}}"#,
        );
        root
    }

    /// Loads a stable provider-first selection without directory enumeration assumptions.
    fn ruby_units(root: &Path, extra: usize) -> Vec<Unit> {
        let names = ["provider.rb".to_owned(), "steps.rb".to_owned()]
            .into_iter()
            .chain((0..extra).map(|index| format!("unrelated{index}.rb")));
        let files: Vec<_> = names
            .map(|name| SourceFile {
                path: root.join(name),
                language: crate::ruby::RUBY,
            })
            .collect();
        crate::ruby::providers::load_units(&files, (8, 32_768))
            .unwrap()
            .unwrap()
    }

    /// Creates the actual provider-load edge from the parsed root call.
    fn ruby_edges(units: &[Unit]) -> Vec<SourceDependency> {
        let steps = &units[1];
        vec![SourceDependency::new(
            steps.columns.location(
                &steps.file,
                steps.tree.root_node().named_child(0).unwrap(),
                &steps.source,
            ),
            units[0].canonical_path.clone(),
        )]
    }

    /// Prepares normal registration evidence, then applies the isolated assertion work budget.
    fn ruby_prepare(
        root: &Path,
        units: &[Unit],
        edges: &[SourceDependency],
        configured: &[String],
        budget: usize,
    ) -> (SourceExtractionSession, (bool, bool)) {
        let files: Vec<_> = units.iter().map(|unit| unit.file.clone()).collect();
        let mut session = SourceExtractionSession::new(root).with_dependencies(edges);
        session
            .state::<crate::ruby::RubySession>()
            .unwrap()
            .assertion_modules = configured.to_vec();
        let adapter = crate::source_adapter::adapter_for_language(crate::ruby::RUBY).unwrap();
        adapter.prepare_session(&files, &mut session).unwrap();
        let state = session.state::<crate::ruby::RubySession>().unwrap();
        state.assertions =
            crate::ruby::assertions::AssertionProviders::from_units_with_registrations(
                units,
                edges,
                configured,
                budget,
                Some(&state.providers),
            );
        let publication = state
            .assertions
            .get(&units[1].file.path, &units[1].source)
            .map(|bindings| (true, !bindings.factories.is_empty()))
            .unwrap_or((false, false));
        (session, publication)
    }

    /// Checks final definition locations and returns analysis endpoints as fixture indices.
    fn ruby_outcome(
        root: &Path,
        units: &[Unit],
        edges: &[SourceDependency],
        configured: &[String],
        budget: usize,
    ) -> Outcome {
        let (mut session, publication) = ruby_prepare(root, units, edges, configured, budget);
        let adapter = crate::source_adapter::adapter_for_language(crate::ruby::RUBY).unwrap();
        let mut definitions = Vec::new();
        for unit in units {
            definitions.extend(
                adapter
                    .extract_with_session(&unit.source, &unit.file, &mut session)
                    .unwrap()
                    .definitions,
            );
        }
        let files: Vec<_> = units.iter().map(|unit| unit.file.clone()).collect();
        let finalized = session.finalize(&files, &mut definitions).unwrap();
        let count = definitions.len();
        let findings = ruby_findings(root, &units[1], definitions);
        (publication, count, finalized.uncertainties.len(), findings)
    }

    /// Asserts real extraction endpoints before normalizing the final analyzer findings.
    fn ruby_findings(root: &Path, unit: &Unit, definitions: Vec<StepDefinition>) -> Findings {
        let lines: Vec<_> = unit
            .source
            .lines()
            .enumerate()
            .filter_map(|(index, line)| line.starts_with("Then(").then_some(index + 1))
            .collect();
        assert_eq!(
            definitions
                .iter()
                .map(|definition| definition.location.line)
                .collect::<Vec<_>>(),
            lines
        );
        let config = crate::config::Config::load(root, Default::default()).unwrap();
        let result = crate::analysis::analyze_with_diagnostics(definitions, vec![], &config)
            .unwrap()
            .result;
        let index = |location: &SourceLocation| {
            assert_eq!(location.path, unit.file.path);
            lines
                .iter()
                .position(|line| *line == location.line)
                .unwrap()
        };
        result
            .findings
            .iter()
            .map(|finding| {
                (
                    finding.rule,
                    index(&finding.primary),
                    finding.related.iter().map(&index).collect(),
                )
            })
            .collect()
    }

    /// Separates optional assertion findings from direct findings and untrusted ordinary calls.
    fn expected_outcome(configured: bool, conflicting: bool, admitted: bool) -> Outcome {
        let mut findings = vec![(Rule::DuplicateHandler, 2, vec![3])];
        if admitted && (!conflicting || !configured) {
            let rule = if conflicting {
                Rule::ParameterizationCandidate
            } else {
                Rule::DuplicateHandler
            };
            findings.insert(0, (rule, 0, vec![1]));
        }
        (
            (admitted, admitted && configured),
            4,
            usize::from(configured && !admitted),
            findings,
        )
    }

    /// Pins repeated project-scan admission and atomic publication with final finding controls.
    #[test]
    fn constructor_project_work_preserves_outcomes_at_exact_boundaries() {
        // Each reached allocation and declaration scan costs one named-node project traversal.
        // The two-constructor rows also refuse after an earlier constructor proof was collected.
        for (extra, constructors, project_nodes, minimum) in [
            (0, 1, 104, 2717),
            (3, 1, 155, 2993),
            (0, 2, 132, 3652),
            (3, 2, 183, 4030),
        ] {
            for conflicting in [false, true] {
                let root = ruby_constructor_fixture(extra, conflicting, constructors);
                let units = ruby_units(root.path(), extra);
                let edges = ruby_edges(&units);
                assert_eq!(
                    units
                        .iter()
                        .map(|unit| descendants(unit.tree.root_node()).len())
                        .sum::<usize>(),
                    project_nodes
                );
                for configured in [vec![], vec!["provider".to_owned()]] {
                    for budget in [minimum, minimum + 1, minimum - 1] {
                        assert_eq!(ruby_outcome(root.path(), &units, &edges, &configured, budget),
                            expected_outcome(!configured.is_empty(), conflicting, budget >= minimum),
                            "extra={extra}; constructors={constructors}; conflict={conflicting}; configured={configured:?}; budget={budget}");
                    }
                }
            }
        }
    }

    /// Builds scan controls without changing the final-outcome fixture contract.
    fn ruby_scan_fixture(
        constructors: usize,
        duplicate: bool,
        inherited: bool,
    ) -> (tempfile::TempDir, Vec<Unit>) {
        let root = ruby_constructor_fixture(0, false, constructors);
        let path = root.path().join("steps.rb");
        let mut source = std::fs::read_to_string(&path).unwrap();
        if duplicate {
            source.push_str("other = BoundChecks0.new(check)\n");
        }
        if inherited {
            source = source.replace("class BoundChecks0", "class BoundChecks0 < Parent");
        }
        std::fs::write(path, source).unwrap();
        let units = ruby_units(root.path(), 0);
        (root, units)
    }

    /// Returns complete injected proof counts under one caller-owned budget.
    fn injected_counts(
        units: &[Unit],
        project_nodes: usize,
        work: &mut WorkBudget,
    ) -> Option<(usize, usize)> {
        let values = BTreeMap::from([(
            "check".to_owned(),
            Some(Value::Callable(Callable {
                owner: "Assertions".to_owned(),
                trusted: true,
                proxy: false,
                denied: false,
                negated: false,
            })),
        )]);
        injected_origins(
            units[1].tree.root_node(),
            &units[1].source,
            &values,
            &BTreeMap::new(),
            units,
            project_nodes,
            work,
        )
        .map(|(arguments, factories)| (arguments.len(), factories.len()))
    }

    /// Charges each reached scan and discards accumulated proofs on any refusal.
    #[test]
    fn constructor_scan_admission_is_atomic_and_skips_unreached_passes() {
        for (constructors, duplicate, inherited, scans, proofs) in [
            (1, false, false, 2, 1),
            (2, false, false, 4, 2),
            (1, true, false, 2, 0),
            (1, false, true, 1, 0),
        ] {
            let (_root, units) = ruby_scan_fixture(constructors, duplicate, inherited);
            let project_nodes: usize = units
                .iter()
                .map(|unit| descendants(unit.tree.root_node()).len())
                .sum();
            let required = project_nodes * scans;
            for budget in [0, project_nodes - 1, required - 1, required] {
                let mut work = WorkBudget::new(budget);
                let result = injected_counts(&units, project_nodes, &mut work);
                assert_eq!(
                    work.spent(),
                    (budget / project_nodes + 1).min(scans) * project_nodes
                );
                assert_eq!(result,
                    (budget == required).then_some((proofs, proofs)),
                    "constructors={constructors}; duplicate={duplicate}; inherited={inherited}; budget={budget}");
            }
            let mut exhausted = WorkBudget::new(0);
            assert!(exhausted.charge(1));
            assert!(injected_counts(&units, project_nodes, &mut exhausted).is_none());
        }
    }
}
