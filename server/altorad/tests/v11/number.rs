//! Четыре режима H11. Целое значение, коэффициент с масштабом и NULL по сети.
use super::*;

#[path = "summary.rs"]
mod summary;

const NUMBER: &[u8] = b"H\x0b\0\x04\0\0";
const BOTH: &[u8] = b"H\x0b\0\x06\0\0";
const BY_AMOUNT: &str = "select id from events where amount = :x order by id";
const DELETE: &str = "delete from events where amount < :x";
const MOVE: &str = "update events set amount = :x where amount < :X";

fn number(n: i128, scale: i32) -> Vec<u8> {
    [&[5][..], &n.to_le_bytes(), &scale.to_le_bytes()].concat()
}

fn setup(c: &mut Multi) {
    assert!(
        c.call(
            b'D',
            b"create table events(id number primary key, amount number(5,2), stamp date)"
        ) == [0]
    );
    let add = c.plan(
        "insert into events values (:id,:x,:d)",
        2,
        &[],
        &["ID", "X", "D"],
    );
    for (i, cell) in [
        number(-1, 2),
        number(1, 0),
        number(100, 2),
        number(101, 2),
        NIL.to_vec(),
    ]
    .iter()
    .enumerate()
    {
        let mut payload = add.to_le_bytes().to_vec();
        payload.extend_from_slice(&3u32.to_le_bytes());
        encode(&mut payload, &[Number(i as i64 + 1)]);
        payload.extend_from_slice(cell);
        payload.extend_from_slice(BEFORE);
        assert!(c.call(b'E', &payload) == b"\0\x02\x01\0\0\0\0\0\0\0");
    }
    assert!(c.call(b'T', b"commit") == [0]);
}

fn plan(c: &mut Multi, sql: &str) -> u64 {
    select(c, sql, &["ID"], &["X"], &[KEY])
}

#[test]
fn v11_number_and_date_are_independent_on_live_connections() {
    let plain = Server::start();
    let mut raw = plain.connect();
    for request in [NUMBER, BOTH] {
        assert!(raw.call(request) == b"\x01BAD_VERSION");
    }
    drop(raw);
    let server = typed_server();
    let mut a = Multi::negotiate(&server, BASE, 511);
    let mut b = Multi::negotiate(&server, NUMBER, 1535);
    let mut c = Multi::negotiate(&server, EXT, 1023);
    let mut d = Multi::negotiate(&server, BOTH, 2047);
    let mut old = Multi::handshake(&server, 10, 511);
    setup(&mut d);
    for session in [&mut a, &mut c, &mut old] {
        for sql in [BY_AMOUNT, DELETE, MOVE] {
            assert!(session.call(b'P', sql.as_bytes()) == MISMATCH);
        }
        assert!(session.call(b'H', &BOTH[1..]) == b"\x01ALREADY_OPEN");
        assert!(session.call(b'P', BY_AMOUNT.as_bytes()) == MISMATCH);
    }
    for session in [&mut a, &mut b, &mut old] {
        assert!(session.call(b'P', BY_DATE.as_bytes()) == MISMATCH);
        let key = plan(session, "select id from events where id = :x");
        assert!(session.call(b'E', &args(key, BEFORE)) == BAD);
    }
    for session in [&mut c, &mut d] {
        let query = select(session, BY_DATE, &["ID"], &["D"], &[KEY]);
        expect(session, query, BEFORE, &[1, 2, 3, 4, 5]);
    }
    for session in [&mut b, &mut d] {
        let query = plan(session, BY_AMOUNT);
        expect(session, query, &number(100, 2), &[2, 3]);
        expect(session, query, &number(1001, 3), &[]);
        let mut integer = vec![];
        encode(&mut integer, &[Number(1)]);
        expect(session, query, &integer, &[2, 3]);
        expect(session, query, NIL, &[]);
    }
    for session in [a, b, c, d, old] {
        session.close();
    }
}

#[test]
fn v11_number_rebinds_after_rejection_and_compares_before_assignment() {
    let server = typed_server();
    let mut c = Multi::negotiate(&server, BOTH, 2047);
    setup(&mut c);
    let eq = plan(&mut c, BY_AMOUNT);
    let gt = plan(
        &mut c,
        "select id from events where amount > :x order by id",
    );
    let change = c.plan(MOVE, 3, &[], &["X"]);
    let remove = c.plan(DELETE, 4, &[], &["X"]);
    expect(&mut c, gt, &number(-1, i32::MAX), &[2, 3, 4]);
    expect(&mut c, gt, &number(-1, i32::MIN), &[1, 2, 3, 4]);
    expect(&mut c, gt, &number(1, i32::MIN), &[]);
    let live = cursor(&mut c, gt, &number(1, 0));
    let input = number(1004, 3);
    for p in [eq, change, remove] {
        for end in 0..input.len() {
            assert!(c.call(b'E', &args(p, &input[..end])) == BAD);
        }
        let mut trailing = args(p, &input);
        trailing.push(0);
        assert!(c.call(b'E', &trailing) == BAD);
        assert!(c.call(b'E', &args(p, &number(10i128.pow(38), 0))) == BAD);
        assert!(c.call(b'E', &args(p, BEFORE)) == MISMATCH);
        assert!(c.call(b'E', &execution(p, &[Text("x")])) == MISMATCH);
    }
    c.fetch_typed(live, 2, &[[Number(4)]]);
    expect(&mut c, eq, &input, &[]);
    affect(&mut c, change, NIL, 0);
    affect(&mut c, remove, NIL, 0);
    affect(&mut c, change, &input, 3);
    expect(&mut c, eq, &number(1, 0), &[1, 2, 3]);
    assert!(c.call(b'E', &args(change, &number(1, i32::MIN))) == b"\x01NUMERIC_OVERFLOW");
    expect(&mut c, eq, &number(1, 0), &[1, 2, 3]);
    affect(&mut c, remove, &input, 3);
    expect(&mut c, gt, &number(-1, i32::MIN), &[4]);
    assert!(c.call(b'T', b"rollback") == [0]);
    expect(&mut c, eq, &number(1, 0), &[2, 3]);
    c.close();
}
