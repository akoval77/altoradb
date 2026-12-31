//! Проверка формата по байтам через отдельный процесс на loopback.
use super::*;
#[path = "../v8/client_v8.rs"]
mod client_v8;

const NUM: [u8; 8] = [1, 0, 19, 0, 8, 0, 0, 0];
const DEC: [u8; 8] = [3, 1, 5, 2, 16, 0, 0, 0];
const DATE: [u8; 8] = [4, 1, 0, 0, 7, 0, 0, 0];
const WIDE: [u8; 8] = [2, 0, 0, 0, 160, 15, 0, 0];

fn select(
    c: &mut Multi,
    sql: &str,
    names: &[&str],
    params: &[&str],
    descriptors: &[[u8; 8]],
) -> u64 {
    let reply = c.call(b'P', sql.as_bytes());
    assert_eq!(reply[0], 0, "{reply:?}");
    let statement = u64::from_le_bytes(reply[1..9].try_into().unwrap());
    assert_ne!(statement, 0);
    let mut expected = vec![1];
    for list in [names, params] {
        expected.extend_from_slice(&(list.len() as u32).to_le_bytes());
        for name in list {
            expected.push(name.len() as u8);
            expected.extend_from_slice(name.as_bytes());
        }
    }
    expected.extend_from_slice(descriptors.as_flattened());
    assert_eq!(&reply[9..], expected);
    statement
}

fn fetch(c: &mut Multi, id: u64, limit: u32) -> Vec<u8> {
    let mut args = id.to_le_bytes().to_vec();
    args.extend_from_slice(&limit.to_le_bytes());
    c.call(b'F', &args)
}

#[test]
fn v7_mixed_dual_reexecutes_and_rejects_result_only_binds() {
    let server = Server::start();
    let mut c = Multi::handshake(&server, 7, 63);
    let sql = "select cast(-12.305 as number(5,2)) as x,
        to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS') as t,
        cast(null as number(5,2)) as x, cast(null as date) as u,
        7 as n, cast(:p as varchar2(4)) as v,
        cast(9223372036854775808 as number(19,0)) as b from dual";
    let plan = select(
        &mut c,
        sql,
        &["X", "T", "X", "U", "N", "V", "B"],
        &["P"],
        &[
            DEC,
            DATE,
            [3, 2, 5, 2, 16, 0, 0, 0],
            [4, 2, 0, 0, 7, 0, 0, 0],
            NUM,
            [2, 0, 0, 0, 4, 0, 0, 0],
            [3, 1, 19, 0, 16, 0, 0, 0],
        ],
    );
    for value in [Null, Text("ёж")] {
        let cur = c.cursor(plan, &[value]);
        let mut row = vec![0, 1, 0, 0, 0, 3];
        row.extend_from_slice(&(-1231i128).to_le_bytes());
        row.extend_from_slice(&[4, 0xe8, 7, 2, 29, 23, 59, 59, 0, 0]);
        encode(&mut row, &[Number(7), value]);
        row.push(3);
        row.extend_from_slice(&(1i128 << 63).to_le_bytes());
        assert_eq!(fetch(&mut c, cur, 1024), row);
        assert_eq!(fetch(&mut c, cur, 1), [0; 5]);
    }
    assert_eq!(c.call(b'P', b"select :a$ as x from dual"), b"\x01SYNTAX");
    let desc = [2, 0, 0, 0, 4, 0, 0, 0];
    let other = select(
        &mut c,
        "select cast(:p as varchar2(4)) as x,cast(:P as varchar2(4)) as x from dual",
        &["X", "X"],
        &["P"],
        &[desc; 2],
    );
    let live = c.cursor(other, &[Text("ok")]);
    for (tag, width) in [(3, 16), (4, 7)] {
        let old = c.cursor(plan, &[Null]);
        let mut bad = execution(plan, &[Null]);
        *bad.last_mut().unwrap() = tag;
        bad.resize(bad.len() + width, 0);
        assert_eq!(c.call(b'E', &bad), b"\x01BAD_REQUEST");
        assert_eq!(fetch(&mut c, old, 1), b"\x01NO_CURSOR");
    }
    c.fetch_typed(live, 1, &[[Text("ok"); 2]]);
    c.close();
}

#[test]
fn v7_limit_uses_descriptors_before_fetch_and_at_eof() {
    let server = Server::start();
    let mut c = Multi::handshake(&server, 7, 63);
    let sql = format!(
        "select {} from dual",
        ["cast(1 as number(5,2)) as d"; 32].join(",")
    );
    let decimals = select(&mut c, &sql, &["D"; 32], &[], &[DEC; 32]);
    let cursor = c.cursor(decimals, &[]);
    assert_eq!(fetch(&mut c, cursor, 1025), b"\x01FETCH_LIMIT");
    let mut expected = vec![0, 1, 0, 0, 0];
    for _ in 0..32 {
        expected.push(3);
        expected.extend_from_slice(&100i128.to_le_bytes());
    }
    assert_eq!(fetch(&mut c, cursor, 1024), expected);

    assert_eq!(c.call(b'D', b"create table wide (s varchar2(4000))"), [0]);
    let insert = c.plan("insert into wide values (:s)", 2, &[], &["S"]);
    let sql = format!("select {} from wide", ["s"; 32].join(","));
    let plan = select(&mut c, &sql, &["S"; 32], &[], &[WIDE; 32]);
    for _ in 0..8 {
        c.affected(insert, &[Null], 1);
    }
    c.affected(insert, &[Text("last")], 1);
    assert_eq!(c.call(b'T', b"commit"), [0]);
    let live = c.cursor(plan, &[]);
    assert_eq!(c.call(b'D', b"drop table wide"), [0]);
    for bad in [0, 9, u32::MAX] {
        assert_eq!(fetch(&mut c, live, bad), b"\x01FETCH_LIMIT");
    }
    c.fetch_typed(live, 8, &[[Null; 32]; 8]);
    assert_eq!(fetch(&mut c, live, 9), b"\x01FETCH_LIMIT");
    c.fetch_typed(live, 8, &[[Text("last"); 32]]);
    assert_eq!(fetch(&mut c, live, 9), b"\x01FETCH_LIMIT");
    c.fetch_typed::<32>(live, 8, &[]);
    c.close();
}

#[test]
fn v7_legacy_block_and_sql_errors_keep_their_formats() {
    let server = Server::start();
    let mut c = Multi::handshake(&server, 7, 63);
    let plan = select(&mut c, "select 1/2 as n from dual", &["N"], &[], &[NUM]);
    assert_eq!(
        c.call(b'E', &execution(plan, &[])),
        b"\x01FRACTIONAL_RESULT"
    );
    let reply = c.call(b'P', b"begin sys.dbms_output.get_line(:s,:n); end;");
    assert_eq!(reply[0], 0);
    assert_eq!(
        &reply[9..],
        &[5, 0, 0, 0, 0, 2, 0, 0, 0, 1, b'S', 1, b'N', 2, 255, 127, 0, 0, 2, 0, 0, 0, 0]
    );
    let mut args = reply[1..9].to_vec();
    args.extend_from_slice(&[2, 0, 0, 0, 2, 16, 0, 0, 0, 2, 4, 0, 0, 0]);
    assert_eq!(
        c.call(b'E', &args),
        &[0, 3, 2, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0]
    );
    c.close();
}
