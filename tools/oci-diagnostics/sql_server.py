"""Private loopback server used by OCI integration tests."""
from contextlib import contextmanager
import re
import selectors
import subprocess


@contextmanager
def listening(command, interrupt=False, *, storage=()):
    with subprocess.Popen([*command, '--port', '0', *storage], stdout=subprocess.PIPE) as child:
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
