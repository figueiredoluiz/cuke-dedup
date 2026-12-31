import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, URL } from "node:url";
import { spawnSync } from "node:child_process";
import process from "node:process";
import test from "node:test";
import { languageParityOptions } from "./language-parity-options.mjs";

const checker = fileURLToPath(new URL("../check-language-parity.mjs", import.meta.url));

/** Both modes retain path identity and order, including explicit option separators. */
test("language parity options preserve mode and path ordering", () => {
  for (const [args, expected] of [
    [["current", "baseline", "report"], { regression: false, paths: ["current", "baseline", "report"] }],
    [["--regression", "current", "report"], { regression: true, paths: ["current", null, "report"] }],
    [["current", "--regression", "report"], { regression: true, paths: ["current", null, "report"] }],
    [["current", "report", "--regression"], { regression: true, paths: ["current", null, "report"] }],
    [["--regression", "--regression", "binary path", "report path"], { regression: true, paths: ["binary path", null, "report path"] }],
    [["--", "--current", "baseline", "--regression"], { regression: false, paths: ["--current", "baseline", "--regression"] }],
  ]) {
    assert.deepEqual(languageParityOptions(args), expected, JSON.stringify(args));
  }
});

/** Invalid arguments fail before manifest lookup; valid modes reach that existing boundary. */
test("language parity distinguishes argument errors from missing manifests", () => {
  const cwd = mkdtempSync(join(tmpdir(), "parity-options-"));
  try {
    for (const [args, expected] of [
      [["--unknown", "baseline", "report"], /Unknown option '--unknown'/],
      [["--regression=false", "current", "report"], /Option '--regression' does not take an argument/],
      [[], /Usage:/],
      [["current", "baseline"], /Usage:/],
      [["current", "baseline", "report", "extra"], /Usage:/],
      [["--regression", "current"], /Usage:/],
      [["--regression", "current", "baseline", "report"], /Usage:/],
      [["", "baseline", "report"], /paths must not be empty/],
      [["current", "", "report"], /paths must not be empty/],
      [["--regression", "current", ""], /paths must not be empty/],
      [["--regression", "current", "report"], /ENOENT.*manifest\.json/],
      [["current", "baseline", "report"], /ENOENT.*manifest\.json/],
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
