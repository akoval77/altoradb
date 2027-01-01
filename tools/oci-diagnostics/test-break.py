"""Addressed cancellation through the x86 DLL. Synthetic loopback peers only."""
import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import re
import select
import shutil
import socket
from struct import pack
import subprocess
import tempfile

from break_deadline import BreakDeadline, measure_client
from build import CC, FLAGS, OUT, SRC, link_probe
from session_peer import A, FIRST, META, Peer, SECOND, SQL, cursor, frame, u32, u64


def listener():
    sock = socket.socket()
    sock.bind(('127.0.0.1', 0))
    sock.listen()
    sock.settimeout(20)
    return sock


@contextmanager
def session(main, control, child, number, timer=None, protocol=6):
    identity = u64(2**44 + number)
    secret = b'CONTROL_FIXTURE' + bytes([number])
    port = pack('<H', control.getsockname()[1])
    with main.accept()[0] as conn, conn.makefile('rb') as reader:
        conn.settimeout(7)
        assert reader.read(6) == frame(b'H' + bytes([protocol]))
        mask = 63 if protocol == 7 else 31
        conn.sendall(frame(bytes([0, protocol]) + u32(mask) + identity + port + secret))
        peer = Peer(conn, reader)
        meta = META[:-4] + pack('<4BI', 1, 0, 19, 0, 8) if protocol == 7 else META
        peer.rpc(b'P' + SQL, A + meta)

        def execute(delay=0):
            peer.read(b'E' + A + u32(0))
            if delay:
                timer.mark('e_read')
                ready = bool(select.select([conn], [], [], delay)[0])
                timer.mark('delay_done', ready)
                assert not ready, 'early E timeout'
            child.stdin.write(b'!')
            child.stdin.flush()

        @contextmanager
        def interrupt():
            with control.accept()[0] as sock, sock.makefile('rb') as stream:
                sock.settimeout(5)
                expected = frame(b'K' + u64(peer.number) + identity + secret)
                assert stream.read(len(expected)) == expected, 'incorrect cancellation address'
                channel = Peer(sock, stream)
                channel.number = peer.number
                yield channel
                try:
                    assert stream.read(1) == b'', 'K replay'
                except ConnectionResetError:
                    pass  # An invalid K reply may be discarded unread.

        yield peer, execute, interrupt
        if timer is None:
            assert reader.read(1) == b'', 'unexpected replay or disconnect traffic'
        else:
            timer.check_eof(reader)


def send_barrier(work, main, env):
    exe = work / 'client-break.exe'
    subprocess.run([CC, *FLAGS, SRC / 'client-break.c', '-lws2_32', '-o', exe], check=True)
    with listener() as control, subprocess.Popen(['wine', exe], cwd=work, env=env) as child:
        try:
            with session(main, control, child, 3) as (peer, _, interrupt):
                peer.read(b'E' + A + u32(0))
                with interrupt() as k:
                    k.reply()
                peer.reply(b'CANCELLED', 1)
                peer.finish(A)
            with session(main, control, child, 4) as (peer, _, _):
                partial = frame(b'E' + u64(2) + A + u32(0))[:-1]
                assert peer.reader.read(len(partial)) == partial
            assert child.wait(10) == 0
            assert not select.select([control, main], [], [], 0)[0], 'K after a partial E'
        finally:
            if child.poll() is None:
                child.kill()


def exercise(main, child, protocol=6):
    with listener() as first, listener() as second:
        with session(main, first, child, 1, protocol=protocol) as (peer, execute, interrupt):
            execute()
            with interrupt() as k:
                k.reply(b'NO_REQUEST', 1)
            with interrupt() as k:
                k.reply(offset=-1)
            with interrupt() as k:
                k.reply(status=2)
            with interrupt() as k:
                k.reply(b'x')
            with interrupt() as k:
                k.conn.sendall(frame(b'\0'))
            with interrupt() as k:
                k.conn.shutdown(socket.SHUT_WR)
            with interrupt() as k:
                k.reply()
            peer.reply(b'CANCELLED', 1)
            execute()
            with interrupt() as delayed:
                peer.reply(cursor(FIRST))
                execute()
                delayed.reply()
            with interrupt() as k:
                k.reply()
            peer.reply(cursor(SECOND))
            peer.finish(A)

        # Reuse the same service and E numbers with a new port, session and secret.
        with BreakDeadline() as timer, session(main, second, child, 2, timer, protocol) as (peer, execute, interrupt):
            execute()
            with interrupt() as k:
                k.reply()
            peer.reply(b'CANCELLED', 1)
            peer.rpc(b'E' + A + u32(0), cursor(FIRST))
            timer.start()
            execute(delay=6)
            with interrupt() as k:
                k.reply()
            timer.mark('k_done')
            timer.fragments(peer.conn, frame(b'\0' + u64(peer.number) + cursor(SECOND)))
        assert not select.select([main, first, second], [], [], 0)[0], 'unexpected connection'


PASSED = b'PASS SQL addressed break x86'


def run(timing=False, protocol=6):
    with tempfile.TemporaryDirectory(prefix='Altora Break ') as tmp, listener() as main:
        work = Path(tmp)
        dll = 'altora_oci_probe.dll'
        if timing:
            # MinGW thread-local storage can otherwise import libwinpthread-1.dll.
            link_probe(work / dll, SRC / 'client-timing.c', extra_flags=('-static',))
        else:
            shutil.copyfile(OUT / dll, work / dll)
        exe = work / 'sql-break.exe'
        subprocess.run([CC, *FLAGS, '-municode', SRC / 'sql-break.c', '-o', exe], check=True)
        path = subprocess.check_output(['winepath', '-w', tmp], text=True).strip()
        env = dict(os.environ, ALTORA_OCI_TEST_PORT=str(main.getsockname()[1]),
                   ALTORA_OCI_LOCAL_ATTACH='1', ALTORA_OCI_LOCAL_SESSION='1', ALTORA_OCI_PROBE_DIR=path)
        env.pop('ALTORA_OCI_PROTOCOL', None)
        env.pop('ALTORA_OCI_EXTENSIONS', None)
        if protocol == 6:
            send_barrier(work, main, env)
        env['ALTORA_OCI_PROTOCOL'] = str(protocol)
        with subprocess.Popen(['wine', exe, path+'\\'+dll], cwd=work, env=env,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
            try:
                if timing:
                    measure_client(lambda m, c: exercise(m, c, protocol), main, child, PASSED)
                else:
                    exercise(main, child, protocol)
                    output, _ = child.communicate(timeout=10)
                    assert not child.returncode and output.splitlines() == [PASSED]
            finally:
                if child.poll() is None:
                    child.kill()
        log, = work.glob('p0-*.log')
        trace = log.read_text(encoding='ascii')
        calls = [line for line in trace.splitlines() if 'OCIBreak' in line]
        assert calls and all(re.fullmatch(r'CALL OCIBreak rc=(?:0|-1|-2)', line) for line in calls)
        assert 'CONTROL_FIXTURE' not in trace and '127.0.0.1' not in trace
        assert all(str(2**44 + n) not in trace for n in (1, 2))
        print(PASSED.decode('ascii'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--client-timing', action='store_true')
    parser.add_argument('--protocol', type=int, choices=(6, 7), default=6)
    args = parser.parse_args()
    run(args.client_timing, args.protocol)
