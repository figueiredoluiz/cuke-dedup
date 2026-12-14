# Contributing to CukeDedup

Thanks for helping. This page covers what you need to open a pull request. Maintainer detail
(gates, coverage rules, corpus and benchmark tooling) is in [docs/development.md](docs/development.md);
release steps are in [docs/releasing.md](docs/releasing.md).

## Reporting a bug

Include a small `.feature` file and a step-definition sample. Remove application secrets and
identifiers first.

## Setup

| Tool | Version | Notes |
| --- | --- | --- |
| Rust (rustup) | `1.100.0` pinned in `rust-toolchain.toml` | Development, rust-analyzer and release builds. |
| Rust MSRV | `1.100` in `Cargo.toml` | Same release as the pin. CI tests it and current stable. |
| Node.js | 24 LTS | npm launcher and check scripts. CI also tests Node.js 20. |
| Python 3 | 3.11 or later; 3.15 for TOML 1.1, which Cargo reads | Release packaging, docstring checks and the TOML reader of `check:versions` and `bump:version` (`python` on Windows). |
| Gitleaks, actionlint | current | Secret scan and workflow lint in the hooks. |

Install the Rust tools once:

```sh
rustup toolchain install 1.100.0 --profile minimal --component clippy,rustfmt,llvm-tools-preview
rustup toolchain install stable --profile minimal --component clippy,rustfmt
cargo install cargo-llvm-cov --locked
cargo install cargo-audit --version 0.22.2 --locked
cargo install cargo-deny --version 0.20.2 --locked
cargo +stable install cargo-shear --version 1.13.4 --locked
cargo install cargo-mutants --version 27.1.0 --locked
```

Install the check tools and enable the hooks:

```sh
npm ci --prefix scripts/check/tools
git config core.hooksPath .githooks
```

The commit hook checks the staged patch for secrets, whitespace errors and malformed npm manifests. The push hook checks the outgoing range on a clean checkout, including function documentation for source edits and workflow lint for workflow or local Action metadata edits. Fetch `origin main` before the first push of a new branch.

Set `CUKE_STATIC_ANALYSIS=1` when committing or pushing to run the advisory Clippy pilot. It uses the project's pinned toolchain to report `expect_used` in changed production configuration and discovery files from the staged or outgoing snapshot. The pilot keeps its own Cargo package and build caches under Git metadata. Warnings and incomplete runs are advisory.

If the pilot reports unconfirmed Windows Cargo cleanup, restart Windows. Then remove the reported `advisory-clippy-target.cleanup-required` file and retry.

## Running the checks

| Command | What it does |
| --- | --- |
| `scripts/check/preflight.sh` | Whitespace, `rustfmt`, Ruby keyword table, checker unit tests, language boundaries, docs parity. Fastest feedback. |
| `scripts/check/check.sh --quick` | Preflight plus clippy and the test suite. Run when changing Rust behavior. |
| `scripts/check/check.sh` | Run the complete project checks on demand. |
| `cargo test --all-targets --all-features --locked` | Unit and integration tests only. |
| `cargo build --release --locked && npm run corpus:check` | End-to-end corpus, recall and reporter parity. Needs a fresh release build. |
| `node scripts/check/check-docstrings.mjs --base origin/main` | Every function touched by the branch needs a doc comment; CI checks the complete PR. |

Build the release binary before any corpus or benchmark command; the checkers run whatever binary
is on disk.

## Making a change

- Keep the boundaries: source adapter -> shared IR -> analysis -> reporters.
- Every bug fix adds a focused regression test. Prefer small inline fixtures. Never commit
  third-party repositories or private code.
- New functionality adds tests for its public behaviour and failure modes. Parser and discovery
  changes add adversarial cases, not only happy paths.
- Output is deterministic. Keep ordering and the JSON schema unless the change introduces a
  documented schema version. A reporter change keeps active finding counts, rule, message and
  location evidence, and threshold results equal across terminal, JSON, JSONL, HTML and SARIF.
- A public type returned by the analyzer is `#[non_exhaustive]`; a type callers construct stays
  exhaustive. `src/lib.rs` lists the constructed types.
- Document every function you touch with a one-line doc comment, tests included.
- Commit subjects use Conventional Commits with a scope, `type(scope): summary`, for example
  `fix(gherkin): keep outline headers after a stray angle bracket`.
- Do not edit generated release assets or commit build output.

## Corpus cases

End-to-end fixtures live in [`fixtures/corpus`](fixtures/corpus/README.md); exact findings that
must stay detectable, deliberate non-findings and budgeted known misses live in
[`fixtures/recall`](fixtures/recall/README.md). Add a case for parser, discovery, policy or
reporting regressions. State in a comment which property the case pins, and include a control
that fails if the analyzer stops reporting the rule. Never add a known miss to make CI pass.

## Pull requests

- Describe the user-visible problem, the chosen behaviour and the validation you ran.
- One behaviour class per pull request. Maintainers may ask to split a change that mixes parser,
  rule, reporter and distribution work.
- Run the closest regression before opening the PR. CI selects jobs from the complete change.
- CI runs on Linux, macOS and Windows: tests at the MSRV and on stable, coverage (97% line floor),
  clippy and rustdoc, dependency policy, secret history scan, the parser fuzz target, clean-room
  Cargo and npm installs, the corpus and reporter parity, the npm launcher, and release packaging.
  Hosted CodeRabbit reviews every pull request.

The project maintainer has final responsibility for scope, compatibility and release decisions.
