import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import sys
sys.dont_write_bytecode = True
import review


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
    def test_complete_diff(self, run):
        a = b"diff --git a/a b/a\n+" + b"x"*35000 + b"\n"
        b = b"diff --git a/b b/b\n+" + b"y"*35000 + b"\n"
        run.return_value = a + b
        parts = list(review.packets("base", "tree", b"goal"))
        self.assertEqual(len(parts), 2)
        self.assertTrue(parts[0].endswith(a) and parts[1].endswith(b))
        for bad in [b"", a+b"Binary files a/b and b/b differ\n"]:
            run.return_value = bad
            with self.assertRaises(ValueError):
                list(review.packets("base", "tree", b"goal"))
        large = a + b"z"*40000
        run.return_value = large
        large_parts = list(review.packets("base", "tree", b"goal"))
        self.assertEqual(len(large_parts), 1)
        self.assertTrue(large_parts[0].endswith(large))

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
