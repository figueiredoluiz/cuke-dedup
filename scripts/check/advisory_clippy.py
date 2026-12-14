"""Run the opt-in expect_used pilot on a staged or outgoing Git tree."""

import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile


MODULES = (
    "src/config", "src/discovery", "src/ruby/config", "src/source_adapter/config",
    "src/typescript/framework_config", "src/typescript/project_resolution",
)
TEST_PARTS = {"test", "tests", "test.rs", "tests.rs", "fixtures"}
MAX_FINDINGS_SHOWN = 20
WINDOWS_RECOVERY = (
    "could not confirm Windows Cargo cleanup. "
    "Restart Windows, then remove {marker} and retry."
)


def git(*args, env=None, data=None):
    """Read Git objects or materialize a separate index, preserving staged input."""
    return subprocess.check_output(["git", *args], env=env, input=data, timeout=20)


def snapshot_diff(args, scratch):
    """Materialize the proposed commit tree using disposable Git metadata and objects."""
    metadata = scratch / "git"
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    format_name = git("rev-parse", "--show-object-format").decode().strip()
    git("init", "--bare", "--quiet", "--template=", f"--object-format={format_name}", str(metadata), env=env)
    object_dir = git("rev-parse", "--path-format=absolute", "--git-path", "objects").rstrip(b"\n")
    (metadata / "objects/info/alternates").write_bytes(object_dir + b"\n")
    env.update(GIT_DIR=str(metadata), GIT_WORK_TREE=str(scratch / "source"))
    if args.outgoing:
        base, tip = (git("rev-parse", "--verify", "--end-of-options", ref + "^{tree}").decode().strip()
                     for ref in args.outgoing)
    else:
        live_index = Path(os.fsdecode(git("rev-parse", "--path-format=absolute", "--git-path", "index")).rstrip("\n"))
        try:
            shutil.copyfile(live_index, metadata / "index")
        except FileNotFoundError:
            # An absent index has no staged changes.
            return b"", env
        for location in ("--git-dir", "--git-common-dir"):
            directory = Path(os.fsdecode(git("rev-parse", "--path-format=absolute", location)).rstrip("\n"))
            for shared_index in directory.glob("sharedindex.*"):
                shutil.copyfile(shared_index, metadata / shared_index.name)
        tip = git("write-tree", env=env).decode().strip()
        head = subprocess.run(["git", "rev-parse", "--verify", "--quiet", "HEAD^{tree}"],
                              capture_output=True, timeout=20)
        if head.returncode == 1 and not head.stderr:
            base = git("mktree", env=env, data=b"").decode().strip()
        else:
            head.check_returncode()
            base = head.stdout.decode().strip()
    git("read-tree", tip, env=env)
    raw = git("diff", "--name-only", "-z", "--no-renames", "--diff-filter=AMT", base, tip, "--", env=env)
    return raw, env


def changed_modules(raw):
    """Select production Rust modules from Git's NUL-separated change list."""
    paths = (os.fsdecode(name) for name in raw.split(b"\0") if name)
    return {
        path for path in paths
        if path.endswith(".rs") and TEST_PARTS.isdisjoint(Path(path).parts)
        and any(path == module + ".rs" or path.startswith(module + "/") for module in MODULES)
    }


def stop_windows_tree(process, recovery):
    """Stop Cargo and its descendants, withholding the cache if cleanup cannot be confirmed."""
    try:
        subprocess.run(["taskkill", "/F", "/T", "/PID", str(process.pid)],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10, check=True)
    except (OSError, subprocess.SubprocessError) as error:
        recovery.touch()
        if process.poll() is None:
            process.kill()
        raise ValueError(WINDOWS_RECOVERY.format(marker=recovery)) from error


def cargo(args, source, env, output, timeout):
    """Bound Cargo execution and terminate its children if interrupted."""
    command = ["cargo", *args]
    with (tempfile.TemporaryFile() as stderr,
          subprocess.Popen(command, cwd=source, env=env, stdout=output, stderr=stderr,
                           start_new_session=os.name == "posix") as process):
        try:
            status = process.wait(timeout=timeout)
        except (KeyboardInterrupt, subprocess.TimeoutExpired):
            if os.name == "nt":
                stop_windows_tree(process, Path(env["CARGO_TARGET_DIR"]).with_suffix(".cleanup-required"))
            else:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            raise
        if status:
            size = stderr.tell()
            stderr.seek(max(0, size - 1200))
            return stderr.read().decode(errors="replace").strip() or f"Cargo exited {status}"
    return None


def diagnose(output, source, selected):
    """Read primary expect_used spans from Clippy's production crate diagnostics."""
    source = source.resolve()
    manifest = (source / "Cargo.toml").resolve()
    findings = set()
    error = None
    for line in output:
        record = json.loads(line)
        if record["reason"] != "compiler-message" or Path(record["manifest_path"]).resolve() != manifest:
            continue
        message = record["message"]
        if message["level"] == "error" and error is None:
            error = message["message"]
        if (message["code"] or {}).get("code") == "clippy::expect_used":
            for span in message["spans"]:
                if not span["is_primary"]:
                    continue
                reported = source / span["file_name"].replace(os.sep, "/")
                resolved = reported.resolve()
                if not resolved.is_relative_to(source) or not reported.is_file():
                    raise ValueError("could not map a Clippy diagnostic to the snapshot")
                alias = reported.relative_to(source) if reported.is_relative_to(source) else None
                # Parent segments after a symlink can name a different file than a lexical collapse.
                if alias is None or ".." in alias.parts:
                    alias = resolved.relative_to(source)
                path = alias.as_posix()
                if path in selected:
                    findings.add((path, span["line_start"], span["column_start"], message["message"]))
    return sorted(findings), error


def inspect_tree(source, index_env, selected, target):
    """Check the materialized index with isolated Cargo package and build caches."""
    source.mkdir()
    git("checkout-index", "--all", "--prefix=" + source.as_posix() + "/", env=index_env)
    if not (source / "rust-toolchain.toml").is_file():
        raise ValueError("candidate lacks a pinned Rust toolchain")
    env = {key: value for key, value in os.environ.items()
           if not key.upper().startswith("GIT_") and key.upper() != "RUSTUP_TOOLCHAIN"}
    env["CARGO_HOME"] = str(target.with_name("advisory-clippy-cargo"))
    env.update(CARGO_TARGET_DIR=str(target), CARGO_BUILD_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target))
    # A caller's lint cap can disable Clippy before it applies the requested lint level.
    env["CARGO_ENCODED_RUSTFLAGS"] = "--cap-lints=warn"
    with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as output:
        failure = cargo(["clean", "--quiet", "--package", "cuke-dedup"], source, env, subprocess.DEVNULL, 30)
        if failure:
            raise ValueError(f"could not refresh the project package: {failure}")
        failure = cargo(
            ["clippy", "--quiet", "--locked", "--lib", "--bins", "--all-features", "--message-format=json",
             "--", "-A", "clippy::all", "-W", "clippy::expect_used"], source, env, output, 180)
        output.seek(0)
        findings, error = diagnose(output, source, selected)
    if failure:
        raise ValueError((error or failure)[-1200:])
    return findings


def lock_cache(handle):
    """Acquire an exclusive lock that the OS releases when the handle closes."""
    if os.name == "nt":
        import msvcrt
        msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)


def main():
    """Run the opt-in pilot and print its findings without failing the hook."""
    if os.environ.get("CUKE_STATIC_ANALYSIS") != "1":
        return
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--staged", action="store_true")
    mode.add_argument("--outgoing", nargs=2, metavar=("BASE", "TIP"))
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="cuke-advisory-clippy-") as folder:
            scratch = Path(folder).resolve()
            raw, index_env = snapshot_diff(args, scratch)
            selected = changed_modules(raw)
            if not selected:
                return
            cache = Path(os.fsdecode(git("rev-parse", "--path-format=absolute", "--git-common-dir")).rstrip("\n"))
            target = cache / "advisory-clippy-target"
            with (cache / "advisory-clippy.lock").open("a+b") as lock:
                lock.seek(0)
                lock_cache(lock)
                recovery = target.with_suffix(".cleanup-required")
                if recovery.exists():
                    raise ValueError(WINDOWS_RECOVERY.format(marker=recovery))
                findings = inspect_tree(scratch / "source", index_env, selected, target)
    except (OSError, KeyError, ValueError, subprocess.SubprocessError) as error:
        print(f"Advisory Clippy incomplete: {error}", file=sys.stderr)
        return
    for path, line, column, message in findings[:MAX_FINDINGS_SHOWN]:
        print(f"{path}:{line}:{column}: advisory clippy::expect_used: {message}")
    print(f"Advisory Clippy: {len(findings)} expect_used site(s) in {len(selected)} changed file(s).")


if __name__ == "__main__":
    main()
