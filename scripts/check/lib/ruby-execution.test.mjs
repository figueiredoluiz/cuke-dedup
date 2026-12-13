import assert from "node:assert/strict";
import test from "node:test";
import { discoveredDefinitions, problems, selectionProblems, surplus } from "./ruby-execution.mjs";

/** A malformed discovery list cannot establish exact selection. */
test("discoveredDefinitions parses paths and rejects truncated or repeated entries", () => {
  const lines = ["cuke-dedup: feature suite.feature", "cuke-dedup: definition path with spaces.rb", ""];
  assert.deepEqual(discoveredDefinitions(lines.join("\r\n")), ["path with spaces.rb"]);
  assert.throws(() => discoveredDefinitions([...lines, lines[1]].join("\n")), /discovery list contains duplicate definitions/);
  lines.push("cuke-dedup: diagnostic details omitted after reaching the safety limit");
  assert.throws(() => discoveredDefinitions(lines.join("\n")), /discovery list was truncated/);
});

/** Entry selection is exact even for files that register no steps. */
test("selectionProblems names both missing and unexpected entries", () => {
  assert.deepEqual(selectionProblems(["a.rb", "b.rb"], ["b.rb", "a.rb"]), []);
  assert.deepEqual(selectionProblems(["a.rb"], ["a.rb", "extra.rb"]), ["discovered but not selected: extra.rb"]);
  assert.deepEqual(selectionProblems(["a.rb", "missing.rb"], ["a.rb"]), ["selected but not discovered: missing.rb"]);
});

/** A `steps.rb` Cucumber-expression registration, with optional overrides. */
const registration = (matcher, line = 1, extra = {}) =>
  ({ path: "steps.rb", line, matcherKind: "cucumber-expression", matcher, matcherFlags: "", ...extra });

/** Identity ignores locations but counts duplicates and keeps kind and flags apart. */
test("surplus compares matcher multisets", () => {
  assert.deepEqual(surplus([registration("a", 1)], [registration("a", 9)]), []);
  assert.deepEqual(surplus([registration("a"), registration("a", 2)], [registration("a")]), ['cucumber-expression "a" at steps.rb:2']);
  assert.deepEqual(surplus([registration("a", 1, { matcherKind: "regular-expression" })], [registration("a")]),
    ['regular-expression "a" at steps.rb:1']);
  assert.deepEqual(surplus([registration("a", 1, { matcherKind: "regular-expression", matcherFlags: "i" })],
    [registration("a", 1, { matcherKind: "regular-expression" })]), ['regular-expression "a"/i at steps.rb:1']);
});

/** Each kind of disagreement is reported; agreement reports nothing. */
test("problems name every disagreement", () => {
  const ruby = { registrations: [registration("a")], loadErrors: [], replaced: [] };
  assert.deepEqual(problems({ registrations: [registration("a")] }, ruby), []);
  assert.deepEqual(problems({ registrations: [registration("b")] }, {
    registrations: [registration("a")],
    loadErrors: [{ path: "steps.rb", line: 2, error: "RuntimeError", message: "stop" }],
    replaced: ["Then"],
  }), [
    'extracted but not registered by Ruby: cucumber-expression "b" at steps.rb:1',
    'registered by Ruby but not extracted: cucumber-expression "a" at steps.rb:1',
    "steps.rb:2 fails to load: RuntimeError: stop",
    "step keyword replaced at load time: Then",
  ]);
});
