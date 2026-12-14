"""Controls for scoped advisory Clippy on Git snapshots."""

import argparse
from contextlib import chdir, redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

import advisory_clippy as pilot


def isolated_git_env():
    """Keep Git fixture behavior independent of contributor configuration."""
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    return env


class AdvisoryClippyTests(unittest.TestCase):
    """Exercise scope selection and diagnostic matching without compiling fixtures."""

    def test_staged_scope_excludes_tests_deletions_and_unstaged_paths(self):
        """Select changed source modules from the staged tree of an unborn branch."""
        with (tempfile.TemporaryDirectory() as folder, chdir(folder),
              patch.dict(os.environ, isolated_git_env(), clear=True)):
            pilot.git("init", "--quiet", "--template=")
            kept = {"src/config.rs", "src/discovery/ignore_rules.rs", "src/ruby/config.rs",
                    "src/source_adapter/config.rs", "src/typescript/project_resolution.rs"}
            excluded = {"src/config/tests.rs", "src/configuration.rs", "src/discovery/tests/budget.rs",
                        "src/discovery/fixtures/example.rs", "src/cli.rs", "README.md"}
            for name in kept | excluded:
                path = Path(name)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("// fixture\n", encoding="utf-8")
            pilot.git("add", "--", *sorted(kept | excluded))
            Path("src/discovery/intent.rs").write_text("// intent only\n", encoding="utf-8")
            pilot.git("add", "-N", "--", "src/discovery/intent.rs")
            pilot.git("update-index", "--skip-worktree", "--", "src/config.rs")
            pilot.git("update-index", "--split-index")
            index = Path(".git/index")
            original = index.read_bytes()
            shared_index, = Path(".git").glob("sharedindex.*")
            os.utime(shared_index, (1600000000, 1600000000))
            shared_mtime = shared_index.stat().st_mtime_ns
            scratch = Path(folder) / "before"
            raw, checkout_env = pilot.snapshot_diff(argparse.Namespace(outgoing=None), scratch)
            self.assertEqual(pilot.changed_modules(raw), kept)
            self.assertEqual(index.read_bytes(), original)
            self.assertEqual(shared_index.stat().st_mtime_ns, shared_mtime)
            source = scratch / "source"
            source.mkdir()
            pilot.git("checkout-index", "--all", "--prefix=" + source.as_posix() + "/", env=checkout_env)
            self.assertTrue((source / "src/config.rs").is_file())
            self.assertFalse((source / "src/discovery/intent.rs").exists())
            pilot.git("rm", "--quiet", "--cached", "--sparse", "--", "src/config.rs")
            Path("src/config.rs").write_text("// unstaged replacement\n", encoding="utf-8")
            raw, _ = pilot.snapshot_diff(argparse.Namespace(outgoing=None), Path(folder) / "after")
            self.assertEqual(pilot.changed_modules(raw), kept - {"src/config.rs"})
            self.assertEqual(pilot.changed_modules(b"README.md\0src/cli.rs\0"), set())

    def test_outgoing_scope_uses_the_selected_tip(self):
        """Select additions from the outgoing tip while omitting deletions and staged edits."""
        with (tempfile.TemporaryDirectory() as folder, chdir(folder),
              patch.dict(os.environ, isolated_git_env(), clear=True)):
            pilot.git("init", "--quiet", "--template=")
            pilot.git("config", "user.name", "Fixture")
            pilot.git("config", "user.email", "fixture@example.test")
            Path("src").mkdir()
            Path("src/config.rs").touch()
            pilot.git("add", "src/config.rs")
            pilot.git("commit", "--quiet", "-m", "Base")
            base = pilot.git("rev-parse", "HEAD").decode().strip()
            Path("src/discovery.rs").touch()
            pilot.git("rm", "--quiet", "src/config.rs")
            pilot.git("add", "src/discovery.rs")
            pilot.git("commit", "--quiet", "-m", "Tip")
            tip = pilot.git("rev-parse", "HEAD").decode().strip()
            Path("src/config.rs").write_text("// staged only\n", encoding="utf-8")
            pilot.git("add", "src/config.rs")
            raw, _ = pilot.snapshot_diff(argparse.Namespace(outgoing=[base, tip]), Path(folder) / "scratch")
            self.assertEqual(pilot.changed_modules(raw), {"src/discovery.rs"})

    def test_only_primary_spans_of_the_selected_crate_and_lint_count(self):
        """Exclude unrelated files, targets and lint codes, and deduplicate primary sites."""
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        matches = "src/ruby/config.rs"
        (root / matches).parent.mkdir(parents=True)
        (root / matches).touch()
        (root / "src/cli.rs").touch()
        message = "used expect()"
        expected = [(matches, 91, 3, message), (matches, 91, 7, message)]
        records = []
        for file, code, primary, manifest, column in (
            (matches, "expect_used", True, root / "Cargo.toml", 3),
            (matches, "expect_used", True, root / "Cargo.toml", 3),
            (matches, "expect_used", True, root / "Cargo.toml", 7),
            (matches, "expect_used", False, root / "Cargo.toml", 11),
            (matches, "unwrap_used", True, root / "Cargo.toml", 12),
            ("src/cli.rs", "expect_used", True, root / "Cargo.toml", 13),
            (matches, "expect_used", True, root / "dependency" / "Cargo.toml", 14),
        ):
            records.append(json.dumps({
                "reason": "compiler-message", "manifest_path": str(manifest),
                "message": {"level": "warning", "code": {"code": f"clippy::{code}"},
                            "message": message,
                            "spans": [{"file_name": file, "line_start": 91, "column_start": column,
                                       "is_primary": primary}]},
            }))
        self.assertEqual(pilot.diagnose(records, root, {matches}), (expected, None))
        windows_record = json.loads(records[0])
        windows_record["message"]["spans"][0]["file_name"] = matches.replace("/", "\\")
        with patch.object(pilot.os, "sep", "\\"):
            self.assertEqual(pilot.diagnose([json.dumps(windows_record)], root, {matches}), ([expected[0]], None))
        windows_record["message"]["spans"][0]["file_name"] = "remapped/src/ruby/config.rs"
        with self.assertRaisesRegex(ValueError, "could not map a Clippy diagnostic"):
            pilot.diagnose([json.dumps(windows_record)], root, {matches})

    @unittest.skipUnless(os.name == "posix", "requires directory symlinks")
    def test_manifest_and_module_aliases_preserve_the_staged_name(self):
        """Match a symlinked module by its staged name and reject a target outside the snapshot."""
        with tempfile.TemporaryDirectory() as folder:
            real = Path(folder).resolve() / "snapshot"
            real.mkdir()
            (real / "src").mkdir()
            (real / "src/config.rs").touch()
            (real / "src/discovery.rs").symlink_to("config.rs")
            (real / "src/outside.rs").symlink_to("../../alias-outside.rs")
            (real.parent / "alias-outside.rs").touch()
            alias = real.with_name("alias")
            alias.symlink_to(real, target_is_directory=True)
            finding = ("src/discovery.rs", 12, 9, "used expect()")
            record = {
                "reason": "compiler-message", "manifest_path": str(real / "Cargo.toml"),
                "message": {"level": "warning", "code": {"code": "clippy::expect_used"},
                            "message": finding[3],
                            "spans": [{"file_name": finding[0], "line_start": finding[1],
                                       "column_start": finding[2], "is_primary": True}]},
            }
            self.assertEqual(pilot.diagnose([json.dumps(record)], alias, {finding[0]}), ([finding], None))
            (real / "src/modules/subdir").mkdir(parents=True)
            (real / "src/modules/config.rs").touch()
            (real / "src/link").symlink_to("modules/subdir", target_is_directory=True)
            record["message"]["spans"][0]["file_name"] = "src/link/../config.rs"
            selected = {"src/config.rs", "src/modules/config.rs"}
            actual = ("src/modules/config.rs", *finding[1:])
            self.assertEqual(pilot.diagnose([json.dumps(record)], alias, selected), ([actual], None))
            (real / "src/config.rs").unlink()
            (real / "src/config.rs").symlink_to("missing/../modules/config.rs")
            self.assertEqual(pilot.diagnose([json.dumps(record)], alias, selected), ([actual], None))
            record["message"]["spans"][0]["file_name"] = "src/config.rs"
            with self.assertRaisesRegex(ValueError, "could not map a Clippy diagnostic"):
                pilot.diagnose([json.dumps(record)], alias, selected)
            record["message"]["spans"][0]["file_name"] = "src/outside.rs"
            with self.assertRaisesRegex(ValueError, "could not map a Clippy diagnostic"):
                pilot.diagnose([json.dumps(record)], alias, {"src/outside.rs"})

    def test_cache_lock_is_exclusive_and_reusable(self):
        """Allow a new check once the previous check's file handle closes."""
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "lock"
            with path.open("a+b") as owner, path.open("a+b") as other:
                pilot.lock_cache(owner)
                with self.assertRaises(OSError):
                    pilot.lock_cache(other)
            with path.open("a+b") as successor:
                pilot.lock_cache(successor)

    def test_windows_cleanup_withholds_cache_only_when_unconfirmed(self):
        """Require subtree termination, and flag the cache if that command fails."""
        with tempfile.TemporaryDirectory() as folder, patch.object(pilot.subprocess, "run") as terminate:
            recovery = Path(folder) / "cleanup-required"
            process = Mock(pid=123, **{"poll.return_value": None})
            pilot.stop_windows_tree(process, recovery)
            self.assertEqual(terminate.call_args.args[0], ["taskkill", "/F", "/T", "/PID", "123"])
            self.assertFalse(recovery.exists())
            terminate.side_effect = subprocess.CalledProcessError(1, "taskkill")
            with self.assertRaisesRegex(ValueError, "could not confirm Windows Cargo cleanup"):
                pilot.stop_windows_tree(process, recovery)
            process.kill.assert_called_once()
            self.assertTrue(recovery.is_file())

    def test_cargo_timeout_terminates_children(self):
        """Use the platform's cleanup path and preserve the original timeout."""
        with (patch.object(pilot.subprocess, "Popen") as spawn,
              patch.object(pilot, "os") as platform,
              patch.object(pilot, "signal") as signals,
              patch.object(pilot, "stop_windows_tree") as terminate):
            process = spawn.return_value.__enter__.return_value
            process.wait.side_effect = subprocess.TimeoutExpired("cargo", 1)
            env = {"CARGO_TARGET_DIR": "advisory-clippy-target"}
            for platform_name in ("nt", "posix"):
                with self.subTest(platform=platform_name):
                    terminate.reset_mock()
                    platform.killpg.reset_mock()
                    platform.name = platform_name
                    with self.assertRaises(subprocess.TimeoutExpired) as error:
                        pilot.cargo(["clippy"], Path.cwd(), env, subprocess.DEVNULL, 1)
                    self.assertIs(error.exception, process.wait.side_effect)
                    if platform_name == "nt":
                        terminate.assert_called_once_with(process, Path("advisory-clippy-target.cleanup-required"))
                        platform.killpg.assert_not_called()
                    else:
                        platform.killpg.assert_called_once_with(process.pid, signals.SIGKILL)
                        terminate.assert_not_called()

    def test_cleanup_marker_withholds_cache_until_manual_recovery(self):
        """Explain recovery while the marker exists and allow the next run after its removal."""
        cache = Path(self.enterContext(tempfile.TemporaryDirectory()))
        recovery = cache / "advisory-clippy-target.cleanup-required"
        recovery.touch()
        errors, output = io.StringIO(), io.StringIO()
        with (patch.dict(os.environ, {"CUKE_STATIC_ANALYSIS": "1"}),
              patch.object(pilot.sys, "argv", ["advisory_clippy.py", "--staged"]),
              patch.object(pilot, "git", return_value=os.fsencode(cache) + b"\n"),
              patch.object(pilot, "snapshot_diff", return_value=(b"src/config.rs\0", {})),
              patch.object(pilot, "inspect_tree", return_value=[]) as inspect,
              redirect_stderr(errors), redirect_stdout(output)):
            pilot.main()
            inspect.assert_not_called()
            self.assertTrue(recovery.is_file())
            self.assertIn("Advisory Clippy incomplete", errors.getvalue())
            self.assertIn(
                f"Restart Windows, then remove {recovery} and retry.",
                errors.getvalue(),
            )
            self.assertEqual(output.getvalue(), "")

            recovery.unlink()
            pilot.main()
            inspect.assert_called_once()
            self.assertIn("0 expect_used site(s) in 1 changed file(s)", output.getvalue())

    def test_opt_out_does_not_resolve_git_inputs(self):
        """Keep Git and Cargo out of the disabled path."""
        with patch.dict(pilot.os.environ, {"CUKE_STATIC_ANALYSIS": "0"}), patch.object(pilot, "git") as git:
            pilot.main()
        git.assert_not_called()


if __name__ == "__main__":
    unittest.main()
