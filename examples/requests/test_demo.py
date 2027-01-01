"""Запуск из корня: python3 -B examples/requests/test_demo.py ПУТЬ_К_ALTORAD."""

import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest

SERVER = Path(sys.argv.pop(1)).resolve()
DEMO = Path(__file__).with_name("demo")

# Приложение ALT-157 проверяется отдельно. Здесь управляем временем его работы.
JAVA = """#!/usr/bin/env bash
if [[ $1 == -version ]]; then
    echo "openjdk version \\"${MAJOR:-17}.0\\"" >&2
    exit 0
fi
[[ $1 == -Dfile.encoding=UTF-8 && $2 == -cp && $3 == altoradb-jdbc.jar:requests.jar &&
   $4 == Requests && $5 =~ ^[1-9][0-9]*$ && $LC_ALL == C.UTF-8 ]] || exit 90
echo "$$ $5" > client
shift 5
case ${1:-} in
    '') exit 0 ;;
    hold) exec sleep 60 ;;
    fail) [[ $# == 2 && $2 == 'one argument' ]] && exit 23 ;;
esac
exit 91
"""


def executable(path, text):
    path.write_text(text)
    path.chmod(0o755)


class Demo(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cwd = Path(tmp.name)
        self.bundle = self.cwd / "Путь : с пробелом"
        self.bundle.mkdir()
        self.demo = self.bundle / "demo"
        shutil.copy(DEMO, self.demo)
        self.server = self.bundle / "altorad"
        self.server.symlink_to(SERVER)
        for jar in ("altoradb-jdbc.jar", "requests.jar"):
            (self.bundle / jar).touch()
        self.data = self.bundle / "data"
        self.client = self.bundle / "client"
        binary = self.cwd / "bin"
        binary.mkdir()
        for name in ("bash", "readlink", "sleep"):
            (binary / name).symlink_to(shutil.which(name))
        self.java = binary / "java"
        executable(self.java, JAVA)
        self.env = dict(PATH=str(binary), LC_ALL="C")

    def launch(self, *args, status=0):
        result = subprocess.run([self.demo, *args], cwd=self.cwd, env=self.env,
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, status)
        if status == 1:
            self.assertTrue(result.stderr)
            self.assertFalse(result.stdout)
        else:
            _, port = self.client.read_text().split()
            self.assertEqual(result.stdout, f"READY 127.0.0.1:{port}\n".encode())
        return result.stderr

    def test_preflight(self):
        self.launch("--db", status=1)
        self.launch("--db", "", status=1)
        self.env["MAJOR"] = "16"
        self.launch(status=1)
        self.java.unlink()
        self.launch(status=1)
        self.assertFalse(self.data.exists())

    def test_reopen_and_client_failure(self):
        self.launch()
        header = self.data / "altora.db"
        before = header.read_bytes()
        self.launch("fail", "one argument", status=23)
        self.env["MAJOR"] = "21"
        self.launch()
        self.assertTrue(before == header.read_bytes())
        self.launch("--db", "другой каталог")
        self.assertTrue((self.cwd / "другой каталог" / "altora.db").is_file())

    def test_incompatible_directory(self):
        self.data.mkdir()
        marker = self.data / "keep"
        marker.touch()
        self.assertIn(b"DATABASE_NOT_FOUND", self.launch(status=1))
        self.assertEqual(list(self.data.iterdir()), [marker])

    def test_wrong_profile(self):
        with subprocess.Popen([SERVER, "--port", "0", "--create", self.data],
                              stdout=subprocess.PIPE) as legacy:
            try:
                self.assertTrue(legacy.stdout.readline().startswith(b"READY "))
            finally:
                legacy.terminate()
        files = {p: p.read_bytes() for p in self.data.iterdir()}
        self.assertIn(b"UNSUPPORTED_DATABASE_FORMAT", self.launch(status=1))
        self.assertTrue(files == {p: p.read_bytes() for p in self.data.iterdir()})

    def test_busy_and_signals(self):
        for sig in (signal.SIGTERM, signal.SIGINT):
            self.client.unlink(missing_ok=True)
            with subprocess.Popen([self.demo, "hold"], cwd=self.cwd, env=self.env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE) as owner:
                try:
                    for _ in range(500):
                        if self.client.exists() and self.client.stat().st_size:
                            break
                        time.sleep(0.01)
                    pid, port = map(int, self.client.read_text().split())
                    self.assertIn(b"DATABASE_BUSY", self.launch(status=1))
                    with socket.create_connection(("127.0.0.1", port), timeout=1):
                        pass
                    owner.send_signal(sig)
                    owner.communicate(timeout=3)
                    self.assertEqual(owner.returncode, 128 + sig)
                    with self.assertRaises(ProcessLookupError):
                        os.kill(pid, 0)
                finally:
                    if owner.poll() is None:
                        owner.terminate()
            self.launch()

    def test_bad_ready_and_timeout(self):
        self.server.unlink()
        for line in ("READY 0", "READY 65536", "READY 0.0.0.0:80", ""):
            executable(self.server, "#!/usr/bin/env bash\necho $$ > server\n"
                       + (f"echo '{line}'\n" if line else "trap '' TERM\n") + "exec sleep 60\n")
            self.assertIn(b"READY", self.launch(status=1))
            with self.assertRaises(ProcessLookupError):
                os.kill(int((self.bundle / "server").read_text()), 0)
            self.assertFalse(self.client.exists())


if __name__ == "__main__":
    unittest.main()
