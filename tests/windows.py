"""Check the actual PE files, then call the DLL in a fresh test directory."""

import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

DLL = "altora_oci_probe.dll"
EXE = "smoke-x86.exe"
API = {"OCIClientVersion", "OCIInitialize", "OCIEnvInit", "OCIEnvCreate", "OCIEnvNlsCreate"}
SYSTEM = {
    "kernel32.dll", "msvcrt.dll", "ntdll.dll", "userenv.dll", "ws2_32.dll",
    "api-ms-win-core-synch-l1-2-0.dll", "bcryptprimitives.dll",
}


def check(condition, details):
    if not condition:
        raise RuntimeError(details)


def inspect(path):
    pe = subprocess.check_output(
        ["i686-w64-mingw32-objdump", "-p", path], text=True, env=dict(os.environ, LC_ALL="C")
    )
    check("file format pei-i386" in pe, path)
    imports = set(re.findall(r"DLL Name: (\S+)", pe.lower(), re.IGNORECASE))
    check(imports and imports <= SYSTEM, imports)
    if path.name == DLL:
        exports = set(re.findall(r"^\s*\[\s*\d+\]\s+(\S+)$", pe, re.MULTILINE))
        check(exports == API, exports)


def capture_wine(command, **kwargs):
    # Wine services can keep a pipe open after the command exits. Read the
    # file through a separate handle so we don't move their write offset.
    with tempfile.NamedTemporaryFile() as output:
        result = subprocess.run(command, stdout=output, **kwargs)
        result.stdout = Path(output.name).read_text()
        return result


def run(exe, cwd, marker_dir=None):
    env = os.environ.copy()
    env.pop("ALTORA_OCI_PROBE_DIR", None)
    if marker_dir:
        env["ALTORA_OCI_PROBE_DIR"] = marker_dir
    result = capture_wine(
        ["wine", exe], cwd=cwd, env=env, stderr=subprocess.STDOUT, timeout=90,
    )
    if result.returncode == 0:
        print(result.stdout.strip(), flush=True)
    return result


def main(out):
    for filename in (DLL, EXE):
        inspect(out / filename)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        app = root / "Test x86"
        app.mkdir()
        exe = app / EXE
        shutil.copyfile(out / EXE, exe)
        # A DLL in the working directory must not be used as a fallback.
        shutil.copyfile(out / DLL, root / DLL)
        missing = run(exe, root)
        check(missing.returncode == 1 and "FAIL loading" in missing.stdout, missing)
        print("PASS missing adjacent DLL rejected", flush=True)
        (root / DLL).rename(app / DLL)
        check(run(exe, root).returncode == 0, "default mode")
        check(not list(root.rglob("altora-*")), "unexpected diagnostics")
        win_dir = capture_wine(["winepath", "-w", root])
        win_dir.check_returncode()
        logged = run(exe, root, win_dir.stdout.strip())
        pid = re.search(r"PID (\d+)", logged.stdout)
        check(logged.returncode == 0 and pid, logged)
        markers = set(root.glob("*.called"))
        check(markers == {root / f"altora-{pid[1]}-{name}.called" for name in API}, markers)
        first = root / f"altora-{pid[1]}-first.txt"
        check(first.is_file() and first.read_bytes() == b"OCIClientVersion", "first call missing or replaced")
        check(all(f.stat().st_size == 0 for f in markers), "markers must be empty")
        print("PASS Win32 load isolation, default mode and first call and five opt-in markers")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
