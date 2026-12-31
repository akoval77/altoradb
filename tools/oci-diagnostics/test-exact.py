"""Check exact scalar conversions on the host and in a standalone Win32 process."""
from pathlib import Path
import subprocess
import tempfile

from build import CC, FLAGS, SRC


def check():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for compiler, opts, runner in [
            ('cc', ['-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-pedantic'], []),
            (CC, FLAGS, ['wine']),
        ]:
            for test in ('sql-exact-test', 'sql-number-input-test'):
                executable = root / (test + ('.exe' if runner else ''))
                subprocess.run([compiler, *opts, SRC / (test + '.c'), '-o', executable],
                               cwd=root, check=True)
                subprocess.run([*runner, executable], cwd=root, check=True, timeout=90)


if __name__ == '__main__':
    check()
