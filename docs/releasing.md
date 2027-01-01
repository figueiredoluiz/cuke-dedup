# Releasing

## Version sites

### Before publication

Use the version bump script to update the Cargo and npm manifests and lockfiles, and the version inputs in `action.yml` and `release.yml`.

```bash
npm run bump:version -- 0.3.0
```

The script requires Git and Python 3.11 or later. It validates the Action examples and planned Cargo manifest edits before writing, restores changes if a lockfile refresh fails, and preserves line endings and a Cargo manifest's leading BOM.

Check the versions and inspect the diff.

```bash
npm run check:versions
git diff
```

Commit the version changes, tag that commit, and dispatch the release workflow from the tag.

`check:versions` also runs in the development gate and in `ci.yml`. It also checks that the Rust
pin matches the MSRV and that the docs state both. The release workflow runs
`check-release-version.mjs` with `EXPECTED_VERSION` and `RELEASE_TAG`, which pin the agreed version
to the dispatched release and its tag, and `check-rust-toolchain.mjs --print pin`, which checks the
pin against the MSRV but not the docs. Both read the Cargo files as TOML with Python 3.11 or later;
TOML 1.1 syntax, which Cargo accepts, needs 3.15, and CI runs 3.15.

### Action example pins

Every release updates the Action example pins. Open the pin PR right after dispatching the release workflow from the pushed tag with `publish_release` set to `true`. Merge it only after that publishing run succeeds.

Resolve the tag to the full commit SHA with `git rev-parse 'vX.Y.Z^{commit}'`. Update the literal Action references in `README.md` and `docs/ci-and-baselines.md` to that SHA and put `# vX.Y.Z` on the same line. For a YAML block scalar, use `|-` or `>-` to strip the final line break and put the version comment on its header line. The examples refer to a published release throughout version preparation.

Run `REQUIRE_ACTION_PIN_TAGS=true npm run check:versions` with the referenced release tags available locally. This checks that each annotation resolves to its recorded commit, as required by CI and the release metadata job. Commit the pin update separately from the version bump.

Release notes live in [GitHub Releases](https://github.com/figueiredoluiz/cuke-dedup/releases).

## Comparison with the previous release

`npm run release:compare` runs a previous release binary and a new one on every committed corpus case
(the behavior corpus and the recall corpus) and prints a markdown table for the release notes:

```bash
npm run release:compare -- --previous PATH --candidate target/release/cuke-dedup \
  --previous-label v0.13.0 --candidate-label v0.14.0
```

- Rows are findings per rule, total findings, definitions and feature steps analyzed, and the median
  analysis time per case. Counts are exact. Time is the report's own `analysisMs`, the median of
  `--repeats` runs (default 3), and is advisory: shared runners are noisy. Each run is killed after
  `--timeout-ms` (default 120000) and counts as failed.
- A case counts only when both releases produce a report with stable counts across repeats. Cases left
  out are listed under the table with the reason (the first ten, then a count; `--json` has all), and
  cases whose exit status changed are named. The command
  exits 1, with the first reasons on stderr and every reason in the `--json` output, when no case could
  be compared.
- `--markdown FILE` and `--json FILE` write the outputs; the table goes to stdout only when neither
  is given. The
  command takes two binaries and does not download or build anything. A different rule set between
  releases appears as a rule with `0` on one side.

### In the release workflow

When `publish_release` is set (and `publish_npm_only` is not), `release.yml` runs the comparison and
appends the table to the GitHub release notes:

- The `release-comparison` job has `contents: read` and `attestations: read` only. It checks out the
  dispatched commit (validated to equal the release tag) and takes the newest published release
  below `release_tag` (drafts and pre-releases excluded). It verifies that release's
  `x86_64-unknown-linux-gnu` archive with `gh attestation verify`, pinned to this repository's
  `release.yml`; that command needs `attestations: read`. It then compares the binary with the
  `binary-x86_64-unknown-linux-gnu` artifact built in the same run and uploads the table as the
  `comparison-table` artifact. Only the Linux gnu target is compared. The job times out after 10
  minutes and `github-release` waits for it.
- After `gh release create`, the `github-release` job (the one with `contents: write`, which has no
  checkout) downloads `comparison-table` and appends it to the notes with `gh release edit`.
- The `release-comparison` job and the download and append steps in `github-release` use
  `continue-on-error`. A first release with no predecessor, a release that predates attestations, a
  failed comparison or a failed edit leaves the release published without the table, and the
  `github-release` job emits a warning annotation.
- To add the table to an existing release by hand, run `npm run release:compare` as above with
  `--markdown FILE` and paste the file into the notes.

## Website rebuild

After a publish, the `notify-site` job asks the website repository (`cuke-dedup-site`) to rebuild by
sending a `release-published` `repository_dispatch` event with `client_payload` `{"tag": "vX.Y.Z"}`.
The site documents the latest released version, so it rebuilds from that tag.

- It runs after the `github-release` job, and after the crate and npm jobs, each of which must have
  succeeded or been skipped (failed and cancelled both block it). A registry job that is switched off
  (`PUBLISH_CRATES` or `PUBLISH_NPM` not `true`) is skipped, so the site is still rebuilt after the
  GitHub release.
- It runs for a normal publish, and for an npm-only recovery once the packages land. It never runs
  when `publish_release` is off. It does not wait on `release-comparison`.
- `release_tag` must match `vX.Y.Z`; the job fails before sending anything otherwise, so a
  pre-release tag such as `v0.14.0-rc.1` publishes but does not rebuild the site.
- A failure here unpublishes nothing. Re-run only that job from the workflow run page. The request is
  sent once, with no automatic retry; any status other than 204 fails the job and shows the response.
- It needs the repository secret `SITE_DISPATCH_TOKEN`: a fine-grained personal access token limited to
  the website repository, with `Contents: read and write`, which `repository_dispatch` requires. A
  cross-repository dispatch cannot use OIDC, so this is the one long-lived secret in the workflow.
  Without it the job fails with a message saying so.
- The website repository must run a workflow `on: repository_dispatch` for `release-published` and
  read the tag from `github.event.client_payload.tag`.

## Prerequisites

- Cargo, npm, the Git tag and the GitHub release use one version.
- npm publication uses OIDC trusted publishing and never reads a long-lived registry token. Every
  package in the npm matrix must authorize the `figueiredoluiz/cuke-dedup` repository,
  `.github/workflows/release.yml` and the `npm` environment on npmjs.com, with direct
  `npm publish` allowed. The workflow rejects npm clients older than the trusted-publishing minimum.

For an npm-only retry, start with a published, immutable GitHub release and dispatch the workflow from its tag with `publish_npm_only` enabled. The job repacks the published GitHub archives with the Node distribution and bundled npm pinned by that tag. It verifies npm tarballs against the prepared packages and the release workflow's provenance. It publishes the missing platform packages and verifies them, then publishes and verifies the launcher.

npm can accept an upload minutes before its version, tarball and provenance are readable. Each phase (existing packages, platform packages, launcher) waits up to 10 minutes for that data, polling at most every 30 seconds. A failed `npm publish` is not fatal on its own. If the registry later serves the exact prepared tarball with this workflow's provenance, the package counts as published. A mismatch fails immediately. A package still unverified at the deadline fails the job, and a rerun resumes from the verified packages.

## Ruby releases

Ruby releases use the ordinary project and packaging checks, the Ruby regression gate, and the reviewed real-project snapshot gate. Describe the [supported static subset](discovery/cucumber-ruby.md) and its conservative handling of unknown gems and unresolved loads in GitHub Release notes. The completion census and reviewed snapshots cover finite inputs; complete Ruby semantics and JavaScript/TypeScript parity remain outside their guarantee. Assess serious regressions and security exposure before publication.

The project maintainer has final responsibility for scope, compatibility and release decisions.
