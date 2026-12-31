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
        packet = review.prepare_packet("base", "tree", b"goal")
        self.assertTrue(packet.endswith(run.return_value))

    @patch("review.output")
    def test_large_packet(self, run):
        brief = b"b" * (17 * 1024)
        diff = file_diff("z", 110000) + file_diff("a", 30000)
        run.return_value = diff
        packet = review.prepare_packet("base", "tree", brief)
        self.assertTrue(packet.endswith(brief + b"\n" + diff))

    @patch("review.output")
    def test_large_context(self, run):
        body = b"x" * (17 * 1024) + b"\n"
        run.side_effect = [b"100644 blob oid", body, b"100644 blob oid", b"end\n"]
        data = review.context("tree", ["src/file.rs:1-1", "tests/end.rs:1-1"])
        self.assertIn(body, data)
        self.assertTrue(data.endswith(b"end\n"))

    @patch("review.git")
    @patch("review.output")
    @patch("review.subprocess.run")
    def test_one_request(self, invoke, output, git):
        with tempfile.TemporaryDirectory() as folder:
            brief = Path(folder) / "brief"
            brief.write_bytes(b"goal")
            git.side_effect = ["base", "head", "base", "tree"]
            diff = file_diff("big", 150000)
            output.return_value = diff

            def send(cmd, timeout):
                self.assertEqual(cmd[1], "rush-dev-example-1")
                self.assertTrue(Path(cmd[2]).read_bytes().endswith(diff))
                self.assertEqual(cmd[3:], ["--send", "a"*64])
                self.assertGreater(timeout, 1200)
                return review.subprocess.CompletedProcess(cmd, 1)

            invoke.side_effect = send
            argv = ["review", "dev", "example", str(brief), "--send", "a"*64]
            with patch("sys.argv", argv), patch("review.STATE", Path(folder)):
                self.assertEqual(review.main(), 1)
            invoke.assert_called_once()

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
                review.prepare_packet("base", "tree", b"goal")

    @patch("review.git")
    @patch("review.output")
    def test_history_sync(self, run, git):
        git.side_effect = ["tree", "tree", "base", "main", "main", "main"]
        run.side_effect = [b"", b"head base main\n"]
        packet = review.prepare_packet("base", "tree", b"goal")
        self.assertTrue(packet.endswith(b"diff --git history-only\nhead base main\n"))

    @patch("review.output")
    @patch("builtins.print")
    def test_publish(self, _printed, run):
        pr = dict(state="open", head=dict(sha="head", ref="feature"),
                  base=dict(sha="base", ref="dev"))
        run.return_value = json.dumps(pr)
        for args in [("dev","base","other"), ("dev","old","head"), ("main","base","head")]:
            with self.assertRaises(ValueError):
                review.publish(7, *args, "a"*64)
            self.assertEqual(run.call_count, 1)
            run.reset_mock()
        review.publish(7,"dev","base","head","a"*64)
        self.assertIn("context=Rush CodeArts / dev", run.call_args.args)
        self.assertIn("repos/WalkerBaoZhi/rush/statuses/head", run.call_args.args)


if __name__ == "__main__":
    unittest.main()
