"""Only the acceptance stage may appear on the failure path."""
import io
import subprocess as sp
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

import test_archive


class Diagnostics(unittest.TestCase):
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
