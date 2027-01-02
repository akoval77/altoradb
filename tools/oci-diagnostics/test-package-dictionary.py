"""Synthetic v12 dictionary. Compare the private output pipe without logging cells."""
import contextlib
import signal
import socket
import struct
import subprocess
import sys

from package_peer import Peer

# Width zero denotes NUMBER. Only DATA_LENGTH is nullable.
VIEWS = {
    "OBJECTS": [("OBJECT_NAME", 30), ("OBJECT_TYPE", 12), ("STATUS", 7)],
    "SOURCE": [("NAME", 30), ("TYPE", 12), ("LINE", 0), ("PIECE", 0), ("TEXT", 4000)],
    "ERRORS": [("NAME", 30), ("TYPE", 12), ("LINE", 0), ("POSITION", 0), ("TEXT", 64)],
    "PROCEDURES": [("OBJECT_NAME", 30), ("PROCEDURE_NAME", 30)],
    "ARGUMENTS": [("PACKAGE_NAME", 30), ("OBJECT_NAME", 30), ("ARGUMENT_NAME", 30),
                  ("POSITION", 0), ("IN_OUT", 6), ("DATA_TYPE", 8), ("DATA_LENGTH", 0)],
    "OBJECT_TYPE": [("OBJECT_TYPE", 5)],
}
TARGET = ("ALTORA", "STOCK_SEARCH")
SPEC = TARGET + ("PACKAGE",)
BODY = TARGET + ("PACKAGE BODY",)
GROUPS = ("USER", "SYS.ALL")


def data(value):
    return value if isinstance(value, bytes) else str(value).encode()


def cell(value):
    if value is None:
        return b"\0"
    if isinstance(value, int):
        return struct.pack("<Bq", 1, value)
    raw = data(value)
    return struct.pack("<BI", 2, len(raw)) + raw


def field(value):
    if value is None:
        return " 1 0"
    raw = data(value)
    return f" 0 {len(raw)}" + (" " + raw.hex() if raw else "")


def sql(group, view):
    name = f"{group}_{view}".lower()
    if view == "OBJECT_TYPE":
        return "select object_type from user_objects"
    if view == "OBJECTS":
        schema = "schema_name" if group == "USER" else "owner"
        return f"select {schema},object_name,object_type,status from {name} order by object_type"
    tail = {"SOURCE": " where name='STOCK_SEARCH'", "PROCEDURES": " order by procedure_name"}
    return f"select * from {name}" + tail.get(view, "")


class Reader(Peer):
    def expect(self, line):
        assert self.process.stdout.readline() == line.encode() + b"\n", "unexpected command reply"

    def send(self, command):
        self.process.stdin.write((command + "\n").encode())
        self.process.stdin.flush()

    def command(self, group, view):
        self.send(f"{group}_{view}")
        self.request(b"P", sql(group, view).encode())

    def description(self, group, view, wrong=None):
        columns = VIEWS[view]
        if view != "OBJECT_TYPE":
            schema = "SCHEMA_NAME" if group == "USER" else "OWNER"
            columns = [(schema, 30)] + columns
        names = b"".join(bytes([len(name)]) + name.encode() for name, _ in columns)
        desc = bytearray()
        width = 0
        for name, size in columns:
            if size:
                desc.extend(struct.pack("<BBBBI", 2, 1, 0, 0, 5 if name == wrong else size))
                width += size + 5
            else:
                desc.extend(struct.pack("<BBBBI", 1, 2 if name == "DATA_LENGTH" else 1, 19, 0, 8))
                width += 9
        plan = self.count
        self.reply(struct.pack("<QBI", plan, 1, len(columns)) + names + bytes(4) + desc)
        return plan, width, len(columns)

    def query(self, group, view, rows, expected, wrong=None, reject_second=False):
        self.command(group, view)
        plan, width, fields = self.description(group, view, wrong)
        cursor = plan + 1
        if wrong:
            self.expect("PROTOCOL")
            return
        self.request(b"E", struct.pack("<QI", plan, 0))
        self.reply(struct.pack("<BQ", 1, cursor))
        limit = min(1024, (1048576 - 13) // width)
        for start in range(0, len(rows) + 1, limit):
            self.request(b"F", struct.pack("<QI", cursor, limit))
            if reject_second and start:
                self.reply(b"NO_CURSOR", 1)
                self.release(plan)
                self.expect("REJECTED NO_CURSOR")
                return
            batch = rows[start:start + limit]
            self.reply(struct.pack("<I", len(batch)) + b"".join(cell(v) for row in batch for v in row))
        if expected is None:
            self.expect("PROTOCOL")
            return
        self.release(plan)
        count = 4 if view == "SOURCE" else fields
        self.expect(f"OK {len(expected)} {count}" + "".join(field(v) for row in expected for v in row))


@contextlib.contextmanager
def reader(failure=False):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(5)
        port = str(listener.getsockname()[1])
        with subprocess.Popen([sys.argv[1], port], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
            try:
                conn, _ = listener.accept()
                with conn:
                    p = Reader(conn, 101)
                    p.process = process
                    p.expect("H OK")
                    yield p
                    process.stdin.close()
                    assert process.wait(timeout=5) == int(failure)
                    assert process.stdout.read() == b""
                    p.done(p.count)
            finally:
                if process.poll() is None:
                    process.kill()


def parts():
    # Same byte boundaries as server/core/tests/package_source.rs. Break a
    # CRLF at 4000 bytes and stop at 3999 before a two-byte character.
    first = [b"CREATE PACKAGE p AS\r\n", b"\r\n", b"/*" + b"x" * 3997 + "ё*/\r".encode(),
             b"/*" + b"y" * 3995 + b"*/\r\n"]
    last = [b"  PROCEDURE read_n(v OUT NUMBER);\n", b"END p;\n"]
    filler = b"z" * (65536 - len(b"".join(first + last)) - 5)
    lines = first + [b"/*" + filler + b"*/\n"] + last
    fragments = [(1, 1, lines[0]), (2, 1, lines[1]), (3, 1, lines[2][:3999]),
                 (3, 2, lines[2][3999:]), (4, 1, lines[3][:4000]), (4, 2, lines[3][4000:])]
    fragments.extend((5, i // 4000 + 1, lines[4][i:i+4000]) for i in range(0, len(lines[4]), 4000))
    fragments.extend([(6, 1, lines[5]), (7, 1, lines[6])])
    spec = b"".join(lines)
    assert len(spec) == 65536 and [len(f[2]) for f in fragments[:6]] == [21, 2, 3999, 5, 4000, 1]
    # Interleave parts across several F replies and mix in another schema.
    body = [b"\r", b"text\n", b"\r\n"] + [b"\n"] * 500 + [b"end;"]
    rows = [BODY + (i, 1, line) for i, line in enumerate(body, 1)]
    for i, part in enumerate(fragments):
        rows.insert(22 * i, SPEC + part)
    rows.insert(0, ("APP", "STOCK_SEARCH", "PACKAGE", 1, 1, b"ignored"))
    return rows[::-1], [SPEC + (spec,), BODY + (b"".join(body),)]


def catalog():
    with reader() as p:
        p.command("USER", "OBJECTS")
        p.reply(b"UNKNOWN_NAME", 1)
        p.expect("REJECTED UNKNOWN_NAME")
        p.command("SYS.ALL", "SOURCE")
        p.reply(b"NO_TABLE", 1)
        p.expect("REJECTED NO_TABLE")
        p.query("USER", "OBJECT_TYPE", [("TABLE",)], [("TABLE",)])
        p.query("USER", "SOURCE", *parts(), reject_second=True)
        for group in GROUPS:
            for view in ("OBJECTS", "SOURCE", "ERRORS", "PROCEDURES", "ARGUMENTS"):
                p.query(group, view, [], [])
            objects = [SPEC + ("VALID",), BODY + ("INVALID",), ("ALTORA", "STOCK", "TABLE", "VALID")]
            p.query(group, "OBJECTS", objects, objects)
            p.query(group, "ERRORS", [], [])  # An invalid body need not have a diagnostic.
            p.query(group, "SOURCE", *parts())
            errors = [BODY + (9, 14, "UNKNOWN_NAME")]
            p.query(group, "ERRORS", errors, errors)
            procedures = [TARGET + ("FIRST_AVAILABLE",), TARGET + ("OTHER",)]
            p.query(group, "PROCEDURES", [("ALTORA", "OTHER", "FIRST_AVAILABLE")] + procedures,
                    procedures)
            args = [procedures[0] + ("P_LAST", 1, "IN", "NUMBER", None),
                    procedures[0] + ("P_ID", 2, "OUT", "NUMBER", None),
                    procedures[0] + ("P_STATUS", 3, "OUT", "VARCHAR2", 16),
                    procedures[1] + ("P_ONE", 1, "IN OUT", "NUMBER", None),
                    procedures[1] + ("P_TWO", 2, "IN", "VARCHAR2", 7)]
            p.query(group, "ARGUMENTS", [args[i] for i in (4, 1, 2, 3, 0)], args)


def open_source(p, cursor, plan=None):
    p.send("OPEN_SOURCE")
    if plan is None:
        p.request(b"P", b"select * from user_source where type='PACKAGE BODY' order by line")
        plan, _, _ = p.description("USER", "SOURCE")
    p.request(b"E", struct.pack("<QI", plan, 0))
    p.reply(struct.pack("<BQ", 1, cursor))
    p.expect("OPEN_SOURCE OK")
    return plan


def fetch_piece(p, cursor, line, content):
    p.request(b"F", struct.pack("<QI", cursor, 1))
    if content is None:
        p.reply(bytes(4))
    else:
        row = BODY + (line, 1, content)
        p.reply(struct.pack("<I", 1) + b"".join(cell(v) for v in row))


def cursor_reuse():
    with reader() as p:
        plan = None
        for cursor, lines in [(7, [b"first\r\n", b"second"]), (8, [b"replaced"])]:
            plan = open_source(p, cursor, plan)
            if cursor == 7:
                p.send("FETCH_SOURCE")
                fetch_piece(p, cursor, 1, lines[0])
                p.expect("FETCH_SOURCE OK 1")
            p.send("READ_SOURCE")
            for i in range(1 if cursor == 7 else 0, len(lines)):
                fetch_piece(p, cursor, i + 1, lines[i])
            fetch_piece(p, cursor, 0, None)
            p.expect("OK 1 4" + "".join(field(v) for v in BODY + (b"".join(lines),)))
            p.send("CLOSE_SOURCE")
            p.request(b"X", struct.pack("<Q", cursor))
            p.reply()
            p.expect("CLOSE_SOURCE OK")
        p.send("RELEASE_SOURCE")
        p.release(plan)
        p.expect("RELEASE_SOURCE OK")

    with reader() as p:
        plan = open_source(p, 7)
        p.send("FETCH_SOURCE")
        fetch_piece(p, 7, 1, b"first")
        p.expect("FETCH_SOURCE OK 1")
        p.send("READ_SOURCE")
        p.request(b"F", struct.pack("<QI", 7, 1))
        p.reply(b"NO_CURSOR", 1)
        p.release(plan)
        p.expect("REJECTED NO_CURSOR")

    with reader(True) as p:
        open_source(p, 7)
        p.send("FETCH_SOURCE")
        fetch_piece(p, 7, 1, b"first")
        p.expect("FETCH_SOURCE OK 1")
        p.send("READ_SOURCE")
        fetch_piece(p, 7, 1, b"duplicate")
        fetch_piece(p, 7, 0, None)
        p.expect("PROTOCOL")


def malformed():
    a = SPEC + (1, 1, b"start")
    for other in [(1, 1), (1, 3), (3, 1), (2, 2), (0, 1), (2, 0)]:
        with reader(True) as p:
            p.query("USER", "SOURCE", [a, SPEC + other + (b"x",)], None)
    with reader(True) as p:
        rows = [BODY + (1, i + 1, b"x" * 4000) for i in range(16)]
        p.query("SYS.ALL", "SOURCE", [a] + rows + [BODY + (1, 17, b"x" * 1537)], None)
    for name in ("OBJECT_TYPE", "STATUS"):
        with reader(True) as p:
            p.query("USER", "OBJECTS", [], None, wrong=name)
    with reader(True) as p:
        p.query("USER", "ERRORS", [BODY + (9, 14, "bad")], None)


if __name__ == "__main__":
    signal.alarm(30)
    catalog()
    cursor_reuse()
    malformed()
    print("PASS package dictionary USER/SYS.ALL, source assembly and signatures")
