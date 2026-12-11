import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, copyFileSync, writeFileSync, rmSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname, resolve } from "node:path";
import { test } from "node:test";

/** Locate Git Bash when its executable is absent from the native Windows PATH. */
function bashExecutable() {
  if (process.platform !== "win32") return "bash";
  const lookup = spawnSync("where.exe", ["git"], { encoding: "utf8", timeout: 10_000 });
  for (const git of lookup.stdout?.split(/\r?\n/).filter(Boolean) ?? []) {
    const candidate = resolve(dirname(git), "..", "bin", "bash.exe");
    if (existsSync(candidate)) return candidate;
  }
  throw new Error("Git Bash was not found beside the installed Git executable");
}

/** The caller's environment without Git's repository overrides, which a hook run from a linked worktree inherits. */
function isolatedEnvironment() {
  return Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("GIT_")));
}

/** Put fixture commands first in the hook's Bash search path while native Git keeps its inherited environment. */
function runHook(args, options) {
  return spawnSync(bashExecutable(), ["-c", 'PATH="$PWD/bin:$PATH" exec "$BASH" "$@"', "fixture", ...args], options);
}

/** Exercise the real hook and checker with immutable commits and a cheap full-gate stand-in. */
function documentationContract() {
  const root = mkdtempSync(join(tmpdir(), "cuke-docstring-hook-"));
  const env = isolatedEnvironment();
  /** Run bounded Git commands in the disposable repository. */
  const git = (...args) => execFileSync("git", args, { cwd: root, env, encoding: "utf8", timeout: 10_000 });
  /** Create synthetic fixture commits without invoking developer hooks. */
  function snapshot() {
    git("add", ".");
    const tree = git("write-tree").trim();
    const parent = spawnSync("git", ["rev-parse", "--verify", "HEAD"], { cwd: root, env, encoding: "utf8" });
    const commit = git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit-tree", tree,
      ...(parent.status === 0 ? ["-p", parent.stdout.trim()] : []), "-m", "Fixture").trim();
    git("update-ref", "HEAD", commit);
    return commit;
  }
  /** Invoke the hook with Git's ref-update protocol. */
  function push(head, remote = "0".repeat(40)) {
    // The hook loads TypeScript, which can pass 10 s on a slow Windows host.
    return runHook([".githooks/pre-push", "origin"], {
      cwd: root, env, encoding: "utf8", timeout: 60_000,
      input: `refs/heads/topic ${head} refs/heads/topic ${remote}\n`,
    });
  }
  try {
    git("init", "--quiet");
    for (const path of [".githooks/pre-push", "scripts/check/check-docstrings.mjs", "scripts/check/lib/docstrings.mjs", "scripts/check/lib/rust-docstring-code.mjs",
      "scripts/check/tools/node_modules/typescript/package.json", "scripts/check/tools/node_modules/typescript/lib/typescript.js"]) {
      mkdirSync(join(root, path, ".."), { recursive: true });
      copyFileSync(new URL(`../../../${path}`, import.meta.url), join(root, path));
    }
    writeFileSync(join(root, "package.json"), '{"type":"module"}');
    mkdirSync(join(root, "bin"));
    writeFileSync(join(root, "bin/actionlint"), "#!/bin/sh\ntouch actionlint-ran\n", { mode: 0o755 });
    writeFileSync(join(root, ".gitignore"), "full-gate-ran\nactionlint-ran\n");
    writeFileSync(join(root, "scripts/check/check.sh"), "#!/bin/sh\ntouch full-gate-ran\n", { mode: 0o755 });
    const base = snapshot();
    git("update-ref", "refs/remotes/origin/main", base);
    writeFileSync(join(root, "sample.rs"), "fn missing() {}\n");
    const undocumented = snapshot();
    let result = push(undocumented);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /missing has no doc comment/);
    assert.equal(existsSync(join(root, "full-gate-ran")), false);

    // An unrelated follow-up checks only its outgoing range. The PR gate covers the full branch.
    writeFileSync(join(root, "note.txt"), "Unrelated change.\n");
    const later = snapshot();
    result = push(later, undocumented);
    assert.equal(result.status, 0, result.stderr);
    assert.doesNotMatch(result.stdout, /Local docstrings/);
    assert.match(push(later).stderr, /missing has no doc comment/);

    writeFileSync(join(root, "sample.rs"), "/// Run the sample.\nfn missing() {}\n");
    const documented = snapshot();
    result = push(documented, later);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(existsSync(join(root, "full-gate-ran")), false);

    assert.match(push(documented, "f".repeat(40)).stderr, /fetch.*refs\/heads\/topic/i);
    // Restoring the undocumented tree over a divergent tip must check the actual before-and-after pair.
    git("reset", "--hard", undocumented);
    writeFileSync(join(root, "note.txt"), "Topic change.\n");
    const divergent = snapshot();
    assert.match(push(divergent, documented).stderr, /missing has no doc comment/);
    git("reset", "--hard", documented);

    for (const path of ["action.yml", ".github/actions/nested/action.yaml"]) {
      mkdirSync(dirname(join(root, path)), { recursive: true });
      writeFileSync(join(root, path), "name: fixture\n");
      const actionTip = snapshot();
      assert.equal(push(actionTip, documented).status, 0);
      assert.equal(existsSync(join(root, "actionlint-ran")), true);
      rmSync(join(root, "actionlint-ran"));
      git("reset", "--hard", documented);
    }
    git("update-ref", "-d", "refs/remotes/origin/main");
    assert.equal(push(documented).status, 1);
    assert.equal(existsSync(join(root, "full-gate-ran")), false);
    git("update-ref", "refs/remotes/origin/main", base);
    assert.match(push(base).stderr, /checked-out HEAD/);
    writeFileSync(join(root, "note.txt"), "Dirty.\n");
    assert.match(push(documented).stderr, /worktree must be clean/);
    // Ref deletion remains allowed without checking documentation or requiring a clean tree.
    assert.equal(push("0".repeat(40), documented).status, 0);
  } finally {
    // Windows can hold a handle on the fixture briefly after its hook processes exit.
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
}

/** The hook blocks undocumented pushed commits and leaves broad validation to CI. */
test("pre-push documentation contract", documentationContract);

/** A commit from a linked worktree exports an absolute GIT_DIR to hooks; fixture Git must not act on that repository. */
test("fixture Git ignores the caller's repository overrides", () => {
  const sentinel = mkdtempSync(join(tmpdir(), "cuke-docstring-sentinel-"));
  /** Read the sentinel repository's state with no inherited overrides. */
  const inspect = (...args) => execFileSync("git", ["-C", sentinel, ...args], { env: isolatedEnvironment(), encoding: "utf8" });
  const saved = { GIT_DIR: process.env.GIT_DIR, GIT_INDEX_FILE: process.env.GIT_INDEX_FILE };
  try {
    inspect("init", "--quiet");
    const before = { bare: inspect("config", "core.bare"), refs: inspect("for-each-ref") };
    process.env.GIT_DIR = join(sentinel, ".git");
    process.env.GIT_INDEX_FILE = join(sentinel, ".git", "index");
    try {
      documentationContract();
    } finally {
      for (const [key, value] of Object.entries(saved)) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
    }
    assert.deepEqual({ bare: inspect("config", "core.bare"), refs: inspect("for-each-ref") }, before);
  } finally {
    rmSync(sentinel, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

/** Validate owned npm manifests from the index while allowing deliberately invalid fixture data. */
test("commit checks staged workspace and tools manifests", () => {
  const root = mkdtempSync(join(tmpdir(), "cuke-manifest-hook-"));
  const bin = join(root, "bin");
  const env = isolatedEnvironment();
  const hook = ".githooks/pre-commit";
  try {
    mkdirSync(bin);
    mkdirSync(join(root, ".githooks"));
    copyFileSync(new URL("../../../.githooks/pre-commit", import.meta.url), join(root, hook));
    writeFileSync(join(bin, "gitleaks"), "#!/bin/sh\ncat >/dev/null\n", { mode: 0o755 });
    execFileSync("git", ["init", "--quiet"], { cwd: root, env });
    for (const path of ["npm/platforms/example/package.json", "scripts/check/tools/package-lock.json", "fixtures/sample/package.json"]) {
      mkdirSync(dirname(join(root, path)), { recursive: true });
      writeFileSync(join(root, path), "broken\n");
      execFileSync("git", ["add", "--", path], { cwd: root, env });
      writeFileSync(join(root, path), "{}\n");
      const result = runHook([hook], { cwd: root, env, encoding: "utf8", timeout: 20_000 });
      assert.equal(result.status, path.startsWith("fixtures/") ? 0 : 1, result.stderr);
      execFileSync("git", ["add", "--", path], { cwd: root, env });
    }
    // Use the index so the type-change case also runs on Windows without symlink privileges.
    const options = { cwd: root, env, encoding: "utf8" };
    const tree = execFileSync("git", ["write-tree"], options).trim();
    const base = execFileSync("git", ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
      "commit-tree", tree, "-m", "Fixture"], options).trim();
    execFileSync("git", ["update-ref", "HEAD", base], options);
    const blob = execFileSync("git", ["hash-object", "-w", "--stdin"], { ...options, input: "{}" }).trim();
    execFileSync("git", ["update-index", "--cacheinfo", `120000,${blob},npm/platforms/example/package.json`], options);
    const linked = runHook([hook], { ...options, timeout: 20_000 });
    assert.equal(linked.status, 1);
    assert.match(linked.stderr, /regular staged manifest/);
  } finally {
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});
