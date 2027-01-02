"""Synthetic v12 dictionary frames. Compare bytes without logging payloads."""
import signal
import socket
import struct
import sys

from package_peer import server

SQL = b"select * from user_source"
NAMES = (b"SCHEMA_NAME", b"NAME", b"TYPE", b"LINE", b"PIECE", b"TEXT")


def prepare(p, plan):
    p.request(b"P", SQL)
    names = b"".join(bytes([len(name)]) + name for name in NAMES)
    descriptors = b"".join(struct.pack("<BBBBI", 2, 1, 0, 0, width) if width
                           else struct.pack("<BBBBI", 1, 1, 19, 0, 8)
                           for width in (30, 30, 12, 0, 0, 4000))
    p.reply(struct.pack("<QBI", plan, 1, 6) + names + bytes(4) + descriptors)


def execute(p, plan, cursor):
    p.request(b"E", struct.pack("<QI", plan, 0))
    if isinstance(cursor, bytes):
        p.reply(cursor, 1)
    else:
        p.reply(struct.pack("<BQ", 1, cursor))


def fetch(p, cursor, limit, rows):
    p.request(b"F", struct.pack("<QI", cursor, limit))
    p.reply(struct.pack("<I", len(rows)) + b"".join(rows))


def text(value):
    return struct.pack("<BI", 2, len(value)) + value


def row(number=1, value=b"x"):
    return (text(b"X") + text(b"Y") + text(b"Z")
            + struct.pack("<BqBq", 1, number, 1, 1) + text(value))


def interleaved():
    with server("interleaved") as (a, b):
        for p in (a, b):
            prepare(p, 7)
            execute(p, 7, 8)
        fetch(a, 8, 1, [row(-(1 << 63), b"a" * 4000)])
        fetch(b, 8, 255, [row((1 << 63) - 1), row(-1, "ё".encode())])
        fetch(a, 8, 1, [])
        a.request(b"X", struct.pack("<Q", 8))
        a.reply()
        execute(a, 7, 9)
        execute(a, 7, 10)
        fetch(a, 10, 1, [row()])
        a.request(b"F", struct.pack("<QI", 10, 1))
        a.reply(b"NO_CURSOR", 1)
        execute(a, 7, b"NO_STATEMENT")
        b.release(7)
        b.done(4)
        a.done(10)


def limits():
    with server("limits") as (p,):
        p.prepare(1)
        for plan in range(2, 17):
            prepare(p, plan)
        p.request(b"P", SQL)
        p.reply(b"STATEMENT_LIMIT", 1)
        p.release(1)
        prepare(p, 17)
        execute(p, 2, 20)
        execute(p, 3, 21)
        fetch(p, 20, 255, [row()])
        fetch(p, 21, 1, [row()])
        execute(p, 3, b"RESULT_LIMIT")
        p.request(b"X", struct.pack("<Q", 20))
        p.reply()
        execute(p, 3, 22)
        for count in (255, 255, 0):
            fetch(p, 22, 255, [row()] * count)
        for plan in range(2, 18):
            p.release(plan)
        p.done(45)


def define_failure(mode):
    with server("define-" + mode) as (p,):
        p.prepare(1)
        prepare(p, 7)
        execute(p, 7, 8)
        fetch(p, 8, 255, [row(i, "ё".encode()) for i in range(1, 256)])
        p.request(b"F", struct.pack("<QI", 8, 2))
        if mode in ("NO_CURSOR", "NO_STATEMENT"):
            p.reply(mode.encode(), 1)
            if mode == "NO_CURSOR":
                execute(p, 7, 9)
                fetch(p, 9, 2, [row()])
                p.release(7)
            p.release(1)
            p.done(9 if mode == "NO_CURSOR" else 6)
        else:
            if mode == "eof":
                p.conn.sendall(struct.pack("<I", 100) + bytes(1))
                p.conn.shutdown(socket.SHUT_WR)
            else:
                # Only the last cell of the second row is invalid.
                p.reply(struct.pack("<I", 2) + row(256) + row(257, b"\xc0\xaf"))
            p.done(5)


def failure(mode):
    with server(mode) as (p,):
        p.prepare(1)
        prepare(p, 7)
        execute(p, 7, 8)
        fetch(p, 8, 1, [row()])
        if mode == "X":
            p.request(b"X", struct.pack("<Q", 8))
            p.reply(offset=1)
        elif mode == "T":
            p.request(b"T", b"rollback")
            p.reply(b"x")
        elif mode == "duplicate":
            prepare(p, 1)  # The block already owns this statement ID.
        elif mode == "cursor":
            prepare(p, 9)
            execute(p, 9, 8)
        elif mode == "budget":
            prepare(p, 9)
            execute(p, 9, 10)
            full = (text(b"a" * 30) * 2 + text(b"b" * 12)
                    + struct.pack("<BqBq", 1, 1, 1, 1) + text(b"x" * 4000))
            assert len(full) == 4110
            for count in (255, 255, 0):
                fetch(p, 8, 255, [full] * count)
            fetch(p, 10, 255, [full])
        else:
            p.request(b"F", struct.pack("<QI", 8, 2))
            if mode == "eof":
                p.conn.sendall(struct.pack("<I", 100) + b"\0")
                p.conn.shutdown(socket.SHUT_WR)
            elif mode == "timeout":
                p.conn.sendall(struct.pack("<IBQ", 100, 0, p.count))
            elif mode == "echo":
                p.reply(b"NO_CURSOR", 1, offset=-1)
            elif mode == "oversize":
                p.conn.sendall(struct.pack("<IBQ", 14 + 2 * 4110, 0, p.count))
            else:
                # A valid first row must not escape alongside a bad second.
                bad = {"utf8": row(value=b"\xc0\xaf"), "nul": row(value=b"x\0"),
                       "truncated": row()[:-1], "tail": row() + b"!",
                       "null": b"\0" + row()[6:], "type": b"\x01" + row()[1:],
                       "width": row(value=b"z" * 4001), "tag": b"\x03",
                       "count": row(), "length": b"\x02" + b"\xff" * 4}
                p.reply(struct.pack("<I", 3 if mode == "count" else 2) + row() + bad[mode])
        p.done({"cursor": 6, "budget": 10}.get(mode, 5))


if __name__ == "__main__":
    signal.alarm(30)
    interleaved()
    limits()
    for case in ("NO_CURSOR", "NO_STATEMENT", "eof", "utf8"):
        define_failure(case)
    if "--short-io" in sys.argv:
        print("PASS dictionary loopback short I/O")
    else:
        for case in ("echo", "X", "T", "eof", "timeout", "oversize", "duplicate", "cursor",
                     "budget", "utf8", "nul", "truncated", "tail", "null", "type", "width",
                     "tag", "count", "length"):
            failure(case)
        print("PASS dictionary loopback P/E/F/X/R, sessions, limits and no retry")
