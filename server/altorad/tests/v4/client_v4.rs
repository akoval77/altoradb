//! Тесты v4 через отдельный процесс altorad и общие клиентские кадры v3.
use super::*;

#[path = "../v5/client_v5.rs"]
mod client_v5;
#[path = "../v6/client_v6.rs"]
mod client_v6;
#[path = "../v7/client_v7.rs"]
mod client_v7;

include!("lifecycle.rs");

impl Multi {
    fn open_v4(server: &Server) -> Self {
        Self::handshake(server, 4, 7)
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
