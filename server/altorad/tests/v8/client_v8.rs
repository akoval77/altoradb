//! Временная и дисковая базы с типизированными колонками. Кадры SELECT имеют формат v7.
use super::*;
#[path = "../v10/client_v10.rs"]
mod client_v10;
#[path = "../v11/client_v11.rs"]
mod client_v11;
#[path = "../v9/client_v9.rs"]
mod client_v9;
#[path = "join.rs"]
mod join;

fn typed_server() -> Server {
    Server::launch(Command::new(BIN).args(["--port", "0", "--typed-memory"]))
}

fn reject_legacy(server: &Server) {
    let mut client = server.connect();
    for version in 1..=7 {
        assert_eq!(client.call(&[b'H', version]), b"\x01BAD_VERSION");
        for sql in [
            b"Pselect 1 from dual".as_slice(),
            b"Dcreate table t(id number)",
            b"E",
            b"Tcommit",
        ] {
            assert_eq!(client.call(sql), b"\x01HANDSHAKE_REQUIRED");
        }
    }
    for bad in [
        b"H".as_slice(),
        b"H\x08\0",
        b"H\x09\0",
        b"H\x0a\0",
        b"H\x0b",
    ] {
        assert_eq!(client.call(bad), b"\x01BAD_VERSION");
    }
    let hello = client.call(b"H\x08");
    assert_eq!(hello.len(), 32);
    assert_eq!(&hello[..6], &[0, 8, 127, 0, 0, 0]);
}

#[test]
fn v8_handshake_depends_on_database_even_before_ddl() {
    let plain = Server::start();
    let mut client = plain.connect();
    assert_eq!(client.call(b"H\x08"), b"\x01BAD_VERSION");
    assert_eq!(client.prepare(SQL), b"\x01HANDSHAKE_REQUIRED");
    assert_eq!(client.call(b"H\x01"), [0, 1]);
    client.close();

    let server = typed_server();
    reject_legacy(&server);
    let mut c = Multi::handshake(&server, 8, 127);
    assert_eq!(c.call(b'H', &[7]), b"\x01ALREADY_OPEN");
    assert_eq!(c.call(b'H', &[8]), b"\x01ALREADY_OPEN");
    assert_eq!(c.call(b'D', b"create table t(id number, d date)"), [0]);
    let insert = c.plan("insert into t values (1,null)", 2, &[], &[]);
    c.affected(insert, &[], 1);
    assert_eq!(c.call(b'T', b"commit"), [0]);
    reject_legacy(&server);
    c.close();
}

#[test]
fn v8_disk_reopens_committed_decimal_and_date() {
    use super::super::client_v5::disk::Sandbox;

    let db = Sandbox::new();
    let server = db.start("--create-typed");
    reject_legacy(&server);
    let mut c = Multi::handshake(&server, 8, 127);
    let ddl = b"create table ledger(amount number(5,2), d date)";
    assert_eq!(c.call(b'D', ddl), [0]);
    let insert = c.plan(
        "insert into ledger values (cast(-12.305 as number(5,2)),
         to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS'))",
        2,
        &[],
        &[],
    );
    c.affected(insert, &[], 1);
    assert_eq!(c.call(b'T', b"commit"), [0]);
    let pending = c.plan("insert into ledger values (null, null)", 2, &[], &[]);
    c.affected(pending, &[], 1);
    c.close();
    drop(server);

    let server = db.start("--open-typed");
    reject_legacy(&server);
    let mut c = Multi::handshake(&server, 8, 127);
    let plan = select(
        &mut c,
        "select amount, d from ledger",
        &["AMOUNT", "D"],
        &[],
        &[[3, 2, 5, 2, 16, 0, 0, 0], [4, 2, 0, 0, 7, 0, 0, 0]],
    );
    let cursor = c.cursor(plan, &[]);
    let mut row = vec![0, 1, 0, 0, 0, 3];
    row.extend_from_slice(&(-1231i128).to_le_bytes());
    row.extend_from_slice(&[4, 0xe8, 7, 2, 29, 23, 59, 59]);
    assert_eq!(fetch(&mut c, cursor, 2), row);
    assert_eq!(fetch(&mut c, cursor, 2), [0; 5]);
    c.close();
}

#[test]
fn v8_input_tags_stay_at_null_integer_and_text() {
    let server = typed_server();
    let mut c = Multi::handshake(&server, 8, 127);
    let text = select(
        &mut c,
        "select cast(:p as varchar2(4)) as s from dual",
        &["S"],
        &["P"],
        &[[2, 0, 0, 0, 4, 0, 0, 0]],
    );
    let empty = c.cursor(text, &[Null]);
    c.fetch_typed(empty, 1, &[[Null]]);
    let live = c.cursor(text, &[Text("ok")]);
    let plan = select(&mut c, "select :v as n from dual", &["N"], &["V"], &[NUM]);
    let old = c.cursor(plan, &[Number(1)]);
    let mut decimal = vec![3];
    decimal.extend_from_slice(&(-1231i128).to_le_bytes());
    for cell in [decimal, vec![4, 0xe8, 7, 2, 29, 23, 59, 59]] {
        let mut bad = execution(plan, &[Null]);
        bad.pop();
        bad.extend_from_slice(&cell);
        assert_eq!(c.call(b'E', &bad), b"\x01BAD_REQUEST");
    }
    assert_eq!(fetch(&mut c, old, 1), b"\x01NO_CURSOR");
    c.fetch_typed(live, 1, &[[Text("ok")]]);
    let fresh = c.cursor(plan, &[Number(-9)]);
    c.fetch_typed(fresh, 1, &[[Number(-9)]]);
    c.close();
}

#[test]
fn v8_typed_table_batches_and_snapshot_after_commit() {
    let server = typed_server();
    let mut a = Multi::handshake(&server, 8, 127);
    let mut b = Multi::handshake(&server, 8, 127);
    let ddl = b"create table ledger(id number primary key, amount number(5,2), d date)";
    assert_eq!(a.call(b'D', ddl), [0]);
    let plan = select(
        &mut b,
        "select * from ledger order by id",
        &["ID", "AMOUNT", "D"],
        &[],
        &[
            [1, 1, 19, 0, 8, 0, 0, 0],
            [3, 2, 5, 2, 16, 0, 0, 0],
            [4, 2, 0, 0, 7, 0, 0, 0],
        ],
    );
    let insert = a.plan(
        "insert into ledger values (:id, cast(-12.305 as number(5,2)),
         to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS'))",
        2,
        &[],
        &["ID"],
    );
    for id in 1..=9 {
        a.affected(insert, &[Number(id)], 1);
    }
    let nulls = a.plan("insert into ledger values (10,null,null)", 2, &[], &[]);
    a.affected(nulls, &[], 1);
    let before = b.cursor(plan, &[]);
    assert_eq!(a.call(b'T', b"commit"), [0]);
    assert_eq!(fetch(&mut b, before, 3), [0; 5]);
    let after = b.cursor(plan, &[]);
    for first in [1, 4, 7] {
        let mut batch = vec![0, 3, 0, 0, 0];
        for id in first..first + 3 {
            encode(&mut batch, &[Number(id)]);
            batch.push(3);
            batch.extend_from_slice(&(-1231i128).to_le_bytes());
            batch.extend_from_slice(&[4, 0xe8, 7, 2, 29, 23, 59, 59]);
        }
        assert_eq!(fetch(&mut b, after, 3), batch);
    }
    b.fetch_typed(after, 3, &[[Number(10), Null, Null]]);
    assert_eq!(fetch(&mut b, after, 3), [0; 5]);
    a.close();
    b.close();
}
