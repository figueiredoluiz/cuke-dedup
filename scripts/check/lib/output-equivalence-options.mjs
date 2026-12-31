import assert from "node:assert/strict";
import { parseArgs } from "node:util";

/** Validate the checker's existing options before repository lookup or binary construction. */
export function equivalenceOptions(args, suiteNames) {
  const { values, positionals } = parseArgs({
    args, allowPositionals: true,
    options: { ref: { type: "string" }, suites: { type: "string" } },
  });
  assert.ok(positionals.length <= 1, "expected at most one candidate binary");
  assert.notEqual(values.ref, "", "--ref must not be empty");
  assert.notEqual(positionals[0], "", "candidate must not be empty");
  const selected = values.suites === undefined ? [...suiteNames] : values.suites.split(",");
  for (const suite of selected) {
    assert.ok(suiteNames.includes(suite), `unknown suite ${suite}; known: ${suiteNames.join(", ")}`);
  }
  return { ref: values.ref ?? null, selected, candidate: positionals[0] ?? "target/release/cuke-dedup" };
}
