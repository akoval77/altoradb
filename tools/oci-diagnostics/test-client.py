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


def run():
    with tempfile.TemporaryDirectory() as tmp, socket.socket() as listener:
        exe = Path(tmp) / 'client-wire.exe'
        subprocess.run([CC, *FLAGS, SRC/'client-wire.c', SRC/'altora_client.c',
                        '-lws2_32', '-o', exe], check=True)
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        listener.settimeout(25)
        env = dict(os.environ, ALTORA_OCI_TEST_PORT=str(listener.getsockname()[1]))
        with subprocess.Popen(['wine', exe, *(name for name, _, _ in cases())], env=env, cwd=tmp) as child:
            try:
                for _, meta, rows in cases():
                    serve(listener, meta, rows)
                assert child.wait(10) == 0
            finally:
                if child.poll() is None:
                    child.kill()


if __name__ == '__main__':
    run()
