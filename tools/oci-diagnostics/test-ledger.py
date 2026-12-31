"""Two independent clients on a private disk database. Linux + Wine x86 only."""
from contextlib import contextmanager
import os
from pathlib import Path
import selectors
import shutil
import subprocess
import tempfile
import time

from build import CC, FLAGS, OUT, SRC
from sql_server import listening

ROOT = SRC.parents[1]
JAR = ROOT / 'clients/jdbc/build/altoradb-jdbc.jar'
LINUX = ROOT / 'server/altorad/target/release/altorad'


def marker(child, expected):
    """Wait for one complete sync line. Don't wait forever for a partial line."""
    deadline = time.monotonic() + 45
    data = b''
    with selectors.DefaultSelector() as events:
        events.register(child.stdout, selectors.EVENT_READ)
        while not data.endswith(b'\n'):
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not events.select(remaining):
                raise TimeoutError(f'missing {expected}')
            chunk = os.read(child.stdout.fileno(), 128)
            if not chunk or len(data) + len(chunk) > 128:
                raise RuntimeError(f'invalid response before {expected}')
            data += chunk
    if data.splitlines() != [expected.encode('ascii')]:
        raise RuntimeError(f'unexpected response before {expected}')


@contextmanager
def client(command, work, env=None):
    with subprocess.Popen(command, cwd=work, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.kill()


def finish(child, expected, signal=None):
    output, _ = child.communicate(signal, timeout=60)
    if child.returncode != 0 or output.splitlines() != [expected.encode('ascii')]:
        raise RuntimeError(f'expected {expected}, exit {child.returncode}')


def wine_path(path):
    return subprocess.check_output(['winepath', '-w', path], text=True, timeout=30).strip()


def exercise(work, command, windows):
    case = work / ('win' if windows else 'linux')
    case.mkdir()
    db = case / 'database'
    directory = wine_path(db) if windows else db
    library = wine_path(work / 'altora_oci_probe.dll')

    def jdbc(port, mode):
        return client([os.environ.get('JAVA', 'java'), '-cp', os.pathsep.join((str(work), str(JAR))),
                       'LedgerJdbc', port, mode], case)

    def oci(port, mode):
        env = dict(os.environ, ALTORA_OCI_LOCAL_ATTACH='1', ALTORA_OCI_LOCAL_SESSION='1',
                   ALTORA_OCI_TEST_PORT=port, ALTORA_OCI_PROTOCOL='8')
        env.pop('ALTORA_OCI_PROBE_DIR', None)
        name = 'sql-session.exe' if mode == 'wrong-profile' else 'sql-v8.exe'
        return client(['wine', work / name, library, mode], case, env)

    with listening(command) as (port, _):
        with jdbc(port, 'reject') as j:
            finish(j, 'PASS JDBC reject')
        with oci(port, 'wrong-profile') as c:
            finish(c, 'PASS SQL shared login x86')
    print('PASS H8 JDBC and OCI refuse ordinary profile', command[-1].name, flush=True)

    with listening(command, storage=('--create-typed', directory)) as (port, _):
        with jdbc(port, 'seed') as j:
            finish(j, 'PASS JDBC seed')
        with jdbc(port, 'update') as j:
            marker(j, 'PENDING')
            with oci(port, 'joint') as c:
                marker(c, 'SNAPSHOT')
                finish(j, 'PASS JDBC update', b'COMMIT\n')
                finish(c, 'PASS SQL typed table x86', b'C\n')
    print('PASS H8 JDBC commit, OCI old cursor and re-execute', command[-1].name, flush=True)

    # Reuse the same directory. Do not re-create the table on the second run.
    with listening(command, storage=('--open-typed', directory)) as (port, _):
        with jdbc(port, 'verify') as j:
            finish(j, 'PASS JDBC verify')
        with oci(port, 'reopened') as c:
            finish(c, 'PASS SQL typed table x86')
    print('PASS H8 JDBC and OCI after restart', command[-1].name, flush=True)


def run():
    with tempfile.TemporaryDirectory(prefix='Altora ledger ') as tmp:
        work = Path(tmp)
        shutil.copyfile(OUT / 'altora_oci_probe.dll', work / 'altora_oci_probe.dll')
        for name in ('sql-session', 'sql-v8'):
            subprocess.run([CC, *FLAGS, '-municode', SRC / (name + '.c'), '-o',
                            work / (name + '.exe')], check=True)
        subprocess.run([os.environ.get('JAVAC', 'javac'), '--release', '17', '-Xlint:all', '-Werror',
                        '-cp', JAR, '-d', work, SRC / 'LedgerJdbc.java'], check=True)
        exercise(work, [LINUX], False)
        exercise(work, ['wine', OUT / 'altorad.exe'], True)


if __name__ == '__main__':
    run()
