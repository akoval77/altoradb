//! Согласование расширений и привязки на отдельных соединениях с одним сервером.
#[path = "number.rs"]
mod number;
use super::*;

const EXT: &[u8] = b"H\x0b\0\x02\0\0";
const BASE: &[u8] = b"H\x0b\0\0\0\0";
const BEFORE: &[u8] = &[4, 0xd0, 7, 2, 29, 23, 59, 59];
const AFTER: &[u8] = &[4, 0xd0, 7, 3, 1, 0, 0, 0];
const NIL: &[u8] = &[0];
const KEY: [u8; 8] = [1, 1, 19, 0, 8, 0, 0, 0];
const BY_DATE: &str = "select id from events where stamp = :d order by id";
const BAD: &[u8] = b"\x01BAD_REQUEST";
const MISMATCH: &[u8] = b"\x01TYPE_MISMATCH";

fn seed(c: &mut Multi) {
    assert!(
        c.call(
            b'D',
            b"create table events(id number primary key, stamp date)"
        ) == [0]
    );
    let add = c.plan(
        "insert into events values ( :id, :d )",
        2,
        &[],
        &["ID", "D"],
    );
    for (i, date) in [BEFORE, AFTER, AFTER, NIL].iter().enumerate() {
        let mut payload = add.to_le_bytes().to_vec();
        payload.extend_from_slice(&2u32.to_le_bytes());
        encode(&mut payload, &[Number(i as i64 + 1)]);
        payload.extend_from_slice(date);
        assert!(c.call(b'E', &payload) == b"\0\x02\x01\0\0\0\0\0\0\0");
    }
    assert!(c.call(b'T', b"commit") == [0]);
}

fn args(plan: u64, field: &[u8]) -> Vec<u8> {
    [&plan.to_le_bytes()[..], &1u32.to_le_bytes(), field].concat()
}

fn cursor(c: &mut Multi, plan: u64, field: &[u8]) -> u64 {
    open_cursor(c, &args(plan, field))
}

fn open_cursor(c: &mut Multi, payload: &[u8]) -> u64 {
    let result = c.call(b'E', payload);
    assert!(result.starts_with(&[0, 1]));
    u64::from_le_bytes(result[2..].try_into().unwrap())
}

fn expect(c: &mut Multi, plan: u64, field: &[u8], keys: &[i64]) {
    let id = cursor(c, plan, field);
    let rows: Vec<_> = keys.iter().map(|v| [Number(*v)]).collect();
    c.fetch_typed(id, 10, &rows);
    assert!(fetch(c, id, 1) == [0; 5]);
}

fn affect(c: &mut Multi, plan: u64, field: &[u8], count: u64) {
    let mut expected = vec![0, 2];
    expected.extend_from_slice(&count.to_le_bytes());
    assert!(c.call(b'E', &args(plan, field)) == expected);
}

#[test]
fn v11_requires_an_exact_extension_mask_and_typed_database() {
    let plain = Server::start();
    let mut raw = plain.connect();
    for request in [BASE, EXT] {
        assert!(raw.call(request) == b"\x01BAD_VERSION");
    }
    assert!(raw.call(b"H\x01") == [0, 1]);
    raw.close();
    let server = typed_server();
    let mut raw = server.connect();
    for bad in [
        &EXT[..2],
        &EXT[..3],
        &EXT[..4],
        &EXT[..5],
        b"H\x0b\0\x02\0\0\0",
        b"H\x0b\x01\x02\0\0",
        b"H\x0b\0\x02\0\x80",
        b"H\x0b\0\x08\0\0",
        b"H\x0a\0\x02\0\0",
    ] {
        assert!(raw.call(bad) == b"\x01BAD_VERSION");
        assert!(raw.call(b"E") == b"\x01HANDSHAKE_REQUIRED");
    }
    let hello = raw.call(EXT);
    assert!(hello.len() == 32 && hello[..6] == [0, 11, 255, 3, 0, 0]);
}

#[test]
fn v11_negotiation_is_per_connection_and_controls_prepare_and_execute() {
    let server = typed_server();
    let basic = Multi::negotiate(&server, BASE, 511);
    let mut c = Multi::negotiate(&server, EXT, 1023);
    seed(&mut c);
    let query = select(&mut c, BY_DATE, &["ID"], &["D"], &[KEY]);
    assert!(c.call(b'H', &BASE[1..]) == b"\x01ALREADY_OPEN");
    for mut old in [
        basic,
        Multi::handshake(&server, 10, 511),
        Multi::handshake(&server, 9, 255),
        Multi::handshake(&server, 8, 127),
    ] {
        assert!(old.call(b'H', &EXT[1..]) == b"\x01ALREADY_OPEN");
        for sql in [
            BY_DATE,
            "delete from events where stamp = :d",
            "update events set stamp = :d where stamp = :d",
        ] {
            assert!(old.call(b'P', sql.as_bytes()) == MISMATCH);
        }
        let key = select(
            &mut old,
            "select id from events where id = :k",
            &["ID"],
            &["K"],
            &[KEY],
        );
        assert!(old.call(b'E', &args(key, BEFORE)) == BAD);
        assert!(old.call(b'E', &args(key, NIL)) == MISMATCH);
        let id = old.cursor(key, &[Number(1)]);
        old.fetch_typed(id, 2, &[[Number(1)]]);
        expect(&mut c, query, AFTER, &[2, 3]);
        old.close();
    }
    c.close();
}

#[test]
fn v11_rejects_invalid_inputs_before_writing_and_preserves_neighbor() {
    let server = typed_server();
    let mut c = Multi::negotiate(&server, EXT, 1023);
    seed(&mut c);
    let query = select(&mut c, BY_DATE, &["ID"], &["D"], &[KEY]);
    let other = select(&mut c, BY_DATE, &["ID"], &["D"], &[KEY]);
    let live = cursor(&mut c, other, BEFORE);
    let remove = c.plan("delete from events where stamp >= :d", 4, &[], &["D"]);
    let change = c.plan(
        "update events set stamp = :d where stamp < :D",
        3,
        &[],
        &["D"],
    );
    for plan in [query, remove, change] {
        for end in 0..BEFORE.len() {
            assert!(c.call(b'E', &args(plan, &BEFORE[..end])) == BAD);
        }
        for invalid in [
            &[4, 0xd0, 7, 2, 30, 0, 0, 0][..],
            &[4, 0xd0, 7, 2, 29, 24, 0, 0],
            &[4, 0xd0, 7, 2, 29, 0, 0, 60],
        ] {
            assert!(c.call(b'E', &args(plan, invalid)) == BAD);
        }
        let mut extra = args(plan, BEFORE);
        extra.push(0);
        assert!(c.call(b'E', &extra) == BAD);
        assert!(c.call(b'E', &execution(plan, &[Number(1)])) == MISMATCH);
    }
    c.fetch_typed(live, 1, &[[Number(1)]]);
    expect(&mut c, query, NIL, &[]);
    expect(&mut c, query, BEFORE, &[1]);
    expect(&mut c, query, AFTER, &[2, 3]);
    affect(&mut c, change, NIL, 0);
    affect(&mut c, remove, NIL, 0);
    affect(&mut c, change, AFTER, 1);
    expect(&mut c, query, AFTER, &[1, 2, 3]);
    affect(&mut c, remove, AFTER, 3);
    expect(&mut c, query, AFTER, &[]);
    assert!(c.call(b'T', b"rollback") == [0]);
    expect(&mut c, query, BEFORE, &[1]);
    expect(&mut c, query, AFTER, &[2, 3]);
    let block = c.call(b'P', b"begin dbms_output.put_line(:msg); end;");
    assert!(block[0] == 0);
    let put = u64::from_le_bytes(block[1..9].try_into().unwrap());
    assert!(c.call(b'E', &args(put, &[&[1][..], BEFORE].concat())) == BAD);
    c.close();
}

#[test]
fn v11_keeps_decimal_and_date_assignment_with_either_mask() {
    let server = typed_server();
    for (request, caps) in [(BASE, 511), (EXT, 1023)] {
        let mut c = Multi::negotiate(&server, request, caps);
        assert!(
            c.call(
                b'D',
                b"create table amounts(id number, total number(5,2), stamp date)"
            ) == [0]
        );
        let add = c.plan("insert into amounts values(1,:n,:d)", 2, &[], &["N", "D"]);
        let mut payload = add.to_le_bytes().to_vec();
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.push(5);
        payload.extend_from_slice(&125i128.to_le_bytes());
        payload.extend_from_slice(&2i32.to_le_bytes());
        payload.extend_from_slice(BEFORE);
        assert!(c.call(b'E', &payload) == b"\0\x02\x01\0\0\0\0\0\0\0");
        let scan = select(
            &mut c,
            "select total, stamp from amounts",
            &["TOTAL", "STAMP"],
            &[],
            &[[3, 2, 5, 2, 16, 0, 0, 0], [4, 2, 0, 0, 7, 0, 0, 0]],
        );
        let id = c.cursor(scan, &[]);
        let mut row = vec![0, 1, 0, 0, 0, 3];
        row.extend_from_slice(&125i128.to_le_bytes());
        row.extend_from_slice(BEFORE);
        assert!(fetch(&mut c, id, 2) == row);
        assert!(c.call(b'T', b"rollback") == [0]);
        assert!(c.call(b'D', b"drop table amounts") == [0]);
        c.close();
    }
}
