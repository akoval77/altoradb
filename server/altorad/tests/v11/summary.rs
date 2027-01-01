//! Проверка метаданных и строк агрегатов через реальное соединение.
use super::*;

const TOTAL: [u8; 8] = [3, 2, 38, 2, 16, 0, 0, 0];
const PAIR: &str = "select count(*), sum(amount) from events";
const EXACT: &str = "select count(*) as n, sum(amount) as total from events where amount > :x";
const DATED: &str = "select count(*), sum(amount) from events where stamp >= :d";

fn expect_pair(c: &mut Multi, id: u64, count: i64, sum: Option<i128>) {
    let mut row = vec![0, 1, 0, 0, 0];
    encode(&mut row, &[Number(count)]);
    if let Some(coefficient) = sum {
        row.push(3);
        row.extend_from_slice(&coefficient.to_le_bytes());
    } else {
        row.push(0);
    }
    assert!(fetch(c, id, 1) == row);
    assert!(fetch(c, id, 1) == [0; 5]);
}

fn summary(c: &mut Multi) -> u64 {
    select(c, PAIR, &["COUNT", "SUM"], &[], &[KEY, TOTAL])
}

#[test]
fn aggregate_descriptors_and_predicates_on_each_v11_mask() {
    let server = typed_server();
    let mut owner = Multi::negotiate(&server, BOTH, 2047);
    setup(&mut owner);
    for (hello, flags) in [(BASE, 511), (EXT, 1023), (NUMBER, 1535), (BOTH, 2047)] {
        let c = &mut Multi::negotiate(&server, hello, flags);
        let p = summary(c);
        let first = c.cursor(p, &[]);
        expect_pair(c, first, 5, Some(300));

        if flags & 1024 == 0 {
            assert!(c.call(b'P', EXACT.as_bytes()) == MISMATCH);
        } else {
            let x = select(c, EXACT, &["N", "TOTAL"], &["X"], &[KEY, TOTAL]);
            let neighbor = select(c, EXACT, &["N", "TOTAL"], &["X"], &[KEY, TOTAL]);
            let opened = cursor(c, neighbor, &number(1009, 3));
            let invalid = if flags & 512 == 0 { BAD } else { MISMATCH };
            assert!(c.call(b'E', &args(x, BEFORE)) == invalid);
            expect_pair(c, opened, 1, Some(101));
            let empty = cursor(c, x, NIL);
            expect_pair(c, empty, 0, None);
            let retry = cursor(c, x, &number(999, 3));
            expect_pair(c, retry, 3, Some(301));
        }
        if flags & 512 == 0 {
            assert!(c.call(b'P', DATED.as_bytes()) == MISMATCH);
        } else {
            let d = select(c, DATED, &["COUNT", "SUM"], &["D"], &[KEY, TOTAL]);
            let inclusive = cursor(c, d, BEFORE);
            expect_pair(c, inclusive, 5, Some(300));
            let empty = cursor(c, d, AFTER);
            expect_pair(c, empty, 0, None);
        }
    }
}

#[test]
fn aggregate_keeps_open_snapshot_across_commit_and_rollback() {
    let server = typed_server();
    let a = &mut Multi::negotiate(&server, BOTH, 2047);
    setup(a);
    let b = &mut Multi::negotiate(&server, BASE, 511);
    let pa = summary(a);
    let pb = summary(b);
    let delete = a.plan(DELETE, 4, &[], &["X"]);
    affect(a, delete, &number(1001, 3), 3);
    let before = b.cursor(pb, &[]);
    let own = a.cursor(pa, &[]);
    expect_pair(a, own, 2, Some(101));
    assert!(a.call(b'T', b"commit") == [0]);
    expect_pair(b, before, 5, Some(300));
    let current = b.cursor(pb, &[]);
    expect_pair(b, current, 2, Some(101));
    affect(a, delete, &number(2, 0), 1);
    let only_null = a.cursor(pa, &[]);
    expect_pair(a, only_null, 1, None);
    assert!(a.call(b'T', b"rollback") == [0]);
    let restored = a.cursor(pa, &[]);
    expect_pair(a, restored, 2, Some(101));
}

#[test]
fn combined_bounds_on_each_v11_mask() {
    let server = typed_server();
    let owner = &mut Multi::negotiate(&server, BOTH, 2047);
    setup(owner);
    let shift = owner.plan("update events set stamp = :d where id >= 3", 3, &[], &["D"]);
    affect(owner, shift, AFTER, 3);
    assert!(owner.call(b'T', b"commit") == [0]);

    for (hello, flags) in [(BOTH, 2047), (BASE, 511), (EXT, 1023), (NUMBER, 1535)] {
        let c = &mut Multi::negotiate(&server, hello, flags);
        for (filter, names) in [
            ("stamp >= :d and amount <= :x", ["D", "X"]),
            ("amount <= :x and stamp >= :d", ["X", "D"]),
        ] {
            let list = format!("select id from events where {filter} order by id");
            let summary = format!("{PAIR} where {filter}");
            if hello != BOTH {
                for query in [list, summary] {
                    assert!(c.call(b'P', query.as_bytes()) == MISMATCH);
                }
                continue;
            }
            let rows = select(c, &list, &["ID"], &names, &[KEY]);
            let totals = select(c, &summary, &["COUNT", "SUM"], &names, &[KEY, TOTAL]);
            let bind = |plan: u64, date: &[u8], amount: &[u8]| {
                let mut fields = [date, amount];
                if names[0] == "X" {
                    fields.reverse();
                }
                [
                    &plan.to_le_bytes()[..],
                    &2u32.to_le_bytes(),
                    fields[0],
                    fields[1],
                ]
                .concat()
            };
            let below = number(1009, 3);
            let exact = number(101, 2);
            for plan in [rows, totals] {
                assert!(c.call(b'E', &bind(plan, AFTER, BEFORE)) == MISMATCH);
                assert!(c.call(b'E', &bind(plan, &exact, &below)) == MISMATCH);
            }
            for (date, amount, keys, sum) in [
                (AFTER, below.as_slice(), &[3][..], Some(100)),
                (BEFORE, &below, &[1, 2, 3], Some(199)),
                (AFTER, &exact, &[3, 4], Some(201)),
                (NIL, &exact, &[], None),
                (AFTER, NIL, &[], None),
            ] {
                let id = open_cursor(c, &bind(rows, date, amount));
                let mut expected = vec![0];
                expected.extend_from_slice(&(keys.len() as u32).to_le_bytes());
                for &key in keys {
                    encode(&mut expected, &[Number(key)]);
                }
                assert!(fetch(c, id, 10) == expected);
                assert!(fetch(c, id, 1) == [0; 5]);
                let id = open_cursor(c, &bind(totals, date, amount));
                expect_pair(c, id, keys.len() as i64, sum);
            }
        }
    }
}
