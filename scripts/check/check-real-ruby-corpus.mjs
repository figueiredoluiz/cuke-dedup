import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { devNull } from "node:os";
import { dirname, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath, pathToFileURL } from "node:url";
import { assertSanitized } from "../evaluate/lib/real-corpus.mjs";
import { childEnv, spawnExited } from "./lib/spawn-exited.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const FLOORS = new Map([
  ["cucumber-cucumber-ruby", { definitions: 6, steps: 23, work: 3, findings: { "duplicate-handler": 2 } }],
  ["cucumber-aruba", { definitions: 18, steps: 1528, work: 3, findings: { "duplicate-handler": 3 } }],
  ["middleman-middleman", { definitions: 41, steps: 3101, work: 5, findings: { "duplicate-handler": 3, "near-duplicate-step": 3 } }],
]);
export const RUBY_SUITES = Object.freeze([...FLOORS.keys()]);

/** Read the fixed reviewed baselines from paths anchored to this command. */
export function readRubySnapshots() {
  return new Map([
    ["cucumber-cucumber-ruby", JSON.parse(readFileSync(resolve(ROOT, "evaluation/real/snapshots/cucumber-cucumber-ruby.json"), "utf8"))],
    ["cucumber-aruba", JSON.parse(readFileSync(resolve(ROOT, "evaluation/real/snapshots/cucumber-aruba.json"), "utf8"))],
    ["middleman-middleman", JSON.parse(readFileSync(resolve(ROOT, "evaluation/real/snapshots/middleman-middleman.json"), "utf8"))],
  ]);
}

/** Require measured Ruby work and reviewed finding categories before comparing a baseline. */
export function checkRubySnapshot(name, snapshot) {
  const floor = FLOORS.get(name);
  assert.ok(floor, `unreviewed Ruby suite: ${name}`);
  assert.ok(snapshot && typeof snapshot === "object", `${name}: missing snapshot evidence`);
  assertSanitized(snapshot);
  assert.equal(snapshot.suite, name, `${name}: snapshot suite`);
  assert.equal(snapshot.framework, "cucumber-ruby", `${name}: Ruby framework`);
  const census = snapshot.census;
  assert.ok(census.definitions >= floor.definitions, `${name}: definition floor`);
  assert.ok(census.featureSteps >= floor.steps, `${name}: feature step floor`);
  assert.ok(census.frameworks["cucumber-ruby"] >= floor.definitions, `${name}: Ruby definition floor`);
  const findings = new Map(Object.entries(census.findings));
  const evidence = new Map(Object.entries(snapshot.findings));
  for (const [rule, count] of Object.entries(floor.findings)) {
    assert.ok(findings.get(rule) >= count, `${name}: ${rule} floor`);
    assert.ok((evidence.get(rule)?.length ?? 0) >= count, `${name}: ${rule} evidence floor`);
  }
  assert.equal(census.suppressed, 0, `${name}: suppressed findings`);
  assert.equal(census.truncatedFindings, 0, `${name}: truncated findings`);
  assert.equal(census.candidates.truncated, false, `${name}: truncated candidates`);
  assert.equal(census.candidates.skipped, 0, `${name}: skipped comparisons`);
  assert.ok(census.candidates.evaluated >= floor.work, `${name}: candidate work floor`);
  assert.ok(census.pairs.evaluated >= floor.work, `${name}: pair work floor`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  assert.ok(process.argv.length <= 3, "usage: check-real-ruby-corpus.mjs [binary]");
  const binary = resolve(ROOT, process.argv[2] ?? `target/release/cuke-dedup${process.platform === "win32" ? ".exe" : ""}`);
  const snapshots = readRubySnapshots();
  for (const name of RUBY_SUITES) {
    checkRubySnapshot(name, snapshots.get(name));
  }
  const env = Object.fromEntries(Object.entries(childEnv()).filter(([key]) => !/^(GIT_|RUBY|BUNDLE|CUKE_DEDUP_)/i.test(key)));
  Object.assign(env, { GIT_CONFIG_GLOBAL: devNull, GIT_CONFIG_NOSYSTEM: "1", GIT_TERMINAL_PROMPT: "0" });
  for (const name of RUBY_SUITES) {
    const run = spawnExited(process.execPath, ["scripts/evaluate/real-corpus.mjs", "run", "--gate", "--suite", name, "--binary", binary], {
      cwd: ROOT, env, encoding: "utf8", timeout: 650_000, maxBuffer: 1024 * 1024,
    });
    assert.equal(run.status, 0, `${name}: real-project gate failed\n${run.stderr}\n${run.stdout}`);
    process.stdout.write(run.stdout);
  }
}
