"""Timing of a single synthetic E deadline. Never retain frames or socket details."""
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
