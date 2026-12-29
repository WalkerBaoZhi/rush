import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import sys
sys.dont_write_bytecode = True
import review


def file_diff(path, size):
    return f"diff --git a/{path} b/{path}\n+".encode() + b"x" * size + b"\n"


class Gate(unittest.TestCase):
    def test_evidence(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "report"
            ok = dict(packet=review.digest(b"first"), request="a"*64, round=1,
                      verdict="clean", reason="checked", findings=[])
            path.write_text(json.dumps(ok))
            self.assertEqual(review.evidence(path, b"first"), "a"*64)
            with self.assertRaises(ValueError):
                review.evidence(path, b"changed")
            for bad in [{"verdict":"incomplete"}, {"findings":[{}]}, {"verdict":"findings"},
                        {"reason":""}, {"round":4}, {"request":"bad"}]:
                path.write_text(json.dumps(ok | bad))
                with self.assertRaises(ValueError):
                    review.evidence(path, b"first")

    @patch("review.output")
    def test_single_packet_preserves_git_order(self, run):
        run.return_value = file_diff("README.md", 5_000) + file_diff("src/main.rs", 15_000)
        packet, = review.packets("base", "tree", b"goal")
        self.assertTrue(packet.endswith(run.return_value))

    @patch("review.output")
    def test_budget_and_stable_scope(self, run):
        self.assertEqual(review.DIFF_LIMIT, 24 * 1024)
        self.assertEqual(review.PREFIX_LIMIT, 16 * 1024)
        first = file_diff("src/a.rs", 24_000)
        size = review.DIFF_LIMIT - len(first) - len(file_diff("src/b.rs", 0))
        run.return_value = first + file_diff("src/b.rs", size)
        exact, = review.packets("base", "tree", b"goal")
        self.assertTrue(exact.endswith(run.return_value))
        max_brief = b"goal" + b"x" * (40 * 1024 - len(exact))
        full, = review.packets("base", "tree", max_brief)
        self.assertEqual(len(full), 40 * 1024)
        run.return_value = first + file_diff("src/b.rs", size + 1)
        for brief in (b"goal", max_brief):
            parts = list(review.packets("base", "tree", brief))
            self.assertEqual(len(parts), 2)
            self.assertTrue(parts[0].endswith(first))
            self.assertTrue(parts[1].endswith(file_diff("src/b.rs", size + 1)))
            self.assertTrue(all(len(p) <= review.DIFF_LIMIT + review.PREFIX_LIMIT for p in parts))
        with self.assertRaises(ValueError):
            list(review.packets("base", "tree", max_brief + b"x"))

    @patch("review.output")
    def test_related_tests_stay_with_source(self, run):
        source = file_diff("src/agent/approval.rs", 12_000)
        test = file_diff("tests/approval.rs", 10_000)
        other = file_diff("src/a.rs", 15_000)
        run.return_value = source + other + test
        parts = list(review.packets("base", "tree", b"goal"))
        self.assertEqual(len(parts), 2)
        self.assertTrue(parts[0].endswith(other))
        self.assertTrue(parts[1].endswith(source + test))
        self.assertEqual(parts, list(review.packets("base", "tree", b"goal")))

    @patch("review.output")
    def test_related_tests_split_over_budget(self, run):
        source = file_diff("src/agent/approval.rs", 18_000)
        test = file_diff("tests/approval.rs", 10_000)
        run.return_value = source + test
        parts = list(review.packets("base", "tree", b"goal"))
        self.assertEqual(len(parts), 2)
        diffs = [part.split(b"goal\n", 1)[1] for part in parts]
        self.assertTrue(all(len(diff) <= 24 * 1024 for diff in diffs))
        self.assertEqual(b"".join(diffs), run.return_value)

    @patch("review.output")
    def test_python_tests_stay_with_source(self, run):
        source = file_diff("scripts/review.py", 12_000)
        test = file_diff("scripts/test_review.py", 10_000)
        other = file_diff("scripts/setup.py", 15_000)
        run.return_value = source + other + test
        a, b = review.packets("base", "tree", b"goal")
        self.assertTrue(a.endswith(source + test))
        self.assertTrue(b.endswith(other))

    @patch("review.output")
    def test_single_hunk_over_budget(self, run):
        header = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n"
        run.return_value = header + b"@@ -1 +1 @@\n-old\n+" + b"x" * 30_000 + b"\n"
        with self.assertRaises(ValueError):
            list(review.packets("base", "tree", b"goal"))

    @patch("review.output")
    def test_hunks_and_oversized_file(self, run):
        header = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n"
        h1 = b"@@ -1 +1 @@\n-old\n+" + b"a" * 15000 + b"\n"
        h2 = b"@@ -9 +9 @@\n-old\n+" + b"b" * 15000 + b"\n"
        run.return_value = header + h1 + h2
        a, b = review.packets("base", "tree", b"goal")
        self.assertTrue(a.endswith(header + h1))
        self.assertTrue(b.endswith(header + h2))
        for bad in [header + h1 + b"x"*50000, file_diff("src/f.rs", 125_000)]:
            run.return_value = bad
            with self.assertRaises(ValueError):
                list(review.packets("base", "tree", b"goal"))

    @patch("review.output")
    def test_context(self, run):
        run.side_effect = [b"100644 blob oid", b"one\ntwo\nthree\n"]
        self.assertTrue(review.context("tree", ["src/file.rs:2-2"]).endswith(b"\ntwo\n"))
        self.assertEqual(run.call_args.args, ("git", "cat-file", "blob", "tree:src/file.rs"))
        for unsafe in ["src/../outside.rs:1-1", "/etc/hosts:1-2", "tests/key.txt:2-2"]:
            with self.assertRaises(ValueError):
                review.context("tree", [unsafe])
        for entry in [[b"120000 blob oid"], [b"100644 blob oid", b"one\0two"],
                      [b"100644 blob oid", b"one\n"]]:
            run.side_effect = entry
            with self.assertRaises(ValueError):
                review.context("tree", ["src/file.rs:1-2"])

    @patch("review.output")
    def test_reject_empty_or_binary(self, run):
        for bad in [b"", file_diff("a", 10) + b"Binary files a/b and b/b differ\n"]:
            run.return_value = bad
            with self.assertRaises(ValueError):
                list(review.packets("base", "tree", b"goal"))

    @patch("review.git")
    @patch("review.output")
    def test_history_sync(self, run, git):
        git.side_effect = ["tree", "tree", "base", "main", "main", "main"]
        run.side_effect = [b"", b"head base main\n"]
        packet, = review.packets("base", "tree", b"goal")
        self.assertTrue(packet.endswith(b"diff --git history-only\nhead base main\n"))

    @patch("review.output")
    @patch("builtins.print")
    def test_publish(self, _printed, run):
        pr = dict(state="open", head=dict(sha="head", ref="feature"),
                  base=dict(sha="base", ref="dev"))
        run.return_value = json.dumps(pr)
        for args in [("dev","base","other"), ("dev","old","head"), ("main","base","head")]:
            with self.assertRaises(ValueError):
                review.publish(7, *args, ["a"*64])
            self.assertEqual(run.call_count, 1)
            run.reset_mock()
        review.publish(7,"dev","base","head",["a"*64])
        self.assertIn("context=Rush CodeArts / dev", run.call_args.args)
        self.assertIn("repos/WalkerBaoZhi/rush/statuses/head", run.call_args.args)


if __name__ == "__main__":
    unittest.main()
