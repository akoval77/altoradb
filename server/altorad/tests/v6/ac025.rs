use super::*;
#[path = "../../../core/tests/ac025/fixture.rs"]
mod fixture;
use fixture::{Disk, CALL};

fn add_wide(s: &mut altora_core::Session) {
    // Максимальный ответ проверяем до входа в процедуру, включая служебные байты.
    let params = (0..32)
        .map(|i| format!("p{i} out varchar2(16)"))
        .collect::<Vec<_>>()
        .join(",");
    let header = format!("procedure emit({params})");
    for sql in [
        format!("create package app.wide_pkg as {header}; end;"),
        format!("create package body app.wide_pkg as {header} as begin dbms_output.put_line('ok'); end; end;"),
    ] { s.execute_package_ddl(&sql).unwrap(); }
}

fn frame_boundary(a: &mut Multi, get: u64) {
    let names = (0..32).map(|i| format!("P{i}")).collect::<Vec<_>>();
    let params = names
        .iter()
        .map(|name| (name.as_str(), 2, LINE))
        .collect::<Vec<_>>();
    let sql = format!("begin app.wide_pkg.emit(:{}); end;", names.join(",:"));
    let p = a.block(&sql, &params);
    let exact = 1_048_576 - (9 + 1 + 4 + 32 * 5 + 31 * LINE);
    let mut args = [Out(LINE); 32];
    args[31] = Out(exact + 1);
    assert_eq!(a.call(b'E', &packet(p, &args)), b"\x01FRAME_SIZE");
    a.check_line(get, None);
    args[31] = Out(exact);
    a.run_block(p, &args, &[Null; 32]);
    a.check_line(get, Some("ok"));
    a.check_line(get, None);
}

fn legacy(server: &Server) {
    for v in [1, 2] {
        let mut old = server.connect();
        assert_eq!(old.call(&[b'H', v]), [0, v]);
        assert_eq!(old.prepare(CALL), b"\x01SYNTAX");
        old.close();
    }
    for mut old in [
        Multi::open(server),
        Multi::open_v4(server),
        Multi::handshake(server, 5, 15),
    ] {
        assert_eq!(old.call(b'P', CALL.as_bytes()), b"\x01SYNTAX");
        old.close();
    }
}

fn slots(id: i64) -> [Slot<'static>; 3] {
    [In(Number(id)), Out(8), Out(16)]
}

fn exercise(server: &Server) {
    let mut a = Multi::open_v6(server);
    let mut b = Multi::open_v6(server);
    let params = [("ID", 1, 0), ("N", 2, 0), ("TXT", 2, LINE)];
    let pa = a.block(CALL, &params);
    assert_eq!(b.call(b'E', &packet(pa, &slots(1))), b"\x01NO_STATEMENT");
    let pb = b.block(CALL, &params);
    for c in [&mut a, &mut b] {
        let put = c.block(PUT, &[("MSG", 1, LINE)]);
        c.run_block(put, &[In(Text("off"))], &[]);
        let get = c.block(GET, &[("S", 2, LINE), ("N", 2, 0)]);
        c.check_line(get, None);
    }
    let (_, ga) = a.output_plans();
    let (_, gb) = b.output_plans();
    for n in [1, 2] {
        a.run_block(pa, &slots(1), &[Number(n), Text("ёж")]);
    }
    b.run_block(pb, &slots(1), &[Number(1), Text("ёж")]);
    a.check_line(ga, Some("ёж"));
    a.check_line(ga, Some("ёж"));
    a.check_line(ga, None);
    b.check_line(gb, Some("ёж"));
    b.check_line(gb, None);

    let insert = a.plan(
        "insert into app.t values (:id,:txt)",
        2,
        &[],
        &["ID", "TXT"],
    );
    a.affected(insert, &[Number(2), Text("два")], 1);
    assert_eq!(a.call(b'T', b"savepoint S"), [0]);
    a.affected(insert, &[Number(3), Text("три")], 1);
    a.run_block(pa, &slots(3), &[Number(3), Text("три")]);
    assert_eq!(b.call(b'E', &packet(pb, &slots(3))), b"\x01NO_DATA_FOUND");
    b.check_line(gb, None);
    a.affected(insert, &[Number(3), Text("ещё")], 1);
    assert_eq!(a.call(b'E', &packet(pa, &slots(3))), b"\x01TOO_MANY_ROWS");
    assert_eq!(a.call(b'T', b"rollback to S"), [0]);
    assert_eq!(a.call(b'E', &packet(pa, &slots(3))), b"\x01NO_DATA_FOUND");
    a.run_block(pa, &slots(2), &[Number(4), Text("два")]);
    assert_eq!(a.call(b'T', b"rollback"), [0]);
    assert_eq!(a.call(b'E', &packet(pa, &slots(2))), b"\x01NO_DATA_FOUND");
    a.check_line(ga, Some("три"));
    a.check_line(ga, Some("два"));
    a.check_line(ga, None);

    let short = packet(pa, &[In(Number(1)), Out(8), Out(3)]);
    assert_eq!(a.call(b'E', &short), b"\x01OUT_CAPACITY");
    a.check_line(ga, None);
    a.run_block(pa, &slots(1), &[Number(5), Text("ёж")]);
    b.run_block(pb, &slots(1), &[Number(2), Text("ёж")]);
    assert_eq!(a.call(b'R', &pa.to_le_bytes()), [0]);
    assert_eq!(a.call(b'E', &packet(pa, &slots(1))), b"\x01NO_STATEMENT");
    a.check_line(ga, Some("ёж"));
    a.check_line(ga, None);
    b.check_line(gb, Some("ёж"));
    b.check_line(gb, None);
    let fresh = a.block(CALL, &params);
    a.run_block(
        fresh,
        &[In(Number(1)), Out(8), Out(4)],
        &[Number(6), Text("ёж")],
    );
    a.check_line(ga, Some("ёж"));
    a.check_line(ga, None);
    frame_boundary(&mut a, ga);
    a.close();
    b.close();
}

#[test]
fn v6_ac025_two_restarts_and_two_clients() {
    let disk = Disk::new(cfg!(unix), add_wide);
    for round in 1..=2 {
        let server = Server::launch(
            Command::new(BIN)
                .args(["--port", "0", "--open"])
                .arg(&disk.root),
        );
        legacy(&server);
        exercise(&server);
        drop(server);
        let db =
            altora_core::Instance::new(altora_core::Database::open(&disk.root).unwrap()).unwrap();
        let s = db.open_session().unwrap();
        assert_eq!(s.package_info("app.counter_pkg").unwrap(), disk.info);
        eprintln!("TCP v6, открытие {round}: A=1,2,3,4,5,6 B=1,2. Граница 1 МиБ проверена.");
    }
}
