"""Verify Win32 typed wire decoding with a synthetic loopback peer."""
import os
from pathlib import Path
import socket
import struct
import subprocess
import tempfile

from build import SRC, CC, FLAGS


def u32(n):
    return struct.pack('<I', n)


def frame(body):
    return u32(len(body)) + body


def cases():
    names = u32(2) + b'\x01N\x01S' + u32(0)
    meta = names + u32(0) + u32(4)
    yield 'legacy', meta, None
    for bad in (names, meta[:-1], meta + b'!', names + u32(0) + u32(4001)):
        yield 'metadata', bad, None

    number = b'\x01' + struct.pack('<q', 7)
    text = b'\x02' + u32(4) + '🌍'.encode()
    first = u32(1) + number
    valid = u32(2) + number + text + b'\x01' + struct.pack('<q', -3) + b'\0'
    for bad in (b'', u32(3), u32(1) + text + number, first + number,
                first + b'\x03', first + b'\x02' + u32(0),
                first + b'\x02' + u32(5) + b'12345',
                first + b'\x02' + u32(3) + b'abc!',
                first + b'\x02' + u32(3) + b'a\0b',
                first + b'\x02' + u32(3) + b'\xed\xa0\x80',
                first + b'\x02' + u32(0xffffffff),
                valid[:-1], valid + b'!'):
        yield 'protocol', meta, frame(b'\0' + bad)
    yield 'protocol', meta, u32(1048577)
    yield 'valid', meta, frame(b'\0' + valid)


def serve(listener, meta, rows):
    with listener.accept()[0] as conn, conn.makefile('rb') as reader:
        conn.settimeout(5)
        assert reader.read(6) == frame(b'H\x02')
        conn.sendall(frame(b'\0\x02'))
        n = int.from_bytes(reader.read(4), 'little')
        assert 1 < n < 100 and reader.read(n).startswith(b'P')
        conn.sendall(frame(b'\0' + meta))
        if rows is not None:
            assert reader.read(9) == frame(b'E' + u32(0))
            conn.sendall(frame(b'\0'))
            assert reader.read(9) == frame(b'F' + u32(2))
            conn.sendall(rows)


def u64(n):
    return struct.pack('<Q', n)


def shared_cases():
    # Use IDs above 2^32 to catch truncation in Win32 clients.
    hello = b'\x03' + u32(3) + u64(1) + b'\x01\x00' + bytes(16)
    for bad in (hello[:-1], b'\x02' + hello[1:], b'\x03' + u32(1) + hello[5:]):
        yield 'hello', [(b'H\x03', b'\0' + bad)]
    sql = b'select 7 as n from dual'
    meta = u32(1) + b'\x01N' + u32(0) + u32(0)
    a, b, ca, cb = (u64(2**32 + i) for i in range(2, 6))

    def request(op, number, args=b''):
        return op + u64(number) + args

    def ok(number, data=b''):
        return b'\0' + u64(number) + data

    start = [(b'H\x03', b'\0' + hello),
             (request(b'P', 1, sql), ok(1, a + meta)),
             (request(b'E', 2, a + u32(0)), ok(2, ca))]
    prepare = request(b'P', 3, sql)
    for bad in (a, u64(0)):
        yield 'plan', start + [(prepare, ok(3, bad + meta))]
    yield 'meta', start + [(prepare, ok(3, b + meta[:-1]))]
    start.append((prepare, ok(3, b + meta)))
    execute = request(b'E', 4, b + u32(0))
    for bad in (ca, u64(0), cb[:-1]):
        yield 'cursor', start + [(execute, ok(4, bad))]
    yield 'execute-eof', start + [(execute, None)]
    start.append((execute, ok(4, cb)))
    yield 'release-eof', start + [(request(b'R', 5, b), None)]
    fetch = request(b'F', 5, cb + u32(1))
    row = u32(1) + b'\x01' + u64(7)
    for bad in (ok(4, row), b'\x01' + u64(4) + b'NO_CURSOR', b'\0' + u32(5),
                b'\x01' + u64(5) + b'BAD\0', ok(5, row[:-1])):
        yield 'bad-frame', start + [(fetch, bad)]
    yield 'eof', start + [(fetch, None)]
    yield 'success', start + [(fetch, ok(5, row)), (request(b'R', 6, b), ok(6)),
                              (request(b'X', 7, ca), ok(7)), (request(b'C', 8), ok(8))]


def serve_shared(listener, name, steps):
    with listener.accept()[0] as conn, conn.makefile('rb') as reader:
        conn.settimeout(5)
        for request, response in steps:
            assert reader.read(len(request)+4) == frame(request)
            if response is None:
                conn.sendall(frame(b'\0' + request[1:9])[:-1])
                conn.shutdown(socket.SHUT_WR)
            else:
                conn.sendall(frame(response))
        # Includes cleanup of both handles after a broken frame. No replay or R/C.
        try:
            assert reader.read(1) == b''
        except ConnectionResetError:
            # A mismatched request ID leaves unread bytes when the client closes.
            if name != 'bad-frame':
                raise


def run():
    with tempfile.TemporaryDirectory() as tmp, socket.socket() as listener:
        exe = Path(tmp) / 'client-wire.exe'
        subprocess.run([CC, *FLAGS, SRC/'client-wire.c', SRC/'altora_client.c',
                        '-lws2_32', '-o', exe], check=True)
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        listener.settimeout(25)
        env = dict(os.environ, ALTORA_OCI_TEST_PORT=str(listener.getsockname()[1]))
        names = [name for name, _, _ in cases()] + ['v3-' + name for name, _ in shared_cases()]
        with subprocess.Popen(['wine', exe, *names], env=env, cwd=tmp) as child:
            try:
                for _, meta, rows in cases():
                    serve(listener, meta, rows)
                for name, steps in shared_cases():
                    serve_shared(listener, name, steps)
                assert child.wait(10) == 0
            finally:
                if child.poll() is None:
                    child.kill()


if __name__ == '__main__':
    run()
