//! Публикация через G и вызов через прежние кадры блоков v6.
use super::*;

const SPEC: &str =
    "create package altora.tally as procedure add_n(x in number, total out number); end;";
const BODY: &str = "create package body altora.tally as n number := 0;
procedure add_n(x in number, total out number) as begin n := n + x; total := n; end; end;";
const CALL: &str = "begin altora.tally.add_n(:p1, :p2); end;";
const UNKNOWN: &[u8] = b"\x01UNKNOWN_OPCODE";

fn enabled() -> Server {
    Server::launch(Command::new(BIN).args(["--port", "0", "--typed-memory", "--allow-package-ddl"]))
}

#[test]
fn v12_requires_exact_hello_and_explicit_server_opt_in() {
    let plain = Server::start();
    let typed = Server::launch(Command::new(BIN).args(["--port", "0", "--typed-memory"]));
    for server in [&plain, &typed] {
        let mut c = server.connect();
        assert!(c.call(b"H\x0c") == b"\x01BAD_VERSION");
        assert!(c.call(b"G") == b"\x01HANDSHAKE_REQUIRED");
    }
    let server = enabled();
    let mut c = server.connect();
    for bad in [
        b"H\x0c\0".as_slice(),
        b"H\x0c\0\0\0\0",
        b"H\x0b\0\x08\0\0",
        b"H\x0b\0\x0e\0\0",
        b"H\x07",
    ] {
        assert!(c.call(bad) == b"\x01BAD_VERSION");
        assert!(c.call(b"G") == b"\x01HANDSHAKE_REQUIRED");
    }
    let mut new = Multi::handshake(&server, 12, 4095);
    for version in 1..=2 {
        let mut old = plain.connect();
        assert!(old.call(&[b'H', version]) == [0, version]);
        assert!(old.call(b"G") == UNKNOWN);
        old.close();
    }
    for version in 3..=10 {
        let host = if version < 8 { &plain } else { &server };
        let mut old = Multi::handshake(host, version, (1 << (version - 1)) - 1);
        assert!(old.call(b'G', SPEC.as_bytes()) == UNKNOWN);
        old.close();
    }
    for mask in [0, 512, 1024, 1536u32] {
        let mut hello = vec![b'H', 11];
        hello.extend_from_slice(&mask.to_le_bytes());
        let mut old = Multi::negotiate(&server, &hello, 511 | mask);
        assert!(old.call(b'H', &[12]) == b"\x01ALREADY_OPEN");
        assert!(old.call(b'G', SPEC.as_bytes()) == UNKNOWN);
        assert!(old.call(b'D', SPEC.as_bytes()) == b"\x01SYNTAX");
        old.close();
    }
    assert!(new.call(b'G', SPEC.as_bytes()) == [0, 1, 0]);
    new.close();
}

#[test]
fn v12_rejects_malformed_or_multiple_commands_before_publication() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    assert!(c.client.call(b"G") == b"\x01\0\0\0\0\0\0\0\0BAD_REQUEST");
    assert!(c.call(b'G', &[0xff]) == b"\x01BAD_ENCODING");
    assert!(c.call(b'G', b"") == b"\x01SYNTAX");
    assert!(c.call(b'G', format!("{SPEC} {BODY}").as_bytes()) == b"\x01SYNTAX");
    assert!(c.call(b'G', b"create table t(id number)") == b"\x01SYNTAX");
    assert!(c.call(b'D', SPEC.as_bytes()) == b"\x01SYNTAX");
    let mut sql = format!("/* ё */ {SPEC}").into_bytes();
    sql.resize(65_537, b' ');
    assert!(c.call(b'G', &sql) == b"\x01SQL_LENGTH");
    assert!(c.call(b'G', &sql[..65_536]) == [0, 1, 0]);
    assert!(c.call(b'G', SPEC.as_bytes()) == b"\x01PACKAGE_EXISTS");
    c.close();
}

#[test]
fn v12_returns_only_the_published_part_and_its_diagnostic() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    let duplicate = b"create package tally as procedure p;\nprocedure p; end;";
    assert!(c.call(b'G', duplicate) == b"\0\x01\x01\x02\0\0\0\x0b\0\0\0DUPLICATE_PROCEDURE");
    let replace = SPEC.replace("create", "create or replace");
    assert!(c.call(b'G', replace.as_bytes()) == [0, 1, 0]);
    let invalid = BODY.replace("total out", "total in");
    let error = b"\0\x02\x01\x02\0\0\0\x24\0\0\0DIRECTION_MISMATCH";
    assert!(c.call(b'G', invalid.as_bytes()) == error);
    assert!(c.call(b'G', b"alter package tally compile body") == error);
    assert!(c.call(b'P', CALL.as_bytes()) == b"\x01INVALID_PACKAGE");
    let repair = BODY.replace("create", "create or replace");
    assert!(c.call(b'G', repair.as_bytes()) == [0, 2, 0]);
    assert!(c.call(b'G', replace.as_bytes()) == [0, 1, 0]);
    assert!(c.call(b'P', CALL.as_bytes()) == b"\x01INVALID_PACKAGE");
    assert!(c.call(b'G', b"alter package tally compile body") == [0, 2, 0]);
    c.close();
}

#[test]
fn v12_keeps_table_ddl_both_filters_and_block_frames() {
    let server = enabled();
    let mut c = Multi::handshake(&server, 12, 4095);
    assert!(c.call(b'D', b"create table t(d date, n number(5,2))") == [0]);
    let query = c.call(b'P', b"select n from t where d = :d and n > :n");
    assert!(query[0] == 0);
    let mut args = query[1..9].to_vec();
    args.extend_from_slice(&[2, 0, 0, 0, 4, 0xd0, 7, 2, 29, 23, 59, 59, 5]);
    args.extend_from_slice(&125i128.to_le_bytes());
    args.extend_from_slice(&2i32.to_le_bytes());
    assert!(c.call(b'E', &args).starts_with(&[0, 1]));
    assert!(c.call(b'R', &query[1..9]) == [0]);
    assert!(c.call(b'G', SPEC.as_bytes()) == [0, 1, 0]);
    assert!(c.call(b'G', BODY.as_bytes()) == [0, 2, 0]);
    let plan = c.block(CALL, &[("P1", 1, 0), ("P2", 2, 0)]);
    c.run_block(plan, &[In(Number(3)), Out(8)], &[Number(3)]);
    assert!(c.call(b'T', b"rollback") == [0]);
    let slots = [In(Number(2)), Out(8)];
    c.run_block(plan, &slots, &[Number(5)]);
    assert!(c.call(b'R', &plan.to_le_bytes()) == [0]);
    assert!(c.call(b'E', &packet(plan, &slots)) == b"\x01NO_STATEMENT");
    c.close();
}
