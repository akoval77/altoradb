"""Match complete v12 requests and their count without logging client SQL."""
import signal
import struct
from importlib import import_module

from package_peer import server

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


if __name__ == "__main__":
    signal.alarm(15)
    for encoding in ("cp1251", "utf16le"):
        routing(encoding)
    with server("mismatch") as (peer,):
        peer.request(b"P", b"select * from user_errors")
        Reader.description(peer, "USER", "ERRORS", wrong="TEXT")
        peer.done(1)
    print("PASS API public client, v12 handshake and Prepare")
