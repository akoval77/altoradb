"""Match complete v12 requests and their count without logging client SQL."""
import signal
import struct
from importlib import import_module

from package_peer import DDL, server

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


def interleaved():
    bind = import_module("test-package-bind")
    with server("interleaved") as peers:
        # Identical plan IDs on both channels, different text profiles.
        for p in peers:
            p.request(b"P", b"select * from user_arguments order by position")
            Reader.description(p, "USER", "ARGUMENTS")
            bind.Client.block(p, 2, b"begin p.f(:a,:b); end;", [("A", 1, 0), ("B", 2, 0)])
        for p in peers:
            def execute(cursor):
                p.request(b"E", struct.pack("<QI", 1, 0))
                p.reply(struct.pack("<BQ", 1, cursor))

            def fetch(cursor, rows):
                p.request(b"F", struct.pack("<QI", cursor, 2))
                p.reply(struct.pack("<I", len(rows)) + b"".join(bind.cell(v) for row in rows for v in row))

            def call(value, result):
                p.request(b"E", struct.pack("<QIB", 2, 2, 1) + bind.cell(value) + bind.out(4))
                p.reply(bind.result(result))

            # A bad iteration count, then a bad mode on an active cursor.
            # Neither the refused Execute nor its subsequent Fetch sends data.
            for cursor in (10, 11):
                execute(cursor)
                fetch(cursor, bind.ARGS[:2])
            execute(3)
            fetch(3, bind.ARGS[:2])
            call(4, 3)
            p.request(b"G", DDL)
            p.reply(bytes([2, 0]))
            call(2, 1)
            fetch(3, bind.ARGS[2:])
            p.request(b"X", struct.pack("<Q", 3))
            p.reply()
            execute(4)
            fetch(4, [bind.ARGS[0], bind.ARGS[-1][:-1] + (128,)])
            execute(5)
            p.request(b"X", struct.pack("<Q", 5))
            p.reply()
            p.release(2)
            p.release(1)
        for p in peers:
            p.done(19)


if __name__ == "__main__":
    signal.alarm(15)
    for encoding in ("cp1251", "utf16le"):
        routing(encoding)
    with server("mismatch") as (peer,):
        peer.request(b"P", b"select * from user_errors")
        Reader.description(peer, "USER", "ERRORS", wrong="TEXT")
        peer.done(1)
    interleaved()
    print("PASS API public client, v12 handshake, Prepare, Bind, Define, Execute and Fetch")
