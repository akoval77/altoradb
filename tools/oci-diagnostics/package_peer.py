"""Shared synthetic loopback peer. Check every payload and ID, including refusals."""
import contextlib
import select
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
def server(mode, *, session_ids=None, with_listener=False):
    with socket.socket() as listener, contextlib.ExitStack() as stack:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(5)
        port = listener.getsockname()[1]
        with subprocess.Popen([sys.argv[1], str(port), mode]) as client:
            try:
                peers = []
                if session_ids is None:
                    session_ids = (101, 102) if mode == "interleaved" else (101,)
                for session in session_ids:
                    conn, _ = listener.accept()
                    peers.append(Peer(stack.enter_context(conn), session))
                yield (peers, listener) if with_listener else peers
                assert client.wait(timeout=5) == 0, mode
                # No automatic reconnect queued, even after a lost reply.
                if listener.fileno() >= 0:
                    assert not select.select([listener], [], [], 0)[0]
            finally:
                if client.poll() is None:
                    client.kill()
