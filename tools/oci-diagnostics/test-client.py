"""Verify Win32 typed wire decoding with a synthetic loopback peer."""
import os
from itertools import chain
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


def request(op, number, args=b''):
    return op + u64(number) + args


def ok(number, data=b''):
    return b'\0' + u64(number) + data


def shared_cases():
    # Use IDs above 2^32 to catch truncation in Win32 clients.
    hello = b'\x03' + u32(3) + u64(1) + b'\x01\x00' + bytes(16)
    for bad in (hello[:-1], b'\x02' + hello[1:], b'\x03' + u32(1) + hello[5:]):
        yield 'hello', [(b'H\x03', b'\0' + bad)]
    sql = b'select 7 as n from dual'
    meta = u32(1) + b'\x01N' + u32(0) + u32(0)
    a, b, ca, cb = (u64(2**32 + i) for i in range(2, 6))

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


def block_cases():
    hello = b'\x06' + u32(31) + u64(1) + b'\x01\0' + bytes(16)
    for bad in (hello[:-1], b'\x05' + hello[1:], b'\x06' + u32(15) + hello[5:],
                b'\x06' + u32(63) + hello[5:]):
        yield 'hello', [(b'H\x06', b'\0' + bad)]

    query, cursor, block = (u64(2**32 + i) for i in range(2, 5))
    meta = b'\x01' + u32(1) + b'\x01N' + u32(1) + b'\x01K' + u32(0)
    start = [(b'H\x06', b'\0' + hello),
             (request(b'P', 1, b'select :k as n from dual'), ok(1, query + meta))]
    number = b'\x01' + u64(7)
    execute = request(b'E', 2, query + u32(1) + number)
    for bad in (cursor, b'\x02' + cursor, b'\x01' + query, b'\x01' + u64(0)):
        yield 'cursor', start + [(execute, ok(2, bad))]
    start.append((execute, ok(2, b'\x01' + cursor)))
    prepare = request(b'P', 3, b'begin dbms_output.put_line(:s); dbms_output.get_line(:s,:n); end;')
    names = b'\x05' + u32(0) + u32(2) + b'\x01S\x01N'
    directions = b'\x03' + u32(32767) + b'\x02' + u32(0)
    meta = names + directions
    for bad in (u64(0), query, cursor):
        yield 'plan', start + [(prepare, ok(3, bad + meta))]
    for bad in (meta[:-1], meta + b'!', b'\x06' + meta[1:],
                names[:-1] + b'S' + directions, names + b'\x04' + directions[1:],
                names + directions[:-4] + u32(4000),
                b'\x05' + u32(1) + b'\x01N' + meta[5:]):
        yield 'meta', start + [(prepare, ok(3, block + bad))]
    start.append((prepare, ok(3, block + meta)))

    def text(value):
        return b'\x02' + u32(len(value)) + value

    args = block + u32(2) + b'\x03' + text(b'x') + u32(4) + b'\x02' + u32(4)
    header = b'\x03' + u32(2)
    zero = b'\x01' + u64(0)
    start.append((request(b'E', 4, args), ok(4, header + text(b'x') + zero)))
    execute = request(b'E', 5, args)
    first = header + text(b'new')
    valid = first + zero
    for bad in (b'\x01' + valid[1:], b'\x03' + u32(1) + text(b'new'),
                header + number + zero, header + text(b'12345') + zero,
                header + text(b'a\0b') + zero, header + text(b'\xed\xa0\x80') + zero,
                header + b'\x02' + u32(0xffffffff), first + b'\x03', first + text(b'1'),
                first + b'\x01' + u64(2**32), valid[:-1], valid + b'!'):
        yield 'bad-frame', start + [(execute, ok(5, bad))]
    for response in (ok(4, valid), b'\x01' + u64(5) + b'ORU-10028\0'):
        yield 'bad-frame', start + [(execute, response)]
    yield 'eof', start + [(execute, None)]
    yield 'oru', start + [(execute, b'\x01' + u64(5) + b'ORU-10028'),
                          (request(b'F', 6, cursor + u32(1)), ok(6, u32(1) + number)),
                          (request(b'R', 7, block), ok(7)), (request(b'R', 8, query), ok(8)),
                          (request(b'C', 9), ok(9))]


def text_cases():
    hello = b'\x06' + u32(31) + u64(1) + b'\x01\0' + bytes(16)
    plan, cursor = u64(2**32 + 1), u64(2**32 + 2)
    meta = b'\x01' + u32(2) + b'\x01V\x01N' + u32(2) + b'\x01S\x01K' + u32(16) + u32(0)
    sql = b'select cast(:s as varchar2(16)) as v,:k as n from dual'
    start = [(b'H\x06', b'\0' + hello), (request(b'P', 1, sql), ok(1, plan + meta))]
    number = b'\x01' + struct.pack('<q', -4294967297)
    args = plan + u32(2) + b'\x02' + u32(4) + 'ёж'.encode() + number
    execute = request(b'E', 2, args)
    for bad in (b'\x02' + cursor, b'\x01' + plan, b'\x01' + u64(0)):
        yield 'bad-frame', start + [(execute, ok(2, bad))]
    null = plan + u32(2) + b'\0' + number
    yield 'success', start + [
        (execute, ok(2, b'\x01' + cursor)), (request(b'X', 3, cursor), ok(3)),
        (request(b'E', 4, null), ok(4, b'\x01' + u64(7))),
        (request(b'E', 5, null), ok(5, b'\x01' + u64(8))),
        (request(b'R', 6, plan), ok(6)), (request(b'C', 7), ok(7))]


def write_cases():
    hello = b'\x06' + u32(31) + u64(1) + b'\x01\0' + bytes(16)
    start = [(b'H\x06', b'\0' + hello)]
    ddl = request(b'D', 1, b'create table t(id number, s varchar2(8), a number, b number)')
    for bad in (ok(1, b'!'), ok(2), b'\0', b'\x01' + u64(1)):
        yield 'bad-frame-ddl', start + [(ddl, bad)]
    start.append((ddl, ok(1)))
    plan = u64(2**32 + 1)
    prepare = request(b'P', 2, b'insert into t values (:i,:s,:a,:b)')
    params = u32(4) + b'\x01I\x01S\x01A\x01B'
    meta = b'\x02' + u32(0) + params
    for bad in (meta[:-1], meta + b'!', b'\x02' + u32(1) + b'\x01X' + params + u32(0)):
        yield 'meta', start + [(prepare, ok(2, plan + bad))]
    start.append((prepare, ok(2, plan + meta)))
    args = (plan + u32(4) + b'\x01' + struct.pack('<q', -4294967297)
            + b'\x02' + u32(4) + 'ёж'.encode() + b'\0\0')
    execute = request(b'E', 3, args)
    count = b'\x02' + u64(2**64-1)
    for bad in (b'', b'\x01' + u64(7), b'\x03' + u64(7), count[:-1], count + b'!'):
        yield 'bad-frame-dml', start + [(execute, ok(3, bad))]
    for bad in (ok(4, count), b'\x01' + u64(2) + b'DEADLOCK'):
        yield 'bad-frame-dml', start + [(execute, bad)]
    yield 'eof-dml', start + [(execute, None)]
    start.append((execute, ok(3, count)))
    commit = request(b'T', 4, b'commit')
    for bad in (ok(4, b'!'), ok(3), b'\0' + u32(4)):
        yield 'bad-frame-tx', start + [(commit, bad)]
    yield 'eof-tx', start + [(commit, None)]
    yield 'success', start + [(commit, ok(4)),
                              (request(b'E', 5, args), b'\x01' + u64(5) + b'DEADLOCK'),
                              (request(b'E', 6, args), b'\x01' + u64(6) + b'CANCELLED'),
                              (request(b'E', 7, args), ok(7, b'\x02' + u64(0))),
                              (request(b'R', 8, plan), ok(8)), (request(b'C', 9), ok(9))]


def exact_cases(version, extensions=None):
    def column(tag, nullable, precision, scale, size):
        return struct.pack('<4BI', tag, nullable, precision, scale, size)

    requested = 0x200 if extensions is None else extensions
    masks = {6: 31, 7: 63, 8: 127, 9: 255, 10: 511, 11: 511 | requested}

    def hello(v=version, mask=masks[version], session=2**32, port=256):
        return struct.pack('<BIQH16x', v, mask, session, port)

    handshake = b'H' + bytes([version]) + (u32(requested) if version == 11 else b'')
    for bad in (hello()[:-1], hello(version-1), hello(version-1, masks[version-1]),
                hello(session=0), hello(port=0)):
        yield 'hello', [(handshake, b'\0' + bad)]
    for mask in (*masks.values(), masks[version] & ~1, 1023, 1535, 2047, masks[version] | 2048):
        if mask != masks[version]:
            yield 'hello', [(handshake, b'\0' + hello(mask=mask))]
    yield 'bad-frame-hello', [(handshake, b'\0' + hello() + b'!')]
    yield 'rejected', [(handshake, b'\x01BAD_VERSION')]
    start = [(handshake, b'\0' + hello())]
    plan, cursor = u64(2**32 + 1), u64(2**32 + 2)
    insert = request(b'P', 1, b'insert into t values (:d)')
    meta = plan + b'\x02' + u32(0) + u32(1) + b'\x01D'
    steps = start + [(insert, ok(1, meta))]
    if version >= 9:
        date = struct.pack('<BH5B', 4, 2024, 2, 29, 23, 59, 59)
        for i, cell in enumerate((date, b'\0'), 2):
            steps.append((request(b'E', i, plan + u32(1) + cell), ok(i, b'\x02' + u64(1))))
    release = len(steps)
    yield 'date-input', steps + [(request(b'R', release, plan), ok(release)),
                                 (request(b'C', release + 1), ok(release + 1))]
    if version >= 10:
        def number(coefficient, scale):
            return b'\x05' + coefficient.to_bytes(16, 'little', signed=True) + struct.pack('<i', scale)

        high = number(10**38-1, -(2**31))
        low = number(1-10**38, 2**31-1)
        update = request(b'P', 1, b'update t set a=:a,b=:b,d=:d,c=:c where k=:k')
        meta = plan + b'\x03' + u32(0) + u32(5) + b'\x01A\x01B\x01D\x01C\x01K'
        tail = low + date + b'\0\x01' + struct.pack('<q', -1)
        delete = request(b'P', 5, b'delete from t where k=:k')
        deletion = plan + b'\x04' + u32(0) + u32(1) + b'\x01K'
        yield 'number-input', start + [
            (update, ok(1, meta)),
            (request(b'E', 2, plan + u32(5) + high + tail), b'\x01' + u64(2) + b'DECIMAL_PRECISION'),
            (request(b'E', 3, plan + u32(5) + b'\0' + tail), ok(3, b'\x02' + u64(1))),
            (request(b'R', 4, plan), ok(4)), (delete, ok(5, deletion)),
            (request(b'E', 6, plan + u32(1) + number(1, 0)), ok(6, b'\x02' + u64(0))),
            (request(b'R', 7, plan), ok(7)), (request(b'C', 8), ok(8))]
    prepare = request(b'P', 1, b'select 1 as n from dual')
    decimal = column(3, 1, 5, 3, 16)
    date = column(4, 2, 0, 0, 7)
    text = column(2, 0, 0, 0, 8)
    integer = column(1, 0, 19, 0, 8)
    names = u32(32) + b''.join(b'\x1e' + b'N'*28 + f'{i:02}'.encode() for i in range(32))
    maximum = plan + b'\x01' + names*2 + decimal*32
    assert len(maximum) == 2257
    steps = start + [(prepare, ok(1, maximum))]
    if version >= 10:
        execute = request(b'E', 2, plan + u32(32) + (high + low)*16)
        assert len(execute) == 693
        steps.append((execute, ok(2, b'\x01' + cursor)))
    release = len(steps)
    yield 'max', steps + [(request(b'R', release, plan), ok(release)),
                          (request(b'C', release + 1), ok(release + 1))]
    prefix = plan + b'\x01' + u32(4) + b'\x01D\x01T\x01S\x01I' + u32(1) + b'\x01P'
    schema = decimal + date + text + integer
    for bad in (ok(2, prefix + schema), ok(1, u64(0) + prefix[8:] + schema)):
        yield 'bad-frame-plan', start + [(prepare, bad)]
    for bad in (schema[:-1], schema + b'!', schema[:16], u32(0)*2 + u32(8) + u32(0),
                column(3, 1, 0, 0, 16) + schema[8:], column(3, 1, 39, 0, 16) + schema[8:],
                column(3, 1, 5, 6, 16) + schema[8:], column(3, 1, 5, 3, 15) + schema[8:],
                decimal + column(4, 3, 0, 0, 7) + schema[16:],
                decimal + column(4, 1, 0, 0, 8) + schema[16:],
                decimal + column(4, 1, 1, 0, 7) + schema[16:],
                schema[:16] + column(2, 0, 0, 0, 4001) + integer,
                schema[:24] + column(1, 0, 0, 0, 8), schema[:24] + column(5, 0, 19, 0, 8)):
        yield 'meta', start + [(prepare, ok(1, prefix + bad))]
    start.append((prepare, ok(1, prefix + schema)))
    execute = request(b'E', 2, plan + u32(1) + b'\x02' + u32(1) + b'a')
    for bad in (b'\x01' + plan, b'\x02' + cursor, b'\x01' + u64(0)):
        yield 'exec', start + [(execute, ok(2, bad))]
    start.append((execute, ok(2, b'\x01' + cursor)))
    fetch = request(b'F', 3, cursor + u32(2))
    d = b'\x03' + b'\xff'*16
    t = struct.pack('<BH5B', 4, 2024, 2, 29, 23, 59, 59)
    row = d + t + b'\x02' + u32(1) + b'a\x01' + struct.pack('<q', -7)
    for bad in (b'\0'*4, d[:16], d + t[:-1], d + t[:-1] + b'\x3c\0\0',
                d + struct.pack('<BH5B', 4, 1900, 2, 29, 0, 0, 0) + b'\0\0',
                b'\x03' + (100000).to_bytes(16, 'little') + bytes(3),
                b'\x03' + (2**127).to_bytes(16, 'little') + bytes(3),
                b'\x04' + d[1:] + bytes(3), d + bytes(4), row[:-1]):
        yield 'bad-frame', start + [(fetch, ok(3, u32(2) + row + bad))]
    rows = row + d + bytes(3)
    for bad in (ok(2, u32(2) + rows), ok(3, u32(3) + rows), ok(3, u32(2) + rows + b'!')):
        yield 'bad-frame', start + [(fetch, bad)]
    yield 'valid', start + [(fetch, ok(3, u32(2) + rows)),
                            (request(b'R', 4, plan), ok(4)), (request(b'C', 5), ok(5))]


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
            # A mismatched request ID or oversized reply can leave unread bytes.
            if not name.startswith('bad-frame'):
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
        names += ['v6-' + name for name, _ in block_cases()]
        names += ['text-' + name for name, _ in text_cases()]
        names += ['dml-' + name for name, _ in write_cases()]
        with subprocess.Popen(['wine', exe, *names], env=env, cwd=tmp) as child:
            try:
                for _, meta, rows in cases():
                    serve(listener, meta, rows)
                for name, steps in chain(shared_cases(), block_cases(), text_cases(), write_cases()):
                    serve_shared(listener, name, steps)
                assert child.wait(10) == 0
            finally:
                if child.poll() is None:
                    child.kill()

        exe = Path(tmp) / 'client-v7.exe'
        subprocess.run([CC, *FLAGS, SRC/'client-v7.c', SRC/'altora_client.c',
                        '-lws2_32', '-o', exe], check=True)
        profiles = [(v, None) for v in (7, 8, 9, 10, 11)]
        profiles.extend((11, mask) for mask in (0, 512, 1024, 1536))
        for version, extensions in profiles:
            tests = list(exact_cases(version, extensions))
            profile = str(version) if extensions is None else f'{version}/{extensions}'
            names = [name for name, _ in tests]
            with subprocess.Popen(['wine', exe, profile, *names], env=env, cwd=tmp) as child:
                try:
                    for name, steps in tests:
                        serve_shared(listener, name, steps)
                    assert child.wait(10) == 0
                finally:
                    if child.poll() is None:
                        child.kill()


if __name__ == '__main__':
    run()
