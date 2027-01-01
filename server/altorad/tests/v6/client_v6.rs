//! Запускаем altorad отдельным процессом. Формат обычного SQL берём из тестов v4.
use super::*;
use Slot::*;

#[path = "../v12/client_v12.rs"]
mod client_v12;

const ENABLE: &str = "/* output */ BeGiN sys.dbms_output.enable(null); end;";
const DISABLE: &str = "begin sys.dbms_output.disable; end;";
const PUT: &str = "begin dbms_output.put_line(:msg); end;";
const GET: &str = "begin sys.dbms_output.get_line(:s, :n); end;";
const LINE: u32 = 32_767;

#[derive(Clone, Copy)]
enum Slot<'a> {
    In(Cell<'a>),
    Out(u32),
    InOut(Cell<'a>, u32),
}

fn packet(plan: u64, slots: &[Slot<'_>]) -> Vec<u8> {
    let mut args = plan.to_le_bytes().to_vec();
    args.extend_from_slice(&(slots.len() as u32).to_le_bytes());
    for &slot in slots {
        args.push(match slot {
            In(_) => 1,
            Out(_) => 2,
            InOut(_, _) => 3,
        });
        if let In(value) | InOut(value, _) = slot {
            encode(&mut args, &[value]);
        }
        if let Out(capacity) | InOut(_, capacity) = slot {
            args.extend_from_slice(&capacity.to_le_bytes());
        }
    }
    args
}

impl Multi {
    fn open_v6(server: &Server) -> Self {
        Self::handshake(server, 6, 31)
    }

    fn block(&mut self, sql: &str, params: &[(&str, u8, u32)]) -> u64 {
        let reply = self.call(b'P', sql.as_bytes());
        assert_eq!(reply[0], 0, "{reply:?}");
        let mut expected = vec![5, 0, 0, 0, 0];
        expected.extend_from_slice(&(params.len() as u32).to_le_bytes());
        for (name, _, _) in params {
            expected.push(name.len() as u8);
            expected.extend_from_slice(name.as_bytes());
        }
        for (_, direction, width) in params {
            expected.push(*direction);
            expected.extend_from_slice(&width.to_le_bytes());
        }
        assert_eq!(&reply[9..], expected);
        let id = u64::from_le_bytes(reply[1..9].try_into().unwrap());
        assert_ne!(id, 0);
        id
    }

    fn run_block(&mut self, plan: u64, slots: &[Slot<'_>], outputs: &[Cell<'_>]) {
        let mut expected = vec![0, 3];
        expected.extend_from_slice(&(outputs.len() as u32).to_le_bytes());
        for &value in outputs {
            // В ответе GET_LINE отличаем пустую строку от отсутствующей.
            if let Text("") = value {
                expected.extend_from_slice(&[2, 0, 0, 0, 0]);
            } else {
                encode(&mut expected, &[value]);
            }
        }
        assert_eq!(self.call(b'E', &packet(plan, slots)), expected);
    }

    fn output_plans(&mut self) -> (u64, u64) {
        let enable = self.block(ENABLE, &[]);
        self.run_block(enable, &[], &[]);
        let put = self.block(PUT, &[("MSG", 1, LINE)]);
        let get = self.block(GET, &[("S", 2, LINE), ("N", 2, 0)]);
        (put, get)
    }

    fn check_line(&mut self, get: u64, line: Option<&str>) {
        self.run_block(
            get,
            &[Out(LINE), Out(4)],
            &[line.map_or(Null, Text), Number(i64::from(line.is_none()))],
        );
    }
}

#[test]
fn v6_output_is_private_and_independent_of_dml() {
    let server = Server::start();
    let mut a = Multi::open_v6(&server);
    let mut b = Multi::open_v6(&server);
    let (put, get) = a.output_plans();
    let (_, other) = b.output_plans();
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let insert = a.plan(INSERT, 2, &[], &["ID", "LABEL", "GRP"]);
    let left = a.table_select(8);
    let right = b.table_select(8);
    let row = [Number(1), Text("ёж"), Number(7)];
    a.affected(insert, &row, 1);
    a.run_block(put, &[In(Text("Кириллица"))], &[]);
    a.run_block(put, &[In(Null)], &[]);
    a.check_rows(left, &[row]);
    b.check_rows::<3>(right, &[]);
    assert_eq!(a.call(b'T', b"rollback"), [0]);
    a.check_rows::<3>(left, &[]);
    b.check_line(other, None);
    a.check_line(get, Some("Кириллица"));
    a.check_line(get, Some(""));
    a.check_line(get, None);
    a.affected(insert, &row, 1);
    a.run_block(put, &[In(Text("one"))], &[]);
    a.run_block(put, &[In(Text("two"))], &[]);
    assert_eq!(a.call(b'T', b"commit"), [0]);
    b.check_rows(right, &[row]);
    a.check_line(get, Some("one"));
    a.check_line(get, Some("two"));
    a.run_block(put, &[In(Text("erase"))], &[]);
    let disable = a.block(DISABLE, &[]);
    a.run_block(disable, &[], &[]);
    a.check_line(get, None);
    a.close();
    b.close();
}

#[test]
fn v6_invalid_slots_preserve_queue() {
    let server = Server::start();
    let mut a = Multi::open_v6(&server);
    let (put, get) = a.output_plans();
    let valid = packet(get, &[Out(4), Out(4)]);
    let mut trailing = valid.clone();
    trailing.push(0);
    let mut invalid_utf8 = packet(put, &[In(Text("x"))]);
    *invalid_utf8.last_mut().unwrap() = 0xff;
    let mut nul = invalid_utf8.clone();
    *nul.last_mut().unwrap() = 0;
    for (args, code) in [
        (trailing, "BAD_REQUEST"),
        (valid[..valid.len() - 1].to_vec(), "BAD_REQUEST"),
        (packet(get, &[Out(4)]), "BAD_REQUEST"),
        (packet(get, &[Out(4); 33]), "BAD_REQUEST"),
        (packet(get, &[In(Text("ok")), Out(4)]), "BAD_REQUEST"),
        (packet(get, &[Out(4), InOut(Number(1), 4)]), "BAD_REQUEST"),
        (packet(get, &[Out(4), Out(3)]), "OUT_CAPACITY"),
        (packet(get, &[Out(3), Out(4)]), "OUT_CAPACITY"),
        (packet(put, &[In(Number(1))]), "TYPE_MISMATCH"),
        (invalid_utf8, "BAD_ENCODING"),
        (nul, "BAD_REQUEST"),
        (packet(put, &[In(Text(&"a".repeat(32_768)))]), "BAD_REQUEST"),
    ] {
        a.run_block(put, &[In(Text("ёж"))], &[]);
        assert_eq!(a.call(b'E', &args), format!("\x01{code}").as_bytes());
        a.check_line(get, Some("ёж"));
        a.check_line(get, None);
    }
    let long = "x".repeat(32_767);
    a.run_block(put, &[In(Text(&long))], &[]);
    a.run_block(get, &[Out(u32::MAX), Out(4)], &[Text(&long), Number(0)]);
    a.close();
}

#[test]
fn v6_branches_inout_and_late_error_are_atomic() {
    let server = Server::start();
    let mut a = Multi::open_v6(&server);
    let (put, get) = a.output_plans();
    a.run_block(put, &[In(Text("first"))], &[]);
    let sql = "begin if :flag = 1 then dbms_output.get_line(status=>:rc, line=>:s);
               else dbms_output.put_line(:S); end if; end;";
    let block = a.block(sql, &[("FLAG", 1, 0), ("RC", 2, 0), ("S", 3, LINE)]);
    assert_eq!(
        a.call(b'P', sql.replace("put_line", "unknown").as_bytes()),
        b"\x01UNKNOWN_NAME"
    );
    let twice = a.block(
        "begin dbms_output.get_line(:s,:n); dbms_output.get_line(:t,:n); end;",
        &[("S", 2, LINE), ("N", 2, 0), ("T", 2, LINE)],
    );
    a.run_block(put, &[In(Text("second"))], &[]);
    assert_eq!(
        a.call(b'E', &packet(twice, &[Out(10), Out(4), Out(2)])),
        b"\x01OUT_CAPACITY"
    );
    a.run_block(
        block,
        &[In(Number(1)), Out(4), InOut(Text("unused"), 6)],
        &[Number(0), Text("first")],
    );
    a.check_line(get, Some("second"));
    a.check_line(get, None);
    a.run_block(
        block,
        &[In(Number(0)), Out(4), InOut(Text("third"), 5)],
        &[Null, Text("third")],
    );
    a.check_line(get, Some("third"));
    a.close();
}

#[test]
fn v6_registry_ownership_limits_and_legacy_versions() {
    let server = Server::start();
    for version in [1, 2] {
        let mut old = server.connect();
        assert_eq!(old.call(&[b'H', version]), [0, version]);
        assert_eq!(old.prepare(ENABLE), b"\x01SYNTAX");
        old.close();
    }
    for mut old in [
        Multi::open(&server),
        Multi::open_v4(&server),
        Multi::handshake(&server, 5, 15),
    ] {
        assert_eq!(old.call(b'P', ENABLE.as_bytes()), b"\x01SYNTAX");
        old.close();
    }
    let mut a = Multi::open_v6(&server);
    let mut b = Multi::open_v6(&server);
    let select = a.plan("select 1 as n from dual", 1, &[("N", 0)], &[]);
    let cursor = a.cursor(select, &[]);
    let plan = a.block(ENABLE, &[]);
    let args = packet(plan, &[]);
    assert_eq!(b.call(b'E', &args), b"\x01NO_STATEMENT");
    assert_eq!(b.call(b'R', &plan.to_le_bytes()), [0]);
    for _ in 2..16 {
        a.block(DISABLE, &[]);
    }
    assert_eq!(a.call(b'P', ENABLE.as_bytes()), b"\x01STATEMENT_LIMIT");
    assert_eq!(a.call(b'P', b"select 2 from dual"), b"\x01STATEMENT_LIMIT");
    a.run_block(plan, &[], &[]);
    assert_eq!(a.call(b'F', &plan.to_le_bytes()), b"\x01NO_CURSOR");
    assert_eq!(a.call(b'R', &plan.to_le_bytes()), [0]);
    assert_eq!(a.call(b'E', &args), b"\x01NO_STATEMENT");
    a.block(ENABLE, &[]);
    a.fetch_typed(cursor, 1, &[[Number(1)]]);
    a.close();
    b.close();
}

#[test]
fn v6_chararr_batches_use_scalar_slots_and_keep_live_select() {
    let server = Server::start();
    let mut a = Multi::open_v6(&server);
    let mut b = Multi::open_v6(&server);
    let select = a.plan("select 23 as k from dual", 1, &[("K", 0)], &[]);
    let cursor = a.cursor(select, &[]);
    let control = a.block(
        "begin if :mode = 7 then sys.dbms_output.enable(buffer_size => :bytes);
         else sys.dbms_output.disable; end if; end;",
        &[("MODE", 1, 0), ("BYTES", 1, 0)],
    );
    let put = a.block(PUT, &[("MSG", 1, LINE)]);
    let sql = "declare spool sys.dbms_output.chararr;
        begin
            :qty := 2;
            sys.dbms_output.get_lines(numlines => :qty, lines => spool);
            if :qty > 0 then :first := spool(1); end if;
            if :qty > 1 then :last := spool(2); end if;
        end;";
    let params = [("QTY", 2, 0), ("FIRST", 2, LINE), ("LAST", 2, LINE)];
    let batch = a.block(sql, &params);
    let mut old = Multi::handshake(&server, 5, 15);
    assert_eq!(old.call(b'P', sql.as_bytes()), b"\x01SYNTAX");
    old.close();
    let (put_other, _) = b.output_plans();
    let other = b.block(sql, &params);
    let slots = [Out(4), Out(5), Out(4)];
    let enable = [In(Number(7)), In(Number(4093))];
    a.run_block(control, &enable, &[]);
    for value in [Text("start"), Text("юг"), Null] {
        a.run_block(put, &[In(value)], &[]);
    }
    b.run_block(put_other, &[In(Text("solo"))], &[]);
    b.run_block(other, &slots, &[Number(1), Text("solo"), Null]);
    assert_eq!(
        a.call(b'P', sql.replace("spool(2)", "spool(0)").as_bytes()),
        b"\x01ARRAY_INDEX"
    );
    assert_eq!(
        a.call(b'E', &packet(batch, &[In(Number(2)), Out(5), Out(4)])),
        b"\x01BAD_REQUEST"
    );
    assert_eq!(
        a.call(b'E', &packet(batch, &[Out(4), Out(5), Out(3)])),
        b"\x01OUT_CAPACITY"
    );
    a.run_block(batch, &slots, &[Number(2), Text("start"), Text("юг")]);
    a.run_block(batch, &slots, &[Number(1), Text(""), Null]);
    a.run_block(batch, &slots, &[Number(0), Null, Null]);

    a.run_block(put, &[In(Text("drop"))], &[]);
    a.run_block(control, &[In(Number(8)), In(Null)], &[]);
    a.run_block(put, &[In(Text("skip"))], &[]);
    a.run_block(control, &enable, &[]);
    a.run_block(put, &[In(Text("new"))], &[]);
    a.run_block(batch, &slots, &[Number(1), Text("new"), Null]);
    a.fetch_typed(cursor, 1, &[[Number(23)]]);
    a.close();
    b.close();
}

#[test]
fn v6_clients_cannot_choose_a_principal_or_use_a_peers_plan() {
    let server = Server::start();
    assert_eq!(server.connect().call(b"H\x06ALPHA"), b"\x01BAD_VERSION");
    let mut a = Multi::open_v6(&server);
    let mut b = Multi::open_v6(&server);
    let user = "select user from dual";
    let plan = a.plan(user, 1, &[("USER", 6)], &[]);
    assert_eq!(b.call(b'E', &execution(plan, &[])), b"\x01NO_STATEMENT");
    assert_eq!(b.call(b'P', b"set user beta"), b"\x01SYNTAX");
    let other = b.plan(user, 1, &[("USER", 6)], &[]);
    a.check_rows(plan, &[[Text("ALTORA")]]);
    b.check_rows(other, &[[Text("ALTORA")]]);
    a.close();
    b.close();
}

#[test]
fn v6_select_into_uses_the_connection_transaction_and_reuses_failed_plan() {
    let server = Server::start();
    let mut a = Multi::open_v6(&server);
    let mut b = Multi::open_v6(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let insert = a.plan(INSERT, 2, &[], &["ID", "LABEL", "GRP"]);
    let sql = "declare v number := :key; begin
        select label into :result from app.t where grp = v;
        end;";
    let params = [("KEY", 1, 0), ("RESULT", 2, LINE)];
    let left = a.block(sql, &params);
    let right = b.block(sql, &params);
    let slots = [In(Number(5)), Out(8)];
    a.affected(insert, &[Number(1), Text("ёж"), Number(5)], 1);
    a.run_block(left, &slots, &[Text("ёж")]);
    assert_eq!(b.call(b'E', &packet(right, &slots)), b"\x01NO_DATA_FOUND");
    assert_eq!(a.call(b'T', b"savepoint keep"), [0]);
    a.affected(insert, &[Number(2), Text("б"), Number(5)], 1);
    assert_eq!(a.call(b'E', &packet(left, &slots)), b"\x01TOO_MANY_ROWS");
    assert_eq!(a.call(b'T', b"rollback to keep"), [0]);
    a.run_block(left, &slots, &[Text("ёж")]);
    assert_eq!(a.call(b'T', b"commit"), [0]);
    b.run_block(right, &slots, &[Text("ёж")]);
    let handled = b.block(
        &sql.replace(
            "end;",
            "exception when no_data_found then :RESULT := 'нет'; end;",
        ),
        &params,
    );
    b.run_block(handled, &[In(Number(6)), Out(6)], &[Text("нет")]);
    assert_eq!(a.call(b'R', &left.to_le_bytes()), [0]);
    assert_eq!(a.call(b'E', &packet(left, &slots)), b"\x01NO_STATEMENT");
    a.close();
    b.close();
}

#[test]
fn v6_text_cast_reports_width_and_keeps_neighbor_cursor() {
    let server = Server::start();
    let sql = "select cast(:p as varchar2(16)) as v,:n as k from dual";
    for version in [1, 2] {
        let mut old = server.connect();
        assert_eq!(old.call(&[b'H', version]), [0, version]);
        assert_eq!(old.prepare(sql), b"\x01UNKNOWN_NAME");
        old.close();
    }
    for mut old in [
        Multi::open(&server),
        Multi::open_v4(&server),
        Multi::handshake(&server, 5, 15),
    ] {
        assert_eq!(old.call(b'P', sql.as_bytes()), b"\x01UNKNOWN_NAME");
        old.close();
    }
    let mut a = Multi::open_v6(&server);
    let plan = a.plan(sql, 1, &[("V", 16), ("K", 0)], &["P", "N"]);
    let neighbor = a.plan("select 1 as n from dual", 1, &[("N", 0)], &[]);
    let kept = a.cursor(neighbor, &[]);
    for value in [Null, Text("АБВГДЕЁЖ"), Text("Я"), Null, Text("abc")] {
        let c = a.cursor(plan, &[value, Number(-2)]);
        a.fetch_typed(c, 2, &[[value, Number(-2)]]);
    }
    for (args, code) in [
        (execution(plan, &[Number(1), Number(2)]), "TYPE_MISMATCH"),
        (
            execution(plan, &[Text("АБВГДЕЁЖ1"), Number(2)]),
            "STRING_LENGTH",
        ),
        (execution(plan, &[Null]), "BIND_COUNT"),
        (execution(plan, &[Text("x\0"), Number(1)]), "BAD_REQUEST"),
    ] {
        assert_eq!(a.call(b'E', &args), format!("\x01{code}").as_bytes());
    }
    let mut invalid = execution(plan, &[Null, Number(1)]);
    invalid.splice(12..13, [2, 0, 0, 0, 0]);
    assert_eq!(a.call(b'E', &invalid), b"\x01BAD_REQUEST");
    let c = a.cursor(plan, &[Text("ёж"), Number(8)]);
    a.fetch_typed(c, 2, &[[Text("ёж"), Number(8)]]);
    a.fetch_typed(kept, 1, &[[Number(1)]]);
    a.close();
}

#[path = "ac025.rs"]
mod ac025;
