"""Synthetic v12 peer. Only loopback, no real SQL engine or credentials."""
import contextlib
import select
import signal
import socket
import struct
import subprocess
import sys

SPEC = b"create package p as procedure f; end;"
BODY = b"create package body p as procedure f is begin null; end; end;"
HELLO = struct.pack("<BBIQH16s", 0, 12, 4095, 7, 9876, bytes(16))
COMMAND = b"alter package p compile body"


def frame(data):
    return struct.pack("<I", len(data)) + data


def read_exact(sock, size):
    data = bytearray()
    while len(data) < size:
        chunk = sock.recv(min(211, size - len(data)))
        assert chunk, "unexpected EOF"
        data.extend(chunk)
    return bytes(data)


class Peer:
    def __init__(self, client, conn):
        self.client = client
        self.conn = conn
        self.requests = 0
        self.connections = 1

    def request(self, expected):
        length, = struct.unpack("<I", read_exact(self.conn, 4))
        assert length == len(expected)
        assert read_exact(self.conn, length) == expected
        self.requests += 1

    def line(self, expected):
        assert select.select([self.client.stdout], [], [], 4)[0], "missing client result"
        assert self.client.stdout.readline() == expected + b"\n", expected

    def hello(self):
        self.conn.sendall(frame(HELLO))
        self.line(b"H OK")

    def command(self, sql):
        self.client.stdin.write(b"%d\n" % len(sql) + sql)
        self.client.stdin.flush()
        # The first request is H, so the count before G equals its expected ID.
        self.request(b"G" + struct.pack("<Q", self.requests) + sql)

    def reply(self, status, payload):
        return frame(struct.pack("<BQ", status, self.requests - 1) + payload)

    def finish(self, expected, success=False):
        # Failure must terminate on its own, without another input command.
        if success:
            self.client.stdin.close()
        assert self.client.wait(timeout=3) == (0 if success else 1)
        assert not self.client.stdout.read()
        if self.conn.fileno() >= 0:
            try:
                assert not self.conn.recv(1), "unexpected request after last G"
            except ConnectionResetError:
                # The client may have discarded trailing bytes of a broken frame.
                pass
        assert self.requests == expected
        self.conn.close()


@contextlib.contextmanager
def server(timeout=2500):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(4)
        port = listener.getsockname()[1]
        with subprocess.Popen([sys.argv[1], str(port), str(timeout)], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE) as client:
            try:
                conn, _ = listener.accept()
                with conn:
                    conn.settimeout(4)
                    conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    peer = Peer(client, conn)
                    peer.request(b"H\x0c")
                    yield peer
                # Client has exited. Count any reconnections queued by the kernel.
                listener.setblocking(False)
                while True:
                    try:
                        extra, _ = listener.accept()
                    except BlockingIOError:
                        break
                    extra.close()
                    peer.connections += 1
                assert peer.connections == 1
            finally:
                if client.poll() is None:
                    client.kill()


def publications():
    with server() as peer:
        peer.hello()
        large = (SPEC + b" -- " + "образец".encode()).ljust(65536)
        peer.command(large)
        peer.conn.sendall(peer.reply(0, b"\x01\x00"))
        peer.line(b"G 65536 SPECIFICATION VALID")
        peer.command(BODY)
        peer.conn.sendall(peer.reply(0, struct.pack("<BBII", 2, 1, 9, 14) + b"UNKNOWN_NAME"))
        peer.line(b"G %d BODY INVALID UNKNOWN_NAME 9 14" % len(BODY))
        peer.command(SPEC)
        peer.conn.sendall(peer.reply(1, b"PACKAGE_EXISTS"))
        peer.line(b"G %d REJECTED PACKAGE_EXISTS" % len(SPEC))
        peer.command(COMMAND)
        peer.conn.sendall(peer.reply(0, b"\x02\x00"))
        peer.line(b"G %d BODY VALID" % len(COMMAND))
        peer.finish(5, success=True)


def broken(data, expected, eof=False):
    with server() as peer:
        peer.hello()
        peer.command(COMMAND)
        peer.conn.sendall(data)
        if eof:
            peer.conn.shutdown(socket.SHUT_WR)
        peer.line(b"G %d " % len(COMMAND) + expected)
        peer.finish(2)


def slow_reply():
    # Each fragment arrives within the timeout, but not the whole response.
    with server(timeout=400) as peer:
        peer.hello()
        peer.command(COMMAND)
        for byte in peer.reply(0, b"\x02\x00"):
            try:
                peer.conn.sendall(bytes([byte]))
            except (BrokenPipeError, ConnectionResetError):
                break
            if select.select([peer.client.stdout], [], [], 0.08)[0]:
                break
        peer.line(b"G %d TRANSPORT" % len(COMMAND))
        peer.finish(2)


def failures():
    with server() as peer:
        peer.conn.sendall(frame(b"\x01BAD_VERSION"))
        peer.line(b"H BAD_VERSION")
        peer.finish(1)
    with server(timeout=400) as peer:
        # Leave the connection open with an incomplete H response.
        peer.conn.sendall(frame(HELLO)[:10])
        peer.line(b"H TRANSPORT")
        peer.finish(1)
    for n in (0, 8, (1 << 20) + 1, 0xffffffff):
        broken(struct.pack("<I", n), b"PROTOCOL")
    for status, number, data in (
        (0, 0, b"\x02\x00"), (0, 1 + (1 << 56), b"\x02\x00"),
        (1, 2, b"PACKAGE_EXISTS"), (2, 1, b""),
        (1, 1, b""), (1, 1, b"X\0"), (1, 1, b"x"), (1, 1, b"X" * 41),
        (0, 1, b"\x01\x00"), (0, 1, b"X" * 51),
    ):
        broken(frame(struct.pack("<BQ", status, number) + data), b"PROTOCOL")
    response = frame(struct.pack("<BQBB", 0, 1, 2, 0))
    # All cuts follow receipt of the entire G, including loss before any reply.
    for cut in (0, 2, 4, 9, len(response) - 1):
        broken(response[:cut], b"TRANSPORT", eof=True)
    with server() as peer:
        peer.hello()
        peer.command(COMMAND)
        peer.conn.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
        peer.conn.close()  # TCP reset after receiving all SQL.
        peer.line(b"G %d TRANSPORT" % len(COMMAND))
        peer.finish(2)
    slow_reply()


if __name__ == "__main__":
    signal.alarm(25)
    publications()
    if "--short-io" in sys.argv:
        print("PASS package loopback short I/O")
    else:
        failures()
        print("PASS package loopback H/G, refusals, EOF, deadline and no retry")
