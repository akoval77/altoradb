//! Проверяем кадры H9 напрямую, без кодировщика дат сервера.
use super::super::super::client_v5::disk::Sandbox;
use super::*;

const LEAP: &[u8] = &[4, 0xd0, 7, 2, 29, 12, 34, 56];
const FIRST: &[u8] = &[4, 1, 0, 1, 1, 0, 0, 0];
const LAST: &[u8] = &[4, 0x0f, 0x27, 12, 31, 23, 59, 59];
const NIL: &[u8] = &[0];

fn create(c: &mut Multi) {
    assert_eq!(
        c.call(
            b'D',
            b"create table events(id number primary key, stamp date)"
        ),
        [0]
    );
}

fn inserts(c: &mut Multi) -> u64 {
    c.plan(
        "insert into events values (:id, :stamp)",
        2,
        &[],
        &["ID", "STAMP"],
    )
}

fn updates(c: &mut Multi) -> u64 {
    c.plan(
        "update events set stamp = :stamp where id = :id",
        3,
        &[],
        &["STAMP", "ID"],
    )
}

fn scan(c: &mut Multi) -> u64 {
    select(
        c,
        "select id, stamp from events order by id",
        &["ID", "STAMP"],
        &[],
        &[[1, 1, 19, 0, 8, 0, 0, 0], [4, 2, 0, 0, 7, 0, 0, 0]],
    )
}

// Подменяем одно поле целиком, включая тег, чтобы проверять и повреждённые кадры.
fn args(plan: u64, before: &[Cell<'_>], field: &[u8], after: &[Cell<'_>]) -> Vec<u8> {
    let mut data = plan.to_le_bytes().to_vec();
    let count = (before.len() + 1 + after.len()) as u32;
    data.extend_from_slice(&count.to_le_bytes());
    encode(&mut data, before);
    data.extend_from_slice(field);
    encode(&mut data, after);
    data
}

fn write_one(c: &mut Multi, data: &[u8]) {
    assert_eq!(c.call(b'E', data), b"\0\x02\x01\0\0\0\0\0\0\0");
}

fn rows(c: &mut Multi, cursor: u64, stamps: &[&[u8]]) {
    let mut expected = vec![0];
    expected.extend_from_slice(&(stamps.len() as u32).to_le_bytes());
    for (i, stamp) in stamps.iter().enumerate() {
        encode(&mut expected, &[Number(i as i64 + 1)]);
        expected.extend_from_slice(stamp);
    }
    assert!(fetch(c, cursor, 8) == expected);
    assert!(fetch(c, cursor, 1) == [0; 5]);
}

fn check(c: &mut Multi, plan: u64, stamps: &[&[u8]]) {
    let cursor = c.cursor(plan, &[]);
    rows(c, cursor, stamps);
}

#[test]
fn v9_requires_explicit_negotiation_and_keeps_v8_isolated() {
    let plain = Server::start();
    let mut raw = plain.connect();
    assert_eq!(raw.call(b"H\x09"), b"\x01BAD_VERSION");
    assert_eq!(raw.call(b"E"), b"\x01HANDSHAKE_REQUIRED");
    assert_eq!(raw.call(b"H\x01"), [0, 1]);
    raw.close();

    let server = typed_server();
    let mut a = Multi::handshake(&server, 9, 255);
    let mut b = Multi::handshake(&server, 8, 127);
    assert_eq!(a.call(b'H', &[8]), b"\x01ALREADY_OPEN");
    assert_eq!(b.call(b'H', &[9]), b"\x01ALREADY_OPEN");
    create(&mut a);
    let old_insert = inserts(&mut b);
    let read = scan(&mut b);
    assert_eq!(
        b.call(b'E', &args(old_insert, &[Number(1)], LEAP, &[])),
        b"\x01BAD_REQUEST"
    );
    check(&mut b, read, &[]);
    b.affected(old_insert, &[Number(1), Null], 1);
    assert_eq!(b.call(b'T', b"commit"), [0]);

    let update = updates(&mut a);
    write_one(&mut a, &args(update, &[], LEAP, &[Number(1)]));
    check(&mut b, read, &[NIL]);
    let before = b.cursor(read, &[]);
    assert_eq!(a.call(b'T', b"commit"), [0]);
    rows(&mut b, before, &[NIL]);
    check(&mut b, read, &[LEAP]);
    let old_update = updates(&mut b);
    assert_eq!(
        b.call(b'E', &args(old_update, &[], LAST, &[Number(1)])),
        b"\x01BAD_REQUEST"
    );
    check(&mut b, read, &[LEAP]);
    a.close();
    b.close();
}

#[test]
fn v9_rebinds_inserts_and_updates_across_rollback_and_restart() {
    let db = Sandbox::new();
    let server = db.start("--create-typed");
    let mut c = Multi::handshake(&server, 9, 255);
    create(&mut c);
    let insert = inserts(&mut c);
    let update = updates(&mut c);
    let read = scan(&mut c);
    for (key, stamp) in [(1, FIRST), (2, NIL), (3, LAST)] {
        write_one(&mut c, &args(insert, &[Number(key)], stamp, &[]));
    }
    check(&mut c, read, &[FIRST, NIL, LAST]);
    write_one(&mut c, &args(update, &[], LEAP, &[Number(2)]));
    c.affected(update, &[Null, Number(1)], 1);
    assert_eq!(c.call(b'T', b"commit"), [0]);
    write_one(&mut c, &args(update, &[], FIRST, &[Number(3)]));
    check(&mut c, read, &[NIL, LEAP, FIRST]);
    assert_eq!(c.call(b'T', b"rollback"), [0]);
    check(&mut c, read, &[NIL, LEAP, LAST]);
    c.close();
    drop(server);

    let server = db.start("--open-typed");
    for (version, mask) in [(9, 255), (8, 127)] {
        let mut c = Multi::handshake(&server, version, mask);
        let read = scan(&mut c);
        check(&mut c, read, &[NIL, LEAP, LAST]);
        c.close();
    }
}

#[test]
fn v9_invalid_fields_leave_pending_rows_and_other_cursor_intact() {
    let server = typed_server();
    let mut c = Multi::handshake(&server, 9, 255);
    create(&mut c);
    let insert = inserts(&mut c);
    let update = updates(&mut c);
    let read = scan(&mut c);
    let other = scan(&mut c);
    write_one(&mut c, &args(insert, &[Number(1)], FIRST, &[]));
    let live = c.cursor(other, &[]);

    for bad in [
        &LEAP[..7],
        &[LEAP, &[0]].concat(),
        &[3; 17],
        &[5],
        &[4, 0, 0, 1, 1, 0, 0, 0],
        &[4, 0x10, 0x27, 1, 1, 0, 0, 0],
        &[4, 1, 0, 0, 1, 0, 0, 0],
        &[4, 1, 0, 13, 1, 0, 0, 0],
        &[4, 1, 0, 1, 0, 0, 0, 0],
        &[4, 1, 0, 4, 31, 0, 0, 0],
        &[4, 0x6c, 7, 2, 29, 0, 0, 0], // 1900
        &[4, 1, 0, 1, 1, 24, 0, 0],
        &[4, 1, 0, 1, 1, 0, 60, 0],
        &[4, 1, 0, 1, 1, 0, 0, 60],
    ] {
        let payload = args(insert, &[Number(2)], bad, &[]);
        assert_eq!(c.call(b'E', &payload), b"\x01BAD_REQUEST");
        check(&mut c, read, &[FIRST]);
    }
    let mut trailing = args(update, &[], LEAP, &[Number(1)]);
    trailing.push(0);
    assert_eq!(c.call(b'E', &trailing), b"\x01BAD_REQUEST");
    check(&mut c, read, &[FIRST]);

    let mixed = c.plan("update events set stamp = :v where id = :V", 3, &[], &["V"]);
    for bad in [
        execution(insert, &[Number(2), Number(1)]),
        args(insert, &[], LEAP, &[Null]),
        execution(update, &[Text("2000-02-29"), Number(1)]),
        args(update, &[Null], LEAP, &[]),
        args(mixed, &[], LEAP, &[]),
    ] {
        assert_eq!(c.call(b'E', &bad), b"\x01TYPE_MISMATCH");
        check(&mut c, read, &[FIRST]);
    }
    write_one(&mut c, &args(insert, &[Number(2)], LAST, &[]));
    write_one(&mut c, &args(update, &[], LEAP, &[Number(1)]));
    check(&mut c, read, &[LEAP, LAST]);
    rows(&mut c, live, &[FIRST]);
    c.close();
}

#[test]
fn v9_date_input_is_unavailable_to_select_delete_and_blocks() {
    let server = typed_server();
    let mut c = Multi::handshake(&server, 9, 255);
    create(&mut c);
    let insert = inserts(&mut c);
    write_one(&mut c, &args(insert, &[Number(1)], LEAP, &[]));
    let read = scan(&mut c);
    let query = select(&mut c, "select :v as n from dual", &["N"], &["V"], &[NUM]);
    let delete = c.plan("delete from events where id = :id", 4, &[], &["ID"]);
    let block = c.call(b'P', b"begin dbms_output.put_line(:msg); end;");
    assert_eq!(block[0], 0);
    let put = u64::from_le_bytes(block[1..9].try_into().unwrap());
    let stale = c.cursor(query, &[Number(1)]);
    for bad in [
        args(query, &[], LEAP, &[]),
        args(delete, &[], LEAP, &[]),
        args(put, &[], &[&[1][..], LEAP].concat(), &[]),
    ] {
        assert_eq!(c.call(b'E', &bad), b"\x01BAD_REQUEST");
        check(&mut c, read, &[LEAP]);
    }
    assert!(fetch(&mut c, stale, 1) == b"\x01NO_CURSOR");
    let fresh = c.cursor(query, &[Number(1)]);
    c.fetch_typed(fresh, 1, &[[Number(1)]]);
    c.close();
}
