#!/usr/bin/env bash

set -euo pipefail

mode="full"
if (( $# > 1 )); then
  echo "usage: scripts/check/check.sh [--quick|--full]" >&2
  exit 2
fi
case "${1:-}" in
  "") ;;
  --quick) mode="quick" ;;
  --full) ;;
  *)
    echo "usage: scripts/check/check.sh [--quick|--full]" >&2
    exit 2
    ;;
esac

project_root="$(git rev-parse --show-toplevel)"
cd "$project_root"

scripts/check/preflight.sh

check_actions="${CUKE_DEDUP_CHECK_ACTIONS:-}"
if [[ -z "$check_actions" ]]; then
  check_actions=0
  if [[ "$mode" == "full" ]] ||
    git diff --cached --name-only --diff-filter=ACMRD | grep -E '^(action\.ya?ml|\.github/(actions|workflows)/)' >/dev/null; then
    check_actions=1
  fi
fi
if [[ "$check_actions" != "0" && "$check_actions" != "1" ]]; then
  echo "CUKE_DEDUP_CHECK_ACTIONS must be 0 or 1." >&2
  exit 2
fi

check_dependencies="${CUKE_DEDUP_CHECK_DEPENDENCIES:-}"
if [[ -z "$check_dependencies" ]]; then
  check_dependencies=0
  if [[ "$mode" == "full" ]] ||
    git diff --cached --name-only --diff-filter=ACMRD | grep -E '(^|/)(Cargo\.toml|Cargo\.lock|deny\.toml)$' >/dev/null; then
    check_dependencies=1
  fi
fi
if [[ "$check_dependencies" != "0" && "$check_dependencies" != "1" ]]; then
  echo "CUKE_DEDUP_CHECK_DEPENDENCIES must be 0 or 1." >&2
  exit 2
fi

cargo +stable clippy --all-targets --all-features --locked -- -D warnings
# The capture records every Ruby source the tests feed the analyzer, including inline ones, so
# real Ruby can compile them.
ruby_sources="$(mktemp -d)"
parity_report=""
# One EXIT trap for every temporary path, so a failing step still removes them.
trap 'rm -rf ${ruby_sources:+"$ruby_sources"} ${parity_report:+"$parity_report"}' EXIT
CUKE_DEDUP_RUBY_SOURCE_CAPTURE="$ruby_sources" cargo +stable test --all-targets --all-features --locked
# A rejected source stays on disk for inspection; the trap skips an emptied path.
if ! node scripts/check/check-ruby-syntax.mjs --captured "$ruby_sources"; then
  echo "Captured Ruby sources kept in $ruby_sources" >&2
  ruby_sources=""
  exit 1
fi
rm -rf "$ruby_sources"

if [[ "$mode" == "full" ]]; then
  RUSTDOCFLAGS="-D warnings" cargo +stable doc --no-deps --all-features --locked
  cargo +stable package --list --allow-dirty >/dev/null
  cargo +stable build --release --locked
  RUSTUP_TOOLCHAIN=stable bash scripts/check/check-identifier-growth.sh
  node scripts/check/check-corpus.mjs target/release/cuke-dedup fixtures/corpus
  # Matcher compilation is windowed, and every fixture is far smaller than the default window, so
  # the default run never crosses a window boundary. Forcing one definition per window makes every
  # pair cross-window and exercises the merge paths — notably that a proven ambiguity split across
  # windows still withholds the overlap finding that `ambiguous-step` owns.
  CUKE_DEDUP_MATCHER_WINDOW=1 node scripts/check/check-corpus.mjs target/release/cuke-dedup fixtures/corpus
  node scripts/check/check-ruby-parity.mjs --regression target/release/cuke-dedup
  node scripts/check/check-ruby-execution.mjs target/release/cuke-dedup
  parity_report="$(mktemp)"
  node scripts/check/check-language-parity.mjs --regression target/release/cuke-dedup "$parity_report"
  node scripts/check/check-memory.mjs target/release/cuke-dedup
  node scripts/check/check-duplication.mjs
  CUKE_DEDUP_BENCH_SMOKE=1 CUKE_DEDUP_BENCH_REPEATS=1 \
    node scripts/benchmark/benchmark-analysis.mjs target/release/cuke-dedup >/dev/null
fi

npm test
npm run skills:check
npm run check:versions

if [[ "$mode" == "full" ]]; then
  node --test scripts/check/preflight.test.mjs
  npm run pack:check
  node scripts/release/prepare-npm-packages.mjs --check
fi

python3 -m unittest discover -s scripts/release -p 'test_*.py'
python3 -m unittest discover -s scripts/check -p 'test_*.py'

if [[ "$check_actions" == "1" ]]; then
  if ! command -v actionlint >/dev/null 2>&1; then
    echo "actionlint is required by the full gate and when GitHub Actions files change." >&2
    echo "Install it from: https://github.com/rhysd/actionlint" >&2
    exit 1
  fi
  actionlint .github/workflows/*.yml
fi

if [[ "$check_dependencies" == "1" ]]; then
  if ! cargo audit --version >/dev/null 2>&1; then
    echo "cargo-audit is required by the full gate and when Rust dependency files change." >&2
    echo "Install it with: cargo +stable install cargo-audit --version 0.22.2 --locked" >&2
    exit 1
  fi
  if ! cargo deny --version >/dev/null 2>&1; then
    echo "cargo-deny is required by the full gate and when Rust dependency policy files change." >&2
    echo "Install it with: cargo +stable install cargo-deny --version 0.20.2 --locked" >&2
    exit 1
  fi
  if ! cargo shear --version >/dev/null 2>&1; then
    echo "cargo-shear is required by the full gate and when Rust dependency files change." >&2
    echo "Install it with: cargo +stable install cargo-shear --version 1.13.4 --locked" >&2
    exit 1
  fi
  cargo audit --deny warnings
  cargo audit --deny warnings --file fuzz/Cargo.lock
  cargo deny check advisories bans licenses sources
  cargo deny --manifest-path fuzz/Cargo.toml check advisories bans licenses sources
  cargo shear --deny-warnings
  (cd fuzz && cargo shear --deny-warnings)
fi
