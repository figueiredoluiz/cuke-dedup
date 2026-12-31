# CI and baselines

CukeDedup can gate a repository through its CLI or GitHub Action. Start with warnings or a
baseline when introducing it to an established suite, then tighten policy deliberately.

## GitHub Action

The Action downloads the native binary for the runner and verifies its checksum, provenance
bundle, build identity, and archive contents before execution.

```yaml
permissions:
  contents: read

steps:
  - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
    with:
      fetch-depth: 0
      persist-credentials: false

  - uses: figueiredoluiz/cuke-dedup@ff169dace013aa656b534b7f1de86a80eec229be # v0.21.0
    id: cuke-dedup
    with:
      path: .
      threshold: 5
      config: .cuke-dedup.json
      exclude: |
        generated/**
        fixtures/vendor/**
      reporters: terminal,json,html,sarif
      changed-since: ${{ github.event.pull_request.base.sha }}
      no-metrics: true

  - uses: actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a # v7
    if: always()
    with:
      name: cuke-dedup-reports
      path: reports/cuke-dedup/
```

The Action exposes:

- `exit-code`
- `duplicate-rate`
- `duplicate-definitions`
- `total-definitions`
- `json-report`
- `html-report`
- `sarif-report`

It adds JSON internally when necessary so these outputs remain available. Omitted threshold,
reporter, and output inputs preserve project configuration; explicit Action inputs override it.
Inputs are passed directly to the native executable as an argument array.

Set `reporters: jsonl` for an agent-oriented stream in the step log. The Action still creates its
internal JSON report. Set `fail-on-incomplete: true` when truncated comparisons or an incomplete
corpus must fail with exit code `2`.

Downloads require the archive, adjacent SHA-256 checksum, provenance bundle, and exact expected
archive structure. Verification uses the GitHub CLI installed on GitHub-hosted runners and needs
no repository secret or expanded permission. A self-hosted runner must provide `gh` on `PATH`.

For security-sensitive workflows, pin CukeDedup to the release tag's full commit SHA. Use
`continue-on-error` only when a later step deliberately evaluates the `exit-code` output.

The GitHub Action retries HTTP 404 responses while release assets become available, with at most ten attempts and 65 seconds of total backoff per asset. Other HTTP errors, network failures, and stream failures stop immediately. This tolerates short publication delays; it does not guarantee that a release build will finish within the retry window. Checksum and provenance verification remain required.

## Changed-file analysis

Report only findings that involve files changed from a Git revision while still comparing those
files against the complete corpus:

```sh
cuke-dedup . --changed-since origin/main
```

Paths remain correct from a repository subdirectory, and untracked files are included. Summary
definition counts and the duplication-threshold denominator describe the complete corpus.

Worktree comparison follows Git's built-in conversions, ignore rules, and sparse-checkout behavior.
For files with custom clean or smudge filters, comparison may include paths whose worktree bytes differ from the stored content.

Changed-file comparison selects the current path of a renamed file. Partial clones can compare paths with the base commit and its trees available locally.

Changed-file comparison requires regular Git index files and accepts up to 64 MiB per index file. It captures up to 256 KiB of selected Git worktree settings. Operating system limits on process arguments apply when the settings are replayed.

Changed-file comparison requires repository metadata under `info/` and explicitly configured `core.excludesfile` and `core.attributesfile` inputs to be regular files of at most 1 MiB when present. Use checkout-relative paths or the checkout's canonical absolute prefix in repository and worktree settings. Links in those paths must stay inside the checkout. User and system Git settings may select external files. Put `safe.directory` entries in Git's user or system configuration.

Changed-file comparison recognizes `:(optional)` on all supported Git versions and retains Git's default file selection when the optional input is absent. Start a literal filename that begins with `:(optional)` with `./`.

An empty changed-file set warns. Changed-file filtering does not relax corpus validation: operational read, extraction and feature-parse errors remain fatal even in unchanged files. JS/TS and Ruby definition parse failures and unresolved static registrations remain incomplete warnings by default. Use `--fail-on-unparseable` for definition parse failures or `--fail-on-incomplete` for all incompleteness.

On Linux, `--changed-since` follows selected feature-file symlinks to readable regular files inside the checkout, including in mixed suites. Changes to the symlink, an intermediate link or the target can select findings at the symlink path. On other platforms, changed-file scans skip selected feature symlinks. A skipped link marks the affected suite incomplete. Use `--fail-on-incomplete` to reject the run.

When Git checks out links as text (`core.symlinks=false`), an exact copy of the indexed link text is a placeholder. A regular file with different contents is analyzed normally, even when its length is unchanged. Checking placeholders requires the corresponding Git blobs locally. Adding `--baseline-from-ref` preserves current feature selection and the platform's changed-file policy, including Linux link-target projection when `--changed-since` is also set.

Default working-tree scans, including baselines, read selected feature-file symlinks to readable regular files within the analysis root or its enclosing Git checkout. The alias path determines feature selection, parser format, and report locations. Discovery skips directory links and reports selected targets that are unavailable or outside the checkout. Use `--fail-on-external-feature-symlinks` to reject outside targets during a working-tree scan or `--fail-on-incomplete` to reject any omitted selected link. An incomplete scan leaves an existing file baseline untouched.

Historical feature links and index placeholders are omitted because their exact committed identity is not reconstructed. A recorded omission keeps an already selected mixed suite available for partial comparison, so independently proven findings in either suite can still be subtracted. Missing historical evidence cannot suppress a current finding. The reference remains incomplete; `--fail-on-incomplete` rejects it. References with no comparable feature corpus or an unexplained missing suite remain unusable.

## Semantic baselines

Create or replace a baseline from a complete analysis:

```sh
cuke-dedup . \
  --baseline .cuke-dedup-baseline.json \
  --update-baseline
```

Then allow only a configured number of findings beyond it:

```sh
cuke-dedup . --baseline .cuke-dedup-baseline.json --fail-on-new
cuke-dedup . --baseline .cuke-dedup-baseline.json --fail-on-new 3
```

`--fail-on-new` defaults to zero when no count is supplied and requires `--baseline` or
`--baseline-from-ref`. `--update-baseline` requires the file form and cannot be combined with
`--fail-on-new`. The Action exposes `baseline`, `baseline-from-ref`, and `fail-on-new` inputs. A file baseline must resolve to a regular file when applied and must be separate from every selected file report.

Baselines store sorted semantic fingerprints with multiplicity counts. Renames and unrelated line
changes do not make a finding new, while an additional occurrence beyond the recorded count does.
Version `1` and `2` baselines can be replaced by running the version `3` tool with `--update-baseline`; comparison rejects mismatched schemas and names the regeneration command.

When automatic discovery selects both Cucumber-Ruby and Cucumber.js suites, each baseline allowance applies within its comparison domain. Regenerate a saved baseline when switching between single-suite and mixed-suite analysis. Git reference baselines compare each suite within its domain whenever either revision uses mixed discovery.

Updates reject `--changed-since` and are skipped after incomplete analysis or an operational error,
preventing a partial scan from erasing accepted findings. An update whose serialized output exceeds the 8 MiB baseline read limit fails before replacing the previous file.

### Compare against a Git revision

Instead of committing a baseline file, compare with a revision that is already fetched locally:

```sh
cuke-dedup . --baseline-from-ref origin/main --fail-on-new
```

The corresponding Action inputs are:

```yaml
with:
  baseline-from-ref: ${{ github.event.pull_request.base.sha }}
  fail-on-new: "0"
```

Use checkout with `fetch-depth: 0`, or fetch the revision before analysis. CukeDedup does not fetch revisions, initialize submodules, install dependencies, or run project code.

Both Git comparison modes look for Git in absolute `PATH` entries outside the checkout and ignore caller-supplied `GIT_*` environment variables.

The base is scanned in a temporary independent Git checkout using the **current effective
CukeDedup configuration**, including rule overrides, patterns and suppressions. Historical
project module metadata and ignore files remain historical inputs. The same repository-relative
analysis directory must exist in both trees. Missing refs/directories, unsupported submodules,
base extraction errors, definitions without a feature corpus, and a base that kept no definitions
while the current tree has some fail with exit code `2`; none become an empty accepted baseline.
When neither tree has definitions (a genuinely empty historical suite, or a Ruby registry withdrawn
by an unresolved `include` in both) there is nothing to compare. Any other incomplete base
(unresolved registrations, truncated comparisons, definitions partly withdrawn) is used for the
findings it extracted and reported with a warning, since a finding it missed may appear as new;
`--fail-on-incomplete` rejects it with exit code `2`.
Hooks and configured checkout filters are disabled, so Git LFS content is not hydrated.
The full repository snapshot is limited to 512 MiB of tracked content, 100,000 files and 16 MiB of repository-relative path bytes. Larger repositories can use a committed baseline instead. Git submodules anywhere in that snapshot are rejected because their content is not materialized.

Matching findings are suppressed using the existing semantic fingerprints and multiplicity
rules. Current modified/untracked files are analyzed normally. `--baseline-from-ref` conflicts
with `--baseline` and `--update-baseline`; it writes no baseline file or base reports and leaves
the current index, branch and worktree registration untouched. Temporary files are removed after
success or failure. This costs a second scan, not a changed-files-only optimization.

The new-finding allowance is an additional gate: it does not disable the duplication threshold
or independent error rules. Use `--fail-on-incomplete` if incomplete current analysis must also
fail instead of retaining the normal partial-report behavior.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The threshold passed and no independent error policy failed. |
| `1` | The threshold, an error-level rule, or the new-finding allowance failed. |
| `2` | Discovery, parsing, configuration, or another operational failure. |

Warnings alone do not produce exit code `1`. See [Rules](rules.md) for threshold behavior and
[Reports](reports.md) for generated artifacts.
