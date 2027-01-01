"""Only the acceptance stage may appear on the failure path."""
import io
from pathlib import Path
import signal
import subprocess as sp
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

import test_archive


class Diagnostics(unittest.TestCase):
    def test_journal_owns_temporary_files_and_stops_servers_on_failure(self):
        bundle = Path("/work/temporary archive/bundle")
        for failure in (sp.TimeoutExpired("java", 1), KeyboardInterrupt()):
            with self.subTest(reason=type(failure)), patch.object(sp, "Popen") as launch, \
                    patch("test_archive.os.killpg") as stop:
                process = launch.return_value.__enter__.return_value
                process.wait.side_effect = [failure, -signal.SIGKILL]
                with self.assertRaises(type(failure)):
                    test_archive.journal_test(bundle, "requests.jar:altoradb-jdbc.jar", timeout=1)
                self.assertIn("-Djava.io.tmpdir=" + str(bundle.parent), launch.call_args.args[0])
                self.assertTrue(launch.call_args.kwargs["start_new_session"])
                stop.assert_called_once_with(process.pid, signal.SIGKILL)
                self.assertEqual(process.wait.call_count, 2)

    def test_exit_status_and_messages(self):
        marker = "PRIVATE_FIXTURE"
        errors = [
            (sp.TimeoutExpired(["demo", marker], 1, b"PRIVATE", b"PRIVATE"), "process timeout"),
            (sp.CalledProcessError(2, ["javac", marker]), "client compilation"),
            (ValueError(marker), "archive acceptance"),
            (test_archive.CheckFailed("restart"), "restart"),
        ]
        for error, label in errors:
            out, err = io.StringIO(), io.StringIO()
            with patch("sys.argv", ["test_archive.py", marker]), patch.object(
                    test_archive, "main", side_effect=error), redirect_stdout(out), redirect_stderr(err):
                status = test_archive.cli()
            self.assertNotEqual(status, 0)
            self.assertFalse(out.getvalue())
            self.assertTrue(err.getvalue() == "FAIL " + label + "\n")


if __name__ == "__main__":
    unittest.main()
