"""Deterministic checks for the synthetic cancellation peer. No sockets or Wine."""
from contextlib import nullcontext, redirect_stdout
from io import StringIO
from math import inf, nextafter
import subprocess
import unittest
from unittest.mock import Mock, patch

from break_deadline import BreakDeadline, client_timing, measure_client


class DeadlineTest(unittest.TestCase):
    def test_client_sample(self):
        sample = b'Break client (ms) stage=payload reason=timeout read=30003 close=30004 result=ok'
        self.assertEqual(client_timing(sample + b'\r\nPASS\r\n'), sample)
        for record in (b'', sample + b'\n' + sample, sample + b' private',
                       sample.replace(b'payload', b'untrusted'), sample.replace(b'timeout', b'bad'),
                       sample.replace(b'30004', b'30002'), sample.replace(b'30004', b'18446744073709551616')):
            self.assertIsNone(client_timing(record))

    def test_client_keeps_first_failure(self):
        sample = b'Break client (ms) stage=echo reason=expired read=30012 close=30013 result=ok'
        child = Mock(returncode=0)
        child.communicate.side_effect = subprocess.TimeoutExpired('test', 10, output=sample + b'\nprivate')
        log = StringIO()
        with redirect_stdout(log), self.assertRaisesRegex(AssertionError, 'peer failure'):
            measure_client(Mock(side_effect=AssertionError('peer failure')), None, child, b'PASS')
        self.assertEqual(log.getvalue().strip(), sample.decode())

    def test_client_verdict(self):
        sample = b'Break client (ms) stage=payload reason=timeout read=30000 close=30001 result=ok'
        child = Mock(returncode=0)
        for record in (sample, sample.replace(b'timeout', b'eof'), sample.replace(b'ok', b'error'),
                       sample + b' private', sample + b'\nprivate'):
            child.communicate.return_value = (record + b'\nPASS\n', None)
            log = StringIO()
            expected = nullcontext() if record == sample else self.assertRaises(AssertionError)
            with redirect_stdout(log), expected:
                measure_client(Mock(), None, child, b'PASS')
            self.assertNotIn('private', log.getvalue())

    def check_trace(self, elapsed, outcome, ready, *, eof=b'', fragments=4):
        conn = Mock()
        reader = Mock()
        if isinstance(eof, TimeoutError):
            reader.read.side_effect = eof
        else:
            reader.read.return_value = eof
        output = StringIO()
        times = [0, 0.1, 6.1, 6.2]
        for i in range(fragments):
            times.extend([6.2 + 7 * i, min(13.2 + 7 * i, elapsed)])
        times.append(elapsed)
        polls = [False] * (fragments - 1) + [elapsed < 34.2]
        if ready != 'skipped':
            polls.append(ready)
        results = [([conn] if value else [], [], []) for value in polls]
        expected = nullcontext()
        if outcome != 'ok':
            expected = self.assertRaisesRegex(AssertionError, 'E deadline check failed')
        elif isinstance(eof, TimeoutError):
            expected = self.assertRaises(TimeoutError)
        elif eof:
            expected = self.assertRaisesRegex(AssertionError, 'unexpected replay')
        with patch('break_deadline.monotonic', side_effect=times), \
                patch('break_deadline.select', side_effect=results) as poll, redirect_stdout(output):
            with expected, BreakDeadline() as timer:
                timer.start()
                timer.mark('e_read')
                timer.mark('delay_done', False)
                timer.mark('k_done')
                timer.fragments(conn, b'PRIVATE_PAYLOAD')
                self.assertEqual(output.getvalue(), '')
                timer.check_eof(reader)
        self.assertEqual([call.args[0] for call in conn.sendall.call_args_list],
                         [b'PR', b'IVA', b'TE_PA', b'YLOA'][:fragments])
        self.assertEqual([call.args[3] for call in poll.call_args_list],
                         [7] * fragments + ([] if ready == 'skipped' else [0]))
        if outcome == 'ok':
            reader.read.assert_called_once_with(1)
        else:
            reader.read.assert_not_called()
        report = output.getvalue()
        self.assertIn('e_read=0.1 delay_done=6.1/False k_done=6.2', report)
        self.assertIn(f'send{fragments}=', report)
        self.assertIn(f'wait{fragments}={times[-2]}/{polls[fragments-1]}', report)
        self.assertIn(f'elapsed={elapsed} poll={ready} outcome={outcome}', report)
        status = 'skipped' if outcome != 'ok' else str(eof == b'')
        if isinstance(eof, TimeoutError):
            status = 'read_error'
        self.assertIn(f'eof={status}', report)
        self.assertNotIn('PRIVATE', report)
        self.assertNotIn('Mock', report)

    def test_inclusive(self):
        self.check_trace(28, 'ok', True)
        self.check_trace(34.5, 'ok', True)

    def test_short_circuit_without_rounding(self):
        self.check_trace(8, 'early', 'skipped', fragments=1)
        self.check_trace(nextafter(28, -inf), 'early', 'skipped')
        self.check_trace(nextafter(34.5, inf), 'late', 'skipped', fragments=4)

    def test_not_ready(self):
        self.check_trace(34.3, 'not_ready', False)

    def test_readiness_is_not_eof(self):
        self.check_trace(30, 'ok', True, eof=b'PRIVATE')
        self.check_trace(30, 'ok', True, eof=TimeoutError('PRIVATE'))


if __name__ == '__main__':
    unittest.main()
