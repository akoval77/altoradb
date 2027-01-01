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

    def report(db, entries, assignments, deadline, minimum=None):
        # Compute from the fixture, independently of both server aggregates.
        groups = {}
        for row in entries:
            number, amount, due = row.split()
            if due <= deadline:
                status = assignments.get(int(number[1:]))
                groups.setdefault(status, []).append(int(Decimal(amount) * 100))

        def money(cents):
            return f"{cents // 100}.{cents % 100:02d}"

        expected = []
        for status in sorted(groups, key=lambda s: (-len(groups[s]), s is None, s)):
            amounts = groups[status]
            if len(amounts) >= (2 if minimum is None else minimum):
                label = status or "Без статуса"
                expected.append(f"{label} · заявок {len(amounts)} · сумма {money(sum(amounts))}")
        args = [] if minimum is None else [str(minimum)]
        actual = demo("--db", db, "statuses", deadline, *args)[1:]
        check(actual == (expected or ["Подходящих групп нет."]), "ordered status groups")
        if minimum == 1:
            count = sum(len(group) for group in groups.values())
            total = money(sum(map(sum, groups.values()))) if count else "—"
            check(demo("--db", db, "summary", deadline)[1:] == [f"Заявок {count} · сумма {total}"],
                  "status totals versus summary")

    prior = "2028-02-29T23:59:59"
    boundary = "2028-03-01T00:00:00"
    earlier = "2028-02-28T12:00:00"
    pair = [f"№1  120.24  {prior}", f"№2  120.25  {boundary}"]
    demo("init-statuses", fail=True)
    demo("--db", "fresh", "init-statuses", "0", fail=True)
    check(not (work / "fresh").exists(), "invalid source port")
    demo("--db", "fresh", "statuses", boundary, fail=True)
    demo("--db", "fresh", "set-status", "1", "WAIT", fail=True)
    check(not (work / "fresh").exists(), "status commands must open an existing database")
    demo("--db", "fresh", "init-statuses")
    demo("--db", "fresh", "init-statuses", fail=True)
    demo("--db", "fresh", "init-statuses", "65535", fail=True)
    check(demo("--db", "fresh", "list")[1:] == pair, "preserve existing journal")
    report("fresh", pair, {}, boundary, 1)
    print("PASS status journal initialization", flush=True)
    waiting = {1: "WAIT", 2: "WAIT"}
    for number, status in waiting.items():
        demo("--db", "fresh", "set-status", str(number), status)
    report("fresh", pair, waiting, boundary)
    report("fresh", pair, waiting, prior, 2)
    report("fresh", pair, waiting, prior, 1)
    report("fresh", pair, waiting, earlier, 1)
    for invalid in ("0", "-1", "1.5", "2e0", "9223372036854775808"):
        demo("--db", "fresh", "statuses", boundary, invalid, invalid=True)
    report("fresh", pair, waiting, boundary, 9223372036854775807)
    print("PASS status deadlines, empty result and thresholds", flush=True)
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
        check(ready and int(ready[1]) <= 65535, "external server")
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
                if action == b"C":
                    # Keep the pending edit private until the snapshot has been reopened.
                    demo("--db", "snapshot", "init-statuses", ready[1].decode())
                    check(demo("--db", "snapshot", "list")[1:] == added, "committed snapshot only")
                    report("snapshot", added, {}, due, 1)
                # Reuse the same reader across commit or rollback, then verify a fresh connection too.
                with child([*command, "read", before, after], bundle, env) as reader:
                    check(line(reader) == b"OBSERVED\n", "reader before transaction end")
                    out, _ = writer.communicate(action, timeout=25)
                    check(writer.returncode == 0 and out == b"DONE\n", "transaction")
                    out, _ = reader.communicate(b"A", timeout=25)
                    check(reader.returncode == 0 and out == b"READ\n", "reader after transaction end")
            read(after)
        check(demo("--db", "snapshot", "list")[1:] == added, "snapshot after source commit")
        print("PASS snapshot during pending transaction and after commit", flush=True)

        entries = added.copy()
        for number, amount, deadline in ((4, "1.99", due), (5, "2.01", due), (6, "0.00", earlier)):
            demo("--db", "snapshot", "add", str(number), amount, deadline)
            entries.append(f"№{number}  {amount}  {deadline}")
        assigned = {**waiting, 3: "DONE", 4: "DONE"}
        for number, status in assigned.items():
            demo("--db", "snapshot", "set-status", str(number), status)
        report("snapshot", entries, assigned, due)  # Equal counts, NULL last.
        report("snapshot", entries, assigned, earlier, 1)
        demo("--db", "snapshot", "set-status", "3", "WAIT")
        assigned[3] = "WAIT"
        report("snapshot", entries, assigned, due, 1)
        report("snapshot", entries, assigned, due)
        check(demo("--db", "snapshot", "list")[1:] == entries, "snapshot entries after reassignment")
        read("122.50")
        print("PASS ordered groups, reassignment, zero and summary totals", flush=True)
    reopened = rows()
    check(reopened == original + [f"№3  122.50  {due}"], "durable reopen")
    summary(reopened)
    summary(reopened, due, "122.50")
    demo("add", "4", "0.00", earlier)
    check(demo("summary", earlier)[1:] == ["Заявок 1 · сумма 0.00"], "zero versus empty")
    summary(rows(), earlier, "0.00")
    summary(rows())
    check(demo("--db", "snapshot", "list")[1:] == entries, "snapshot after source append")
    report("snapshot", entries, assigned, due, 1)
    print("PASS busy database, separate JDBC processes, commit, rollback and reopen", flush=True)


def journal_test(bundle, jars, timeout=90):
    # RequestsTest starts nested altorad processes. Neither the database files
    # nor a listener should outlive the acceptance run if the JVM is killed.
    command = ["java", "-ea", "-Djava.io.tmpdir=" + str(bundle.parent.resolve()),
               "-cp", jars + ":../probe", "RequestsTest", "./altorad"]
    with sp.Popen(command, cwd=bundle, start_new_session=True, stdout=sp.DEVNULL,
                  stderr=sp.DEVNULL) as process:
        try:
            check(process.wait(timeout=timeout) == 0, "journal schema and transactions")
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
            raise


def main(path):
    with tempfile.TemporaryDirectory(prefix="AltoraDB archive ") as tmp:
        work = Path(tmp)
        bundle = extract(path, work)
        jars = "requests.jar:altoradb-jdbc.jar"
        sp.run([os.environ.get("JAVAC", "javac"), "--release", "17", "-encoding", "UTF-8",
                "-Xlint:all", "-Werror", "-classpath", jars, "-d", "../probe",
                HERE / "Probe.java", HERE / "RequestsTest.java"],
               cwd=bundle, check=True, capture_output=True)
        journal_test(bundle, jars)
        print("PASS journal schema, snapshot and status transactions", flush=True)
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
