"""End-to-end ALT-6 over real TCP. Synthetic fixtures only. Linux + Wine x86."""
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


def run():
    with tempfile.TemporaryDirectory(prefix='Altora SQL ') as tmp:
        work = Path(tmp)
        dll = 'altora_oci_probe.dll'
        shutil.copyfile(OUT / dll, work / dll)
        for test in ['sql-check', 'sql-boundary', 'sql-metadata', 'sql-number']:
            subprocess.run([CC, *FLAGS, '-municode', SRC / (test+'.c'), '-o',
                            work / (test+'.exe')], check=True)
        assert (work / 'sql-check.exe').read_bytes() == (OUT / 'sql-check.exe').read_bytes()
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
            assert not any(s in trace.lower() for s in ['private_fixture', 'select ', 'delta',
                                                        '127.0.0.1', 'altora_p0'])
            if test == 'sql-check' and '--offline' not in args:
                assert len(re.findall(r'CALL OCIStmtPrepare .* rc=0$', trace, re.M)) == 1
                assert len(re.findall(r'CALL OCIStmtExecute .* rc=0$', trace, re.M)) == 2
                assert 'rows=1 rc=100' in trace or 'rows=0 rc=100' in trace
            return result.stdout.splitlines()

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
                validate(invoke(port), 5)
                invoke(port, test='sql-boundary')
                assert invoke(port, test='sql-metadata') == ['PASS SQL metadata']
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
