import unittest

from routes import ALL, classify, select_jobs, verify


class RoutingTests(unittest.TestCase):
    def test_changed_inputs(self):
        """Check single and mixed routes against the known consumers."""
        cases = [
            (["README.md"], {"docs"}),
            (["docs/configuration.md"], {"docs"}),
            (["docs/rules.md"], {"docs", "rust-msrv", "rust-stable-platforms", "coverage", "rust-quality", "docstrings", "codeql"}),
            (["tests/ruby.rs"], {"rust-msrv", "rust-stable-platforms", "coverage", "rust-quality", "docstrings", "codeql", "corpus"}),
            (["npm/test/launcher.test.mjs", "README.md"], {"npm", "docstrings", "codeql"}),
            (["tests/cli.rs", "npm/test/launcher.test.mjs"], {"rust-msrv", "rust-stable-platforms", "coverage", "rust-quality", "npm", "docstrings", "codeql", "corpus"}),
            (["fixtures/corpus/README.md"], ALL),
            (["scripts/ci/routes.py", "README.md"], ALL),
            (["src/ruby.rs"], ALL),
            (["deny.toml"], {"supply-chain"}),
            (["npm/bin/cuke-dedup.js"], {"npm", "corpus", "release-packaging", "docstrings", "codeql"}),
            ([], ALL),
        ]
        for paths, expected in cases:
            with self.subTest(paths=paths):
                self.assertEqual(classify(paths), expected)

    def test_git_changes_preserve_both_sides_and_file_types(self):
        """Escalate deletions, type changes and unknown paths to all jobs."""
        def change(path, old="100644", new="100644", status="M"):
            """Encode a raw Git record with the requested modes and status."""
            return f":{old} {new} 1234567 2345678 {status}\0{path}\0".encode()

        docs = change("README.md")
        self.assertEqual(select_jobs("pull_request", docs), {"docs"})
        self.assertEqual(select_jobs("push", docs), ALL)
        for raw in (docs + change("unknown\nfile"), change("README.md", new="120000"),
                    change("README.md", new="000000", status="D") + change("docs/guide.md", old="000000", status="A")):
            self.assertEqual(select_jobs("pull_request", raw), ALL)

    def test_required_result(self):
        """Reject unsuccessful selected jobs and missing or invalid selections."""
        selected = ["docs"]
        jobs = {"metadata": "success", "secret-scan": "success", "docs": "success", "npm": "skipped"}
        verify(selected, jobs)
        for name in ("docs", "metadata", "secret-scan"):
            for result in ("skipped", "failure", "cancelled", None):
                with self.subTest(name=name, result=result), self.assertRaises(ValueError):
                    verify(selected, {**jobs, name: result})
        for bad in ([], ["missing"], ["codeql"]):
            with self.assertRaises(ValueError):
                verify(bad, jobs)
        with self.assertRaises(ValueError):
            verify(selected, {**jobs, "npm": "failure"})
