"""Synthetic H/G/P/E/R/T peer. Check every payload and ID, including refusals."""
import contextlib
import select
import signal
import socket
import struct
import subprocess
import sys

SQL = b"begin p.f(:s,:n); end;"
DDL = b"alter package p compile body"


def frame(data):
    return struct.pack("<I", len(data)) + data


def read_exact(conn, size):
    data = bytearray()
    while len(data) < size:
        part = conn.recv(size - len(data))
        assert part, "unexpected EOF"
        data.extend(part)
    return bytes(data)


class Peer:
    def __init__(self, conn, session):
        self.conn = conn
        self.count = 0
        conn.settimeout(5)
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        assert read_exact(conn, 6) == frame(b"H\x0c")
        conn.sendall(frame(struct.pack("<BBIQH16s", 0, 12, 4095, session, 9876, bytes(16))))

    def request(self, op, body):
        self.count += 1
        expected = frame(op + struct.pack("<Q", self.count) + body)
        assert read_exact(self.conn, len(expected)) == expected

    def reply(self, payload=b"", status=0, offset=0):
        self.conn.sendall(frame(struct.pack("<BQ", status, self.count + offset) + payload))

    def prepare(self, plan):
        self.request(b"P", SQL)
        self.reply(struct.pack("<QBII", plan, 5, 0, 2) + b"\x01S\x01N"
                   + struct.pack("<BIBI", 1, 32767, 2, 0))

    def execute(self, plan, result):
        self.request(b"E", struct.pack("<QIBBI", plan, 2, 1, 2, 256)
                     + b"x" * 256 + struct.pack("<BI", 2, 8))
        if isinstance(result, bytes):
            self.reply(result, 1)
        elif result is not None:
            self.reply(struct.pack("<BIBq", 3, 1, 1, result))

    def release(self, plan):
        self.request(b"R", struct.pack("<Q", plan))
        self.reply()

    def done(self, count):
        assert self.count == count
        try:
            assert not self.conn.recv(1), "unexpected extra request"
        except ConnectionResetError:
            pass


@contextlib.contextmanager
def server(mode):
    with socket.socket() as listener, contextlib.ExitStack() as stack:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(5)
        port = listener.getsockname()[1]
        with subprocess.Popen([sys.argv[1], str(port), mode]) as client:
            try:
                peers = []
                for n in range(2 if mode == "interleaved" else 1):
                    conn, _ = listener.accept()
                    peers.append(Peer(stack.enter_context(conn), 101 + n))
                yield peers
                assert client.wait(timeout=5) == 0
                # No automatic reconnect queued, even after a lost reply.
                assert not select.select([listener], [], [], 0)[0]
            finally:
                if client.poll() is None:
                    client.kill()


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
