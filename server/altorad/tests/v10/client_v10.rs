//! Кадры H10 через обычный TCP-клиент. Вход и результат кодируем раздельно.
use super::super::super::client_v5::disk::Sandbox;
use super::*;

const BAD: &[u8] = b"\x01BAD_REQUEST";
const OVERFLOW: &[u8] = b"\x01NUMERIC_OVERFLOW";
const NIL: &[u8] = &[0];
const LEAP: &[u8] = &[4, 0xd0, 7, 2, 29, 12, 34, 56];
const KEY: [u8; 8] = [1, 1, 19, 0, 8, 0, 0, 0];
const LIMIT: i128 = 10i128.pow(38);

fn scaled(n: i128, scale: i32) -> [u8; 21] {
    let mut cell = [5; 21];
    cell[1..17].copy_from_slice(&n.to_le_bytes());
    cell[17..].copy_from_slice(&scale.to_le_bytes());
    cell
}

fn integer(n: i64) -> Vec<u8> {
    let mut cell = Vec::new();
    encode(&mut cell, &[Number(n)]);
    cell
}

fn args(plan: u64, cells: &[&[u8]]) -> Vec<u8> {
    let mut data = plan.to_le_bytes().to_vec();
    data.extend_from_slice(&(cells.len() as u32).to_le_bytes());
    for cell in cells {
        data.extend_from_slice(cell);
    }
    data
}

fn write_one(c: &mut Multi, plan: u64, cells: &[&[u8]]) {
    assert!(c.call(b'E', &args(plan, cells)) == b"\0\x02\x01\0\0\0\0\0\0\0");
}

fn create(c: &mut Multi) {
    let ddl = b"create table ledger(id number primary key, cents number(5,2) not null,
        tenths number(4,1), stamp date)";
    assert!(c.call(b'D', ddl) == [0]);
}

fn insert(c: &mut Multi) -> u64 {
    c.plan(
        "insert into ledger values (:id, :v, :V, :d)",
        2,
        &[],
        &["ID", "V", "D"],
    )
}

fn scan(c: &mut Multi) -> u64 {
    select(
        c,
        "select * from ledger order by id",
        &["ID", "CENTS", "TENTHS", "STAMP"],
        &[],
        &[
            KEY,
            DEC,
            [3, 2, 4, 1, 16, 0, 0, 0],
            [4, 2, 0, 0, 7, 0, 0, 0],
        ],
    )
}

fn decimal(out: &mut Vec<u8>, n: i128) {
    out.push(3);
    out.extend_from_slice(&n.to_le_bytes());
}

type Row<'a> = (i64, i128, Option<i128>, &'a [u8]);

fn rows(c: &mut Multi, cursor: u64, expected: &[Row<'_>]) {
    let mut data = vec![0];
    data.extend_from_slice(&(expected.len() as u32).to_le_bytes());
    for &(id, cents, tenths, stamp) in expected {
        encode(&mut data, &[Number(id)]);
        decimal(&mut data, cents);
        if let Some(n) = tenths {
            decimal(&mut data, n);
        } else {
            data.push(0);
        }
        data.extend_from_slice(stamp);
    }
    assert!(fetch(c, cursor, 16) == data);
    assert!(fetch(c, cursor, 1) == [0; 5]);
}

fn check(c: &mut Multi, plan: u64, expected: &[Row<'_>]) {
    let cursor = c.cursor(plan, &[]);
    rows(c, cursor, expected);
}

#[test]
fn v10_requires_typed_profile_and_explicit_negotiation() {
    let plain = Server::start();
    let mut raw = plain.connect();
    assert!(raw.call(b"H\x0a") == b"\x01BAD_VERSION");
    assert!(raw.call(b"E") == b"\x01HANDSHAKE_REQUIRED");
    assert!(raw.call(b"H\x01") == [0, 1]);
    raw.close();

    let server = typed_server();
    let mut raw = server.connect();
    for bad in [b"H\x0b".as_slice(), b"H10", b"H\x0a\0"] {
        assert!(raw.call(bad) == b"\x01BAD_VERSION");
        assert!(raw.call(b"E") == b"\x01HANDSHAKE_REQUIRED");
    }
    let mut c = Multi::handshake(&server, 10, 511);
    assert!(c.call(b'H', &[9]) == b"\x01ALREADY_OPEN");
    create(&mut c);
    let mut owner = Multi::handshake(&plain, 6, 31);
    assert!(owner.call(b'D', b"create table t(id number)") == [0]);
    owner.close();
    for (host, version, mask) in [
        (&plain, 6, 31),
        (&plain, 7, 63),
        (&server, 8, 127),
        (&server, 9, 255),
    ] {
        let mut old = Multi::handshake(host, version, mask);
        assert!(old.call(b'H', &[10]) == b"\x01ALREADY_OPEN");
        let plan = if version < 8 {
            old.plan("insert into t values (:id)", 2, &[], &["ID"])
        } else {
            old.plan("update ledger set cents = :v where id = 1", 3, &[], &["V"])
        };
        assert!(old.call(b'E', &args(plan, &[&scaled(1, 0)])) == BAD);
        if version < 8 {
            old.affected(plan, &[Number(1)], 1);
        }
        old.close();
    }
    c.close();
}

#[test]
fn v10_invalid_cells_close_only_the_own_cursor_and_preserve_pending_rows() {
    let server = typed_server();
    let mut c = Multi::handshake(&server, 10, 511);
    create(&mut c);
    let add = insert(&mut c);
    let read = scan(&mut c);
    let other = scan(&mut c);
    write_one(&mut c, add, &[&integer(1), &scaled(125, 2), LEAP]);
    let initial = [(1, 125, Some(13), LEAP)];
    let live = c.cursor(other, &[]);
    let query = select(
        &mut c,
        "select id from ledger where id = :k",
        &["ID"],
        &["K"],
        &[KEY],
    );
    let valid = scaled(10, 1);
    for len in 0..valid.len() {
        let stale = c.cursor(query, &[Number(1)]);
        assert!(c.call(b'E', &args(query, &[&valid[..len]])) == BAD);
        assert!(fetch(&mut c, stale, 1) == b"\x01NO_CURSOR");
    }

    let update = c.plan("update ledger set cents = :v where id = 1", 3, &[], &["V"]);
    let mut trailing = args(update, &[&valid]);
    trailing.push(0);
    assert!(c.call(b'E', &trailing) == BAD);
    for n in [LIMIT, -LIMIT, i128::MIN, i128::MAX] {
        assert!(c.call(b'E', &args(update, &[&scaled(n, i32::MAX)])) == BAD);
    }
    for bad in [&[3; 17][..], &[6; 21], &[255]] {
        assert!(c.call(b'E', &args(update, &[bad])) == BAD);
    }
    assert!(c.call(b'E', &args(update, &[&valid, NIL])) == b"\x01BIND_COUNT");
    assert!(c.call(b'E', &args(update, &[NIL])) == b"\x01NOT_NULL");
    for n in [999995, -999995] {
        assert!(c.call(b'E', &args(update, &[&scaled(n, 3)])) == OVERFLOW);
    }
    assert!(c.call(b'E', &args(update, &[&scaled(1, i32::MIN)])) == OVERFLOW);
    check(&mut c, read, &initial);
    write_one(&mut c, update, &[&scaled(-1255, 3)]);
    check(&mut c, read, &[(1, -126, Some(13), LEAP)]);
    rows(&mut c, live, &initial);
    c.close();
}

#[test]
fn v10_keys_must_be_exact_and_blocks_keep_their_own_decoder() {
    let server = typed_server();
    let mut c = Multi::handshake(&server, 10, 511);
    create(&mut c);
    let add = insert(&mut c);
    write_one(&mut c, add, &[&scaled(1, -1), &scaled(12, 0), NIL]);
    let read = scan(&mut c);
    let query = select(
        &mut c,
        "select id from ledger where id = :k",
        &["ID"],
        &["K"],
        &[KEY],
    );
    let delete = c.plan("delete from ledger where id = :k", 4, &[], &["K"]);
    let mixed = c.plan("update ledger set cents = :v where id = :V", 3, &[], &["V"]);
    let block = c.call(b'P', b"begin dbms_output.put_line(:msg); end;");
    assert!(block[0] == 0);
    let put = u64::from_le_bytes(block[1..9].try_into().unwrap());
    let slot = [&[1][..], &scaled(1, 0)].concat();
    assert!(c.call(b'E', &args(put, &[&slot])) == BAD);
    for plan in [query, delete] {
        assert!(c.call(b'E', &args(plan, &[LEAP])) == BAD);
    }
    for plan in [query, delete, mixed] {
        for value in [
            scaled(1001, 2),
            scaled(i64::MAX as i128 + 1, 0),
            scaled(i64::MIN as i128 - 1, 0),
            scaled(1, i32::MIN),
            scaled(1, i32::MAX),
        ] {
            assert!(c.call(b'E', &args(plan, &[&value])) == OVERFLOW);
        }
    }
    for sql in [
        b"select id from ledger where cents = :v".as_slice(),
        b"delete from ledger where cents = :v",
    ] {
        assert!(c.call(b'P', sql) == b"\x01TYPE_MISMATCH");
    }
    check(&mut c, read, &[(10, 1200, Some(120), NIL)]);
    write_one(&mut c, mixed, &[&scaled(1000, 2)]);
    check(&mut c, read, &[(10, 1000, Some(120), NIL)]);
    let reply = c.call(b'E', &args(query, &[&scaled(100, 1)]));
    assert!(reply[..2] == [0, 1]);
    let cursor = u64::from_le_bytes(reply[2..].try_into().unwrap());
    let mut expected = vec![0, 1, 0, 0, 0];
    encode(&mut expected, &[Number(10)]);
    assert!(fetch(&mut c, cursor, 1) == expected);
    write_one(&mut c, delete, &[&scaled(1, -1)]);
    check(&mut c, read, &[]);
    c.close();
}

#[test]
fn v10_rebinds_the_original_at_each_scale_and_reopens_typed_data() {
    let db = Sandbox::new();
    let server = db.start("--create-typed");
    let mut legacy = Multi::handshake(&server, 9, 255);
    create(&mut legacy);
    legacy.close();
    drop(server);

    let server = db.start("--open-typed");
    let mut a = Multi::handshake(&server, 10, 511);
    let mut b = Multi::handshake(&server, 9, 255);
    let add = insert(&mut a);
    let read = scan(&mut a);
    let observer = scan(&mut b);
    // После округления до сотых повторное округление до десятых дало бы ошибку.
    for (id, n, scale) in [
        (1, 1249, 3),
        (2, -1249, 3),
        (3, -125, 2),
        (4, 2, -1),
        (5, LIMIT - 1, i32::MAX),
        (6, 0, i32::MIN),
    ] {
        write_one(&mut a, add, &[&integer(id), &scaled(n, scale), LEAP]);
    }
    let date = a.plan(
        "update ledger set stamp = :d where id = :k",
        3,
        &[],
        &["D", "K"],
    );
    let last = &[4, 0x0f, 0x27, 12, 31, 23, 59, 59][..];
    write_one(&mut a, date, &[last, &scaled(20, 1)]);
    let change = a.plan(
        "update ledger set tenths = :v where id = :k",
        3,
        &[],
        &["V", "K"],
    );
    write_one(&mut a, change, &[NIL, &integer(4)]);
    let committed = [
        (1, 125, Some(12), LEAP),
        (2, -125, Some(-12), last),
        (3, -125, Some(-13), LEAP),
        (4, 2000, None, LEAP),
        (5, 0, Some(0), LEAP),
        (6, 0, Some(0), LEAP),
    ];
    check(&mut a, read, &committed);
    check(&mut b, observer, &[]);
    let before = b.cursor(observer, &[]);
    assert!(a.call(b'T', b"commit") == [0]);
    rows(&mut b, before, &[]);
    check(&mut b, observer, &committed);
    write_one(&mut a, change, &[&scaled(1, -1), &integer(4)]);
    let mut pending = committed;
    pending[3].2 = Some(100);
    check(&mut a, read, &pending);
    assert!(a.call(b'T', b"rollback") == [0]);
    check(&mut a, read, &committed);
    a.close();
    b.close();
    drop(server);

    let server = db.start("--open-typed");
    for (version, mask) in [(8, 127), (9, 255), (10, 511)] {
        let mut c = Multi::handshake(&server, version, mask);
        let plan = scan(&mut c);
        check(&mut c, plan, &committed);
        c.close();
    }
}

#[test]
fn v10_accepts_32_full_precision_cells_and_rejects_excess_before_execution() {
    let server = typed_server();
    let mut c = Multi::handshake(&server, 10, 511);
    let names: Vec<_> = (0..32).map(|i| format!("N{i}")).collect();
    let columns: Vec<_> = names.iter().map(|s| format!("{s} number(38,0)")).collect();
    let binds: Vec<_> = names.iter().map(|s| format!(":{s}")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let ddl = format!("create table wide({})", columns.join(","));
    assert!(c.call(b'D', ddl.as_bytes()) == [0]);
    let sql = format!("insert into wide values ({})", binds.join(","));
    let plan = c.plan(&sql, 2, &[], &names);
    let positive = scaled(LIMIT - 1, 0);
    let negative = scaled(1 - LIMIT, 0);
    let pair = [&positive[..], &negative[..]];
    let cells = pair.repeat(16);
    let data = args(plan, &cells);
    assert!(data.len() + 9 == 693);
    assert!(c.call(b'E', &args(plan, &[&positive[..]; 33])) == BAD);
    let mut bad_count = data.clone();
    bad_count[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(c.call(b'E', &bad_count) == BAD);
    write_one(&mut c, plan, &cells);
    let scan = select(
        &mut c,
        "select * from wide",
        &names,
        &[],
        &[[3, 2, 38, 0, 16, 0, 0, 0]; 32],
    );
    let cursor = c.cursor(scan, &[]);
    let mut expected = vec![0, 1, 0, 0, 0];
    for _ in 0..16 {
        decimal(&mut expected, LIMIT - 1);
        decimal(&mut expected, 1 - LIMIT);
    }
    assert!(fetch(&mut c, cursor, 2) == expected);
    assert!(fetch(&mut c, cursor, 1) == [0; 5]);
    c.close();
}

#[test]
fn v10_interrupted_frame_disconnects_without_committing_pending_work() {
    let server = typed_server();
    let mut c = Multi::handshake(&server, 10, 511);
    create(&mut c);
    let add = insert(&mut c);
    write_one(&mut c, add, &[&integer(1), &scaled(10, 0), NIL]);
    let update = c.plan("update ledger set cents = :v where id = 1", 3, &[], &["V"]);
    let mut frame = vec![b'E'];
    frame.extend_from_slice(&(c.request + 1).to_le_bytes());
    frame.extend_from_slice(&args(update, &[&scaled(1, 0)]));
    c.client
        .0
        .write_all(&(frame.len() as u32).to_le_bytes())
        .unwrap();
    c.client.0.write_all(&frame[..frame.len() - 1]).unwrap();
    c.client.0.shutdown(Shutdown::Write).unwrap();
    c.client.eof();

    let mut fresh = Multi::handshake(&server, 10, 511);
    let read = scan(&mut fresh);
    check(&mut fresh, read, &[]);
    fresh.close();
}
