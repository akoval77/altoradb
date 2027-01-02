"""Match complete v12 requests and their count without logging client SQL."""
import select
import signal
import socket
import struct
import subprocess
import sys
from importlib import import_module

from package_peer import DDL, Peer, frame, read_exact, server

# Reuse the independent synthetic P metadata for the five dictionary views.
Reader = import_module("test-package-dictionary").Reader


def routing(profile):
    with server(profile) as (p,):
        # No traffic from unsupported SQL or any of the package headers.
        for sql in ("-- select * from user_source\r\n BeGin p.f(:s,:n); end;",
                    "Declare x number; begin null; end;"):
            p.request(b"P", sql.encode())
            slots = 2 if ":s" in sql else 0
            plan = p.count
            fields = b"\x01S\x01N" + struct.pack("<BIBI", 1, 32767, 2, 0) if slots else b""
            p.reply(struct.pack("<QBII", plan, 5, 0, slots) + fields)
            p.release(plan)
        selects = (
            ("USER", "SOURCE", " /* from user_errors */ SeLeCt * FrOm user_source where name='O''Neil -- ё' order by line"),
            ("SYS.ALL", "SOURCE", "select * from Sys /* ignored */ . all_source where TYPE='ORDER BY -- FROM';"),
            ("USER", "ERRORS", "select * from user_errors"),
            ("SYS.ALL", "ERRORS", "select owner,name,type,line,position,text from sys.all_errors"),
            ("USER", "PROCEDURES", "select * from user_procedures order by procedure_name"),
            ("SYS.ALL", "PROCEDURES", "select * from sys.all_procedures"),
            ("USER", "ARGUMENTS", "select * from USER_ARGUMENTS where package_name='other_name' order by position"),
            ("SYS.ALL", "ARGUMENTS", "select * from sys.all_arguments order by POSITION"),
            ("USER", "OBJECTS", "select schema_name,object_name,object_type,status from user_objects order by object_type"),
            ("SYS.ALL", "OBJECTS", "select owner, object_name, object_type, status from sys.all_objects order by object_type"),
        )
        for group, view, sql in selects:
            p.request(b"P", sql.encode())
            plan, _, _ = Reader.description(p, group, view)
            p.release(plan)
        p.done(24)


bind = import_module("test-package-bind")
QUERY = b"select * from user_arguments order by position"
BLOCK = b"begin p.f(:a,:b); end;"


def query(p):
    p.request(b"P", QUERY)
    return Reader.description(p, "USER", "ARGUMENTS")[0]


def block(p, plan):
    bind.Client.block(p, plan, BLOCK, [("A", 1, 0), ("B", 2, 0)])


def setup(p):
    query(p)
    block(p, 2)


def execute(p, cursor, plan=1):
    p.request(b"E", struct.pack("<QI", plan, 0))
    p.reply(struct.pack("<BQ", 1, cursor))


def fetch(p, cursor, rows, limit=2):
    p.request(b"F", struct.pack("<QI", cursor, limit))
    p.reply(struct.pack("<I", len(rows)) + b"".join(bind.cell(v) for row in rows for v in row))


def call(p, value, result, plan=2):
    p.request(b"E", struct.pack("<QIB", plan, 2, 1) + bind.cell(value) + bind.out(4))
    if isinstance(result, bytes):
        p.reply(result, 1)
    elif result is not None:
        p.reply(bind.result(result))


def interleaved():
    with server("interleaved") as peers:
        # Identical plan IDs on both channels, different text profiles.
        for p in peers:
            setup(p)
        for p in peers:
            # A bad iteration count, then a bad mode on an active cursor.
            # Neither the refused Execute nor its subsequent Fetch sends data.
            for cursor in (10, 11):
                execute(p, cursor)
                fetch(p, cursor, bind.ARGS[:2])
            execute(p, 3)
            fetch(p, 3, bind.ARGS[:2])
            call(p, 4, 3)
            p.request(b"G", DDL)
            p.reply(bytes([2, 0]))
            call(p, 2, 1)
            fetch(p, 3, bind.ARGS[2:])
            p.request(b"X", struct.pack("<Q", 3))
            p.reply()
            execute(p, 4)
            fetch(p, 4, [bind.ARGS[0], bind.ARGS[-1][:-1] + (128,)])
            execute(p, 5)
            p.request(b"X", struct.pack("<Q", 5))
            p.reply()
            p.release(2)
            p.release(1)
        for p in peers:
            p.done(19)


def refuse(p, operation, plan, code):
    p.request(operation, struct.pack("<Q", plan))
    p.reply(code, 1)


def reprepare():
    with server("reprepare") as (p,):
        setup(p)
        p.request(b"G", DDL)
        p.reply(struct.pack("<BBII", 2, 1, 9, 14) + b"UNKNOWN_NAME")
        refuse(p, b"R", 2, b"PLAN_BUSY")
        execute(p, 3)
        fetch(p, 3, bind.ARGS[:2])
        refuse(p, b"R", 1, b"PLAN_BUSY")
        call(p, 4, 3)
        fetch(p, 3, bind.ARGS[2:])
        p.release(1)
        plan = query(p)
        execute(p, 4, plan)
        call(p, 4, b"STALE_PACKAGE")
        p.release(2)
        p.request(b"P", BLOCK)
        p.reply(b"INVALID_PACKAGE", 1)
        p.request(b"G", DDL)
        p.reply(b"DDL_DISABLED", 1)
        block(p, 2)
        p.request(b"G", DDL)
        p.reply(bytes([2, 0]))
        p.release(2)
        p.release(plan)
        p.done(20)


def refusals():
    with server("refusals") as (p,):
        setup(p)
        execute(p, 3)
        p.request(b"F", struct.pack("<QI", 3, 2))
        p.reply(b"NO_CURSOR", 1)
        execute(p, 4)
        fetch(p, 4, bind.ARGS[:2])
        refuse(p, b"X", 4, b"NO_STATEMENT")
        p.release(2)
        bind.Client.block(p, 5, b"begin p.g(:t); end;", [("T", 2, 32767)])
        p.request(b"E", struct.pack("<QI", 5, 1) + bind.out(7))
        p.reply(bind.result("\U0001f600"))  # outside CP1251
        refuse(p, b"R", 5, b"NO_STATEMENT")
        p.done(11)


def tx(p, text, rejection=None):
    p.request(b"T", text)
    if rejection is None:
        p.reply()
    else:
        p.reply(rejection, 1)


def transactions(profile):
    # Even identical session IDs must not redirect a T. No statements,
    # temporary connections or implicit retries are part of this route.
    with server("tx-" + profile, session_ids=(101, 101)) as (a, b):
        tx(a, b"savepoint " + b"x" * 30)
        tx(a, b"rollback to " + b"x" * 30)
        tx(a, b"savepoint S_1$")
        tx(b, b"rollback to s_1$", b"NO_SAVEPOINT")
        tx(b, b"savepoint s_1$")
        tx(b, b"savepoint select", b"SYNTAX")
        tx(b, b"rollback to S_1$")
        tx(a, b"savepoint SAVEPOINT")
        tx(a, b"rollback to savepoint")
        tx(a, b"rollback to s_1$")
        tx(a, b"rollback to S_1$")
        tx(a, b"commit")
        tx(b, b"rollback")
        tx(a, b"rollback")
        tx(b, b"commit")
        tx(a, b"commit", b"TX_DISABLED")
        tx(a, b"rollback")
        a.done(11)
        b.done(6)


def limits():
    for mode in ("limit", "excess"):
        with server(mode) as (p,):
            for i in range(8):
                query(p)
                block(p, 2*i + 2)
            if mode == "excess":
                query(p)  # A successful 17th plan violates the protocol.
                p.done(17)
                continue
            p.request(b"P", QUERY)
            p.reply(b"STATEMENT_LIMIT", 1)
            tx(p, b"commit")
            tx(p, b"rollback")
            p.request(b"G", DDL.rjust(256))
            p.reply(bytes([2, 0]))
            p.release(2)
            query(p)
            execute(p, 30)
            p.done(23)


def loss():
    for mode in ("lost-G", "lost-E", "bad-F"):
        ids = (101, 101) if mode == "bad-F" else (101,)
        with server(mode, session_ids=ids) as peers:
            p = peers[0]
            setup(p)
            execute(p, 3)
            if mode == "bad-F":
                p.request(b"F", struct.pack("<QI", 3, 2))
                p.reply(struct.pack("<I", 1))  # row missing
                other = peers[1]
                other.release(query(other))
                other.done(2)
            else:
                if mode == "lost-G":
                    p.request(b"G", DDL)
                else:
                    call(p, 0, None)
                p.conn.shutdown(socket.SHUT_WR)
            p.done(4)


def temporary(profile):
    with server("temp-" + profile, session_ids=(101, 101), with_listener=True) as (peers, listener):
        for p in peers:
            for plan in range(1, 17):
                block(p, plan)
        # Match every byte in order. Require EOF on each temporary socket
        # after R and before the next description, even with identical IDs.
        with listener.accept()[0] as conn:
            p = Peer(conn, 101)
            bind.Client.block(p, 1, "/* ё */\r\n".encode() + BLOCK, [("A", 1, 0), ("B", 2, 0)])
            p.release(1)
            p.done(2)
        with listener.accept()[0] as conn:
            p = Peer(conn, 101)
            p.release(query(p))
            p.done(2)
        for p in peers:
            for plan in range(1, 17):
                p.release(plan)
        for p in peers:
            p.done(32)


def temporary_failures():
    with server("temp-fail", session_ids=(101, 102), with_listener=True) as (peers, listener):
        with listener.accept()[0] as conn:
            p = Peer(conn, 103)
            p.release(query(p))
            p.done(2)
        with listener.accept()[0] as conn:
            p = Peer(conn, 103)
            block(p, 1)
            p.release(1)
            p.done(2)
        with listener.accept()[0] as conn:
            conn.settimeout(5)
            assert read_exact(conn, 6) == frame(b"H\x0c")
            conn.sendall(frame(b"\x01BAD_VERSION"))
            assert not conn.recv(1)
        with listener.accept()[0] as conn:
            p = Peer(conn, 103)
            p.request(b"P", BLOCK)
            p.reply(b"INVALID_PACKAGE", 1)
            p.done(1)
        with listener.accept()[0] as conn:
            p = Peer(conn, 103)
            refuse(p, b"R", query(p), b"PLAN_BUSY")
            p.done(2)
        with listener.accept()[0] as conn:
            p = Peer(conn, 103)
            p.request(b"P", BLOCK)
            conn.shutdown(socket.SHUT_WR)
            p.done(1)
        with listener.accept()[0] as conn:
            p = Peer(conn, 103)
            p.request(b"P", QUERY)
            Reader.description(p, "USER", "ARGUMENTS", wrong="SCHEMA_NAME")
            p.done(1)
        with listener.accept()[0] as conn:
            p = Peer(conn, 103)
            block(p, 1)
            # Make the following connect fail before the client sees this R.
            listener.close()
            refuse(p, b"R", 1, b"NO_STATEMENT")
            p.done(2)
        for p in peers:
            block(p, 1)
            p.release(1)
        for p in peers:
            p.done(2)


def tx_plans(a, b):
    # Only the explicit Free calls may issue R. In particular no X, P
    # or E is allowed between the first and the following F on cursor 7.
    plan = query(a)
    block(a, 3)
    call(a, 0, b"NO_DATA_FOUND", 3)
    call(b, 4, b"TOO_MANY_ROWS")
    execute(a, 7, plan)
    fetch(a, 7, bind.ARGS[:1], 1)
    tx(a, b"savepoint keep")
    tx(b, b"rollback to keep", b"NO_SAVEPOINT")
    tx(a, b"rollback to KEEP")
    tx(a, b"commit")
    tx(a, b"rollback")
    fetch(a, 7, bind.ARGS[1:])
    fetch(a, 7, [])
    call(a, 2, 1, 3)
    a.release(3)
    a.release(plan)


def deferred(profile):
    with server("defer-" + profile, session_ids=(101, 101, 101),
                with_listener=True) as ((a, b, other), listener):
        with listener.accept()[0] as conn:
            p = Peer(conn, 101)
            p.release(query(p))
            p.done(2)
        sql = "/* ё */\r\n".encode() + BLOCK
        slots = [("A", 1, 0), ("B", 2, 0)]
        with listener.accept()[0] as conn:
            p = Peer(conn, 101)
            bind.Client.block(p, 9, sql, slots)
            p.release(9)
            p.done(2)
        tx(a, b"commit")
        bind.Client.block(b, 2, sql, slots)
        call(b, 4, 3)
        tx_plans(a, b)
        call(b, 2, 1)
        b.request(b"G", DDL)
        b.reply(struct.pack("<BBII", 2, 1, 9, 14) + b"UNKNOWN_NAME")
        call(b, 2, b"STALE_PACKAGE")
        b.request(b"G", DDL)
        b.reply(b"DDL_DISABLED", 1)
        b.request(b"G", DDL)
        b.reply(bytes([2, 0]))
        plan = query(a)
        for cursor in (3, 4):
            execute(a, cursor, plan)
            fetch(a, cursor, bind.ARGS[:2])
        tx(a, b"rollback")
        fetch(a, 4, bind.ARGS[2:])
        a.request(b"X", struct.pack("<Q", 4))
        a.reply()
        a.release(plan)
        b.release(2)
        a.done(24)
        b.done(10)
        other.done(0)


def changed():
    with server("changed", session_ids=(101, 102), with_listener=True) as ((a, b), listener):
        variants = (None, [("A", 1, 0), ("B", 2, 32767)], [("B", 1, 0), ("A", 2, 0)],
                    "select", [("A", 3, 0), ("B", 2, 0)])
        for i, slots in enumerate(variants):
            with listener.accept()[0] as conn:
                p = Peer(conn, 103)
                block(p, 9)
                p.release(9)
                p.done(2)
            if slots is None:
                a.request(b"P", BLOCK)
                a.reply(b"INVALID_PACKAGE", 1)
            elif slots == "select":
                a.request(b"P", BLOCK)
                plan, _, _ = Reader.description(a, "USER", "ERRORS")
                a.release(plan)
            else:
                bind.Client.block(a, 2, BLOCK, slots)
                if i == 4:
                    refuse(a, b"R", 2, b"PLAN_BUSY")
                    refuse(a, b"R", 2, b"PLAN_BUSY")
                a.release(2)
        for busy in (False, True):
            with listener.accept()[0] as conn:
                p = Peer(conn, 103)
                p.release(query(p))
                p.done(2)
            # Change only nullability of the final column.
            a.request(b"P", QUERY)
            fields = b"".join(struct.pack("<BBBBI", 2, 1, 0, 0, size) if size else
                              struct.pack("<BBBBI", 1, 1, 19, 0, 8)
                              for _, size in bind.COLUMNS)
            a.reply(struct.pack("<QBI", 7, 1, 8) + bind.names(bind.COLUMNS) + bytes(4) + fields)
            if busy:
                refuse(a, b"R", 7, b"PLAN_BUSY")
            a.release(7)
        a.done(16)
        b.done(0)


def scalar_assignment(profile):
    # Synthetic metadata only. Both live channels deliberately share the
    # same numeric session and plan IDs. No SQL execution is assumed here.
    sql = b"begin :p1 := altora.warehouse.free_qty(:p2); end;"
    if profile == "utf16le":
        sql = sql.ljust(160)
    slots = (("P1", 2, 0), ("P2", 1, 0))

    def describe(listener):
        with listener.accept()[0] as conn:
            temp = Peer(conn, 101)
            bind.Client.block(temp, 11, sql, slots)
            temp.release(11)
            temp.done(2)

    def request(p, capacity, key):
        p.request(b"E", struct.pack("<QI", 7, 2) + bind.out(capacity) + b"\x01" + bind.cell(key))

    with server("scalar-" + profile, session_ids=(101, 101), with_listener=True) as ((a, b), listener):
        describe(listener)
        bind.Client.block(a, 7, sql, slots)
        request(a, 8, 1)
        a.reply(bind.result(5))
        for changed in ((("P2", 2, 0), ("P1", 1, 0)), (("P1", 1, 0), ("P2", 2, 0))):
            describe(listener)
            bind.Client.block(b, 7, sql, changed)
            b.release(7)

        describe(listener)
        # No P or E on A for the invalid length. B gets only one live P.
        bind.Client.block(b, 7, sql, slots)
        request(b, 4, 4294967297)
        b.reply(b"OUT_CAPACITY", 1)
        for key, value in ((4294967297, 4294967296), (2, 0), (3, None)):
            request(b, 8, key)
            b.reply(bind.result(value))
        request(b, 8, 1)
        b.conn.shutdown(socket.SHUT_WR)
        b.done(10)
        request(a, 8, 4294967297)
        a.reply(bind.result(4294967296))
        a.release(7)
        a.done(4)


def deferred_output():
    sql = b"begin dbms_output.get_line(:s,:n); end;"
    slots = (("S", 2, 32767), ("N", 2, 0))
    with server("defer-output", session_ids=(101, 101), with_listener=True) as ((a, b), listener):
        with listener.accept()[0] as conn:
            p = Peer(conn, 101)
            bind.Client.block(p, 1, sql, slots)
            p.release(1)
            p.done(2)
        bind.Client.block(a, 2, sql, slots)
        a.request(b"E", struct.pack("<QI", 2, 2) + bind.out(2) + bind.out(4))
        a.reply(b"OUT_CAPACITY", 1)
        a.request(b"E", struct.pack("<QI", 2, 2) + bind.out(7) + bind.out(4))
        a.reply(bind.result("\U0001f600", 0))  # Server success, not representable in CP1251.
        a.release(2)
        a.done(4)
        b.done(0)


def temporary_query(listener):
    with listener.accept()[0] as conn:
        p = Peer(conn, 101)
        p.release(query(p))
        p.done(2)


def commit_refusals(profile):
    # The first rejection occurs during validation, before any journal write.
    with server("commit-refusals-" + profile, with_listener=True) as ((p,), listener):
        tx(p, b"commit", b"JOURNAL_OVERFLOW")
        tx(p, b"rollback")
        p.done(2)
        for code in (b"JOURNAL_WRITE_FAILED", b"JOURNAL_SYNC_FAILED", b"RECOVERY_REQUIRED"):
            with listener.accept()[0] as conn:
                peer = Peer(conn, 101)
                tx(peer, b"commit", code)
                peer.done(1)


def owner_loss():
    cases = [("G", 1), ("P", 1), ("E", 2), ("F", 3)]
    cases.extend((f"T-{fault}-{profile}", 3) for profile in ("cp1251", "utf16le")
                 for fault in ("eof", "id", "extra"))
    for op, requests in cases:
        with server("owner-" + op, session_ids=(101, 101), with_listener=True) as ((a, b), listener):
            temporary_query(listener)
            query(b)
            execute(b, 3)
            fetch(b, 3, bind.ARGS[:2])
            b.request(b"G", DDL)
            b.reply(struct.pack("<BBII", 2, 1, 9, 14) + b"UNKNOWN_NAME")
            temporary_query(listener)
            if op == "G":
                a.request(b"G", DDL.rjust(256))
            elif op == "F":
                temporary_query(listener)
                query(a)
                execute(a, 3)
                a.request(b"F", struct.pack("<QI", 3, 2))
                a.reply(struct.pack("<I", 1))  # Count without cells.
            else:
                with listener.accept()[0] as conn:
                    p = Peer(conn, 101)
                    block(p, 1)
                    p.release(1)
                    p.done(2)
                if op == "P":
                    a.request(b"P", BLOCK)
                elif op == "E":
                    block(a, 2)
                    call(a, 0, None)
                else:
                    block(a, 2)
                    call(a, 0, 3)
                    a.request(b"T", b"commit")
                    if op.startswith("T-id-"):
                        a.reply(offset=1)
                    elif op.startswith("T-extra-"):
                        a.reply(b"x")
            if op in ("G", "P", "E") or op.startswith("T-eof-"):
                # Only after the complete request, drop the reply.
                a.conn.shutdown(socket.SHUT_WR)
            a.done(requests)
            fetch(b, 3, bind.ARGS[2:])
            b.request(b"X", struct.pack("<Q", 3))
            b.reply()
            b.release(1)
            b.done(7)


def lost_confirmation(executable, profile, fault):
    # Test the observer itself. A truncated, rejected or mismatched response
    # must never be mistaken for the deliberately hidden success.
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(5)
        command = [executable, str(listener.getsockname()[1]), profile, "sessions"]
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as client:
            try:
                with listener.accept()[0] as left:
                    a = Peer(left, 101)
                    with listener.accept()[0] as right:
                        b = Peer(right, 102)
                        assert client.stdout.readline() == b"H OK\n"
                        client.stdin.write(b"SAVEPOINT test\nCOMMIT_LOST\n")
                        client.stdin.flush()
                        tx(a, b"savepoint test")
                        assert client.stdout.readline() == b"TX OK\n"
                        a.request(b"T", b"commit")
                        if fault == "eof":
                            a.conn.shutdown(socket.SHUT_WR)
                        elif fault == "rejected":
                            a.reply(b"JOURNAL_SYNC_FAILED", 1)
                        elif fault == "extra":
                            a.reply(b"x")
                        elif fault == "id":
                            a.reply(offset=1)
                        else:
                            a.reply()
                            assert client.stdout.readline() == b"TX UNKNOWN\n"
                            client.stdin.write(b"USE B\nROLLBACK\nCLOSE\n")
                            client.stdin.close()
                            tx(b, b"rollback")
                            assert client.stdout.read() == b"USE B OK\nTX OK\nCLOSE OK\n"
                        assert client.wait(timeout=5) == (1 if fault else 0)
                        assert not client.stdout.read()
                        a.done(2)
                        b.done(0 if fault else 1)
                        assert not select.select([listener], [], [], 0)[0]
            finally:
                if client.poll() is None:
                    client.kill()


if __name__ == "__main__":
    signal.alarm(15)
    for encoding in ("cp1251", "utf16le"):
        routing(encoding)
        transactions(encoding)
        commit_refusals(encoding)
        if len(sys.argv) == 3:
            for fault in (None, "eof", "rejected", "extra", "id"):
                lost_confirmation(sys.argv[2], encoding, fault)
        temporary(encoding)
        deferred(encoding)
        scalar_assignment(encoding)
    changed()
    deferred_output()
    owner_loss()
    temporary_failures()
    with server("mismatch") as (peer,):
        peer.request(b"P", b"select * from user_errors")
        Reader.description(peer, "USER", "ERRORS", wrong="TEXT")
        peer.done(1)
    with server("environment", session_ids=(101, 101)) as (a, b):
        a.request(b"G", DDL)
        a.reply(bytes([2, 0]))
        a.done(1)
        setup(b)
        b.done(2)
    interleaved()
    reprepare()
    refusals()
    limits()
    loss()
    print("PASS API COMMIT ROLLBACK, two sessions and 16 plans")
    print("PASS API T refusal, journal uncertainty and owner loss")
    if len(sys.argv) == 3:
        print("PASS API single COMMIT loss observer and invalid confirmations")
    print("PASS API scalar OUT first, 64-bit rebind and owner loss")
    print("PASS API SAVEPOINT, cursor continuity, Bind and Define across T")
    print("PASS API diagnostics, reprepare, plan limit and channel loss")
    print("PASS API public client, v12 handshake, Prepare, Bind, Define, Execute and Fetch")
