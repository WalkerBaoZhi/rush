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
        run.return_value = file_diff("README.md", 35_000) + file_diff("src/main.rs", 40_000)
        packet, = review.packets("base", "tree", b"goal")
        self.assertTrue(packet.endswith(run.return_value))

    @patch("review.output")
    def test_limit_includes_prefix(self, run):
        first = file_diff("src/a.rs", 60_000)
        run.return_value = first
        packet, = review.packets("base", "tree", b"goal")
        size = 120_000 - len(packet) - len(file_diff("src/b.rs", 0))
        run.return_value = first + file_diff("src/b.rs", size)
        exact, = review.packets("base", "tree", b"goal")
        self.assertEqual(len(exact), 120_000)
        run.return_value = first + file_diff("src/b.rs", size + 1)
        self.assertEqual(len(list(review.packets("base", "tree", b"goal"))), 2)

    @patch("review.output")
    def test_split_priority_and_reproducibility(self, run):
        readme = file_diff("README.md", 45_000)
        docs = file_diff("docs/guide.md", 35_000)
        manifest = file_diff("Cargo.toml", 5_000)
        script = file_diff("scripts/review.py", 15_000)
        source = file_diff("src/main.rs", 60_000)
        test = file_diff("tests/cli.rs", 30_000)
        run.return_value = manifest + readme + docs + script + source + test
        parts = list(review.packets("base", "tree", b"goal"))
        prefix = parts[0].split(b"diff --git ", 1)[0]
        self.assertEqual(parts, [prefix + manifest + source + script + test,
                                 prefix + readme + docs])
        again = list(review.packets("base", "tree", b"goal"))
        self.assertEqual(again, parts)
        self.assertEqual(list(map(review.digest, again)), list(map(review.digest, parts)))

    @patch("review.output")
    def test_oversized_file_isolated(self, run):
        files = [file_diff("src/a.rs", 100), file_diff("src/b.rs", 125_000),
                 file_diff("src/c.rs", 100)]
        run.return_value = b"".join(files)
        parts = list(review.packets("base", "tree", b"goal"))
        prefix = parts[0].split(b"diff --git ", 1)[0]
        self.assertEqual(parts, [prefix + file for file in files])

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
