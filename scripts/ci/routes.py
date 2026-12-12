"""Select hosted jobs from the complete PR diff and verify their terminal results."""
import json
import os
from pathlib import PurePosixPath
import subprocess
import sys

RUST_TESTS = {"rust-msrv", "rust-stable-platforms", "coverage", "rust-quality", "docstrings", "codeql"}
ALL = RUST_TESTS | {"npm", "release-packaging", "supply-chain", "fuzz-build", "corpus"}
PROSE = {"README.md", "CONTRIBUTING.md", "SECURITY.md", "CODE_OF_CONDUCT.md"}


def classify(paths):
    """Only narrow paths with known consumers. The npm suite includes the docs checks."""
    selected = set()
    for name in paths:
        path = PurePosixPath(name)
        if name in PROSE or (path.parts[0] == "docs" and path.suffix == ".md"):
            selected.add("docs")
            if name == "docs/rules.md":
                selected.update(RUST_TESTS)
        elif path.parent == PurePosixPath("tests") and path.suffix == ".rs":
            selected.update(RUST_TESTS)
            selected.add("corpus")  # Owns the test census and duplication ratchet.
        elif path.parent == PurePosixPath("npm/test") and name.endswith(".test.mjs"):
            selected.update({"npm", "docstrings", "codeql"})
        elif path.parts[:2] in {("npm", "bin"), ("npm", "lib")} and path.suffix in {".js", ".mjs", ".cjs"}:
            selected.update({"npm", "corpus", "release-packaging", "docstrings", "codeql"})
        elif name in {"deny.toml", "fuzz/deny.toml"}:
            selected.add("supply-chain")
        else:
            return ALL
    if "npm" in selected:
        selected.discard("docs")
    return selected or ALL


def select_jobs(event, raw):
    """Use ordinary file additions and edits only. Deletions and type changes run everything."""
    if event != "pull_request" or not raw:
        return ALL
    fields = raw.removesuffix(b"\0").split(b"\0")
    paths = []
    for header, path in zip(fields[::2], fields[1::2], strict=True):
        old, new, _, _, status = header.split()
        if (old, new, status) not in {(b":100644", b"100644", b"M"), (b":000000", b"100644", b"A")}:
            return ALL
        paths.append(os.fsdecode(path))
    return classify(paths)


def verify(selected, results):
    """Every selected CI job must pass. Only deliberately omitted jobs may skip."""
    if not selected or not set(selected) <= ALL | {"docs"}:
        raise ValueError("Missing or invalid CI selection")
    expected = {"metadata", "secret-scan"} | set(selected)
    if not expected <= results.keys():
        raise ValueError("Missing required job in CI results")
    for name, result in results.items():
        if result != "success" and not (name not in expected and result == "skipped"):
            raise ValueError(f"Unexpected result for {name}: {result}")


def main():
    """Write the workflow output or verify completed jobs for the required check."""
    if sys.argv[1:] == ["verify"]:
        needs = json.loads(os.environ["CI_JOB_RESULTS"])
        verify(json.loads(os.environ["SELECTED"]), {key: job["result"] for key, job in needs.items()})
        return
    event = os.environ["GITHUB_EVENT_NAME"]
    changes = b""
    if event == "pull_request":
        base, head = os.environ["BASE_SHA"], os.environ["HEAD_SHA"]
        changes = subprocess.check_output(["git", "diff", "--no-renames", "--raw", "-z",
                                           "--end-of-options", f"{base}...{head}", "--"])
    selected = sorted(select_jobs(event, changes))
    print("Selected jobs:", ", ".join(selected))
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print("jobs=" + json.dumps(selected), file=output)


if __name__ == "__main__":
    main()
