//! Публикация через G и вызов через прежние кадры блоков v6.
use super::*;

const SPEC: &str =
    "create package altora.tally as procedure add_n(x in number, total out number); end;";
const BODY: &str = "create package body altora.tally as n number := 0;
procedure add_n(x in number, total out number) as begin n := n + x; total := n; end; end;";
const CALL: &str = "begin altora.tally.add_n(:p1, :p2); end;";
const UNKNOWN: &[u8] = b"\x01UNKNOWN_OPCODE";

fn enabled() -> Server {
    Server::launch(Command::new(BIN).args(["--port", "0", "--typed-memory", "--allow-package-ddl"]))
}

#[test]
fn v12_requires_exact_hello_and_explicit_server_opt_in() {
    let plain = Server::start();
    let typed = Server::launch(Command::new(BIN).args(["--port", "0", "--typed-memory"]));
    for server in [&plain, &typed] {
        let mut c = server.connect();
        assert!(c.call(b"H\x0c") == b"\x01BAD_VERSION");
        assert!(c.call(b"G") == b"\x01HANDSHAKE_REQUIRED");
    }
    let server = enabled();
    let mut c = server.connect();
    for bad in [
        b"H\x0c\0".as_slice(),
        b"H\x0c\0\0\0\0",
        b"H\x0b\0\x08\0\0",
        b"H\x0b\0\x0e\0\0",
        b"H\x07",
    ] {
        assert!(c.call(bad) == b"\x01BAD_VERSION");
        assert!(c.call(b"G") == b"\x01HANDSHAKE_REQUIRED");
    }
    let mut new = Multi::handshake(&server, 12, 4095);
    for version in 1..=2 {
        let mut old = plain.connect();
        assert!(old.call(&[b'H', version]) == [0, version]);
        assert!(old.call(b"G") == UNKNOWN);
        old.close();
    }
    for version in 3..=10 {
        let host = if version < 8 { &plain } else { &server };
        let mut old = Multi::handshake(host, version, (1 << (version - 1)) - 1);
        assert!(old.call(b'G', SPEC.as_bytes()) == UNKNOWN);
        old.close();
    }
    for mask in [0, 512, 1024, 1536u32] {
        let mut hello = vec![b'H', 11];
        hello.extend_from_slice(&mask.to_le_bytes());
        let mut old = Multi::negotiate(&server, &hello, 511 | mask);
        assert!(old.call(b'H', &[12]) == b"\x01ALREADY_OPEN");
        assert!(old.call(b'G', SPEC.as_bytes()) == UNKNOWN);
        assert!(old.call(b'D', SPEC.as_bytes()) == b"\x01SYNTAX");
        old.close();
    }
    assert!(new.call(b'G', SPEC.as_bytes()) == [0, 1, 0]);
    new.close();
}

#[test]
fn v12_rejects_malformed_or_multiple_commands_before_publication() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    assert!(c.client.call(b"G") == b"\x01\0\0\0\0\0\0\0\0BAD_REQUEST");
    assert!(c.call(b'G', &[0xff]) == b"\x01BAD_ENCODING");
    assert!(c.call(b'G', b"") == b"\x01SYNTAX");
    assert!(c.call(b'G', format!("{SPEC} {BODY}").as_bytes()) == b"\x01SYNTAX");
    assert!(c.call(b'G', b"create table t(id number)") == b"\x01SYNTAX");
    assert!(c.call(b'D', SPEC.as_bytes()) == b"\x01SYNTAX");
    let mut sql = format!("/* ё */ {SPEC}").into_bytes();
    sql.resize(65_537, b' ');
    assert!(c.call(b'G', &sql) == b"\x01SQL_LENGTH");
    assert!(c.call(b'G', &sql[..65_536]) == [0, 1, 0]);
    assert!(c.call(b'G', SPEC.as_bytes()) == b"\x01PACKAGE_EXISTS");
    c.close();
}

#[test]
fn v12_returns_only_the_published_part_and_its_diagnostic() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    let duplicate = b"create package tally as procedure p;\nprocedure p; end;";
    assert!(c.call(b'G', duplicate) == b"\0\x01\x01\x02\0\0\0\x0b\0\0\0DUPLICATE_PROCEDURE");
    let replace = SPEC.replace("create", "create or replace");
    assert!(c.call(b'G', replace.as_bytes()) == [0, 1, 0]);
    let invalid = BODY.replace("total out", "total in");
    let error = b"\0\x02\x01\x02\0\0\0\x24\0\0\0DIRECTION_MISMATCH";
    assert!(c.call(b'G', invalid.as_bytes()) == error);
    assert!(c.call(b'G', b"alter package tally compile body") == error);
    assert!(c.call(b'P', CALL.as_bytes()) == b"\x01INVALID_PACKAGE");
    let repair = BODY.replace("create", "create or replace");
    assert!(c.call(b'G', repair.as_bytes()) == [0, 2, 0]);
    assert!(c.call(b'G', replace.as_bytes()) == [0, 1, 0]);
    assert!(c.call(b'P', CALL.as_bytes()) == b"\x01INVALID_PACKAGE");
    assert!(c.call(b'G', b"alter package tally compile body") == [0, 2, 0]);
    c.close();
}

#[test]
fn v12_keeps_table_ddl_both_filters_and_block_frames() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    assert!(c.call(b'D', b"create table t(d date, n number(5,2))") == [0]);
    let query = c.call(b'P', b"select n from t where d = :d and n > :n");
    assert!(query[0] == 0);
    let mut args = query[1..9].to_vec();
    args.extend_from_slice(&[2, 0, 0, 0, 4, 0xd0, 7, 2, 29, 23, 59, 59, 5]);
    args.extend_from_slice(&125i128.to_le_bytes());
    args.extend_from_slice(&2i32.to_le_bytes());
    assert!(c.call(b'E', &args).starts_with(&[0, 1]));
    assert!(c.call(b'R', &query[1..9]) == [0]);
    assert!(c.call(b'G', SPEC.as_bytes()) == [0, 1, 0]);
    assert!(c.call(b'G', BODY.as_bytes()) == [0, 2, 0]);
    let plan = c.block(CALL, &[("P1", 1, 0), ("P2", 2, 0)]);
    c.run_block(plan, &[In(Number(3)), Out(8)], &[Number(3)]);
    assert!(c.call(b'T', b"rollback") == [0]);
    let slots = [In(Number(2)), Out(8)];
    c.run_block(plan, &slots, &[Number(5)]);
    assert!(c.call(b'R', &plan.to_le_bytes()) == [0]);
    assert!(c.call(b'E', &packet(plan, &slots)) == b"\x01NO_STATEMENT");
    c.close();
}

fn prepare_lookup(c: &mut Multi) -> u64 {
    let table = b"create table altora.stock(id number, qty number, label varchar2(16))";
    assert!(c.call(b'D', table) == [0]);
    let header = "procedure lookup(p_id in number, p_qty out number,
                                   p_empty in varchar2(16), p_text out varchar2(16))";
    let spec = format!("create package altora.inventory as {header}; end;");
    let body = format!(
        "create package body altora.inventory as
            {header} as
                v_qty number;
                v_label varchar2(16);
            begin
                select qty, label into v_qty, v_label from altora.stock where id = p_id;
                p_qty := v_qty;
                if v_qty = 0 then p_text := p_empty; else p_text := v_label; end if;
            end;
        end;"
    );
    assert!(c.call(b'G', spec.as_bytes()) == [0, 1, 0]);
    assert!(c.call(b'G', body.as_bytes()) == [0, 2, 0]);
    let insert = c.plan(
        "insert into altora.stock values (:id, :qty, :label)",
        2,
        &[],
        &["ID", "QTY", "LABEL"],
    );
    for row in [
        [Number(1), Number(7), Text("чай")],
        [Number(2), Number(0), Text("кофе")],
        [Number(3), Null, Text("сок")],
    ] {
        c.affected(insert, &row, 1);
    }
    assert!(c.call(b'R', &insert.to_le_bytes()) == [0]);
    assert!(c.call(b'T', b"commit") == [0]);
    c.block(
        "begin altora.inventory.lookup(:p1, :p2, :p3, :p4); end;",
        &[("P1", 1, 0), ("P2", 2, 0), ("P3", 1, LINE), ("P4", 2, LINE)],
    )
}

#[test]
fn v12_lookup_reuses_four_slots_and_checks_utf8_byte_limits() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    let plan = prepare_lookup(&mut c);
    let slots = |id, message, capacity| [In(Number(id)), Out(8), message, Out(capacity)];
    for (id, message, expected) in [
        (1, "нет", [Number(7), Text("чай")]),
        (2, "нет", [Number(0), Text("нет")]),
        (3, "нет", [Null, Text("сок")]),
        (2, "", [Number(0), Null]),
    ] {
        c.run_block(plan, &slots(id, In(Text(message)), 16), &expected);
    }

    let exact = "я".repeat(8);
    let too_long = format!("{exact}x");
    let valid = slots(2, In(Text(&exact)), 16);
    for (invalid, code) in [
        (slots(2, In(Text(&exact)), 15), "OUT_CAPACITY"),
        (slots(2, In(Text(&too_long)), 16), "STRING_LENGTH"),
        (slots(2, Out(16), 16), "BAD_REQUEST"),
        (slots(2, In(Number(1)), 16), "TYPE_MISMATCH"),
    ] {
        assert!(
            c.call(b'E', &packet(plan, &invalid)) == format!("\x01{code}").as_bytes(),
            "{code}"
        );
        c.run_block(plan, &valid, &[Number(0), Text(&exact)]);
    }
    assert!(c.call(b'R', &plan.to_le_bytes()) == [0]);
    assert!(c.call(b'E', &packet(plan, &valid)) == b"\x01NO_STATEMENT");
    c.close();
}

mod dictionary;

#[test]
fn prepare_keeps_extended_anonymous_blocks_out_of_v1_through_v12() {
    let plain = Server::start();
    let typed = enabled();
    let extended = [
        "begin begin :x := 1; end; end;",
        "begin for i in 1..2 loop declare x number := i; begin
             if x = 1 then continue; end if; :v := x;
         exception when no_data_found then continue; end; end loop; end;",
    ];
    for version in 1..=2 {
        let mut c = plain.connect();
        assert_eq!(c.call(&[b'H', version]), [0, version]);
        for sql in extended {
            assert_eq!(c.prepare(sql), b"\x01SYNTAX", "v{version}");
        }
        c.close();
    }
    for version in 3..=12 {
        let host = if version < 8 { &plain } else { &typed };
        let mut c = match version {
            11 => Multi::negotiate(host, b"H\x0b\0\x06\0\0", 2047),
            12 => Multi::handshake(host, 12, 4095),
            _ => Multi::handshake(host, version, (1 << (version - 1)) - 1),
        };
        let expected = if version < 6 {
            b"\x01SYNTAX".as_slice()
        } else {
            b"\x01UNKNOWN_NAME"
        };
        for sql in extended {
            assert_eq!(c.call(b'P', sql.as_bytes()), expected, "v{version}");
        }
        if version >= 6 {
            let plan = c.block(
                "declare continue number := :x; begin
                 continue /* имя */ := continue + 1; :y := continue; end;",
                &[("X", 1, 0), ("Y", 2, 0)],
            );
            c.run_block(plan, &[In(Number(6)), Out(8)], &[Number(7)]);
        }
        c.close();
    }
}

const LOCAL_BODY: &str = concat!(
    "create or replace package body altora.tally as\r\n",
    "procedure add_n(x in number, total out number) as\r\n",
    "function bump(n in number, delta in number default 1) return number is ",
    "begin return n + delta; end;\r\n",
    "procedure move_n(a in number, b out number) as begin\r\n",
    "  /*ёж*/ b := bump(n => a); end;\r\n",
    "begin move_n(x, b => total); end; end;"
);

#[test]
fn local_declarations_stay_out_of_prepare_in_v1_through_v12() {
    let plain = Server::start();
    let typed = enabled();
    let forbidden = [
        "declare function f(x in number) return number is
         begin return x; end; begin :v := f(1); end;",
        "declare procedure store_n(v out number) as
         begin v := 7; end; begin store_n(:v); end;",
        LOCAL_BODY,
    ];
    for version in 1..=2 {
        let mut c = plain.connect();
        assert_eq!(c.call(&[b'H', version]), [0, version]);
        for sql in forbidden {
            assert_eq!(c.prepare(sql), b"\x01SYNTAX", "v{version} {sql}");
        }
        assert_eq!(c.call(format!("G{LOCAL_BODY}").as_bytes()), UNKNOWN);
        c.close();
    }
    for version in 3..=12 {
        let host = if version < 8 { &plain } else { &typed };
        let mut c = match version {
            11 => Multi::negotiate(host, b"H\x0b\0\x06\0\0", 2047),
            12 => Multi::handshake(host, 12, 4095),
            _ => Multi::handshake(host, version, (1 << (version - 1)) - 1),
        };
        for sql in forbidden {
            assert_eq!(
                c.call(b'P', sql.as_bytes()),
                b"\x01SYNTAX",
                "v{version} {sql}"
            );
        }
        if version < 12 {
            assert_eq!(c.call(b'G', LOCAL_BODY.as_bytes()), UNKNOWN, "v{version}");
        }
        if version >= 6 {
            let (put, _) = c.output_plans();
            let batch = c.block(
                "declare tray sys.dbms_output.chararr; begin
                 :n := 1; sys.dbms_output.get_lines(lines => tray, numlines => :n);
                 if :n >= 1 then :msg := tray(1); end if; end;",
                &[("N", 2, 0), ("MSG", 2, LINE)],
            );
            c.run_block(put, &[In(Text("ёж"))], &[]);
            let args = [Out(4), Out(4)];
            c.run_block(batch, &args, &[Number(1), Text("ёж")]);
            c.run_block(batch, &args, &[Number(0), Null]);
        }
        c.close();
    }
}

#[test]
fn v12_publishes_local_helpers_but_only_the_public_call_has_a_frame() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    assert_eq!(c.call(b'G', SPEC.as_bytes()), [0, 1, 0]);
    let bad = LOCAL_BODY.replace("n => a", "absent => a");
    let mut expected = vec![0, 2, 1];
    expected.extend_from_slice(&5u32.to_le_bytes());
    let column = "  /*ёж*/ b := bump(".chars().count() as u32 + 1;
    expected.extend_from_slice(&column.to_le_bytes());
    expected.extend_from_slice(b"UNKNOWN_NAME");
    assert_eq!(c.call(b'G', bad.as_bytes()), expected);
    assert_eq!(c.call(b'P', CALL.as_bytes()), b"\x01INVALID_PACKAGE");
    assert_eq!(c.call(b'G', LOCAL_BODY.as_bytes()), [0, 2, 0]);
    assert_eq!(
        c.call(b'P', b"begin altora.tally.move_n(:a, :b); end;"),
        b"\x01UNKNOWN_NAME"
    );
    let params = [("P1", 1, 0), ("P2", 2, 0)];
    let plan = c.block(CALL, &params);
    let args = [In(Number(6)), Out(8)];
    c.run_block(plan, &args, &[Number(7)]);
    c.run_block(plan, &[In(Null), Out(8)], &[Null]);
    let changed = LOCAL_BODY.replace("default 1", "default 2");
    assert_eq!(c.call(b'G', changed.as_bytes()), [0, 2, 0]);
    assert_eq!(c.call(b'E', &packet(plan, &args)), b"\x01STALE_PACKAGE");
    assert_eq!(c.call(b'R', &plan.to_le_bytes()), [0]);
    let fresh = c.block(CALL, &params);
    c.run_block(fresh, &args, &[Number(8)]);
    assert_eq!(c.call(b'R', &fresh.to_le_bytes()), [0]);
    c.close();
}

mod package_insert {
    use super::*;
    use client_v5::disk::Sandbox;

    const DDL: &str = "--allow-package-ddl";
    const DICT: &str = "--package-dictionary";
    const WRITE: &str = "--allow-package-insert";
    const TABLE: &[u8] =
        b"create table altora.pick_request(request_id number primary key, need number not null)";
    const SUBMIT: &str = "begin altora.pick_api.submit(:k, :n, :status); end;";
    const LOOKUP: &str = "begin altora.pick_api.lookup(:k, :n); end;";
    const DISABLED: &[u8] = b"\x01PACKAGE_INSERT_DISABLED";

    fn install(c: &mut Multi) {
        let submit = "procedure submit(k in number, n in number, status out varchar2(16))";
        let lookup = "procedure lookup(k in number, n out number)";
        let spec = format!("create package altora.pick_api as {submit}; {lookup}; end;");
        let body = format!(
            "create package body altora.pick_api as
               {submit} as
               begin
                 insert into altora.pick_request values (k, n);
                 status := 'очередь';
               end submit;
               {lookup} as
               begin
                 select need into n from altora.pick_request where request_id = k;
               exception when no_data_found then n := null;
               end lookup;
             end pick_api;"
        );
        assert_eq!(c.call(b'D', TABLE), [0]);
        assert_eq!(c.call(b'G', spec.as_bytes()), [0, 1, 0]);
        assert_eq!(c.call(b'G', body.as_bytes()), [0, 2, 0]);
    }

    fn submit_plan(c: &mut Multi) -> u64 {
        c.block(SUBMIT, &[("K", 1, 0), ("N", 1, 0), ("STATUS", 2, LINE)])
    }

    fn submit_args(key: i64) -> [Slot<'static>; 3] {
        [In(Number(key)), In(Number(5)), Out(16)]
    }

    fn lookup(c: &mut Multi, key: i64, expected: Cell<'_>) {
        let plan = c.block(LOOKUP, &[("K", 1, 0), ("N", 2, 0)]);
        c.run_block(plan, &[In(Number(key)), Out(8)], &[expected]);
        assert_eq!(c.call(b'R', &plan.to_le_bytes()), [0]);
    }

    fn requests(c: &mut Multi, expected: &[[Cell<'_>; 2]]) {
        // У SELECT с v7 собственный формат описания столбцов.
        let reply = c.call(
            b'P',
            b"select request_id, need from altora.pick_request order by request_id",
        );
        assert_eq!(reply[0], 0, "{reply:?}");
        assert_eq!(reply[9], 1);
        let plan = u64::from_le_bytes(reply[1..9].try_into().unwrap());
        c.check_rows(plan, expected);
        assert_eq!(c.call(b'R', &plan.to_le_bytes()), [0]);
    }

    #[test]
    fn package_insert_flag_requires_typed_package_ddl_and_cannot_repeat() {
        for flags in [
            &[WRITE][..],
            &[DDL, WRITE],
            &["--typed-memory", WRITE],
            &["--typed-memory", DICT, WRITE],
            &["--typed-memory", DDL, WRITE, WRITE],
            &["--typed-memory", DDL, DICT, WRITE, WRITE],
        ] {
            let mut cmd = Command::new(BIN);
            cmd.args(["--port", "0"]).args(flags);
            assert!(rejected(&mut cmd, 2).starts_with("usage:"), "{flags:?}");
        }
    }

    #[test]
    fn package_ddl_can_install_a_writer_without_granting_execution() {
        let server = enabled();
        let mut c = Multi::handshake(&server, 12, 4095);
        install(&mut c);
        let plan = submit_plan(&mut c);
        assert_eq!(c.call(b'E', &packet(plan, &submit_args(101))), DISABLED);
        requests(&mut c, &[]);
        lookup(&mut c, 101, Null);
        assert_eq!(c.call(b'R', &plan.to_le_bytes()), [0]);
        c.close();
    }

    // Проверяем именно E на корректном плане P, в том числе на уже занятом ключе.
    // Запрет записи не мешает обычному DML и читающей процедуре того же пакета.
    fn denied(mut c: Multi) {
        let saved = [Number(101), Number(5)];
        requests(&mut c, &[saved]);
        lookup(&mut c, 101, Number(5));
        let insert = c.plan(
            "insert into altora.pick_request values (:id, :need)",
            2,
            &[],
            &["ID", "NEED"],
        );
        c.affected(insert, &[Number(90), Number(3)], 1);
        assert_eq!(c.call(b'R', &insert.to_le_bytes()), [0]);
        assert_eq!(c.call(b'T', b"savepoint keep"), [0]);
        let plan = submit_plan(&mut c);
        for key in [102, 101] {
            assert_eq!(c.call(b'E', &packet(plan, &submit_args(key))), DISABLED);
            requests(&mut c, &[[Number(90), Number(3)], saved]);
        }
        assert_eq!(c.call(b'R', &plan.to_le_bytes()), [0]);
        lookup(&mut c, 90, Number(3));
        lookup(&mut c, 102, Null);
        assert_eq!(c.call(b'T', b"rollback to keep"), [0]);
        assert_eq!(c.call(b'T', b"rollback"), [0]);
        requests(&mut c, &[saved]);
        c.close();
    }

    fn old_client(mut c: Multi) {
        // Повторный H не повышает уже согласованную версию или права.
        assert_eq!(c.call(b'H', &[12]), b"\x01ALREADY_OPEN");
        assert_eq!(
            c.call(b'G', b"alter package altora.pick_api compile body"),
            UNKNOWN
        );
        denied(c);
    }

    #[test]
    fn restored_package_insert_requires_server_permission_and_a_v12_session() {
        let db = Sandbox::new();
        let first = [Number(101), Number(5)];
        let second = [Number(102), Number(5)];
        {
            let server = db.start_with("--create-typed", &[DDL, DICT, WRITE]);
            let mut a = Multi::handshake(&server, 12, 4095);
            let mut b = Multi::handshake(&server, 12, 4095);
            install(&mut a);
            let plan = submit_plan(&mut a);
            let args = submit_args(101);
            a.run_block(plan, &args, &[Text("очередь")]);
            requests(&mut a, &[first]);
            requests(&mut b, &[]);
            assert_eq!(a.call(b'E', &packet(plan, &args)), b"\x01DUPLICATE_KEY");
            requests(&mut a, &[first]);
            requests(&mut b, &[]);
            assert_eq!(a.call(b'T', b"commit"), [0]);
            requests(&mut b, &[first]);
            a.close();
            b.close();
        }

        // При открытии используем сохранённое тело без повторного создания пакета.
        for flags in [&[DDL][..], &[DDL, DICT]] {
            let server = db.start_with("--open-typed", flags);
            denied(Multi::handshake(&server, 12, 4095));
        }
        {
            let server = db.start("--open-typed");
            assert_eq!(server.connect().call(b"H\x0c"), b"\x01BAD_VERSION");
            old_client(Multi::handshake(&server, 8, 127));
        }
        {
            // Словарь не требуется для записи. Разрешение v12 не передаётся соседям.
            let server = db.start_with("--open-typed", &[DDL, WRITE]);
            let mut a = Multi::handshake(&server, 12, 4095);
            assert_eq!(
                a.call(b'P', b"select status from user_objects"),
                b"\x01UNKNOWN_NAME"
            );
            let plan = submit_plan(&mut a);
            // С типизированной базой старые клиенты v1–7 не проходят даже H.
            let mut legacy = server.connect();
            for version in 1..=7 {
                assert_eq!(legacy.call(&[b'H', version]), b"\x01BAD_VERSION");
                assert_eq!(legacy.prepare(SUBMIT), b"\x01HANDSHAKE_REQUIRED");
            }
            drop(legacy);
            for version in 8..=10 {
                old_client(Multi::handshake(&server, version, (1 << (version - 1)) - 1));
            }
            for mask in [0, 512, 1024, 1536u32] {
                let mut hello = vec![b'H', 11];
                hello.extend_from_slice(&mask.to_le_bytes());
                old_client(Multi::negotiate(&server, &hello, 511 | mask));
            }
            requests(&mut a, &[first]);
            let args = submit_args(102);
            a.run_block(plan, &args, &[Text("очередь")]);
            requests(&mut a, &[first, second]);
            assert_eq!(a.call(b'T', b"rollback"), [0]);
            requests(&mut a, &[first]);
            a.run_block(plan, &args, &[Text("очередь")]);
            assert_eq!(a.call(b'T', b"commit"), [0]);
            assert_eq!(a.call(b'R', &plan.to_le_bytes()), [0]);
            a.close();
        }
        let server = db.start_with("--open-typed", &[DDL, DICT]);
        let mut c = Multi::handshake(&server, 12, 4095);
        requests(&mut c, &[first, second]);
        lookup(&mut c, 102, Number(5));
        let plan = submit_plan(&mut c);
        assert_eq!(c.call(b'E', &packet(plan, &submit_args(103))), DISABLED);
        requests(&mut c, &[first, second]);
        c.close();
    }
}
