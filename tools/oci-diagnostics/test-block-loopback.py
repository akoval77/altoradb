"""Synthetic H/G/P/E/R/T peer."""
import signal
import socket
import struct
import sys

from package_peer import DDL, SQL, server


def interleaved():
    with server("interleaved") as (a, b):
        a.prepare(7)
        b.prepare(7)
        a.execute(7, 1)
        b.execute(7, 2)
        a.request(b"G", DDL)
        a.reply(b"\x02\x00")
        a.request(b"T", b"rollback")
        a.reply()
        a.execute(7, b"ORU-10027")
        a.execute(7, 1)
        a.execute(7, b"STALE_PACKAGE")
        a.release(7)
        a.prepare(8)
        a.execute(8, b"NO_STATEMENT")
        a.prepare(9)
        a.release(9)
        b.request(b"T", b"rollback")
        b.reply(b"BAD_REQUEST", 1)
        b.execute(7, 2)
        b.release(7)
        a.done(12)
        b.done(5)


def failure(mode):
    with server(mode) as (p,):
        p.prepare(7)
        p.prepare(8)
        p.execute(7, 1)
        p.execute(8, 2)
        if mode == "overflow":
            p.done(4)
            return
        if mode == "duplicate":
            p.prepare(7)
        elif mode in ("R", "P", "G", "T"):
            p.request(mode.encode(), {"R": struct.pack("<Q", 7), "P": SQL,
                                      "G": DDL, "T": b"rollback"}[mode])
            p.reply(b"\x00")  # Nonempty T/R or incomplete P/G.
        else:
            p.execute(7, None)
            if mode == "echo":
                p.reply(struct.pack("<BIBq", 3, 1, 1, 3), offset=1)
            elif mode == "refusal":
                p.reply(b"STALE_PACKAGE", 1, offset=-1)
            elif mode == "eof":
                p.conn.shutdown(socket.SHUT_WR)
            elif mode == "timeout":
                # A partial header must not extend the original deadline.
                p.conn.sendall(struct.pack("<I", 23) + b"\x00")
        p.done(5)


if __name__ == "__main__":
    signal.alarm(30)
    interleaved()
    if "--short-io" in sys.argv:
        print("PASS block loopback short I/O")
    else:
        for case in ["echo", "refusal", "eof", "P", "R", "G", "T", "duplicate", "overflow", "timeout"]:
            failure(case)
        print("PASS block loopback P/E/R/G/T, sessions, refusals and no retry")
