"""End-to-end ALT-6 over real TCP. Synthetic fixtures only. Linux + Wine x86."""
from pathlib import Path
import os
import re
import selectors
import shutil
import socket
import subprocess
import tempfile

from build import SRC, OUT, CC, FLAGS, link_probe
from sql_server import listening
from session_peer import Peer, connect, frame, number, probe_peer, u32, u64

SERVER = SRC.parents[1] / 'server' / 'altorad'


def seed_table(port):
    # Use v4 autocommit to give both x86 clients a real nullable NUMBER.
    with socket.create_connection(('127.0.0.1', int(port)), 5) as conn, conn.makefile('rb') as reader:
        def call(command, number=None, payload=b''):
            rid = b'' if number is None else u64(number)
            conn.sendall(frame(command + rid + payload))
            size = int.from_bytes(reader.read(4), 'little')
            assert 1 <= size <= 128
            reply = reader.read(size)
            assert len(reply) == size and reply.startswith(b'\0' + rid)
            return reply[1+len(rid):]

        assert call(b'H\x04').startswith(b'\x04' + u32(7))
        assert call(b'D', 1, b'create table t_check (id number primary key, v$col number)') == b''
        plan = call(b'P', 2, b'insert into t_check values (1, null)')
        assert plan[8:] == b'\x02' + u32(0) + u32(0)
        assert call(b'E', 3, plan[:8] + u32(0)) == b'\x02' + u64(1)
        assert call(b'C', 4) == b''


def check_typed(command, invoke):
    with listening(command, storage=('--typed-memory',)) as (port, _):
        for protocol in (None, '7'):
            assert invoke(port, 'wrong-profile', test='sql-session', protocol=protocol) == [
                'PASS SQL shared login x86']
        with socket.create_connection(('127.0.0.1', int(port)), 10) as conn, conn.makefile('rb') as reader:
            seq = 0

            def call(op, payload=b''):
                nonlocal seq
                seq += 1
                rid = b'' if op == b'H' else u64(seq - 1)
                conn.sendall(frame(op + rid + payload))
                size = int.from_bytes(reader.read(4), 'little')
                assert 1 <= size <= 128, 'H8 seed frame length'
                data = reader.read(size)
                assert len(data) == size and data.startswith(b'\0' + rid), 'H8 seed response'
                return data[1+len(rid):]

            hello = call(b'H', b'\x08')
            assert len(hello) == 31 and hello[:5] == b'\x08' + u32(127)
            assert any(hello[5:13]) and any(hello[13:15])
            assert call(b'D', b'create table ledger(id number primary key, amount number(5,2), d date)') == b''
            for i in range(1, 11):
                cells = ("cast(-12.305 as number(5,2)),to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')"
                         if i < 10 else 'null,null')
                plan = call(b'P', f'insert into ledger values({i},{cells})'.encode('ascii'))
                assert any(plan[:8]) and plan[8:] == b'\x02' + u32(0) + u32(0)
                assert call(b'E', plan[:8] + u32(0)) == b'\x02' + u64(1)
                assert call(b'R', plan[:8]) == b''

            def commit_after_open(child):
                with selectors.DefaultSelector() as selector:
                    selector.register(child.stdout, selectors.EVENT_READ)
                    assert selector.select(45), 'timeout before H8 snapshot'
                    assert child.stdout.readline() == 'SNAPSHOT\n', 'missing H8 snapshot'
                assert call(b'T', b'commit') == b''
                child.stdin.write('C')
                child.stdin.flush()

            assert invoke(port, 'snapshot', test='sql-v8', protocol='8',
                          interact=commit_after_open) == ['PASS SQL typed table x86']
            assert call(b'C') == b''
        assert invoke(port, 'legacy', test='sql-v9', protocol='8') == ['PASS SQL DATE binds x86']
        assert invoke(port, test='sql-v9', protocol='9') == ['PASS SQL DATE binds x86']
        for protocol in ('8', '9'):
            assert invoke(port, 'legacy', test='sql-v10', protocol=protocol) == ['PASS SQL decimal binds x86']
        for protocol in ('10', '11'):
            assert invoke(port, test='sql-v10', protocol=protocol) == ['PASS SQL decimal binds x86']
        expected = ['PASS SQL DATE and NUMBER predicates x86']
        for protocol in ('8', '9', '10'):
            assert invoke(port, 'legacy', test='sql-v11', protocol=protocol) == expected
        for mask, args in [(None, ()), ('0', ('legacy',)), ('512', ()),
                           ('1024', ('numbers',)), ('1536', ('both',))]:
            assert invoke(port, *args, test='sql-v11', protocol='11', extensions=mask) == expected
        print('PASS v11 OCI x86 ->', command[-1].name, 'DATE and NUMBER filters, NULL, retry, snapshot and rollback')
        print('PASS v10 OCI x86 ->', command[-1].name, 'decimal binds, NULL, retry and prior profiles')
        print('PASS v9 OCI x86 ->', command[-1].name, 'DATE binds, NULL, retry, rollback and v8 isolation')
        print('PASS v8 OCI x86 ->', command[-1].name, 'typed table, snapshot, metadata, NULL, batches and retry')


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


def check_diagnostics(trace, case):
    calls = re.findall(r'^CALL (?:OCIStmtPrepare|OCIDefineByPos|OCIStmtExecute) .*$', trace, re.M)
    if case == 'local':
        assert calls == [f'CALL {fn} session=0 stmt=1 exec=0 rows=0 rc=-1'
                         for fn in ('OCIStmtPrepare', 'OCIDefineByPos', 'OCIStmtExecute')]
        return

    def prepare(i, kind, obj, func, reason, shape='', session=1):
        return (f'CALL OCIStmtPrepare session={session} stmt={i} exec=0 rows=0 kind={kind} obj={obj} '
                f'func={func} {shape}reason={reason} rc={-int(bool(reason))}')

    if case == 'peer':
        expected = [prepare(i, 1, 1, 0, reason, session=session)
                    for i, (session, reason) in enumerate([(1, 20), (1, 17), (2, 17), (3, 16)], 1)]
    else:
        expected = [prepare(1, 1, 0, 0, 21), prepare(2, 1, 2, 0, 21), prepare(3, 1, 1, 0, 23),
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
            prepare(9, 1, 5, 0, 21), prepare(10, 1, 3, 0, 21), prepare(11, 1, 4, 3, 61),
            prepare(12, 0, 0, 0, 3), prepare(13, 0, 0, 0, 3),
            prepare(14, 3, 0, 15, 21, 'block=2 action=5 routine=3 binds=2 features=80 '),
        ])
    assert calls == expected, 'unsafe or incomplete diagnostics'


def check_date_binds(invoke):
    # The DLL must reject malformed OCI buffers before issuing E. Only the
    # corrected value may arrive, on the same plan and with no request gap.
    def dates(child):
        with listener.accept()[0] as conn, conn.makefile('rb') as reader:
            conn.settimeout(5)
            assert reader.read(6) == frame(b'H\x09')
            conn.sendall(frame(b'\0\x09' + u32(255) + u64(1) + b'\x01\0' + bytes(16)))
            peer = Peer(conn, reader)
            plan = u64(47)
            prepare = b'Pinsert into events values (:id,:stamp)'
            description = plan + b'\x02' + u32(0) + u32(2) + b'\x02ID\x05STAMP'
            peer.rpc(prepare, description)
            stamp = bytes([4, 0xd0, 7, 2, 29, 12, 34, 56])
            execute = b'E' + plan + u32(2) + number(1) + stamp
            peer.rpc(execute, b'\x02' + u64(1))
            peer.finish(plan)

    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        listener.settimeout(20)
        assert invoke(str(listener.getsockname()[1]), 'peer', test='sql-v9', protocol='9',
                      interact=dates) == ['PASS SQL DATE binds x86']


def check_number_filter(invoke):
    def decimal(coefficient, scale):
        return b'\x05' + coefficient.to_bytes(16, 'little', signed=True) + u32(scale)

    def verify(child):
        with listener.accept()[0] as conn, conn.makefile('rb') as reader:
            conn.settimeout(5)
            assert reader.read(10) == frame(b'H\x0b' + u32(1024))
            conn.sendall(frame(b'\0\x0b' + u32(1535) + u64(1) + b'\x01\0' + bytes(16)))
            peer = Peer(conn, reader)
            plan = u64(47)
            peer.rpc(b'Pdelete from measures where qty >= :cutoff',
                     plan + b'\x04' + u32(0) + u32(1) + b'\x06CUTOFF')
            # Each local failure leaves the next request ID available.
            for cell, rows in [(b'\0', 0), (decimal(1249, 3), 2), (b'\0', 0), (decimal(-125, 2), 4)]:
                peer.rpc(b'E' + plan + u32(1) + cell, b'\x02' + u64(rows))
            peer.finish(plan)

    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        listener.settimeout(20)
        assert invoke(str(listener.getsockname()[1]), 'peer', test='sql-v11', protocol='11',
                      extensions='1024', interact=verify) == ['PASS SQL DATE and NUMBER predicates x86']


def check_affected(invoke):
    def overflow(child):
        plan = u64(47)
        with connect(listener) as peer:
            peer.rpc(b'Pinsert into t values (:id,:v)',
                     plan + b'\x02' + u32(0) + u32(2) + b'\x02ID\x01V')
            execute = b'E' + plan + u32(2) + number(7) + b'\x02' + u32(1) + b'x'
            # Invalid final bind and invalid modes send no E. The overflowing
            # count has already been applied and must never trigger a retry.
            for n in (2**32 - 1, 2**32):
                peer.rpc(execute, b'\x02' + u64(n))
            peer.rpc(b'Trollback')
            peer.finish(plan)

    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        listener.settimeout(20)
        assert invoke(str(listener.getsockname()[1]), 'peer', test='sql-trans',
                      interact=overflow) == ['PASS SQL transactions x86']


def run():
    with tempfile.TemporaryDirectory(prefix='Altora SQL ') as tmp:
        work = Path(tmp)
        dll = 'altora_oci_probe.dll'
        shutil.copyfile(OUT / dll, work / dll)
        link_probe(work / 'barrier.dll', SRC / 'sql-send-barrier.c')
        for test in ['sql-check', 'sql-boundary', 'sql-metadata', 'sql-define', 'sql-number', 'sql-text', 'sql-v7', 'sql-v8',
                     'sql-v9', 'sql-v10', 'sql-v11', 'sql-marker', 'sql-blocks', 'sql-diagnostics', 'sql-session', 'sql-trans', 'sql-table']:
            subprocess.run([CC, *FLAGS, '-municode', SRC / (test+'.c'), '-o',
                            work / (test+'.exe')], check=True)
        assert (work / 'sql-v7.exe').read_bytes() == (OUT / 'sql-v7.exe').read_bytes()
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

        def invoke(port, *args, test='sql-check', interact=None, protocol=None, extensions=None):
            env = dict(os.environ, ALTORA_OCI_TEST_PORT=port, ALTORA_OCI_LOCAL_ATTACH='1',
                       ALTORA_OCI_LOCAL_SESSION='1', ALTORA_OCI_PROBE_DIR=path)
            if protocol is None:
                env.pop('ALTORA_OCI_PROTOCOL', None)
            else:
                env['ALTORA_OCI_PROTOCOL'] = protocol
            if extensions is None:
                env.pop('ALTORA_OCI_EXTENSIONS', None)
            else:
                env['ALTORA_OCI_EXTENSIONS'] = extensions
            library = 'barrier.dll' if test == 'sql-session' and args == ('send_barrier',) else dll
            with subprocess.Popen(['wine', work / (test+'.exe'), path+'\\'+library, *args],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                                  cwd=work, env=env) as child:
                try:
                    if interact:
                        interact(child)
                    output, _ = child.communicate(timeout=90)
                    assert child.returncode == 0, (test, args, child.returncode)
                finally:
                    if child.poll() is None:
                        child.kill()
            log, = work.glob('p0-*.log')
            trace = log.read_text(encoding='ascii')
            log.unlink()
            assert not any(s in trace.lower() for s in [
                'private_fixture', 'select ', 'delta', '127.0.0.1', 'altora_p0', '8359291',
                ':user', 'sys_context', 'dbms_output', 'get_line', 'block_sentinel',
            ])
            if test == 'sql-v11':
                assert not any(token in trace.lower() for token in (
                    'ticks', 'cutoff', 'stamp', 'insert into', 'update ', 'delete from',
                    'measures', 'qty', '1.249', '1.251', '1.25',
                    '2000-02-29', '2000-03-01', '23:59:59', '00:00:00', '00:00:01'))
            if test == 'sql-v10':
                assert not any(token in trace.lower() for token in (
                    'num_inputs', 'gross', 'cents', 'tenths', 'stamp', 'insert into', 'update '))
            if test == 'sql-v9':
                assert not any(token in trace.lower() for token in (
                    'events', 'stamp', 'insert into', 'update ', '2000-02-29', '12:34:56', '9999-12-31'))
            if test == 'sql-text':
                # Two ENV profiles and two mixed SELECTs per profile. Only
                # the call outcome belongs here, never the bind name or data.
                for kind in ('Name', 'Pos'):
                    assert len(re.findall(
                        rf'^CALL OCIBindBy{kind} session=\d+ stmt=\d+ exec=0 rows=0 rc=0$',
                        trace, re.M)) == 4
            if test == 'sql-blocks':
                binds = [line for line in trace.splitlines() if line.startswith('CALL OCIBindBy')
                         and ' fields=' in line]
                assert any('ByName ' in b and ' fields=7 reason=0 rc=0' in b for b in binds)
                assert any('ByPos ' in b and ' fields=0 reason=7 rc=-1' in b for b in binds)
                assert any('ByName ' in b and ' form=2 ' in b and b.endswith('rc=0') for b in binds)
                assert all((' form=' in b) == ('ByName ' in b) for b in binds)
                assert all(re.fullmatch(
                    r'CALL OCIBindBy(?:Name|Pos) session=\d+ stmt=\d+ exec=\d+ rows=0 '
                    r'pos=\d+ dtype=\d+ bytes=-?\d+ mode=\d+ (?:form=[1-8] )?fields=\d+ reason=\d+ rc=-?\d+', b)
                    for b in binds)
            if test == 'sql-diagnostics':
                check_diagnostics(trace, args[0])
            if test == 'sql-session' and args[0] == 'metadata':
                assert re.findall(r'^CALL OCIStmtPrepare session=(\d+) ', trace, re.M) == ['0'] * 5
                assert 'CALL OCIStmtExecute session=2 ' in trace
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
            return output.splitlines()

        invoke('', 'local', test='sql-diagnostics')
        check_date_binds(invoke)
        check_number_filter(invoke)
        check_affected(invoke)
        probe_peer(invoke)
        print('PASS SQL x86 D/T/K barriers, UPDATE send and lost COMMIT replies')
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
            env.pop('ALTORA_OCI_EXTENSIONS', None)
            env.pop('ALTORA_OCI_PROTOCOL', None)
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
            check_typed(command, invoke)
            with listening(command) as (port, _):
                for protocol in ('8', '9', '10', '11'):
                    assert invoke(port, 'wrong-profile', test='sql-session', protocol=protocol) == [
                        'PASS SQL shared login x86']
                seed_table(port)
                assert invoke(port, test='sql-table', protocol='7') == [
                    'PASS T-007 OCI x86 CP1251', 'PASS T-007 OCI x86 UTF-16']
                assert invoke(port, test='sql-trans', protocol='7') == ['PASS SQL transactions x86']
                print('PASS v7 OCI x86 ->', command[-1].name, 'tables, DML, DDL, transactions and savepoints')
            with listening(command) as (port, _):
                seed_table(port)
                assert invoke(port, test='sql-metadata', protocol='7') == ['PASS SQL metadata']
                print('PASS v7 OCI x86 ->', command[-1].name, 'metadata and ROWID')
                assert invoke(port, test='sql-v7', protocol='7') == ['PASS SQL exact x86']
                for test, label in (('sql-text', 'text'), ('sql-number', 'NUMBER'), ('sql-blocks', 'blocks')):
                    assert invoke(port, test=test, protocol='7') == [f'PASS SQL {label} x86']
                print('PASS v7 OCI x86 ->', command[-1].name, 'exact, text, integer and blocks')
                assert invoke(port, test='sql-table') == [
                    'PASS T-007 OCI x86 CP1251', 'PASS T-007 OCI x86 UTF-16']
                print('PASS T-007 OCI x86 ->', command[-1].name,
                      'CP1251, UTF-16, visibility, snapshots, stale plans and metadata')
                assert invoke(port, test='sql-trans') == ['PASS SQL transactions x86']
                print('PASS SQL transactions x86 ->', command[-1].name, 'DML, DDL, savepoints and SQL/API visibility')
                assert invoke(port, test='sql-blocks') == ['PASS SQL blocks x86']
                print('PASS SQL blocks x86 ->', command[-1].name, 'CP1251, UTF-16, session state and atomic outputs')
                subprocess.run(['wine', client], env=dict(os.environ, ALTORA_OCI_TEST_PORT=port),
                               cwd=work, timeout=30, check=True)
                print('PASS T-007 TCP v6 x86 ->', command[-1].name)
                invoke(port, 'server', test='sql-diagnostics')
                assert invoke(port, 'server', test='sql-session') == ['PASS SQL shared login x86']
                print('PASS SQL shared login x86 ->', command[-1].name, 'plan limit, ownership, cleanup')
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
                print('PASS SQL text x86 ->', command[-1].name, 'CP1251, UTF-16, mixed binds, NULL, USER and V$VERSION')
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
