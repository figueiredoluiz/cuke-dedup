import assert from "node:assert/strict";
import { parseArgs } from "node:util";

const USAGE = "Usage: node scripts/check/check-language-parity.mjs CURRENT_BINARY V010_BINARY REPORT_JSON | --regression CURRENT_BINARY REPORT_JSON";

/** Validate the mode and path list before reading manifests or running analyzer lanes. */
export function languageParityOptions(args) {
  const { values, positionals } = parseArgs({
    args, allowPositionals: true,
    options: { regression: { type: "boolean" } },
  });
  const regression = values.regression ?? false;
  assert.equal(positionals.length, regression ? 2 : 3, USAGE);
  assert.ok(positionals.every((path) => path.length > 0), "binary and report paths must not be empty");
  return { regression, paths: regression ? [positionals[0], null, positionals[1]] : positionals };
}
