import assert from "node:assert/strict";
import { test } from "node:test";
import { checkRubySnapshot, readRubySnapshots, RUBY_SUITES } from "../check-real-ruby-corpus.mjs";

const SNAPSHOTS = readRubySnapshots();

/** Read one committed, reviewed baseline without mutating another case. */
function baseline(name) {
  return JSON.parse(JSON.stringify(SNAPSHOTS.get(name)));
}

/** Keep all required reviewed roots measurable without hiding source incompleteness. */
test("all reviewed Ruby scopes retain nonempty findings despite explicit incompleteness", () => {
  assert.deepEqual(RUBY_SUITES, ["cucumber-cucumber-ruby", "cucumber-aruba", "middleman-middleman"]);
  assert.deepEqual([...SNAPSHOTS.keys()], RUBY_SUITES);
  for (const name of RUBY_SUITES) {
    const snapshot = baseline(name);
    assert.equal(snapshot.census.corpusIncomplete, true);
    assert.doesNotThrow(() => checkRubySnapshot(name, snapshot));
  }
});

/** Reject weakened baselines on each evidence axis while retaining positive controls. */
test("reviewed Ruby floors reject empty, unmeasured and weakened baselines", () => {
  const cases = [
    ["definitions", (s) => { s.census.definitions = 0; }, /definition floor/],
    ["features", (s) => { s.census.featureSteps = 0; }, /feature step floor/],
    ["framework", (s) => { s.census.frameworks["cucumber-ruby"] = 0; }, /Ruby definition floor/],
    ["category", (s) => { s.census.findings["duplicate-handler"] = 0; }, /duplicate-handler floor/],
    ["no evidence", (s) => { s.findings["duplicate-handler"] = []; }, /duplicate-handler evidence floor/],
    ["suppressed", (s) => { s.census.suppressed = 1; }, /suppressed findings/],
    ["truncated", (s) => { s.census.candidates.truncated = true; }, /truncated candidates/],
    ["skipped", (s) => { s.census.candidates.skipped = 1; }, /skipped comparisons/],
    ["unmeasured", (s) => { s.census.candidates.evaluated = 0; }, /candidate work floor/],
    ["no pairs", (s) => { s.census.pairs.evaluated = 0; }, /pair work floor/],
  ];
  for (const name of RUBY_SUITES) {
    assert.doesNotThrow(() => checkRubySnapshot(name, baseline(name)));
    for (const [label, change, cause] of cases) {
      const snapshot = baseline(name);
      change(snapshot);
      assert.throws(() => checkRubySnapshot(name, snapshot), cause, `${name}: ${label}`);
    }
  }
  const middleman = baseline("middleman-middleman");
  middleman.census.findings["near-duplicate-step"] = 2;
  assert.throws(() => checkRubySnapshot("middleman-middleman", middleman), /near-duplicate-step floor/);
});

/** Refuse missing snapshots and evidence from an unreviewed suite or framework. */
test("reviewed Ruby scopes reject missing or foreign snapshot evidence", () => {
  assert.throws(() => checkRubySnapshot("unknown", baseline(RUBY_SUITES[0])), /unreviewed Ruby suite/);
  assert.throws(() => checkRubySnapshot(RUBY_SUITES[0], null), /missing snapshot evidence/);
  const snapshot = baseline(RUBY_SUITES[0]);
  snapshot.framework = "cucumber-js";
  assert.throws(() => checkRubySnapshot(RUBY_SUITES[0], snapshot), /Ruby framework/);
});
