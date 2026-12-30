import { test } from "node:test";
import assert from "node:assert/strict";
import { validateManifest } from "./real-corpus.mjs";

/** A pinned suite used to vary only source-selection inputs. */
const entry = { name: "sample", repo: "https://github.com/owner/repo", commit: "a".repeat(40), root: ".", framework: "cucumber-ruby", expectedExits: [0, 1] };

/** Wrap one independently varied selection in a valid manifest. */
const manifest = (selection) => ({ schemaVersion: 1, suites: [{ ...entry, ...selection }] });

/** Explicit pattern lists reject malformed paths while preserving portable multi-pattern controls. */
test("manifest source selections validate independently", () => {
  for (const key of ["definitions", "features"]) {
    for (const value of [null, "*.rb", [], [""], [null], [3], ["/outside"], ["../outside"], ["a/../b"], ["C:\\outside"], ["\\\\server\\share"], ["\\rooted"], ["bad\u0000pattern"], ["a,b"], [",a"], ["a,"], ["a,,b"], ["features/{a,b}.rb"], ["ok.rb,../outside.rb"], ["ok.rb,/outside.rb"]]) {
      assert.throws(() => validateManifest(manifest({ [key]: value })), /invalid real-corpus manifest/, `${key}: ${JSON.stringify(value)}`);
    }
    const patterns = ["features/**/*.rb", "extra steps/*.rb"];
    assert.deepEqual(validateManifest(manifest({ [key]: patterns }))[0], { ...entry, [key]: patterns });
  }
});
