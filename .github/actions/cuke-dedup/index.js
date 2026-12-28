import {
  appendFileSync,
  chmodSync,
  createWriteStream,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  statSync,
} from "node:fs";
import { createHash, randomUUID } from "node:crypto";
import path, { basename, join, resolve } from "node:path";
import { pipeline } from "node:stream/promises";
import { setTimeout as delay } from "node:timers/promises";
import { spawnSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";
import { diagnosticSafe } from "../../../npm/lib/display-text.mjs";
import { TARGETS, targetFor } from "../../../npm/lib/targets.mjs";

/** Returns gnu when the process report identifies glibc, otherwise musl, including when report access throws. */
export function detectLibc(report = process.report) {
  try {
    return report?.getReport()?.header?.glibcVersionRuntime ? "gnu" : "musl";
  } catch {
    return "musl";
  }
}

/** Returns validated release metadata for the platform, architecture, and Linux libc, throwing for unsupported targets. */
export function releaseTarget(
  platform = process.platform,
  arch = process.arch,
  libc = platform === "linux" ? detectLibc() : undefined,
  targets = TARGETS,
) {
  return targetFor(platform, arch, libc, targets);
}

/** Builds analysis arguments from Action inputs and effective defaults, always adding the JSON reporter for output metrics. */
export function buildArguments(inputs, effectiveConfig = {}) {
  const reporters = splitList(inputs.reporters || effectiveConfig.reporters?.join(",") || "terminal");
  if (!reporters.includes("json")) {
    reporters.push("json");
  }
  const args = [inputs.path || "."];
  if (inputs.threshold !== undefined && inputs.threshold !== "") {
    args.push("--threshold", inputs.threshold);
  }
  args.push(
    "--reporters",
    reporters.join(","),
    "--output",
    inputs.output || effectiveConfig.output || "reports/cuke-dedup",
  );
  if (inputs.config) {
    args.push("--config", inputs.config);
  }
  const exclusions = splitList(inputs.exclude);
  if (exclusions.length > 0) {
    args.push("--exclude", exclusions.join(","));
  }
  if (inputs.changedSince) {
    args.push("--changed-since", inputs.changedSince);
  }
  if (inputs.baseline) {
    args.push("--baseline", inputs.baseline);
  }
  if (inputs.baselineFromRef) {
    args.push("--baseline-from-ref", inputs.baselineFromRef);
  }
  if (inputs.failOnNew !== undefined && inputs.failOnNew !== "") {
    args.push("--fail-on-new", inputs.failOnNew);
  }
  if (String(inputs.noMetrics).toLowerCase() === "true") {
    args.push("--no-metrics");
  }
  if (String(inputs.failOnIncomplete).toLowerCase() === "true") {
    args.push("--fail-on-incomplete");
  }
  return args;
}

/** Builds the print-config invocation with the Action inputs that affect effective configuration. */
export function buildEffectiveConfigArguments(inputs) {
  const args = [inputs.path || ".", "--print-config"];
  if (inputs.config) {
    args.push("--config", inputs.config);
  }
  if (inputs.threshold !== undefined && inputs.threshold !== "") {
    args.push("--threshold", inputs.threshold);
  }
  if (inputs.reporters) {
    args.push("--reporters", splitList(inputs.reporters).join(","));
  }
  if (inputs.output) {
    args.push("--output", inputs.output);
  }
  const exclusions = splitList(inputs.exclude);
  if (exclusions.length > 0) {
    args.push("--exclude", exclusions.join(","));
  }
  if (String(inputs.noMetrics).toLowerCase() === "true") {
    args.push("--no-metrics");
  }
  return args;
}

/** Resolves the binary and configuration, runs analysis, and publishes outputs; rejects setup/output errors and returns the analysis status, or 2 for spawn errors, signals, or a missing status. */
export async function runAction({ env = process.env, cwd = process.cwd() } = {}) {
  const inputs = {
    config: readInput(env, "config", ""),
    path: readInput(env, "path", "."),
    threshold: readInput(env, "threshold", ""),
    exclude: readInput(env, "exclude", ""),
    reporters: readInput(env, "reporters", ""),
    output: readInput(env, "output", ""),
    changedSince: readInput(env, "changed-since", ""),
    baseline: readInput(env, "baseline", ""),
    baselineFromRef: readInput(env, "baseline-from-ref", ""),
    failOnNew: readInput(env, "fail-on-new", ""),
    noMetrics: readInput(env, "no-metrics", "false"),
    failOnIncomplete: readInput(env, "fail-on-incomplete", "false"),
    version: readInput(env, "version", ""),
  };
  const binary = env.CUKE_DEDUP_BINARY
    ? resolve(env.CUKE_DEDUP_BINARY)
    : await installRelease(inputs.version, env);
  const effectiveConfig = readEffectiveConfig(binary, inputs, cwd);
  const args = buildArguments(inputs, effectiveConfig);
  const output = inputs.output || effectiveConfig.output || "reports/cuke-dedup";
  const outputDirectory = resolveReportDirectory(
    cwd,
    effectiveConfig.root || inputs.path,
    output,
  );
  const jsonReport = appendPath(outputDirectory, "cuke-dedup.json");
  if (inputs.baseline) {
    const baseline = resolveReportDirectory(cwd, effectiveConfig.root || inputs.path, inputs.baseline);
    const baselineStat = statSync(baseline, { bigint: true, throwIfNoEntry: false });
    const reportStat = statSync(jsonReport, { bigint: true, throwIfNoEntry: false });
    if (
      baselineStat && reportStat &&
      baselineStat.dev === reportStat.dev && baselineStat.ino === reportStat.ino
    ) {
      throw new Error(`baseline path conflicts with the JSON report path: ${jsonReport}`);
    }
  }
  // Keep the configured report location, but never reuse a previous run's metrics.
  // Removal errors abort before analysis; directories are never removed recursively.
  const prepared = spawnSync(process.execPath, [fileURLToPath(new URL("./prepare-report.mjs", import.meta.url)), outputDirectory], { cwd, encoding: "utf8" });
  if (prepared.error) throw prepared.error;
  if (prepared.status !== 0) {
    let detail;
    try { detail = JSON.parse(prepared.stderr); } catch { detail = {}; }
    const fallback = prepared.stderr?.trim() || "failed to prepare JSON report directory";
    throw Object.assign(new Error(detail?.message || fallback), { code: detail?.code });
  }
  const result = spawnSync(binary, args, { cwd, stdio: "inherit" });
  let exitCode = result.status ?? 2;
  if (result.error) {
    console.error(diagnosticSafe(`cuke-dedup: failed to start ${binary}: ${result.error.message}`));
    exitCode = 2;
  } else if (result.signal) {
    console.error(diagnosticSafe(`cuke-dedup: native process terminated by ${result.signal}`));
    exitCode = 2;
  }

  const requestedReporters = splitList(
    inputs.reporters || effectiveConfig.reporters?.join(",") || "terminal",
  );
  const values = reportOutputs(jsonReport, outputDirectory, requestedReporters, exitCode);
  for (const [name, value] of Object.entries(values)) {
    setOutput(env, name, value);
  }
  return exitCode;
}

/** Runs print-config and parses its JSON output, throwing on launch failure, a nonzero exit, or invalid JSON. */
function readEffectiveConfig(binary, inputs, cwd) {
  const args = buildEffectiveConfigArguments(inputs);
  const result = spawnSync(binary, args, { cwd, encoding: "utf8" });
  if (result.error) {
    throw new Error(`failed to resolve CukeDedup configuration: ${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new Error(
      `failed to resolve CukeDedup configuration: ${result.stderr?.trim() || `exit ${result.status}`}`,
    );
  }
  try {
    return JSON.parse(result.stdout);
  } catch (error) {
    throw new Error(`CukeDedup returned invalid effective configuration: ${error.message}`);
  }
}

/** Anchors paths like the native CLI, retaining dot components for filesystem traversal through symlinks. */
export function resolveReportDirectory(cwd, analysisPath, output, paths = path) {
  const root = anchorPath(cwd, cwd, analysisPath, paths);
  return anchorPath(cwd, root, output, paths);
}

/** Resolves only a path's prefix; Windows drive-relative paths use the invocation cwd rather than the analysis root. */
function anchorPath(cwd, base, value, paths) {
  const prefix = paths.parse(value).root;
  const driveRelative = paths.sep === "\\" && /^[a-z]:$/i.test(prefix);
  const anchor = prefix ? paths.resolve(driveRelative ? cwd : base, prefix) : base;
  const tail = value.slice(prefix.length);
  return appendPath(anchor, paths.sep === "\\" ? tail.replaceAll("/", "\\") : tail, paths);
}

/** Appends a relative component without lexically collapsing symlink-sensitive parent components. */
function appendPath(directory, name, paths = path) {
  if (!name) return directory;
  return `${directory}${directory.endsWith(paths.sep) ? "" : paths.sep}${name}`;
}

/** Builds report paths and validated schema 3 or 4 metrics for completed analysis (status 0/1), retaining zero metrics for errors or invalid reports. */
export function reportOutputs(jsonPath, outputDirectory, requestedReporters, exitCode) {
  const defaults = {
    "exit-code": String(exitCode),
    "duplicate-rate": "0",
    "duplicate-definitions": "0",
    "total-definitions": "0",
    "json-report": jsonPath,
    "html-report": requestedReporters.includes("html")
      ? appendPath(outputDirectory, "cuke-dedup.html")
      : "",
    "sarif-report": requestedReporters.includes("sarif")
      ? appendPath(outputDirectory, "cuke-dedup.sarif")
      : "",
  };
  if ((exitCode !== 0 && exitCode !== 1) || !existsSync(jsonPath)) {
    return defaults;
  }
  let report;
  try {
    report = JSON.parse(readFileSync(jsonPath, "utf8"));
  } catch {
    return defaults;
  }
  const duplication = report?.summary?.duplication;
  const schemaVersion = report?.schemaVersion;
  if ((schemaVersion !== "3" && schemaVersion !== "4") || !duplication) {
    return defaults;
  }
  const { percentage, duplicatedDefinitions, totalDefinitions } = duplication;
  if (
    !Number.isFinite(percentage) || percentage < 0 || percentage > 100 ||
    !Number.isSafeInteger(duplicatedDefinitions) || duplicatedDefinitions < 0 ||
    !Number.isSafeInteger(totalDefinitions) || totalDefinitions < 0 ||
    duplicatedDefinitions > totalDefinitions
  ) {
    return defaults;
  }
  return {
    ...defaults,
    "duplicate-rate": String(percentage),
    "duplicate-definitions": String(duplicatedDefinitions),
    "total-definitions": String(totalDefinitions),
  };
}

/** Downloads a versioned target archive, verifies checksum and provenance, validates and extracts its files, and returns the executable path. */
async function installRelease(rawVersion, env) {
  const version = rawVersion.replace(/^v/, "");
  if (!/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error(`invalid release version ${rawVersion}`);
  }
  const target = releaseTarget();
  const extension = target.platform === "win32" ? "zip" : "tar.gz";
  const assetName = `cuke-dedup-v${version}-${target.rustTarget}.${extension}`;
  const installDirectory = join(
    env.RUNNER_TEMP || env.TMPDIR || ".",
    "cuke-dedup-action",
    version,
    target.rustTarget,
    randomUUID(),
  );
  const binary = join(installDirectory, target.binaryName);
  mkdirSync(installDirectory, { recursive: true });
  const archive = join(installDirectory, assetName);
  const checksum = `${archive}.sha256`;
  const provenance = join(installDirectory, "cuke-dedup.intoto.jsonl");
  const base = `https://github.com/figueiredoluiz/cuke-dedup/releases/download/v${version}`;
  await download(`${base}/${assetName}`, archive);
  await download(`${base}/${assetName}.sha256`, checksum);
  await download(`${base}/cuke-dedup.intoto.jsonl`, provenance);
  const digest = verifyChecksum(archive, checksum);
  verifyProvenance(archive, provenance, version, digest);
  validateArchiveMembers(archive, target.binaryName);
  const extracted = spawnSync("tar", ["-xf", archive, "-C", installDirectory], {
    stdio: "inherit",
  });
  if (extracted.status !== 0 || extracted.error) {
    throw new Error(`failed to extract ${basename(archive)}`);
  }
  for (const name of [target.binaryName, "LICENSE"]) {
    const extractedPath = join(installDirectory, name);
    if (!existsSync(extractedPath) || !lstatSync(extractedPath).isFile()) {
      throw new Error(`release archive did not contain a regular ${name} file`);
    }
  }
  if (target.platform !== "win32") {
    chmodSync(binary, 0o755);
  }
  return binary;
}

/** Requires exactly the binary and LICENSE archive entries in that order, throwing for any other listing. */
export function validateArchiveMemberNames(output, binaryName) {
  const members = output.split(/\r?\n/).filter(Boolean);
  const expected = [binaryName, "LICENSE"];
  if (members.length !== expected.length || members.some((name, index) => name !== expected[index])) {
    throw new Error(`unexpected release archive members: ${members.join(", ")}`);
  }
}

/** Lists archive members with tar and rejects listing failures or unexpected entry names. */
function validateArchiveMembers(archive, binaryName) {
  const listed = spawnSync("tar", ["-tf", archive], { encoding: "utf8" });
  if (listed.status !== 0 || listed.error) {
    throw new Error(`failed to inspect ${basename(archive)}`);
  }
  validateArchiveMemberNames(listed.stdout, binaryName);
}

/** Requires hosted release provenance for the tagged workflow with the exact archive name and verified digest on the same subject. */
export function verifyProvenance(archive, provenance, version, digest, spawn = spawnSync) {
  const assetName = basename(archive);
  // pattern-ok: GitHub CLI uses the runner's existing authentication, proxy and trust configuration.
  const verified = spawn(
    "gh",
    [
      "attestation",
      "verify",
      archive,
      "--repo",
      "figueiredoluiz/cuke-dedup",
      "--bundle",
      provenance,
      "--signer-workflow",
      "figueiredoluiz/cuke-dedup/.github/workflows/release.yml",
      "--source-ref",
      `refs/tags/v${version}`,
      "--deny-self-hosted-runners",
      "--format",
      "json",
    ],
    { encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] },
  );
  if (verified.status !== 0 || verified.error) {
    throw new Error(`failed to verify provenance for ${assetName}`);
  }
  let results;
  try {
    results = JSON.parse(verified.stdout);
  } catch {
    throw new Error(`invalid provenance verification output for ${assetName}`);
  }
  if (!Array.isArray(results) || !results.some((result) => {
    const subjects = result?.verificationResult?.statement?.subject;
    return Array.isArray(subjects) && subjects.some((subject) => {
      const subjectDigest = subject?.digest?.sha256;
      return subject?.name === assetName &&
        typeof subjectDigest === "string" && subjectDigest.toLowerCase() === digest;
    });
  })) {
    throw new Error(`provenance does not attest the expected release archive ${assetName}`);
  }
}

// A tag may resolve shortly before its release assets finish publishing.
/** Streams a successful response to disk, retrying HTTP 404 up to ten attempts with capped exponential delays and throwing on other HTTP failures. */
export async function download(url, destination, wait = delay) {
  for (let attempt = 0; attempt < 10; attempt += 1) {
    const response = await fetch(url, {
      redirect: "follow",
      headers: { "user-agent": "cuke-dedup-action" },
    });
    if (response.ok && response.body) {
      await pipeline(response.body, createWriteStream(destination));
      return;
    }
    await response.body?.cancel().catch(() => {});
    if (response.status !== 404 || attempt === 9) {
      throw new Error(`failed to download ${url}: HTTP ${response.status}`);
    }
    await wait(Math.min(1000 * 2 ** attempt, 10000));
  }
}

/** Returns the verified archive SHA-256 after checking the checksum file's single record and exact archive name. */
export function verifyChecksum(archive, checksumFile) {
  const assetName = basename(archive);
  const record = readFileSync(checksumFile, "utf8").trim().match(/^([0-9a-f]{64})[ \t]+(\S+)$/i);
  if (record?.[2] !== assetName) {
    throw new Error(`invalid checksum file for ${assetName}`);
  }
  const actual = createHash("sha256").update(readFileSync(archive)).digest("hex");
  if (actual !== record[1].toLowerCase()) {
    throw new Error(`checksum mismatch for ${assetName}`);
  }
  return actual;
}

/** Splits comma- or newline-separated values, trims entries, and drops empty entries. */
function splitList(value = "") {
  return value
    .split(/[\n,]+/)
    .map((entry) => entry.trim())
    .filter(Boolean);
}

/** Reads the exact Action input environment key, then its underscore variant, then the supplied fallback. */
function readInput(env, name, fallback) {
  const exact = `INPUT_${name.toUpperCase()}`;
  const portable = exact.replaceAll("-", "_");
  return env[exact] ?? env[portable] ?? fallback;
}

/** Appends a delimited output value to GITHUB_OUTPUT when configured, otherwise logs the name and value. */
function setOutput(env, name, value) {
  if (env.GITHUB_OUTPUT) {
    const delimiter = `cuke_dedup_${randomUUID()}`;
    appendFileSync(env.GITHUB_OUTPUT, `${name}<<${delimiter}\n${value}\n${delimiter}\n`);
  } else {
    console.log(`${name}=${value}`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    process.exitCode = await runAction();
  } catch (error) {
    console.error(diagnosticSafe(`cuke-dedup action: ${error.message}`));
    process.exitCode = 2;
  }
}
