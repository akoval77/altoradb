//! Два клиента ALTORA, дисковая база, только обычные H/G и P/E/F/R.
use super::*;
use client_v5::disk::Sandbox;

const DDL: &str = "--allow-package-ddl";
const FLAGS: &[&str] = &[DDL, "--package-dictionary"];

fn prepare(c: &mut Multi, sql: &str) -> u64 {
    let reply = c.call(b'P', sql.as_bytes());
    assert_eq!(reply[0], 0, "{}", String::from_utf8_lossy(&reply[1..]));
    assert_eq!(reply[9], 1);
    u64::from_le_bytes(reply[1..9].try_into().unwrap())
}

fn release(c: &mut Multi, plan: u64) {
    assert!(c.call(b'R', &plan.to_le_bytes()) == [0]);
}

fn legacy(mut c: Multi) {
    assert!(c.call(b'P', b"select status from user_objects") == b"\x01UNKNOWN_NAME");
    for view in ["source", "errors", "procedures", "arguments"] {
        let sql = format!("select * from sys.all_{view}");
        assert!(c.call(b'P', sql.as_bytes()) == b"\x01NO_TABLE");
    }
    let reply = c.call(b'P', b"select * from all_objects");
    assert_eq!(reply[0], 0);
    assert!(reply.ends_with(&[2, 1, 0, 0, 5, 0, 0, 0]));
    let plan = u64::from_le_bytes(reply[1..9].try_into().unwrap());
    c.check_rows(plan, &[[Text("ALTORA"), Text("STOCK"), Text("TABLE")]]);
    c.close();
}

#[test]
fn dictionary_requires_both_flags_and_v12_even_after_reopen() {
    let db = Sandbox::new();
    {
        let server = db.start_with("--create-typed", FLAGS);
        let mut c = Multi::handshake(&server, 12, 4095);
        assert!(c.call(b'D', b"create table stock(id number)") == [0]);
        assert!(c.call(b'G', SPEC.as_bytes()) == [0, 1, 0]);
        let plan = prepare(&mut c, "select status from user_objects");
        c.check_rows(plan, &[[Text("VALID")]; 2]);
        c.close();
        for version in 8..=10 {
            legacy(Multi::handshake(&server, version, (1 << (version - 1)) - 1));
        }
        legacy(Multi::negotiate(&server, b"H\x0b\0\x06\0\0", 2047));
    }
    let server = db.start_with("--open-typed", &[DDL]);
    legacy(Multi::handshake(&server, 12, 4095));
}

const SEARCH: &str = "begin altora.stock_search.first_available(:n,:id,:status); end;";
const HEADER: &str =
    "procedure first_available(p_last in number, p_id out number, p_status out varchar2(16))";
const COMPILE: &[u8] = b"alter package altora.stock_search compile body";
const DIAGNOSTIC: &[u8] = b"\0\x02\x01\x09\0\0\0\x0e\0\0\0UNKNOWN_NAME";

fn body() -> String {
    format!(
        "create or replace package body altora.stock_search as
  {HEADER} as
    v_id number := 1;
    v_qty number;
  begin
    p_id := null;
    p_status := 'нет';
    while v_id <= p_last loop
      select qty into v_qty from altora.stock where id = v_id;
      if v_qty > 0 then
        p_id := v_id;
        p_status := 'найден';
      end if;
      exit when v_qty > 0;
      v_id := v_id + 1;
    end loop;
  exception
    when no_data_found then
      p_status := 'пропуск';
    when too_many_rows then
      p_status := 'дубль';
  end;
end;
"
    )
}

fn stock(c: &mut Multi) {
    assert!(c.call(b'D', b"create table altora.stock(id number, qty number)") == [0]);
    let plan = c.plan(
        "insert into altora.stock values (:id,:qty)",
        2,
        &[],
        &["ID", "QTY"],
    );
    for (id, qty) in [
        (1, Number(0)),
        (2, Null),
        (3, Number(7)),
        (4, Number(1)),
        (4, Number(2)),
    ] {
        c.affected(plan, &[Number(id), qty], 1);
    }
    assert!(c.call(b'T', b"commit") == [0]);
}

fn source(c: &mut Multi, group: &str, part: &str) -> u64 {
    prepare(c, &format!("select name, type, line, piece, text from {group}_source where type='{part}' order by line"))
}

fn read_source(c: &mut Multi, plan: u64, part: &str, expected: &str, after_first: impl FnOnce()) {
    let cursor = c.cursor(plan, &[]);
    let mut change = Some(after_first);
    for (i, line) in expected.split_inclusive('\n').enumerate() {
        c.fetch_typed(
            cursor,
            1,
            &[[
                Text("STOCK_SEARCH"),
                Text(part),
                Number(i as i64 + 1),
                Number(1),
                Text(line),
            ]],
        );
        if let Some(publish) = change.take() {
            publish();
        }
    }
    c.fetch_typed::<5>(cursor, 1, &[]);
}

fn catalog(c: &mut Multi, spec: &str, body: &str, invalid: bool) {
    let name = Text("STOCK_SEARCH");
    let proc = Text("FIRST_AVAILABLE");
    let status = Text(if invalid { "INVALID" } else { "VALID" });
    for group in ["user", "sys.all"] {
        let plan = prepare(
            c,
            &format!(
                "select object_name, object_type, status from {group}_objects order by object_type"
            ),
        );
        c.check_rows(
            plan,
            &[
                [name, Text("PACKAGE"), Text("VALID")],
                [name, Text("PACKAGE BODY"), status],
                [Text("STOCK"), Text("TABLE"), Text("VALID")],
            ],
        );
        release(c, plan);
        for (part, text) in [("PACKAGE", spec), ("PACKAGE BODY", body)] {
            let plan = source(c, group, part);
            read_source(c, plan, part, text, || {});
            release(c, plan);
        }
        let plan = prepare(
            c,
            &format!("select name,type,line,position,text from {group}_errors"),
        );
        let errors = [[
            name,
            Text("PACKAGE BODY"),
            Number(9),
            Number(14),
            Text("UNKNOWN_NAME"),
        ]];
        c.check_rows(plan, if invalid { &errors } else { &[] });
        release(c, plan);
        let plan = prepare(
            c,
            &format!("select object_name,procedure_name from {group}_procedures"),
        );
        c.check_rows(plan, &[[name, proc]]);
        release(c, plan);
        let plan = prepare(
            c,
            &format!(
                "select package_name,object_name,argument_name,
            position,in_out,data_type,data_length from {group}_arguments order by position"
            ),
        );
        c.check_rows(
            plan,
            &[
                [
                    name,
                    proc,
                    Text("P_LAST"),
                    Number(1),
                    Text("IN"),
                    Text("NUMBER"),
                    Null,
                ],
                [
                    name,
                    proc,
                    Text("P_ID"),
                    Number(2),
                    Text("OUT"),
                    Text("NUMBER"),
                    Null,
                ],
                [
                    name,
                    proc,
                    Text("P_STATUS"),
                    Number(3),
                    Text("OUT"),
                    Text("VARCHAR2"),
                    Number(16),
                ],
            ],
        );
        release(c, plan);
    }
}

fn search(c: &mut Multi) -> u64 {
    c.block(SEARCH, &[("N", 1, 0), ("ID", 2, 0), ("STATUS", 2, LINE)])
}

fn slots(last: Cell<'_>) -> [Slot<'_>; 3] {
    [In(last), Out(8), Out(16)]
}

fn first_call(c: &mut Multi) -> (u64, u64) {
    let (_, get) = c.output_plans();
    c.check_line(get, None);
    let plan = search(c);
    c.run_block(plan, &slots(Number(4)), &[Number(1), Text("найден")]);
    (plan, get)
}

fn lines(c: &mut Multi, get: u64, which: &str) {
    c.check_line(get, Some(which));
    c.check_line(get, Some("найден"));
    c.check_line(get, None);
}

#[test]
fn p4_keeps_open_cursor_and_recovers_diagnostic_then_replacement() {
    let db = Sandbox::new();
    let spec = format!("create package altora.stock_search as {HEADER}; end;");
    let body = body();
    let bad = body.replace("select qty", "select missing_qty");
    let changed = body
        .replace("v_qty > 0", "v_qty >= 0")
        .replace("  procedure", "  n number := 0;\n  procedure")
        .replace(
            "    p_id := null;",
            "    n := n + 1;
    if n = 1 then dbms_output.put_line('первый'); else dbms_output.put_line('повтор'); end if;
    p_id := null;",
        )
        .replace(
            "    end loop;",
            "    end loop;\n    dbms_output.put_line(p_status);",
        );
    {
        let server = db.start_with("--create-typed", FLAGS);
        let mut a = Multi::handshake(&server, 12, 4095);
        let mut b = Multi::handshake(&server, 12, 4095);
        stock(&mut a);
        assert!(a.call(b'G', spec.as_bytes()) == [0, 1, 0]);
        assert!(a.call(b'G', bad.as_bytes()) == DIAGNOSTIC);
        assert!(a.call(b'G', COMPILE) == DIAGNOSTIC);
        assert!(b.call(b'P', SEARCH.as_bytes()) == b"\x01INVALID_PACKAGE");
        catalog(&mut b, &spec, &bad, true);
        a.close();
        b.close();
    }
    {
        let server = db.start_with("--open-typed", FLAGS);
        let mut a = Multi::handshake(&server, 12, 4095);
        let mut b = Multi::handshake(&server, 12, 4095);
        catalog(&mut a, &spec, &bad, true);
        assert!(b.call(b'G', body.as_bytes()) == [0, 2, 0]);
        assert!(b.call(b'G', COMPILE) == [0, 2, 0]);
        catalog(&mut a, &spec, &body, false);
        let old = search(&mut a);
        a.run_block(old, &slots(Number(4)), &[Number(3), Text("найден")]);
        a.run_block(old, &slots(Null), &[Null, Text("нет")]);
        let plan = source(&mut a, "user", "PACKAGE BODY");
        read_source(&mut a, plan, "PACKAGE BODY", &body, || {
            assert!(b.call(b'G', changed.as_bytes()) == [0, 2, 0]);
        });
        read_source(&mut a, plan, "PACKAGE BODY", &changed, || {});
        release(&mut a, plan);
        assert!(a.call(b'E', &packet(old, &slots(Number(4)))) == b"\x01STALE_PACKAGE");
        catalog(&mut a, &spec, &changed, false);
        let (fresh, get) = first_call(&mut a);
        let (_, other) = first_call(&mut b);
        lines(&mut b, other, "первый");
        assert!(a.call(b'T', b"rollback") == [0]);
        lines(&mut a, get, "первый");
        a.run_block(fresh, &slots(Number(4)), &[Number(1), Text("найден")]);
        lines(&mut a, get, "повтор");
        a.close();
        b.close();
    }
    let server = db.start_with("--open-typed", FLAGS);
    let mut a = Multi::handshake(&server, 12, 4095);
    catalog(&mut a, &spec, &changed, false);
    let (_, get) = first_call(&mut a);
    lines(&mut a, get, "первый");
    a.close();
}
