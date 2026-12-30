//! Тесты v4 через отдельный процесс altorad и общие клиентские кадры v3.
use super::*;
use Cell::*;

#[path = "../v5/client_v5.rs"]
mod client_v5;
#[path = "../v6/client_v6.rs"]
mod client_v6;

const CREATE: &str =
    "create table app.t (id number primary key, label varchar2(8), grp number not null)";
const INSERT: &str = "insert into app.t values (:id, :label, :grp)";
const UPDATE: &str = "update app.t set label = :v where grp = :g";
const DELETE: &str = "delete from app.t where id = :id";
const SELECT: &str = "select id, label, grp from app.t order by id";

#[derive(Clone, Copy)]
enum Cell<'a> {
    Null,
    Number(i64),
    Text(&'a str),
}

fn encode(out: &mut Vec<u8>, cells: &[Cell<'_>]) {
    for cell in cells {
        match cell {
            Null | Text("") => out.push(0),
            Number(n) => {
                out.push(1);
                out.extend_from_slice(&n.to_le_bytes());
            }
            Text(s) => {
                out.push(2);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
        }
    }
}

fn execution(statement: u64, binds: &[Cell<'_>]) -> Vec<u8> {
    let mut args = statement.to_le_bytes().to_vec();
    args.extend_from_slice(&(binds.len() as u32).to_le_bytes());
    encode(&mut args, binds);
    args
}

impl Multi {
    fn open_v4(server: &Server) -> Self {
        Self::handshake(server, 4, 7)
    }

    fn plan(&mut self, sql: &str, kind: u8, columns: &[(&str, u32)], params: &[&str]) -> u64 {
        let reply = self.call(b'P', sql.as_bytes());
        assert_eq!(reply[0], 0, "{sql}: {reply:?}");
        let mut expected = vec![kind];
        expected.extend_from_slice(&(columns.len() as u32).to_le_bytes());
        for (name, _) in columns {
            expected.push(name.len() as u8);
            expected.extend_from_slice(name.as_bytes());
        }
        expected.extend_from_slice(&(params.len() as u32).to_le_bytes());
        for name in params {
            expected.push(name.len() as u8);
            expected.extend_from_slice(name.as_bytes());
        }
        for (_, width) in columns {
            expected.extend_from_slice(&width.to_le_bytes());
        }
        assert_eq!(&reply[9..], expected, "{sql}");
        let statement = u64::from_le_bytes(reply[1..9].try_into().unwrap());
        assert_ne!(statement, 0);
        statement
    }

    fn table_select(&mut self, width: u32) -> u64 {
        self.plan(SELECT, 1, &[("ID", 0), ("LABEL", width), ("GRP", 0)], &[])
    }

    fn affected(&mut self, statement: u64, binds: &[Cell<'_>], count: u64) {
        let mut expected = vec![0, 2];
        expected.extend_from_slice(&count.to_le_bytes());
        assert_eq!(self.call(b'E', &execution(statement, binds)), expected);
    }

    fn cursor(&mut self, statement: u64, binds: &[Cell<'_>]) -> u64 {
        let reply = self.call(b'E', &execution(statement, binds));
        assert_eq!(&reply[..2], &[0, 1], "{reply:?}");
        let cursor = u64::from_le_bytes(reply[2..].try_into().unwrap());
        assert_ne!(cursor, 0);
        cursor
    }

    fn fetch_typed<const N: usize>(&mut self, cursor: u64, limit: u32, rows: &[[Cell<'_>; N]]) {
        let mut expected = vec![0];
        expected.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for row in rows {
            encode(&mut expected, row);
        }
        let mut args = cursor.to_le_bytes().to_vec();
        args.extend_from_slice(&limit.to_le_bytes());
        assert_eq!(self.call(b'F', &args), expected);
    }

    fn check_rows<const N: usize>(&mut self, statement: u64, rows: &[[Cell<'_>; N]]) {
        let cursor = self.cursor(statement, &[]);
        self.fetch_typed(cursor, 100, rows);
        self.fetch_typed::<N>(cursor, 1, &[]);
    }
}

#[test]
fn v4_table_lifecycle_and_atomic_dml() {
    let server = Server::start();
    let mut a = Multi::open_v4(&server);
    let mut b = Multi::open_v4(&server);
    table_lifecycle(&mut a, &mut b, |_| {});
    a.close();
    b.close();
}

fn table_lifecycle(a: &mut Multi, b: &mut Multi, commit: impl Fn(&mut Multi)) {
    assert_ne!(a.session, b.session);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let select = b.table_select(8);
    let insert = a.plan(INSERT, 2, &[], &["ID", "LABEL", "GRP"]);
    let update = a.plan(UPDATE, 3, &[], &["V", "G"]);
    let conflict = a.plan("update app.t set id = 9 where grp = 7", 3, &[], &[]);
    let delete = a.plan(DELETE, 4, &[], &["ID"]);
    let mut rows = [
        [Number(1), Text("ёж"), Number(7)],
        [Number(2), Null, Number(7)],
        [Number(3), Text("x"), Number(8)],
    ];
    b.check_rows::<3>(select, &[]);
    for (i, row) in rows.iter().enumerate() {
        a.affected(insert, row, 1);
        commit(a);
        b.check_rows(select, &rows[..=i]);
    }
    a.affected(update, &[Text("y"), Number(9)], 0);
    commit(a);
    b.check_rows(select, &rows);
    a.affected(update, &[Text("y"), Number(7)], 2);
    commit(a);
    rows[0][1] = Text("y");
    rows[1][1] = Text("y");
    b.check_rows(select, &rows);
    assert_eq!(
        a.call(b'E', &execution(conflict, &[])),
        b"\x01DUPLICATE_KEY"
    );
    b.check_rows(select, &rows);
    let remaining = [rows[0], rows[2]];
    for count in [1, 0] {
        a.affected(delete, &[Number(2)], count);
        commit(a);
        b.check_rows(select, &remaining);
    }

    // A stale table must take precedence over errors in the predicate.
    let filtered = b.plan(
        "select id from app.t where id = :x + 1",
        1,
        &[("ID", 0)],
        &["X"],
    );
    let overflow = execution(filtered, &[Number(i64::MAX)]);
    assert_eq!(b.call(b'E', &overflow), b"\x01NUMERIC_OVERFLOW");
    let other = b.table_select(8);
    let open = b.cursor(other, &[]);
    b.fetch_typed(open, 1, &remaining[..1]);
    assert_eq!(a.call(b'D', b"drop table app.t"), [0]);
    assert_eq!(b.call(b'P', SELECT.as_bytes()), b"\x01NO_TABLE");
    assert_eq!(a.call(b'D', CREATE.replace("(8)", "(16)").as_bytes()), [0]);
    assert_eq!(b.call(b'E', &execution(select, &[])), b"\x01STALE_TABLE");
    assert_eq!(b.call(b'E', &overflow), b"\x01STALE_TABLE");
    for args in [
        execution(insert, &rows[0]),
        execution(update, &[Text("y"), Number(7)]),
        execution(delete, &[Number(1)]),
    ] {
        assert_eq!(a.call(b'E', &args), b"\x01STALE_TABLE");
    }
    b.fetch_typed(open, 1, &remaining[1..]);
    b.fetch_typed::<3>(open, 1, &[]);
    let new = b.table_select(16);
    b.check_rows::<3>(new, &[]);
}

#[test]
fn v4_malformed_binds_cannot_write_or_keep_a_previous_cursor() {
    let server = Server::start();
    let mut c = Multi::open_v4(&server);
    assert_eq!(c.call(b'D', &[0xff]), b"\x01BAD_ENCODING");
    assert_eq!(c.call(b'D', &vec![b' '; 65_537]), b"\x01SQL_LENGTH");
    assert_eq!(
        c.call(b'D', b"create table t (n number, s varchar2(8))"),
        [0]
    );
    assert_eq!(
        c.call(b'D', b"drop table t; create table t (n number)"),
        b"\x01SYNTAX"
    );
    let insert = c.plan("insert into t values (null, :s)", 2, &[], &["S"]);
    let select = c.plan("select * from t", 1, &[("N", 0), ("S", 8)], &[]);
    for (cell, error) in [
        (&[][..], "BAD_REQUEST"),
        (&[3], "BAD_REQUEST"),
        (&[1, 1], "BAD_REQUEST"),
        (&[2, 0, 0, 0, 0], "BAD_REQUEST"),
        (&[2, 2, 0, 0, 0, b'x'], "BAD_REQUEST"),
        (&[2, 1, 0, 0, 0, 0], "BAD_REQUEST"),
        (&[2, 1, 0, 0, 0, 0xff], "BAD_ENCODING"),
        (&[2, 1, 0, 0, 0, b'x', 0], "BAD_REQUEST"),
    ] {
        let mut args = insert.to_le_bytes().to_vec();
        args.extend_from_slice(&1u32.to_le_bytes());
        args.extend_from_slice(cell);
        assert_eq!(c.call(b'E', &args), format!("\x01{error}").as_bytes());
    }
    assert_eq!(
        c.call(b'E', &execution(insert, &[Null; 33])),
        b"\x01BAD_REQUEST"
    );
    assert_eq!(
        c.call(b'E', &execution(insert, &[Text(&"x".repeat(4001))])),
        b"\x01BAD_REQUEST"
    );
    assert_eq!(c.call(b'E', &execution(insert, &[])), b"\x01BIND_COUNT");
    assert_eq!(
        c.call(b'E', &execution(insert, &[Number(1)])),
        b"\x01TYPE_MISMATCH"
    );
    c.check_rows::<2>(select, &[]);
    c.affected(insert, &[Text("")], 1);
    let cursor = c.cursor(select, &[]);
    assert_eq!(c.call(b'E', &select.to_le_bytes()), b"\x01BAD_REQUEST");
    assert_eq!(c.call(b'F', &cursor.to_le_bytes()), b"\x01NO_CURSOR");
    c.check_rows(select, &[[Null, Null]]);
    c.close();
}

#[test]
fn v4_fetch_over_one_mib_closes_only_that_cursor() {
    let server = Server::start();
    let mut c = Multi::open_v4(&server);
    assert_eq!(c.call(b'D', b"create table wide (s varchar2(4000))"), [0]);
    let insert = c.plan("insert into wide values (:s)", 2, &[], &["S"]);
    let text = "я".repeat(2000);
    for _ in 0..9 {
        c.affected(insert, &[Text(&text)], 1);
    }
    // 8 строк по 32 поля помещаются в кадр, 9 превышают лимит.
    let sql = format!("select {} from wide", ["s"; 32].join(","));
    let wide = c.plan(&sql, 1, &[("S", 4000); 32], &[]);
    let other = c.plan("select s from wide", 1, &[("S", 4000)], &[]);
    let live = c.cursor(other, &[]);
    let cursor = c.cursor(wide, &[]);
    let mut args = cursor.to_le_bytes().to_vec();
    args.extend_from_slice(&9u32.to_le_bytes());
    assert_eq!(c.call(b'F', &args), b"\x01FRAME_SIZE");
    assert_eq!(c.call(b'F', &args), b"\x01NO_CURSOR");
    c.fetch_typed(live, 1, &[[Text(&text)]]);
    let cursor = c.cursor(wide, &[]);
    c.fetch_typed(cursor, 8, &[[Text(&text); 32]; 8]);
    c.fetch_typed(cursor, 1, &[[Text(&text); 32]]);
    c.close();
}

#[test]
fn v4_legacy_clients_cannot_modify_tables() {
    let server = Server::start();
    let mut owner = Multi::open_v4(&server);
    assert_eq!(owner.call(b'D', CREATE.as_bytes()), [0]);
    let insert = owner.plan(INSERT, 2, &[], &["ID", "LABEL", "GRP"]);
    let row = [Number(1), Text("x"), Number(7)];
    owner.affected(insert, &row, 1);
    let select = owner.table_select(8);
    let writes = [
        "insert into app.t values (2,null,7)",
        "update app.t set label='y' where id=1",
        "delete from app.t where id=1",
    ];
    for version in [1, 2] {
        let mut old = server.connect();
        assert_eq!(old.call(&[b'H', version]), [0, version]);
        assert_eq!(old.call(b"Ddrop table app.t"), b"\x01UNKNOWN_OPCODE");
        for sql in writes {
            assert_eq!(old.prepare(sql), b"\x01SYNTAX");
            assert_eq!(old.execute(&[]), b"\x01NO_STATEMENT");
        }
        old.close();
        owner.check_rows(select, &[row]);
    }
    let mut old = Multi::open(&server);
    assert_eq!(old.call(b'D', b"drop table app.t"), b"\x01UNKNOWN_OPCODE");
    for sql in writes {
        assert_eq!(old.call(b'P', sql.as_bytes()), b"\x01SYNTAX");
    }
    old.close();
    owner.check_rows(select, &[row]);
    owner.close();
}

#[test]
fn v4_request_ids_and_plan_ownership() {
    let server = Server::start();
    let mut a = Multi::open_v4(&server);
    let mut b = Multi::open_v4(&server);
    let statement = a.plan("select :x as n from dual", 1, &[("N", 0)], &["X"]);
    let args = execution(statement, &[Number(1)]);
    assert_eq!(b.call(b'E', &args), b"\x01NO_STATEMENT");
    for bind in [Null, Text("1")] {
        assert_eq!(
            a.call(b'E', &execution(statement, &[bind])),
            b"\x01TYPE_MISMATCH"
        );
    }
    let cursor = a.cursor(statement, &[Number(i64::MIN)]);
    assert_eq!(a.cancel(a.request), b"\x01NO_REQUEST");
    assert_eq!(b.call(b'F', &cursor.to_le_bytes()), b"\x01NO_CURSOR");
    a.request -= 1;
    assert_eq!(
        a.call(b'R', &statement.to_le_bytes()),
        b"\x01BAD_REQUEST_ID"
    );
    a.fetch_typed(cursor, 1, &[[Number(i64::MIN)]]);
    assert_eq!(a.call(b'X', &cursor.to_le_bytes()), [0]);
    assert_eq!(a.call(b'F', &cursor.to_le_bytes()), b"\x01NO_CURSOR");
    assert_eq!(a.call(b'R', &statement.to_le_bytes()), [0]);
    assert_eq!(a.call(b'E', &args), b"\x01NO_STATEMENT");
    a.close();
    b.close();
}

#[test]
fn v4_dml_shares_plan_limit_without_displacing_cursors() {
    let server = Server::start();
    let mut c = Multi::open_v4(&server);
    assert_eq!(c.call(b'D', CREATE.as_bytes()), [0]);
    let select = c.table_select(8);
    let cursor = c.cursor(select, &[]);
    let insert = c.plan(INSERT, 2, &[], &["ID", "LABEL", "GRP"]);
    for _ in 2..16 {
        c.plan(DELETE, 4, &[], &["ID"]);
    }
    assert_eq!(c.call(b'P', UPDATE.as_bytes()), b"\x01STATEMENT_LIMIT");
    let row = [Number(1), Text("ёж"), Number(7)];
    c.affected(insert, &row, 1);
    c.fetch_typed::<3>(cursor, 1, &[]);
    assert_eq!(c.call(b'R', &insert.to_le_bytes()), [0]);
    let filtered = c.plan(
        "select id from app.t where grp = :g",
        1,
        &[("ID", 0)],
        &["G"],
    );
    let matched = c.cursor(filtered, &[Number(7)]);
    c.fetch_typed(matched, 1, &[[Number(1)]]);
    c.check_rows(select, &[row]);
    c.close();
}
