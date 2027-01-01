"""Exercise only the packaged binaries from a clean directory on Linux."""
from contextlib import contextmanager
from decimal import Decimal
from hashlib import sha256
import os
from pathlib import Path
import re
import selectors
import shutil
import signal
import subprocess as sp
import sys
import tarfile
import tempfile
import time

HERE = Path(__file__).resolve().parent
NAME = "altoradb-requests-linux-x86_64"
FILES = {"altorad", "demo", "requests.jar", "altoradb-jdbc.jar",
         "Requests.java", "USAGE.md", "RUN.md", "README.md"}


class CheckFailed(Exception):
    """Only fixed, non-data stage labels may be reported."""


def check(ok, stage):
    if not ok:
        raise CheckFailed(stage)


def extract(path, work):
    digest = sha256(path.read_bytes()).hexdigest()
    check(path.with_name(path.name + ".sha256").read_text("ascii")
          == f"{digest}  {path.name}\n", "checksum")
    dest = work / NAME
    dest.mkdir()
    with tarfile.open(path, "r:gz") as tar:
        check(sorted(tar.getnames()) == sorted(f"{NAME}/{f}" for f in FILES), "file list")
        for m in tar:
            filename = Path(m.name).name
            mode = 0o755 if filename in ("altorad", "demo") else 0o644
            check(m.isfile() and m.mode == mode, "entry type and permissions")
            p = dest / filename
            p.write_bytes(tar.extractfile(m).read())
            p.chmod(mode)
    print("PASS archive and SHA-256", digest, flush=True)
    return dest


@contextmanager
def child(command, cwd, env):
    with sp.Popen(command, cwd=cwd, env=env, stdin=sp.PIPE, stdout=sp.PIPE,
                  stderr=sp.DEVNULL) as p:
        try:
            yield p
        finally:
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=5)
                except sp.TimeoutExpired:
                    p.kill()
                    p.wait(timeout=5)


def line(p):
    with selectors.DefaultSelector() as sel:
        sel.register(p.stdout, selectors.EVENT_READ)
        limit = time.monotonic() + 20
        data = b""
        while not data.endswith(b"\n"):
            left = limit - time.monotonic()
            check(left > 0 and sel.select(left), "process did not become ready")
            part = os.read(p.stdout.fileno(), 64)
            check(part and len(data) + len(part) <= 64, "invalid process response")
            data += part
        return data


def run(work, bundle, env):
    def demo(*args, fail=False, busy=False, invalid=False):
        with sp.Popen([bundle / "demo", *args], cwd=work, env=env, start_new_session=True,
                      stdout=sp.PIPE, stderr=sp.PIPE) as p:
            try:
                out, err = p.communicate(timeout=40)
            except sp.TimeoutExpired:
                os.killpg(p.pid, signal.SIGKILL)
                p.communicate()
                raise
        if fail or busy or invalid:
            check(p.returncode in (1, 2) and err and b"Exception" not in err, "expected short error")
            if invalid:
                check(p.returncode == 2 and len(out.splitlines()) == 1, "argument rejection")
            if busy:
                check(b"DATABASE_BUSY" in err, "busy server")
        else:
            check(p.returncode == 0, "demo exit status")
        return out.decode("utf-8").splitlines()

    def rows():
        return [s for s in demo("list") if s.startswith("№")]

    def summary(snapshot, *bounds):
        # The fixture is quiescent between listing the rows and asking for a summary.
        included = []
        for row in snapshot:
            _, amount, due = row.split()
            if bounds and due > bounds[0]:
                continue
            if len(bounds) == 2 and Decimal(amount) < Decimal(bounds[1]):
                continue
            included.append(row)
        if len(bounds) == 2:
            check(demo("due", *bounds)[1:] == (included or ["Заявок нет."]), "combined selection")
        total = format(sum(Decimal(row.split()[1]) for row in included), ".2f") if included else "—"
        expected = f"Заявок {len(included)} · сумма {total}"
        check(demo("summary", *bounds)[1:] == [expected], "server summary")

    demo("init-statuses", fail=True)
    demo("--db", "fresh", "init-statuses", "0", fail=True)
    check(not (work / "fresh").exists(), "invalid source port")
    demo("--db", "fresh", "init-statuses")
    demo("--db", "fresh", "init-statuses", fail=True)
    demo("--db", "fresh", "init-statuses", "65535", fail=True)
    check(len(demo("--db", "fresh", "list")[1:]) == 2, "preserve existing journal")
    print("PASS status journal initialization", flush=True)
    first = demo()
    for step in ("изоляция", "фиксация", "сумма", "срок", "откат"):
        check(f"ОК · {step}" in first, "first run " + step)
    original = rows()
    check(len(original) == 2 and "ОК · повтор" in demo() and rows() == original, "restart")
    print("PASS demo and restart", flush=True)
    due = "2028-03-01T12:00:00"
    demo("add", "3", "121.25", due)
    added = rows()
    check(added == original + [f"№3  121.25  {due}"], "manual entry")
    demo("add", "3", "124.50", due, fail=True)
    demo("add", "4", "1.999", due, fail=True)
    for command in ("due", "summary"):
        demo(command, due, "1e2", invalid=True)
        demo(command, due, "12", "extra", invalid=True)
    check(rows() == added, "failed commands")
    summary(added)
    summary(added, "2028-02-29T23:59:58")
    summary(added, "2028-02-29T23:59:59")
    summary(added, "2028-03-01T00:00:00")
    summary(added, due)
    print("PASS server count and sum against list, empty and inclusive deadline", flush=True)
    # Only the second row meets both inclusive bounds. The others meet one each.
    summary(added, "2028-03-01T00:00:00", "120.25")
    summary(added, "2028-02-29T23:59:59", "120.241")
    summary(added, due, "120.241")
    print("PASS combined list and summary, exact bounds and empty result", flush=True)
    print("PASS manual entry and rejections", flush=True)

    with child(["./altorad", "--port", "0", "--open-typed", "data"], bundle, env) as server:
        ready = re.fullmatch(rb"READY ([1-9][0-9]{0,4})\n", line(server))
        check(ready, "external server")
        command = ["java", "-cp", "altoradb-jdbc.jar:../probe", "Probe", ready[1].decode()]

        def read(amount):
            result = sp.run([*command, "read", amount], cwd=bundle, env=env, capture_output=True,
                            timeout=25)
            check(result.returncode == 0 and result.stdout == b"READ\n", "reader visibility")

        demo(busy=True)
        read("121.25")
        for action, before, pending, after in ((b"C", "121.25", "122.50", "122.50"),
                                               (b"R", "122.50", "122.49", "122.50")):
            with child([*command, "write", pending, after], bundle, env) as writer:
                check(line(writer) == b"PENDING\n", "writer")
                # Reuse the same reader across commit or rollback, then verify a fresh connection too.
                with child([*command, "read", before, after], bundle, env) as reader:
                    check(line(reader) == b"OBSERVED\n", "reader before transaction end")
                    out, _ = writer.communicate(action, timeout=25)
                    check(writer.returncode == 0 and out == b"DONE\n", "transaction")
                    out, _ = reader.communicate(b"A", timeout=25)
                    check(reader.returncode == 0 and out == b"READ\n", "reader after transaction end")
            read(after)
    reopened = rows()
    check(reopened == original + [f"№3  122.50  {due}"], "durable reopen")
    summary(reopened)
    summary(reopened, due, "122.50")
    earlier = "2028-02-28T12:00:00"
    demo("add", "4", "0.00", earlier)
    check(demo("summary", earlier)[1:] == ["Заявок 1 · сумма 0.00"], "zero versus empty")
    summary(rows(), earlier, "0.00")
    summary(rows())
    print("PASS busy database, separate JDBC processes, commit, rollback and reopen", flush=True)


def main(path):
    with tempfile.TemporaryDirectory(prefix="AltoraDB archive ") as tmp:
        work = Path(tmp)
        bundle = extract(path, work)
        sp.run([os.environ.get("JAVAC", "javac"), "--release", "17", "-encoding", "UTF-8",
                "-Xlint:all", "-Werror", "-d", work / "probe", HERE / "Probe.java"],
               check=True, capture_output=True)
        bindir = work / "bin"
        bindir.mkdir()
        for tool in ("bash", "env", "readlink", "sleep", "java"):
            source = shutil.which(tool)
            check(source, "missing " + tool)
            (bindir / tool).symlink_to(Path(source).resolve())
        run(work, bundle, dict(PATH=str(bindir), HOME=str(work), LC_ALL="C.UTF-8"))


def cli():
    # Subprocess errors and traceback source lines can include input data.
    try:
        main(Path(sys.argv[1]))
    except CheckFailed as error:
        print("FAIL", error, file=sys.stderr)
    except sp.TimeoutExpired:
        print("FAIL process timeout", file=sys.stderr)
    except sp.CalledProcessError:
        print("FAIL client compilation", file=sys.stderr)
    except KeyboardInterrupt:
        print("FAIL interrupted", file=sys.stderr)
    except Exception:
        print("FAIL archive acceptance", file=sys.stderr)
    else:
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(cli())
