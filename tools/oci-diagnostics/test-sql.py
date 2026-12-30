"""End-to-end ALT-6 over real TCP. Synthetic fixtures only. Linux + Wine x86."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
import os
import re
import selectors
import shutil
import socket
import subprocess
import tempfile

from build import SRC, OUT, CC, FLAGS

SERVER = SRC.parents[1] / 'server' / 'altorad'


@contextmanager
def listening(command, interrupt=False):
    with subprocess.Popen([*command, '--port', '0'], stdout=subprocess.PIPE) as child:
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(child.stdout, selectors.EVENT_READ)
                if not selector.select(45):
                    raise RuntimeError('server startup timed out')
                match = re.fullmatch(rb'READY ([0-9]+)\r?\n', child.stdout.readline())
                assert match and 0 < int(match[1]) <= 65535, 'invalid listener'
                yield match[1].decode(), child
                assert interrupt or child.poll() is None, 'server exited unexpectedly'
        finally:
            child.terminate()
            try:
                child.wait(10)
            except subprocess.TimeoutExpired:
                child.kill()


def validate(lines, count, variant=False):
    expected = []
    for delta in (7, -3):
        expected += [f'RUN {delta}', 'ID,TOTAL' if variant else 'K,AMOUNT']
        rows = [(i, i * 10) for i in range(1, count + 1)]
        if variant:
            rows[-1] = (count, 31 - delta)
            rows.insert(2, (2, 20))
        else:
            rows[0] = (1, 10 + delta)
        for i in range(0, len(rows), 2):
            batch = rows[i:i+2]
            expected.append(f'BATCH {len(batch)}')
            expected.extend(f'{k},{v}' for k, v in batch)
    assert lines == expected + ['PASS SQL x86'], 'metadata, values, batches or re-execute'


def probe_peer(invoke):
    # Read complete requests so a clean close during the response is observable.
    with socket.socket() as listener, ThreadPoolExecutor(1) as worker:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        listener.settimeout(20)
        call = worker.submit(invoke, str(listener.getsockname()[1]), 'peer', test='sql-diagnostics')
        for body in (b'\x01PRIVATE_FIXTURE', b'\x01SYNTAX\x00PRIVATE_FIXTURE', b'\x02', None):
            with listener.accept()[0] as conn, conn.makefile('rb') as reader:
                conn.settimeout(5)
                assert reader.read(6) == b'\x02\0\0\0H\x02'
                conn.sendall(b'\x02\0\0\0\0\x02')
                n = int.from_bytes(reader.read(4), 'little')
                assert 1 < n < 100 and reader.read(n).startswith(b'P')
                if body:
                    conn.sendall(len(body).to_bytes(4, 'little') + body)
        call.result()


def check_diagnostics(trace, case):
    calls = re.findall(r'^CALL (?:OCIStmtPrepare|OCIDefineByPos|OCIStmtExecute) .*$', trace, re.M)
    if case == 'local':
        assert calls == [f'CALL {fn} session=0 stmt=1 exec=0 rows=0 rc=-1'
                         for fn in ('OCIStmtPrepare', 'OCIDefineByPos', 'OCIStmtExecute')]
        return

    def prepare(i, kind, obj, func, reason, shape=''):
        return (f'CALL OCIStmtPrepare session=1 stmt={i} exec=0 rows=0 kind={kind} obj={obj} '
                f'func={func} {shape}reason={reason} rc={-int(bool(reason))}')

    if case == 'peer':
        expected = [prepare(i, 1, 1, 0, reason) for i, reason in enumerate([20, 20, 17, 16], 1)]
    else:
        expected = [prepare(1, 1, 0, 0, 21), prepare(2, 1, 2, 0, 22), prepare(3, 1, 1, 0, 23),
                    prepare(4, 0, 0, 0, 3), prepare(5, 1, 1, 0, 0)]
        for pos, dtype, size, mode, reason, rc in [
            (1, 3, 4, 0, 5, -1), (2, 3, 4, 0, 6, -1), (1, 3, 4, 0, 7, -1),
            (1, 3, 4, 4294967295, 8, -1), (1, 65535, 4, 0, 9, -1),
            (1, 3, -1, 0, 10, -1), (1, 3, 4, 0, 11, -2), (1, 3, 4, 0, 0, 0),
        ]:
            expected.append(f'CALL OCIDefineByPos session=1 stmt=5 exec=0 rows=0 pos={pos} '
                            f'dtype={dtype} bytes={size} mode={mode} reason={reason} rc={rc}')
        for execution, iters, offset, mode, snap in [
            (1, 7, 19, 4294967295, 3), (2, 0, 0, 0, 1), (3, 0, 0, 0, 2),
            (4, 1, 0, 16, 0), (5, 0, 1, 16, 0), (6, 0, 0, 16, 1), (7, 0, 0, 16, 2),
            (8, 0, 0, 17, 0),
        ]:
            expected.append(f'CALL OCIStmtExecute session=1 stmt=5 exec={execution} rows=0 '
                            f'iters={iters} offset={offset} mode={mode} snap={snap} code=3 reason=3 rc=-1')
        expected.extend([
            'CALL OCIStmtExecute session=1 stmt=5 exec=9 rows=0 '
            'iters=0 offset=0 mode=16 snap=0 code=0 reason=0 rc=0',
            'CALL OCIStmtExecute session=1 stmt=5 exec=10 rows=0 rc=0',
            prepare(6, 1, 1, 1, 21), prepare(7, 2, 0, 0, 21),
            prepare(8, 3, 0, 2, 21, 'block=1 action=3 routine=0 binds=1 features=76 '),
            prepare(9, 1, 5, 0, 21), prepare(10, 1, 3, 0, 21), prepare(11, 1, 4, 3, 23),
            prepare(12, 0, 0, 0, 3), prepare(13, 0, 0, 0, 3),
            prepare(14, 3, 0, 15, 21, 'block=2 action=5 routine=3 binds=2 features=80 '),
        ])
    assert calls == expected, 'unsafe or incomplete diagnostics'


def run():
    with tempfile.TemporaryDirectory(prefix='Altora SQL ') as tmp:
        work = Path(tmp)
        dll = 'altora_oci_probe.dll'
        shutil.copyfile(OUT / dll, work / dll)
        for test in ['sql-check', 'sql-boundary', 'sql-metadata', 'sql-define', 'sql-number', 'sql-text', 'sql-marker', 'sql-diagnostics']:
            subprocess.run([CC, *FLAGS, '-municode', SRC / (test+'.c'), '-o',
                            work / (test+'.exe')], check=True)
        assert (work / 'sql-text.exe').read_bytes() == (OUT / 'sql-text.exe').read_bytes()
        assert (work / 'sql-check.exe').read_bytes() == (OUT / 'sql-check.exe').read_bytes()
        subprocess.run([CC, *FLAGS, SRC / 'sql-shape.c', SRC / 'sql-shape-test.c', '-o',
                        work / 'sql-shape-test.exe'], check=True)
        subprocess.run(['wine', work / 'sql-shape-test.exe'], check=True, cwd=work, timeout=30)
        subprocess.run([CC, *FLAGS, SRC / 'local-blocks-test.c', '-o',
                        work / 'local-blocks-test.exe'], check=True)
        subprocess.run(['wine', work / 'local-blocks-test.exe'], check=True, cwd=work, timeout=30)
        client = work / 'client-session.exe'
        subprocess.run([CC, *FLAGS, SRC/'client-session.c', SRC/'altora_client.c',
                        '-lws2_32', '-o', client], check=True)
        path = subprocess.check_output(['winepath', '-w', tmp], text=True).strip()

        def invoke(port, *args, test='sql-check'):
            env = dict(os.environ, ALTORA_OCI_TEST_PORT=port, ALTORA_OCI_LOCAL_ATTACH='1',
                       ALTORA_OCI_LOCAL_SESSION='1', ALTORA_OCI_PROBE_DIR=path)
            result = subprocess.run(['wine', work / (test+'.exe'), path+'\\'+dll, *args],
                                    stdout=subprocess.PIPE, text=True, cwd=work,
                                    env=env, timeout=90, check=True)
            log, = work.glob('p0-*.log')
            trace = log.read_text(encoding='ascii')
            log.unlink()
            assert not any(s in trace.lower() for s in [
                'private_fixture', 'select ', 'delta', '127.0.0.1', 'altora_p0', '8359291',
                ':user', 'sys_context', 'dbms_output', 'get_line',
            ])
            if test == 'sql-diagnostics':
                check_diagnostics(trace, args[0])
            if test == 'sql-marker':
                # Server execution failures retain their reason in both narrow and wide sessions.
                assert re.findall(r'^CALL OCIStmtExecute .* rc=-1$', trace, re.M) == [
                    f'CALL OCIStmtExecute session={session} stmt={stmt} exec=2 rows=0 '
                    'iters=0 offset=0 mode=0 snap=0 code=7 reason=33 rc=-1'
                    for session, stmt in [(1, 7), (2, 14)]
                ]
            if test == 'sql-boundary':
                # UTF-16LE after login. Odd lengths, invalid handles and modes are unclassified.
                shapes = re.findall(r'^CALL OCIStmtPrepare .* kind=(\d+) obj=(\d+) func=(\d+)', trace, re.M)
                empty, dual = ('0', '0', '0'), ('1', '1', '0')
                assert shapes == [empty, empty, empty, dual, dual, empty, dual]
            if '--offline' in args:
                assert trace.count('reason=14 rc=-1') == 2
            if test == 'sql-check' and '--offline' not in args:
                extra = 0 if args else 2
                assert len(re.findall(r'CALL OCIStmtPrepare .* rc=0$', trace, re.M)) == 1 + extra
                assert len(re.findall(r'CALL OCIStmtExecute .* rc=0$', trace, re.M)) == 2 + extra
                if not args:
                    assert re.findall(r'CALL OCIDefineByPos .*pos=(.) dtype=4 bytes=8 mode=0 reason=0 rc=0$',
                                      trace, re.M) == ['1', '2']
                    assert 'kind=1 obj=1 func=17 reason=0 rc=0' in trace
                assert 'rows=1 rc=100' in trace or 'rows=0 rc=100' in trace
            return result.stdout.splitlines()

        invoke('', 'local', test='sql-diagnostics')
        probe_peer(invoke)
        print('PASS SQL legacy trace, untrusted server replies and transport failures')
        # Hold a non-listening port to avoid a race with other test processes.
        with socket.socket() as unused:
            unused.bind(('127.0.0.1', 0))
            assert invoke(str(unused.getsockname()[1]), '--offline') == ['PASS offline']
        print('PASS SQL missing listener')
        server = SERVER / 'target' / 'release' / 'altorad'
        win = SERVER / 'target' / 'i686-pc-windows-gnu' / 'release' / 'altorad.exe'
        assert win.read_bytes() == (OUT / 'altorad.exe').read_bytes()
        # Drop a real connection after two rows; the next fetch must fail,
        # report zero rows, and never pretend to have reached a clean EOF.
        with listening([server], interrupt=True) as (port, child):
            env = dict(os.environ, ALTORA_OCI_TEST_PORT=port, ALTORA_OCI_LOCAL_ATTACH='1',
                       ALTORA_OCI_LOCAL_SESSION='1')
            env.pop('ALTORA_OCI_PROBE_DIR', None)
            with subprocess.Popen(['wine', work / 'sql-check.exe', path+'\\'+dll, '--disconnect'],
                                  env=env, cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  text=True) as caller:
                try:
                    with selectors.DefaultSelector() as selector:
                        selector.register(caller.stdout, selectors.EVENT_READ)
                        if not selector.select(30):
                            raise RuntimeError('no first batch')
                    assert [caller.stdout.readline().strip() for _ in range(6)] == [
                        'RUN 7', 'K,AMOUNT', 'BATCH 2', '1,17', '2,20', 'WAIT']
                    child.terminate()
                    child.wait(10)
                    output, _ = caller.communicate('X', timeout=20)
                    assert caller.returncode == 0 and 'PASS disconnect' in output
                    print('PASS SQL disconnect after first batch')
                finally:
                    if caller.poll() is None:
                        caller.kill()
        for command in ([server], ['wine', win]):
            with listening(command) as (port, _):
                subprocess.run(['wine', client], env=dict(os.environ, ALTORA_OCI_TEST_PORT=port),
                               cwd=work, timeout=30, check=True)
                invoke(port, 'server', test='sql-diagnostics')
                assert invoke(port, test='sql-marker') == ['PASS SQL marker x86']
                print('PASS SQL marker x86 ->', command[-1].name, 'Prepare error and statement correlation')
                validate(invoke(port), 5)
                invoke(port, test='sql-boundary')
                assert invoke(port, test='sql-metadata') == ['PASS SQL metadata']
                for fixture, count in [('ALT-6-window.sql', 5), ('ALT-6-window-201.sql', 201)]:
                    sql = (SRC / fixture).read_text(encoding='ascii')
                    for delta in ('7', '-3'):
                        (work / fixture).write_text(sql.replace('&delta', delta), encoding='ascii')
                        assert invoke(port, fixture, str(count), delta, test='sql-define') == ['PASS SQL define x86']
                print('PASS SQL define x86 ->', command[-1].name, 'shared handle variable, 5/201 rows, repeat, ownership')
                assert invoke(port, test='sql-text') == ['PASS SQL text x86']
                print('PASS SQL text x86 ->', command[-1].name, 'CP1251, UTF-16, NULL, USER and V$VERSION')
                assert invoke(port, test='sql-number') == ['PASS SQL NUMBER x86']
                print('PASS SQL NUMBER x86 ->', command[-1].name, 'formats, int64 limits, overflow, UTF-16')
                for variant in (False, True):
                    count = 201 if not variant else 38
                    if variant:
                        branches = [f'select {count} as id, 31 - :delta as total from dual']
                        branches += [f'select {i}, {i*10} from dual' for i in range(count-1, 0, -1)]
                        branches.append('select 2, 20 from dual')
                    else:
                        branches = ['select 1 as k, :delta + 10 as amount from dual']
                        branches += [f'select {i}, {i*10} from dual' for i in range(2, count+1)]
                    (work / 'case.sql').write_text(' union all '.join(branches)+' order by 1')
                    validate(invoke(port, 'case.sql'), count, variant)
                print('PASS SQL x86 ->', command[-1].name, '5/201/39 rows, bind by name/position, repeat, EOF')


if __name__ == '__main__':
    run()
