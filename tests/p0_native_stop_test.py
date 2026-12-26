"""Offline regression: a lost revoke-stop receipt must never cause a second dispatch."""
import contextlib
import io
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

from p0_native_readonly import Fixture


class StopOnce(unittest.TestCase):
    def fixture(self, directory):
        f = Fixture.__new__(Fixture)  # Deliberately no WinCred or Daemon.
        f.rt = Path(directory)
        f.ids = ["test-instance"]
        f.daemon = Mock(pid=37)
        f.daemon.poll.return_value = None
        f.stop_attempted = False
        (f.rt / "endpoint.json").write_text(json.dumps({"instance_id": f.ids[0], "pid": 37}))
        def cli(args):
            if args == ["status"]:
                return {"status": {"instance_id": f.ids[0]}}
            self.assertEqual(args, ["token", "revoke"])
            raise subprocess.TimeoutExpired("mock lost receipt", 1)
        f.cli = Mock(side_effect=cli)
        return f

    def test_lost_receipt_does_not_replay_even_if_pid_is_alive(self):
        with TemporaryDirectory() as directory, contextlib.redirect_stderr(io.StringIO()):
            f = self.fixture(directory)
            with self.assertRaises(subprocess.TimeoutExpired):
                f.stop()
            f.stop_on_failure()
            with self.assertRaisesRegex(RuntimeError, "do not replay"):
                f.stop()
            self.assertEqual([call.args[0] for call in f.cli.call_args_list],
                             [["status"], ["token", "revoke"]])

    def test_failure_before_any_dispatch_can_request_one_exact_stop(self):
        with TemporaryDirectory() as directory, contextlib.redirect_stderr(io.StringIO()):
            f = self.fixture(directory)
            f.stop_on_failure()
            f.stop_on_failure()
            self.assertTrue(f.stop_attempted)
            self.assertEqual([call.args[0] for call in f.cli.call_args_list],
                             [["status"], ["token", "revoke"]])


if __name__ == "__main__":
    unittest.main()
