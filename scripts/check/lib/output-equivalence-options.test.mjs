import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, URL } from "node:url";
import { spawnSync } from "node:child_process";
import process from "node:process";
import test from "node:test";
import { equivalenceOptions } from "./output-equivalence-options.mjs";

const checker = fileURLToPath(new URL("../check-output-equivalence.mjs", import.meta.url));

/** Defaults, explicit spellings, ordering and separators retain their effective selections. */
test("valid equivalence options preserve selection and candidate identity", () => {
  const suites = ["ruby", "cli", "corpus"];
  for (const [args, expected] of [
    [[], { ref: null, selected: suites, candidate: "target/release/cuke-dedup" }],
    [["--ref", "v1.0", "--suites", "cli,ruby", "build/bin"], { ref: "v1.0", selected: ["cli", "ruby"], candidate: "build/bin" }],
    [["build/bin", "--suites=ruby,ruby", "--ref=tag"], { ref: "tag", selected: ["ruby", "ruby"], candidate: "build/bin" }],
    [["--ref", "old", "--ref", "new", "--suites", "ruby", "--suites", "cli"], { ref: "new", selected: ["cli"], candidate: "target/release/cuke-dedup" }],
    [["--ref", "a branch", "build directory/bin"], { ref: "a branch", selected: suites, candidate: "build directory/bin" }],
    [["--ref=-tag", "--", "--candidate"], { ref: "-tag", selected: suites, candidate: "--candidate" }],
  ]) {
    assert.deepEqual(equivalenceOptions(args, suites), expected, JSON.stringify(args));
  }
  assert.deepEqual(suites, ["ruby", "cli", "corpus"]);
});

/** Invalid arguments fail before lookup; a valid invocation reaches the missing-binary check. */
test("equivalence options distinguish argument errors from missing binaries", { skip: process.platform === "win32" }, () => {
  const cwd = mkdtempSync(join(tmpdir(), "equivalence-options-"));
  try {
    for (const [args, expected] of [
      [["--unknown"], /Unknown option '--unknown'/],
      [["--ref"], /Option '--ref <value>' argument missing/],
      [["--suites"], /Option '--suites <value>' argument missing/],
      [["--ref", "--suites", "ruby"], /Option '--ref' argument is ambiguous/],
      [["--ref="], /--ref must not be empty/],
      [["--suites="], /unknown suite/],
      [["--suites", "ruby,,cli"], /unknown suite/],
      [["--suites", "unknown"], /unknown suite unknown/],
      [["--suites", "toString"], /unknown suite toString/],
      [["first", "second"], /expected at most one candidate/],
      [[""], /candidate must not be empty/],
      [["--ref", "HEAD", "--suites", "ruby", "missing candidate"], /missing candidate is missing; run `cargo build --release --locked`/],
    ]) {
      const result = spawnSync(process.execPath, [checker, ...args], {
        cwd, encoding: "utf8", timeout: 5000, killSignal: "SIGKILL",
        env: { PATH: process.env.PATH, HOME: cwd, SystemRoot: process.env.SystemRoot },
      });
      assert.ifError(result.error);
      assert.equal(result.signal, null, JSON.stringify(args));
      assert.equal(result.status, 1, JSON.stringify(args));
      assert.match(result.stderr, expected, JSON.stringify(args));
      assert.equal(result.stdout, "", JSON.stringify(args));
      // eslint-disable-next-line security/detect-non-literal-fs-filename -- This test creates and owns the directory; no caller input reaches this path.
      assert.deepEqual(readdirSync(cwd), []);
    }
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
});
