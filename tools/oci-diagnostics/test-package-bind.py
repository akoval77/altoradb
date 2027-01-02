"""One v12 connection, dictionary and scalar binds. Keep values in private pipes."""
import contextlib
import select
import signal
import socket
import struct
import subprocess
import sys

from package_peer import Peer

QUERY = b"select * from user_arguments where package_name='STOCK_SEARCH' order by position"
CALL = b"begin altora.stock_search.first_available(:p1,:p2,:p3); end;"
COLUMNS = (("SCHEMA_NAME", 30), ("PACKAGE_NAME", 30), ("OBJECT_NAME", 30),
           ("ARGUMENT_NAME", 30), ("POSITION", 0), ("IN_OUT", 6),
           ("DATA_TYPE", 8), ("DATA_LENGTH", 0))
TARGET = ("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE")
ARGS = [TARGET + ("P_LAST", 1, "IN", "NUMBER", None),
        TARGET + ("P_ID", 2, "OUT", "NUMBER", None),
        TARGET + ("P_STATUS", 3, "OUT", "VARCHAR2", 16)]
SLOTS = (("P1", 1, 0), ("P2", 2, 0), ("P3", 2, 32767))


def names(columns):
    return b"".join(bytes([len(name)]) + name.encode() for name, *_ in columns)


def cell(value):
    if value is None:
        return bytes(1)
    if isinstance(value, int):
        return struct.pack("<Bq", 1, value)
    raw = value.encode()
    return struct.pack("<BI", 2, len(raw)) + raw


def result(*values):
    return struct.pack("<BI", 3, len(values)) + b"".join(map(cell, values))


def out(capacity):
    return struct.pack("<BI", 2, capacity)


class Client(Peer):
    def send(self, command):
        self.process.stdin.write(command.encode() + b"\n")
        self.process.stdin.flush()

    def expect(self, reply):
        assert self.process.stdout.readline() == reply.encode() + b"\n", "unexpected client status"

    def dictionary(self, rows=ARGS):
        self.request(b"P", QUERY)
        columns = b"".join(struct.pack("<BBBBI", 2, 1, 0, 0, size) if size else
                           struct.pack("<BBBBI", 1, 2 if name == "DATA_LENGTH" else 1, 19, 0, 8)
                           for name, size in COLUMNS)
        self.reply(struct.pack("<QBI", 7, 1, 8) + names(COLUMNS) + bytes(4) + columns)
        self.request(b"E", struct.pack("<QI", 7, 0))
        self.reply(struct.pack("<BQ", 1, 8))
        if rows is None:
            self.request(b"F", struct.pack("<QI", 8, 1024))
            return
        for i in range(0, len(rows) + 1, 1024):
            self.request(b"F", struct.pack("<QI", 8, 1024))
            batch = rows[i:i + 1024]
            self.reply(struct.pack("<I", len(batch)) + b"".join(cell(v) for row in batch for v in row))

    def cursor_close(self):
        self.request(b"X", struct.pack("<Q", 8))
        self.reply()

    def block(self, plan, sql, slots):
        self.request(b"P", sql)
        self.reply(struct.pack("<QBII", plan, 5, 0, len(slots)) + names(slots)
                   + b"".join(struct.pack("<BI", d, w) for _, d, w in slots))

    def prepare_search(self, invalid=False):
        self.send("PREPARE")
        self.dictionary()
        self.cursor_close()
        if invalid:
            self.request(b"P", CALL)
            self.reply(b"INVALID_PACKAGE", 1)
        else:
            self.block(9, CALL, SLOTS)
        self.release(7)
        self.expect("REJECTED INVALID_PACKAGE" if invalid else "PREPARE OK 32767")

    def search(self, value, capacity=12):
        self.request(b"E", struct.pack("<QI", 9, 3) + b"\x01" + cell(value) + out(4) + out(capacity))

    def get(self, capacity=12):
        self.request(b"E", struct.pack("<QI", 11, 2) + out(capacity) + out(4))


@contextlib.contextmanager
def client(profile="cp1251", failure=False):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(5)
        port = str(listener.getsockname()[1])
        with subprocess.Popen([sys.argv[1], port, profile], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
            try:
                conn, _ = listener.accept()
                with conn:
                    p = Client(conn, 101)
                    p.process = process
                    p.expect("H OK")
                    yield p
                    process.stdin.close()
                    assert process.wait(timeout=5) == int(failure)
                    assert not process.stdout.read()
                    p.done(p.count)
                assert not select.select([listener], [], [], 0)[0], "unexpected reconnect"
            finally:
                if process.poll() is None:
                    process.kill()


def calls(wide):
    encoding = "utf-16le" if wide else "cp1251"
    unit = 2 if wide else 1
    with client("utf16le" if wide else "cp1251") as p:
        p.prepare_search(invalid=True)
        p.prepare_search()
        p.send("SEARCH 4")
        p.search(4)
        p.reply(result(3, "найден"))
        p.expect(f"SEARCH OK 0 4 3 0 {6*unit} " + "найден".encode(encoding).hex())

        # A second SELECT spans two batches while the block remains live.
        p.send("SIGNATURE")
        other = TARGET[:2] + ("OTHER",) + ARGS[0][3:]
        foreign = ("APP",) + ARGS[0][1:]
        p.dictionary([other] * 1022 + [foreign] + ARGS)
        p.cursor_close()
        p.release(7)
        p.expect("SIGNATURE OK 3")
        p.send("SEARCH NULL")
        p.search(None)
        p.reply(result(None, "нет"))
        p.expect(f"SEARCH OK -1 0 0 0 {3*unit} " + "нет".encode(encoding).hex())
        p.send("SEARCH 4")
        p.search(4)
        p.reply(b"STALE_PACKAGE", 1)
        p.expect("REJECTED STALE_PACKAGE")
        p.send("SEARCH 4")
        p.expect("INPUT")
        p.send("RELEASE")
        p.release(9)
        p.expect("RELEASE OK")
        p.prepare_search()

        p.send("ENABLE")
        p.block(10, b"begin dbms_output.enable(null); end;", ())
        p.request(b"E", struct.pack("<QI", 10, 0))
        p.reply(result())
        p.expect("ENABLE OK")
        p.send(f"SEARCH 4 {12*unit}")
        p.search(4, 11)
        p.reply(b"OUT_CAPACITY", 1)
        p.expect("REJECTED OUT_CAPACITY")
        p.send("GET_LINE")
        p.block(11, b"begin dbms_output.get_line(:s,:n); end;", (("S", 2, 32767), ("N", 2, 0)))
        p.get()
        p.reply(result(None, 1))
        p.expect("GET_LINE OK 0 4 1 -1 0")
        p.send(f"SEARCH 4 {13*unit}")
        p.search(4)
        p.reply(result(1, "найден"))
        p.expect(f"SEARCH OK 0 4 1 0 {6*unit} " + "найден".encode(encoding).hex())
        p.send(f"GET_LINE {12*unit}")
        p.get(11)
        p.reply(b"OUT_CAPACITY", 1)
        p.expect("REJECTED OUT_CAPACITY")
        p.send("ROLLBACK")
        p.request(b"T", b"rollback")
        p.reply()
        p.expect("ROLLBACK OK")
        p.send(f"GET_LINE {13*unit}")
        p.get()
        p.reply(result("первый", 0))
        p.expect(f"GET_LINE OK 0 4 0 0 {6*unit} " + "первый".encode(encoding).hex())
        for value in ("", "ёж"):
            data = value.encode(encoding)
            p.send("PUT_LINE" + (" " + data.hex() if data else ""))
            if not value:
                p.block(12, b"begin dbms_output.put_line(:msg); end;", (("MSG", 1, 32767),))
            p.request(b"E", struct.pack("<QIB", 12, 1, 1) + cell(value or None))
            p.reply(result())
            p.expect("PUT_LINE OK")
            p.send("GET_LINE")
            p.get()
            p.reply(result(value, 0))
            p.expect(f"GET_LINE OK 0 4 0 0 {len(data)}" + (" " + data.hex() if data else ""))
        p.send("CLOSE")
        for plan in (9, 11, 12, 10):
            p.release(plan)
        p.expect("CLOSE OK")


def mismatches():
    for row, column, wrong in ((0, 3, "P1"), (1, 4, 1), (0, 5, "OUT"),
                               (1, 6, "VARCHAR2"), (0, 7, 4), (2, 7, None), (2, 7, 15)):
        rows = [list(arg) for arg in ARGS]
        rows[row][column] = wrong
        with client(failure=True) as p:
            p.send("PREPARE")
            p.dictionary(rows)
            p.expect("PROTOCOL")
    for rows in (ARGS[:-1], ARGS + ARGS[-1:]):
        with client(failure=True) as p:
            p.send("PREPARE")
            p.dictionary(rows)
            p.expect("PROTOCOL")
    for plan, slots in ((7, SLOTS), (9, SLOTS[:2] + (("P_STATUS", 2, 32767),)),
                        (9, SLOTS[:2] + (("P3", 1, 32767),)), (9, SLOTS[:2] + (("P3", 2, 0),))):
        with client(failure=True) as p:
            p.send("PREPARE")
            p.dictionary()
            p.cursor_close()
            p.block(plan, CALL, slots)
            p.expect("PROTOCOL")


def lost_fetch():
    for eof in (False, True):
        with client(failure=True) as p:
            p.prepare_search()
            p.send("SIGNATURE")
            p.dictionary(None)
            if eof:
                p.conn.shutdown(socket.SHUT_WR)
            else:
                p.reply(struct.pack("<I", 1))
            p.expect("TRANSPORT" if eof else "PROTOCOL")


if __name__ == "__main__":
    signal.alarm(30)
    calls(False)
    calls(True)
    mismatches()
    lost_fetch()
    print("PASS package bind dictionary, shared channel, scalar calls and output")
