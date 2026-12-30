# Adding a source language

Start with one observed behavior and an original fixture that pins final analyzer output. Treat source selection, definition extraction, Gherkin parsing and handler semantics as separate evidence. The [adapter and parity reference](development.md#language-adapters-and-parity) describes the current extension points.

## Establish the boundary

- Pin the runtime or framework revision used to investigate the input. Keep third-party source outside the repository; write a minimized, owned fixture.
- State the admitted registration and handler forms, source-selection rules, required findings, required non-findings and conservative outcome for unresolved provenance. Include syntax forms and execution order that could invalidate the proof.
- Record a current unsupported result before adding extraction. Count selected definition files, extracted definitions, parsed features and concrete steps independently. Check diagnostics and exit status separately from findings.
- Keep a supported-language control beside the new input. It must still extract definitions and produce a real finding, so disabling discovery or detection cannot satisfy the regression.

The [unsupported Java fixture](../fixtures/unsupported-java/README.md) is a boundary example. Its two annotations are not extracted: default discovery selects zero definition files, parses one feature and one step, warns, and reports zero findings. Default exit is `0`; `--require-definitions` returns `2` with a summary still present. The current `corpus.incomplete` and `analysis.incomplete` fields remain `false` because they describe the selected supported inputs; they do not certify Java support. The [CLI regression](../tests/unsupported_sources.rs) also checks real JavaScript and Ruby duplicate-matcher findings beside that Java source in both modes. It does not compile or execute Java.

## Keep responsibilities separate

| Layer | Work to establish before claiming support |
| --- | --- |
| Selection and inputs | Define default versus explicit patterns, source filtering, excludes, file ownership and bounded reads. Cover ordinary paths and affected native spelling, denied-access and work-limit cases. |
| Language adapter | Extract definitions and parameter types through the existing [source adapter contracts](../src/source_adapter.rs). Classify extraction diagnostics explicitly and test the effect of unresolved or unparseable admitted input. |
| Dependencies and configuration | If needed, use the existing session and discovery hooks. Verify load order, missing or excluded dependencies, configuration validation and every consumer of a new input source. |
| Semantic representation | Preserve matcher identity, callable scope, effects and assertion provenance in the shared IR. Unsupported or unknown provenance must not grant optional trust. |
| Shared analysis and reports | Assert actual candidate selection and final findings, exact rule and locations, corpus and analysis completeness, truncation, diagnostics and applicable exit behavior. |

Keep language grammar and framework provenance in the frontend. Reuse shared analysis and reporting, preserving the [language-boundary check](development.md#language-boundary). Adding a file suffix alone does not establish that registrations or handlers are understood.

## Define the outcome matrix

| Input class | Required control |
| --- | --- |
| Equivalent supported behavior | A positive finding survives with the expected extracted definitions and finding endpoints. |
| Conflicting behavior | The inappropriate handler finding is absent, while an independent positive pair still reports. Assert per rule: conflicting handlers can still legitimately share a matcher. |
| Unknown or rebound provenance | Pin the documented conservative result, including any diagnostics and completeness effects. Unknown provenance cannot create assertion or registration authority. |
| Unselected or unsupported source | Check selection and Gherkin counts separately; preserve the existing warning/refusal contract and supported controls. |
| Malformed, denied or bounded input | Distinguish an operational error from recoverable incomplete extraction. Verify the cause and retained independent findings under the relevant flags. |

Run the runtime and analyzer on the same owned inputs when asserting equivalence. A parser accepting syntax, a different fingerprint, a coverage percentage or a successful exit alone cannot establish semantic correctness. Add counterfactuals that would fail if parsing became empty, the positive finding disappeared or trust spread to an unrelated origin.

## Validate and document the supported subset

Use the existing suites as examples, then add the new language's own outcomes:

```sh
cargo test --locked --test unsupported_sources
cargo test --locked --test frontend_conformance
npm run docs:check
```

The [frontend conformance suite](../tests/frontend_conformance.rs) covers its listed selection and adapter cases; it does not prove every syntax form. The unsupported-source suite pins the Java limitation and its supported controls. Passing either suite does not establish support for another language.

- Test the new adapter on supported, conflicting and uncertain final outcomes, including affected platform and resource boundaries. Keep regressions with the implementation.
- Use original synthetic inputs for repository fixtures. Follow the [corpus label contract](../fixtures/recall/README.md) for labelled groups and the existing [census and parity contracts](../fixtures/ruby-parity/README.md) where applicable; an inventory mapping is not semantic parity.
- Document supported forms, unresolved cases, default/explicit selection and flag behavior in the discovery reference. Keep [incomplete-corpus guidance](discovery/incomplete-corpora.md) consistent with the actual reports.
- Qualify claims with pinned runtime comparisons and reviewed real-project findings. Record recall gaps and false positives separately; an unsupported fixture does not become a support claim when its test passes.
