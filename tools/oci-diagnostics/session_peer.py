"""A scripted v6 peer for the public OCI x86 tests, including blocking replies."""
from contextlib import contextmanager
import select
import socket
from struct import pack


def u32(n):
    return pack('<I', n)


def u64(n):
    return pack('<Q', n)


SQL = b'select 7 as n from dual'
SUM = b'select :x + :y as n from dual'
META = b'\x01' + u32(1) + b'\x01N' + u32(0) + u32(0)
BINDS = b'\x01' + u32(1) + b'\x01N' + u32(2) + b'\x01X\x01Y' + u32(0)
A, B, FIRST, SECOND = (u64(2**32 + k) for k in range(1, 5))


def cursor(ident):
    return b'\x01' + ident


def number(n):
    return b'\x01' + u64(n)


def row(n):
    return u32(1) + number(n)


def frame(body):
    return u32(len(body)) + body


class Peer:
    def __init__(self, conn, reader):
        self.conn, self.reader = conn, reader
        self.number = 0

    def read(self, command):
        self.number += 1
        expected = frame(command[:1] + u64(self.number) + command[1:])
        assert self.reader.read(len(expected)) == expected, (self.number, command[:1])

    def reply(self, data=b'', status=0, offset=0):
        self.conn.sendall(frame(bytes([status]) + u64(self.number + offset) + data))

    def rpc(self, command, data=b'', status=0):
        self.read(command)
        self.reply(data, status)

    def finish(self, plan):
        self.rpc(b'R' + plan)
        self.rpc(b'C')


@contextmanager
def connect(listener, wrong_id=False, control=None, generation=1, protocol=6):
    with listener.accept()[0] as conn, conn.makefile('rb') as reader:
        conn.settimeout(5)
        assert reader.read(6) == frame(b'H' + bytes([protocol]))
        port = control.getsockname()[1] if control else 1
        conn.sendall(frame(bytes([0, protocol]) + u32(63 if protocol == 7 else 31) + u64(generation) + pack('<H', port)
                           + bytes([generation if control else 0]) * 16))
        yield Peer(conn, reader)
        try:
            assert reader.read(1) == b'', 'unexpected command after close'
        except ConnectionResetError:
            # A bad ID makes the client close before reading the rest of that reply.
            if not wrong_id:
                raise


def diagnostics(listener, child):
    prepare = b'Pselect 1 as PRIVATE_FIXTURE from dual'
    with connect(listener) as peer:
        peer.rpc(prepare, b'PRIVATE_FIXTURE', 1)
        peer.rpc(prepare, b'SYNTAX\0PRIVATE_FIXTURE', 1)
    with connect(listener) as peer:
        peer.rpc(prepare, status=2)
    with connect(listener) as peer:
        peer.read(prepare)
        peer.conn.shutdown(socket.SHUT_WR)


def metadata7(listener, child):
    query = b'Pselect cast(1 as number(5,2)) as n from dual'
    prefix = b'\x01' + u32(1) + b'\x01N' + u32(0)

    def meta(nullable=1, precision=5, scale=2):
        return prefix + pack('<4BI', 3, nullable, precision, scale, 16)

    def describe():
        with connect(listener, protocol=7) as temp:
            temp.rpc(query, A + meta())
            temp.finish(A)

    describe()
    with connect(listener, protocol=7) as peer:
        for i, changed in enumerate((meta(scale=3), meta(nullable=2), meta(precision=6))):
            if i:
                describe()
            plan = u64(100 + i)
            peer.rpc(query, plan + changed)
            peer.rpc(b'R' + plan)
        peer.rpc(b'C')


def metadata(listener, child):
    def describe():
        with connect(listener) as temp:
            temp.rpc(b'P' + SUM, A + BINDS)
            temp.finish(A)

    describe()
    with connect(listener) as peer:
        for i, meta in enumerate((BINDS.replace(b'N', b'M'), BINDS[:-4] + u32(8),
                                  BINDS.replace(b'X\x01Y', b'Y\x01X'))):
            if i:
                describe()
            plan = u64(100 + i)
            peer.rpc(b'P' + SUM, plan + meta)
            peer.rpc(b'R' + plan)
        describe()
        peer.rpc(b'P' + SUM, b'STATEMENT_LIMIT', 1)
        describe()
        peer.rpc(b'P' + SUM, B + BINDS)
        peer.rpc(b'E' + B + u32(2) + number(3) + number(4), cursor(FIRST))
        peer.rpc(b'F' + FIRST + u32(1), row(7))
        peer.rpc(b'X' + FIRST)
        peer.rpc(b'E' + B + u32(2) + number(5) + number(4), cursor(SECOND))
        peer.rpc(b'F' + SECOND + u32(1), row(9))
        peer.finish(B)


def blockwire(listener, child):
    prepare = b'Pbegin sys.dbms_output.get_line(:s,:rc); end;'
    get = b'\x05' + u32(0) + u32(2) + b'\x01S\x02RC\x02' + u32(32767) + b'\x02' + u32(0)
    out = u32(2) + b'\x02' + u32(16) + b'\x02' + u32(4)
    result = b'\x03' + u32(2) + b'\x02'
    ok = result + u32(2) + b'ok' + number(0)

    def describe():
        with connect(listener) as temp:
            temp.rpc(prepare, A + get)
            temp.finish(A)

    describe()
    with connect(listener) as login:
        for i, meta in enumerate((META, get.replace(b'S', b'T'), get[:-5] + b'\x03' + u32(0),
                                  get[:-5] + b'\x02' + u32(32767), get)):
            if i:
                describe()
            plan = u64(100 + i)
            login.rpc(prepare, plan + meta)
            if meta == get:
                login.rpc(b'E' + plan + out, ok)
            login.rpc(b'R' + plan)
        login.rpc(b'C')

    # The first answer is valid UTF-8 but cannot be published in Windows-1251.
    emoji = '🌍'.encode()
    for i, data in enumerate((result + u32(len(emoji)) + emoji + number(0),
                              result + u32(1) + b'\xff' + number(0),
                              ok[:-1], b'\x01' + ok[1:], ok, ok[:-9] + number(1 << 31), None)):
        with connect(listener, wrong_id=i == 4) as login:
            login.rpc(prepare, A + get)
            login.read(b'E' + A + out)
            if data is None:
                login.conn.shutdown(socket.SHUT_WR)
            else:
                login.reply(data, offset=-1 if i == 4 else 0)
            # connect() requires EOF without replay, release or another RPC.


def broken(listener, child):
    with connect(listener) as live:
        live.rpc(b'P' + SQL, A + META)
        for i in range(5):
            with connect(listener, wrong_id=i>=3) as peer:
                peer.rpc(b'P' + SQL, A + META)
                peer.rpc(b'P' + SQL, B + META)
                peer.rpc(b'E' + B + u32(0), cursor(SECOND))
                if i == 0:
                    peer.read(b'E' + A + u32(0))
                elif i == 2:
                    peer.read(b'R' + A)
                else:
                    peer.rpc(b'E' + A + u32(0), cursor(FIRST))
                    peer.rpc(b'F' + FIRST + u32(1), row(7))
                    peer.read(b'F' + FIRST + u32(1))
                if i < 3:
                    peer.conn.shutdown(socket.SHUT_WR)
                elif i == 3:
                    peer.reply(row(8), offset=-1)
                else:
                    peer.reply(b'NO_CURSOR', 1, offset=-1)
            live.read(b'E' + A + u32(0))
            assert not select.select([listener], [], [], 0)[0], 'unexpected reconnect'
            live.reply(cursor(u64(90 + i)))
        with connect(listener) as peer:
            peer.rpc(b'P' + SQL, A + META)
            peer.rpc(b'E' + A + u32(0), cursor(FIRST))
            peer.finish(A)
        live.finish(A)


def signal(child):
    child.stdin.write('!')
    child.stdin.flush()


def parallel(listener, child):
    with connect(listener) as peer:
        peer.rpc(b'P' + SQL, B + META)
        with connect(listener) as live:
            live.rpc(b'P' + SQL, A + META)
            for i, (command, data) in enumerate([
                (b'P' + SQL, A + META), (b'E' + A + u32(0), cursor(FIRST)),
                (b'F' + FIRST + u32(1), row(7)), (b'R' + A, b''),
            ]):
                peer.read(command)
                signal(child)
                live.rpc(b'E' + A + u32(0), cursor(u64(80 + i)))
                assert not select.select([peer.conn], [], [], 0)[0], 'overlapping RPCs'
                peer.reply(data)
                peer.rpc(b'E' + B + u32(0), cursor(u64(90 + i)))
            peer.finish(B)
            live.finish(A)
    for _ in range(2):
        with connect(listener) as peer:
            peer.rpc(b'P' + SQL, A + META)
            peer.read(b'R' + A)
            signal(child)
            assert select.select([child.stdout], [], [], 4)[0]
            assert child.stdout.readline().strip() == 'RELEASED'
            assert not select.select([peer.conn], [], [], 0)[0], 'early disconnect'
            peer.reply()
            peer.rpc(b'C')

    writes(listener, child)


UPDATE = b'Pupdate app.t set n=:v where id=:k'
UPDATE_META = A + b'\x03' + u32(0) + u32(2) + b'\x01V\x01K'
WRITE = b'E' + A + u32(2) + number(9) + number(7)
AFFECTED = b'\x02' + u64(1)


@contextmanager
def writer(listener, control, generation):
    # With two active services OCIStmtPrepare describes on a temporary channel.
    with connect(listener) as temp:
        temp.rpc(UPDATE, UPDATE_META)
        temp.finish(A)
    with connect(listener, control=control, generation=generation) as peer:
        peer.rpc(UPDATE, UPDATE_META)
        peer.read(WRITE)
        yield peer


@contextmanager
def interrupt(control, peer, generation):
    with control.accept()[0] as conn, conn.makefile('rb') as reader:
        conn.settimeout(5)
        channel = Peer(conn, reader)
        channel.number = peer.number - 1
        channel.read(b'K' + u64(generation) + bytes([generation]) * 16)
        yield channel
        assert reader.read(1) == b'', 'K replay'


def read_live(child, live, *silent):
    result = u64(80 + live.number)
    live.rpc(b'E' + B + u32(0), cursor(result))
    live.rpc(b'F' + result + u32(1), row(7))
    assert select.select([child.stdout], [], [], 4)[0]
    assert child.stdout.readline().strip() == 'READ'
    assert not select.select(silent, [], [], 0)[0], 'overlap, replay or unexpected connection'
    # Do not let the caller start the next explicit login before this check.
    signal(child)


@contextmanager
def reader_and_control(listener):
    with socket.socket() as control, connect(listener) as live:
        control.bind(('127.0.0.1', 0))
        control.listen()
        control.settimeout(5)
        live.rpc(b'P' + SQL, B + META)
        yield live, control
        live.finish(B)
        assert not select.select([control], [], [], 0)[0], 'unexpected K'


def writes(listener, child):
    ddl = b'Dcreate table app.t2(id number primary key)'
    cases = [(ddl, None), (b'Tcommit', None), (b'Tcommit', None),
             (b'Trollback to missing', 'reject'), (b'Tcommit', 'eof'), (b'Tcommit', 'eof'),
             (b'Tcommit', 'echo'), (b'Tcommit', 'echo'), (ddl, 'eof')]
    with reader_and_control(listener) as (live, control):
        for generation, (command, fault) in enumerate(cases, 2):
            with writer(listener, control, generation) as peer:
                peer.reply(AFFECTED)
                peer.read(command)
                signal(child)
                read_live(child, live, listener, control, peer.conn)
                if fault == 'eof':
                    peer.conn.shutdown(socket.SHUT_WR)
                elif fault == 'echo':
                    peer.reply(offset=-1)
                else:
                    if fault == 'reject':
                        peer.reply(b'NO_SAVEPOINT', 1)
                    else:
                        peer.reply()
                    peer.rpc(WRITE, AFFECTED)
                    peer.rpc(b'Trollback')
                read_live(child, live, listener, control)
                if fault not in ('eof', 'echo'):
                    peer.finish(A)

        for generation, late in ((20, True), (21, False)):
            with writer(listener, control, generation) as peer:
                signal(child)
                with interrupt(control, peer, generation) as k:
                    signal(child)
                    read_live(child, live, listener, control, peer.conn)
                    if late:
                        peer.reply(AFFECTED)
                        peer.rpc(b'Trollback')
                        read_live(child, live, listener, control, peer.conn)
                    k.reply()
                if not late:
                    peer.reply(b'CANCELLED', 1)
                    peer.rpc(b'Trollback')
                peer.finish(A)
            read_live(child, live, listener, control)


def send_barrier(listener, child):
    with reader_and_control(listener) as (live, control):
        for generation, fail in ((30, False), (31, True)):
            with writer(listener, control, generation) as peer:
                # All of E reached the peer. OCIBreak still needs the local
                # send result before it can use a separate control socket.
                signal(child)
                read_live(child, live, listener, control, peer.conn)
                if not fail:
                    with interrupt(control, peer, generation) as k:
                        k.reply()
                    peer.reply(b'CANCELLED', 1)
                    peer.finish(A)


def probe_peer(invoke):
    for case in (diagnostics, metadata, metadata7, broken, parallel, send_barrier, blockwire):
        with socket.socket() as listener:
            listener.bind(('127.0.0.1', 0))
            listener.listen()
            listener.settimeout(20)
            test, arg = ('sql-diagnostics', 'peer') if case == diagnostics else ('sql-session', case.__name__)
            lines = invoke(str(listener.getsockname()[1]), arg, test=test,
                           interact=lambda child: case(listener, child), protocol='7' if case == metadata7 else None)
            assert not select.select([listener], [], [], 0)[0], 'unexpected connection'
            if test == 'sql-session':
                assert lines == ['PASS SQL shared login x86']
