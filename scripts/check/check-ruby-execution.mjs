// Loads every Ruby fixture suite under real Ruby with a recording Cucumber DSL and compares what
// Ruby registered with what the analyzer extracted. For a suite the analyzer reports complete, the
// registered and extracted matchers (kind, text, flags) must be the same multiset, discovery must list the expected entry files and their
// dependencies, each entry file must load, and no step keyword may be replaced. Locations are not compared: Cucumber
// records a handler's own location. Incomplete suites are counted, not judged: the analyzer keeps
// error-recovered definitions for them by contract. Owned control suites run first and must each
// produce their expected answer. Handler blocks never run.
//
// Usage: node scripts/check/check-ruby-execution.mjs [BINARY]
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve, sep } from "node:path";
import { materializeParityLane, materializeRubyGroup, rubyGroupSelection, within } from "./lib/parity-runner.mjs";
import { discoveredDefinitions, problems, selectionProblems } from "./lib/ruby-execution.mjs";

const binary = resolve(process.argv[2] ?? "target/debug/cuke-dedup");
const harness = resolve("scripts/check/lib/ruby-load-harness.rb");
const keywords = resolve("src/ruby/step_keywords.rs");
const rubyRoot = resolve("fixtures/ruby-parity");
/** Read a UTF-8 file and parse its JSON. */
const readJson = async (path) => JSON.parse(await readFile(path, "utf8"));

// Suites whose loading depends on a value only runtime decides, with the exact problems they show.
// A changed problem list fails, so a new defect in an exempt suite is still reported.
const exempt = new Map([
  ["ruby-parity/review-gap-computed-key-mutation", [
    'extracted but not registered by Ruby: cucumber-expression "the parcel status is verified" at review-gap-computed-key-mutation/steps.rb:5',
    'extracted but not registered by Ruby: cucumber-expression "the parcel status is now verified" at review-gap-computed-key-mutation/steps.rb:6',
    "review-gap-computed-key-mutation/steps.rb:4 fails to load: NoMethodError: undefined method 'object_containing=' for nil",
  ]],
  ["ruby-parity/equivalent-provider-factory-mutation", [
    'extracted but not registered by Ruby: cucumber-expression "the parcel status is verified" at entry.rb:5',
    'extracted but not registered by Ruby: cucumber-expression "the parcel status is now verified" at entry.rb:8',
    "entry.rb:4 fails to load: NoMethodError: undefined method 'object_containing=' for nil",
  ]],
]);

// Owned controls for the Ruby harness itself, each with what it must observe: a registration at
// its block's location, a load error that stops the file, a replaced keyword, a registration only
// runtime makes, an opaque helper rejected as a pattern, a String mutated after registering, an
// `eval` block located at its call, support files loading before step files and in reverse order,
// an undefined keyword, and a load path. Comparison rules are
// covered by lib/ruby-execution.test.mjs.
const controls = [
  {
    name: "control/registration",
    files: { "steps.rb": "Given('a step') { work() }\nThen(/\\Aother\\z/i) { work() }\n" },
    paths: [],
    expected: { registrations: ["steps.rb:1 cucumber-expression a step", "steps.rb:2 regular-expression \\Aother\\z/i"], loadErrors: [], replaced: [] },
  },
  {
    name: "control/load-error",
    files: { "steps.rb": "Given('a step') { work() }\nraise 'stop'\nThen('never') { work() }\n" },
    paths: [],
    expected: { registrations: ["steps.rb:1 cucumber-expression a step"], loadErrors: ["steps.rb:2 RuntimeError"], replaced: [] },
  },
  {
    name: "control/replaced-keyword",
    files: { "steps.rb": "Cucumber::Glue::Dsl.send(:define_method, :Then) { |*| nil }\nThen('hidden') { work() }\n" },
    paths: [],
    expected: { registrations: [], loadErrors: [], replaced: ["Then"] },
  },
  {
    name: "control/runtime-registration",
    files: { "steps.rb": "['dynamic'].each { |text| Then(text) { work() } }\n" },
    paths: [],
    expected: { registrations: ["steps.rb:1 cucumber-expression dynamic"], loadErrors: [], replaced: [] },
  },
  {
    name: "control/opaque-pattern",
    files: { "steps.rb": "Given(helper_pattern) { work() }\n" },
    paths: [],
    expected: { registrations: [], loadErrors: ["steps.rb:1 ArgumentError"], replaced: [] },
  },
  {
    name: "control/mutated-pattern",
    files: { "steps.rb": "pattern = +'first'\nGiven(pattern) { work() }\npattern.replace('second')\n" },
    paths: [],
    expected: { registrations: ["steps.rb:2 cucumber-expression first"], loadErrors: [], replaced: [] },
  },
  {
    name: "control/eval-block",
    files: { "steps.rb": "handler = eval('proc { work() }')\nGiven('evaluated', &handler)\n" },
    paths: [],
    expected: { registrations: ["steps.rb:2 cucumber-expression evaluated"], loadErrors: [], replaced: [] },
  },
  {
    // Only `support/env.rb` loads first; a step file named `env.rb` waits for support files.
    name: "control/load-order",
    files: { "step_definitions/env.rb": "Given(HELPER) { work() }\n", "support/helper.rb": "HELPER = 'from support'\n" },
    load: ["step_definitions/env.rb", "support/helper.rb"],
    paths: [],
    expected: { registrations: ["step_definitions/env.rb:1 cucumber-expression from support"], loadErrors: [], replaced: [] },
  },
  {
    name: "control/undefined-keyword",
    files: { "steps.rb": "Cucumber::Glue::Dsl.send(:undef_method, :When)\n" },
    paths: [],
    expected: { registrations: [], loadErrors: [], replaced: ["When"] },
  },
  {
    // Cucumber-Ruby loads `support/env.*` first, then other support files in reverse path order.
    name: "control/support-order",
    files: { "support/a.rb": "Given(SHARED) { work() }\n", "support/b.rb": "SHARED = LOCAL + ' b'\n", "support/env.local.rb": "LOCAL = 'env'\n" },
    load: ["support/a.rb", "support/b.rb", "support/env.local.rb"],
    paths: [],
    expected: { registrations: ["support/a.rb:1 cucumber-expression env b"], loadErrors: [], replaced: [] },
  },
  {
    name: "control/load-path",
    files: { "steps.rb": "require 'shared'\n", "lib/shared.rb": "Given('shared step') { work() }\n" },
    paths: ["lib"],
    expected: { registrations: ["lib/shared.rb:1 cucumber-expression shared step"], loadErrors: [], replaced: [] },
  },
];

// Literal expected entry paths exercise discovery without computing another file selection.
const step = "Given('a step') { work() }\n";
const selectionControls = [
  { name: "selection/ignore-file", selection: ["--definitions", "*.rb"], entries: ["steps.rb"],
    files: { ".gitignore": "broken.rb\n", "broken.rb": "raise 'loaded'\n", "steps.rb": step } },
  { name: "selection/ignore-case", selection: ["--definitions", "*.rb"], entries: ["steps.rb"],
    files: { ".gitignore": "STEPS.rb\n", "steps.rb": step } },
  { name: "selection/feature-glob", selection: ["--features", "pages/**", "--definitions", "**/*.rb"],
    entries: ["steps.rb"], files: { "pages/helper.rb": "Feature: claimed by the feature glob\n", "steps.rb": step } },
  { name: "selection/ruby-opt-in", selection: ["--definitions", "**/*,steps.rb"], entries: ["steps.rb"],
    files: { "steps.rb": step, "other.rb": "" } },
  { name: "selection/braced-recursion", selection: [],
    entries: ["steps/given.rb", "steps/nested/given.rb", "support/helper.rb"],
    files: { ".cuke-dedup.json": JSON.stringify({ definitions: ["{steps/**/given.rb,support/helper.rb}"] }),
      "steps/given.rb": step, "steps/nested/given.rb": "", "support/helper.rb": "", "other.rb": "" } },
  { name: "selection/pruned-ignore-file", selection: ["--definitions", "*.rb"], entries: ["steps.rb"],
    files: { ".cuke-dedupignore": "broken.rb\n", "broken.rb": "raise 'loaded'\n", ".hidden/.gitignore": "steps.rb\n", "steps.rb": step } },
  { name: "selection/global-excludes", selection: ["--definitions", "*.rb"], entries: ["steps.rb"], globalExcludes: "broken.rb\n",
    files: { "broken.rb": "Given('a broken step') { work() }\nraise 'loaded'\n", "steps.rb": step } },
  { name: "selection/global-hidden-whitelist", selection: ["--definitions", "*.rb"], entries: [".hidden.rb", "steps.rb"],
    globalExcludes: "!.hidden.rb\n", files: { ".hidden.rb": "", "steps.rb": step } },
  { name: "selection/hidden-hard-exclude", selection: ["--definitions", "*.rb", "--exclude", ".hidden.rb"], entries: ["steps.rb"],
    globalExcludes: "!.hidden.rb\n", files: { ".hidden.rb": "", "steps.rb": step } },
  { name: "selection/missing-global-excludes", selection: ["--definitions", "*.rb"], entries: ["steps.rb"],
    globalExcludes: null, xdgIgnore: "steps.rb\n", files: { "steps.rb": step } },
  { name: "selection/bom-per-file", selection: ["--definitions", "*.rb"], entries: ["steps.rb"],
    files: { ".gitignore": "# first\n", ".ignore": "\uFEFFbroken.rb\n", "broken.rb": "raise 'loaded'\n", "steps.rb": step } },
  { name: "selection/ignored-directory", selection: ["--definitions", "**/*.rb"], entries: ["steps.rb"],
    files: { ".cuke-dedupignore": "vendor/\n", "vendor/.gitignore": "!broken.rb\n", "vendor/broken.rb": "raise 'loaded'\n", "steps.rb": step } },
  { name: "selection/entered-directory", selection: ["--definitions", "**/*.rb"], entries: ["steps.rb", "vendor/steps.rb"],
    files: { ".cuke-dedupignore": "other/\n", "vendor/.gitignore": "x.rb\n", "vendor/steps.rb": "", "vendor/x.rb": "", "steps.rb": step } },
  { name: "selection/ignore-precedence", selection: ["--definitions", "**/*.rb"], entries: ["steps.rb", "vendor/kept.rb"],
    files: { ".cuke-dedupignore": "vendor/skipped.rb\n", ".ignore": "vendor/kept.rb\n", "vendor/.gitignore": "!skipped.rb\n!kept.rb\n",
      "vendor/.cuke-dedupignore": "!kept.rb\n", "vendor/kept.rb": "", "vendor/skipped.rb": "", "steps.rb": step } },
  { name: "selection/self-ignoring-directory", selection: ["--definitions", "**/*.rb"], entries: ["vendor/.hidden.rb", "vendor/steps.rb"],
    files: { "vendor/.gitignore": "*\n!steps.rb\n!.hidden.rb\n", "vendor/.hidden.rb": "", "vendor/steps.rb": step } },
  { name: "selection/line-break-name", selection: ["--definitions", "*.rb"], entries: ["helper\nx.rb", "steps.rb"],
    expected: ['error: unsupported Ruby file name "helper\\nx.rb"'], files: { "helper\nx.rb": "", "steps.rb": step } },
  { name: "selection/bom-negation", selection: ["--definitions", "*.rb"], entries: [".hidden.rb", "steps.rb"],
    globalExcludes: "\uFEFF!.hidden.rb\n", files: { ".hidden.rb": "", "steps.rb": step } },
  { name: "selection/support-order", selection: ["--definitions", "**/*.rb"],
    entries: ["support/b.rb", "support/a.rb", "steps.rb"],
    files: { "support/a.rb": "CHECKER_SHARED\n", "support/b.rb": "CHECKER_SHARED = true\n", "steps.rb": step } },
  { name: "selection/required-dependency", selection: ["--definitions", "steps.rb"], entries: ["steps.rb"],
    dependencies: ["support/helper.rb"], files: { "steps.rb": "CHECKER_ROOT = true\nrequire_relative 'support/helper'\n" + step,
      "support/helper.rb": "CHECKER_ROOT\n", "support/decoy.rb": "" } },
  { name: "selection/wrong-entries", selection: ["--definitions", "steps.rb,extra.rb"], entries: ["steps.rb", "omitted.rb"],
    expected: ["selected but not discovered: omitted.rb", "discovered but not selected: extra.rb"],
    files: { "steps.rb": step, "extra.rb": "", "omitted.rb": "" } },
];

/** A harness result reduced to comparable strings. */
const summarize = (ruby) => ({
  registrations: ruby.registrations.map((item) => `${item.path}:${item.line} ${item.matcherKind} ${item.matcher}${item.matcherFlags ? `/${item.matcherFlags}` : ""}`),
  loadErrors: ruby.loadErrors.map((error) => `${error.path}:${error.line} ${error.error}`),
  replaced: ruby.replaced,
});

/** Every Ruby suite: the ruby-parity groups and the Ruby lane of each paired language case. */
async function suites(scratch) {
  const manifest = await readJson(join(rubyRoot, "manifest.json"));
  const groups = { ...manifest.groupOracles };
  for (const file of manifest.groupManifests ?? []) Object.assign(groups, (await readJson(within(rubyRoot, file))).groupOracles);
  const files = await readJson(join(rubyRoot, "execution-files.json"));
  assert.deepEqual(Object.keys(files).sort(), Object.keys(groups).sort(), "Ruby execution files must cover every parity group");
  const result = Object.entries(groups).map(([name, oracle]) => ({
    name: `ruby-parity/${name}`,
    prepare: async () => ({
      project: await materializeRubyGroup({ root: rubyRoot, scratch: join(scratch, name), oracle }),
      selection: rubyGroupSelection(oracle),
      expectsIncomplete: oracle.complete === false,
      entries: files[name].entries,
      dependencies: files[name].dependencies,
    }),
  }));
  for (const item of (await readJson("fixtures/language-parity/manifest.json")).cases) {
    const directory = join(scratch, "language-parity", item.id);
    result.push({
      name: `language-parity/${item.id}`,
      prepare: async () => ({ project: directory, selection: await materializeParityLane({ directory, item, language: "ruby", extension: "rb" }), entries: ["steps.rb"] }),
    });
  }
  return result;
}

/**
 * Analyzer view: completeness, extracted registrations and the files discovery listed. Exit 2 is
 * accepted only for a suite whose oracle expects incompleteness and whose report says so.
 */
async function analyze(project, selection, expectsIncomplete, env) {
  const run = spawnSync(binary, [".", ...selection, "--reporters", "jsonl", "--no-metrics", "--explain-discovery",
    "--emit-fingerprints", "fingerprints.jsonl"], { cwd: project, env, encoding: "utf8", timeout: 30_000, maxBuffer: 16 * 1024 * 1024 });
  if (run.error) throw new Error(`cannot run the analyzer: ${run.error.message}`);
  const rows = run.stdout.split("\n").filter((line) => line.startsWith("{")).map((line) => JSON.parse(line));
  const summary = rows.find((row) => row.type === "summary");
  if (run.status === 2 && expectsIncomplete && summary?.corpus.incomplete) return { complete: false };
  if (![0, 1].includes(run.status)) {
    throw new Error(`analyzer failed (${run.signal ?? `exit ${run.status}`}): ${run.stderr.trim().split("\n").at(-1)}`);
  }
  if (!summary) throw new Error("analyzer report has no summary record");
  if (summary.corpus.incomplete) return { complete: false };
  // Discovery prints native separators; fixture paths use `/`.
  const listed = discoveredDefinitions(run.stderr).map((path) => path.split(sep).join("/"));
  const registrations = (await readFile(join(project, "fingerprints.jsonl"), "utf8")).split("\n").filter(Boolean)
    .map((line) => JSON.parse(line))
    .map(({ path, line, matcherKind, matcher, matcherFlags }) =>
      ({ path, line, matcherKind, matcher, matcherFlags: [...matcherFlags].filter((flag) => flag !== "u").sort().join("") }));
  return { complete: true, listed, registrations };
}

/** The suite's merged configuration, as `--print-config` reports it. */
function effectiveConfig(project, selection, env) {
  const run = spawnSync(binary, [".", ...selection, "--print-config"], { cwd: project, env, encoding: "utf8", timeout: 30_000 });
  if (run.status !== 0) throw new Error(`analyzer --print-config failed: ${run.stderr.trim()}`);
  return JSON.parse(run.stdout);
}

/** Ruby view: registrations, load errors and replaced keywords. A crash or timeout is a load failure. */
async function execute(project, files, paths) {
  // RUBYOPT can select parse.y and RUBYLIB adds load paths; the suite's own paths are passed.
  const { RUBYOPT: _options, RUBYLIB: _library, ...env } = process.env;
  const output = join(project, ".ruby-execution.json");
  const run = spawnSync("ruby", ["--disable-gems", "--parser=prism", "-W0", harness, output, project, keywords, JSON.stringify(paths), ...files],
    { cwd: project, env, encoding: "utf8", timeout: 30_000, maxBuffer: 16 * 1024 * 1024 });
  if (run.error?.code === "ENOENT") throw new Error(`cannot run ruby: ${run.error.message}`);
  if (run.error || run.status !== 0) {
    const error = run.error ? run.error.code ?? run.error.message : run.signal ? `crashed with ${run.signal}` : `exited with ${run.status}`;
    return { registrations: [], loadErrors: [{ path: "(suite)", line: null, error, message: run.stderr.trim().split("\n")[0] ?? "" }], replaced: [] };
  }
  return readJson(output);
}

/** Checks discovery including dependencies, then asks Ruby to load only the fixture's entry files. */
async function judge({ project, selection, entries, dependencies = [], expectsIncomplete }, env) {
  assert.ok(Array.isArray(entries) && Array.isArray(dependencies), "expected Ruby entry and dependency file lists");
  const expected = [...entries, ...dependencies];
  assert.equal(new Set(expected).size, expected.length, "expected distinct Ruby files");
  for (const file of expected) {
    if (typeof file !== "string" || !file.endsWith(".rb") || /[\x00-\x1f\x7f\\]/u.test(file)) {
      throw new Error(`unsupported Ruby file name ${JSON.stringify(file)}`);
    }
    within(project, file);
  }
  const analyzer = await analyze(project, selection, expectsIncomplete, env);
  if (!analyzer.complete) return null;
  const differences = selectionProblems(expected, analyzer.listed);
  if (differences.length > 0) return differences;
  const config = effectiveConfig(project, selection, env);
  return problems(analyzer, await execute(project, entries.toSorted(), config.rubyLoadPaths ?? []));
}

const scratch = await mkdtemp(join(tmpdir(), "cuke-ruby-execution-"));
const failures = [];
const counts = { matched: 0, exempt: 0, incomplete: 0 };
try {
  // Own the ambient ignore inputs so explicit expectations do not depend on the user's Git files.
  const home = join(scratch, "home");
  await mkdir(home);
  const emptyConfig = join(home, ".gitconfig");
  await writeFile(emptyConfig, "");
  const analyzerEnv = {
    ...Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.toUpperCase().startsWith("GIT_"))),
    HOME: home, USERPROFILE: home, XDG_CONFIG_HOME: home, GIT_CONFIG_GLOBAL: emptyConfig, GIT_CONFIG_SYSTEM: emptyConfig,
  };
  for (const control of controls) {
    const project = join(scratch, control.name);
    for (const [file, source] of Object.entries(control.files)) {
      await mkdir(dirname(join(project, file)), { recursive: true });
      await writeFile(join(project, file), source);
    }
    const observed = summarize(await execute(project, control.load ?? ["steps.rb"], control.paths));
    try {
      assert.deepEqual(observed, control.expected);
    } catch {
      failures.push(`${control.name}: expected ${JSON.stringify(control.expected)}, observed ${JSON.stringify(observed)}`);
    }
  }
  for (const control of selectionControls) {
    const project = join(scratch, control.name);
    for (const [file, source] of Object.entries(control.files)) {
      await mkdir(dirname(join(project, file)), { recursive: true });
      await writeFile(join(project, file), source);
    }
    const env = { ...analyzerEnv };
    if (control.globalExcludes !== undefined) {
      // The crate rejects an `excludesfile` value with whitespace, which a temporary directory may
      // hold, so the value is relative to the project, the analyzer's working directory. `null`
      // names a file that does not exist.
      const excludes = `${project}.excludes`;
      if (control.globalExcludes !== null) await writeFile(excludes, control.globalExcludes);
      await writeFile(`${excludes}.gitconfig`, `[core]\n\texcludesFile = ../${basename(excludes)}\n`);
      env.GIT_CONFIG_GLOBAL = `${excludes}.gitconfig`;
    }
    if (control.xdgIgnore !== undefined) {
      await mkdir(`${project}.xdg/git`, { recursive: true });
      await writeFile(`${project}.xdg/git/ignore`, control.xdgIgnore);
      env.XDG_CONFIG_HOME = `${project}.xdg`;
    }
    const observed = await judge({ ...control, project }, env).catch((error) => [`error: ${error.message}`]);
    const expected = control.expected ?? [];
    try {
      assert.deepEqual(observed, expected);
    } catch {
      failures.push(`${control.name}: expected ${JSON.stringify(expected)}, observed ${JSON.stringify(observed)}`);
    }
  }
  const seen = new Set();
  for (const suite of await suites(scratch)) {
    const observed = await suite.prepare().then((prepared) => judge(prepared, analyzerEnv)).catch((error) => [`error: ${error.message}`]);
    if (observed === null) {
      counts.incomplete += 1;
    } else if (exempt.has(suite.name)) {
      seen.add(suite.name);
      counts.exempt += 1;
      try {
        assert.deepEqual(observed, exempt.get(suite.name));
      } catch {
        failures.push(`${suite.name} (exempt): problems changed\n  ${observed.join("\n  ") || "(none: remove the exemption)"}`);
      }
    } else if (observed.length > 0) {
      failures.push(`${suite.name} (reported complete)\n  ${observed.join("\n  ")}`);
    } else {
      counts.matched += 1;
    }
  }
  for (const name of exempt.keys()) if (!seen.has(name)) failures.push(`${name}: exempt entry names no complete suite`);
  if (counts.matched === 0) failures.push("no complete Ruby suite was judged");
} finally {
  await rm(scratch, { recursive: true, force: true });
}
for (const failure of failures) console.error(failure);
console.log(`check-ruby-execution: ${counts.matched} complete Ruby suites match Ruby, ${failures.length} failures, ` +
  `${counts.exempt} exempt, ${counts.incomplete} incomplete not judged; ${controls.length + selectionControls.length} controls`);
process.exit(failures.length === 0 ? 0 : 1);
