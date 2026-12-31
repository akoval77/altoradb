"""Timing of a single synthetic E deadline. Never retain frames or socket details."""
import re
import subprocess
from select import select
from time import monotonic


class BreakDeadline:
    def __init__(self):
        self.origin = None
        self.events = []
        self.eof = 'skipped'

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        # Nothing is printed while a deadline or the final read is pending.
        if self.origin is not None:
            print('Break timing (s)', *self.events, f'eof={self.eof}', flush=True)

    def start(self):
        self.origin = monotonic()

    def mark(self, stage, ready=None):
        offset = monotonic() - self.origin
        suffix = '' if ready is None else f'/{ready}'
        self.events.append(f'{stage}={offset}{suffix}')

    def fragments(self, conn, data):
        # A per-recv timeout would be reset by each fragment. Require the
        # same deadline across partial headers, status, echo and payload.
        for i, fragment in enumerate((data[:2], data[2:5], data[5:10], data[10:14]), 1):
            self.mark(f'send{i}')
            conn.sendall(fragment)
            ready = bool(select([conn], [], [], 7)[0])
            self.mark(f'wait{i}', ready)
            if ready:
                break
        elapsed = monotonic() - self.origin
        poll = 'skipped'
        if elapsed < 28:
            outcome = 'early'
        elif elapsed > 34.5:
            outcome = 'late'
        else:
            poll = bool(select([conn], [], [], 0)[0])
            outcome = 'ok' if poll else 'not_ready'
        self.events.append(f'elapsed={elapsed} poll={poll} outcome={outcome}')
        assert outcome == 'ok', 'E deadline check failed'

    def check_eof(self, reader):
        self.eof = 'read_error'
        self.eof = reader.read(1) == b''
        assert self.eof, 'unexpected replay or disconnect traffic'


def client_timing(output):
    """Return only a single allowlisted client sample, never arbitrary child output."""
    records = [line for line in output.splitlines() if line.startswith(b'Break client')]
    if len(records) != 1:
        return None
    m = re.fullmatch(
        rb'Break client \(ms\) stage=(?:length|status|echo|error|payload) '
        rb'reason=(?:expired|timeout|select_error|exception|recv_error|eof) '
        rb'read=([0-9]{1,20}) close=([0-9]{1,20}) result=(?:ok|error)', records[0])
    if m and int(m[1]) <= int(m[2]) < 2**64:
        return records[0]
    return None


def measure_client(exercise, main, child, passed):
    # Preserve the peer failure even when the child cannot finish in time.
    try:
        exercise(main, child)
    finally:
        try:
            output, _ = child.communicate(timeout=10)
        except subprocess.TimeoutExpired as exc:
            output = exc.output or b''
            complete = False
        else:
            complete = True
        sample = client_timing(output)
        print(sample.decode('ascii') if sample else 'Break client unavailable', flush=True)
    assert complete and child.returncode == 0, 'timing child did not finish successfully'
    assert sample and sample.endswith(b' result=ok'), 'missing or failed E close'
    assert b' reason=timeout ' in sample or b' reason=expired ' in sample, 'unexpected E failure'
    assert output.splitlines() == [sample, passed]
