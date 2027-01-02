// Отдельный сервер на 127.0.0.1. Адрес и свободный порт сообщает сам altorad.
// Такой же текст пакета применяется в двух вариантах базы в тестах ядра.
use super::*;

mod sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../core/tests/common/warehouse_sql.rs"
    ));
}

fn publish_warehouse(c: &mut Multi) {
    assert_eq!(c.call(b'D', sql::STOCK.as_bytes()), [0]);
    for seed in sql::SEED {
        dml(c, seed, 2);
    }
    dml(c, sql::LARGE, 2);
    transaction(c, "commit");
    for source in [sql::SPEC, sql::BODY] {
        assert_eq!(c.call(b'D', source.as_bytes()), b"\x01SYNTAX");
    }
    assert_eq!(c.call(b'G', sql::SPEC.as_bytes()), [0, 1, 0]);
    assert_eq!(c.call(b'G', sql::BODY.as_bytes()), [0, 2, 0]);
}

fn free_qty(c: &mut Multi) -> u64 {
    // Multi::block сверяет весь ответ P после id, в том числе вид 5 и число столбцов 0.
    c.block(sql::CALL, &[("P1", 2, 0), ("P2", 1, 0)])
}

fn check_procedure(c: &mut Multi) {
    let plan = c.block(sql::READ, &[("P1", 1, 0), ("P2", 2, 0)]);
    c.run_block(plan, &[In(Number(1)), Out(8)], &[Number(7)]);
    release(c, plan);
}

const ONE: [Slot<'static>; 2] = [Out(8), In(Number(1))];

#[test]
fn warehouse_v12_returns_one_slot_and_reuses_the_plan_after_errors() {
    // Доступ к словарю не влияет на вызов. Ни один сервер не разрешает пакетный DML.
    for dictionary in [false, true] {
        let mut command = Command::new(BIN);
        command.args(["--port", "0", "--typed-memory", DDL]);
        if dictionary {
            command.arg(DICT);
        }
        let server = Server::launch(&mut command);
        let mut c = Multi::handshake(&server, 12, 4095);
        publish_warehouse(&mut c);
        let arguments = "select argument_name,position,in_out from user_arguments
                         where object_name='FREE_QTY' order by position";
        if dictionary {
            rows(
                &mut c,
                arguments,
                &[
                    [Text("RETURN"), Number(0), Text("OUT")],
                    [Text("P_ID"), Number(1), Text("IN")],
                ],
            );
        } else {
            assert_eq!(c.call(b'P', arguments.as_bytes()), b"\x01NO_TABLE");
        }
        let p = free_qty(&mut c);
        for (id, result) in [
            (Number(1), Number(5)),
            (Number(2), Number(0)),
            (Number(3), Null),
            (Number(99), Null),
            (Number(-1), Null),
            (Number(0), Null),
            (Null, Null),
        ] {
            c.run_block(p, &[Out(8), In(id)], &[result]);
        }
        assert_eq!(
            c.call(b'E', &packet(p, &[In(Number(1)), Out(8)])),
            b"\x01BAD_REQUEST"
        );
        assert_eq!(
            c.call(b'E', &packet(p, &[Out(4), In(Number(4))])),
            b"\x01OUT_CAPACITY"
        );
        c.run_block(p, &[Out(8), In(Number(4))], &[Number(4_294_967_296)]);
        dml(&mut c, sql::DUPLICATE, 2);
        assert_eq!(c.call(b'E', &packet(p, &ONE)), b"\x01TOO_MANY_ROWS");
        // Ошибка чтения не откатывает вставку клиента и не портит план.
        c.run_block(p, &[Out(4), In(Number(2))], &[Number(0)]);
        assert_eq!(c.call(b'E', &packet(p, &ONE)), b"\x01TOO_MANY_ROWS");
        transaction(&mut c, "rollback");
        c.run_block(p, &ONE, &[Number(5)]);
        check_procedure(&mut c);
        release(&mut c, p);
        assert_eq!(c.call(b'E', &packet(p, &ONE)), b"\x01NO_STATEMENT");
        c.close();
    }
}

#[test]
fn warehouse_v12_tracks_client_transactions_and_rejects_stale_generations() {
    let server = enabled();
    let mut a = Multi::handshake(&server, 12, 4095);
    let mut b = Multi::handshake(&server, 12, 4095);
    assert_ne!(a.session, b.session);
    publish_warehouse(&mut a);
    let left = free_qty(&mut a);
    let right = free_qty(&mut b);
    for (end, expected) in [("rollback", 5), ("commit", 2)] {
        a.run_block(left, &ONE, &[Number(5)]);
        b.run_block(right, &ONE, &[Number(5)]);
        dml(&mut a, sql::CHANGE, 3);
        a.run_block(left, &ONE, &[Number(2)]);
        b.run_block(right, &ONE, &[Number(5)]);
        transaction(&mut a, end);
        a.run_block(left, &ONE, &[Number(expected)]);
        b.run_block(right, &ONE, &[Number(expected)]);
    }
    check_procedure(&mut b);
    let bad = sql::BODY.replace("select qty, held", "select qty, held_typo");
    let mut diagnostic = vec![0, 2, 1];
    diagnostic.extend_from_slice(&11u32.to_le_bytes());
    diagnostic.extend_from_slice(&17u32.to_le_bytes());
    diagnostic.extend_from_slice(b"UNKNOWN_NAME");
    assert_eq!(b.call(b'G', bad.as_bytes()), diagnostic);
    assert_eq!(a.call(b'P', sql::CALL.as_bytes()), b"\x01INVALID_PACKAGE");
    assert_eq!(a.call(b'E', &packet(left, &ONE)), b"\x01STALE_PACKAGE");
    assert_eq!(b.call(b'G', sql::BODY.as_bytes()), [0, 2, 0]);
    assert_eq!(b.call(b'E', &packet(right, &ONE)), b"\x01STALE_PACKAGE");
    let fresh = free_qty(&mut a);
    a.run_block(fresh, &ONE, &[Number(2)]);
    release(&mut a, fresh);
    release(&mut a, left);
    release(&mut b, right);
    a.close();
    b.close();
}

fn no_functions(c: &mut Multi) {
    for source in [sql::SPEC, sql::BODY] {
        assert_eq!(c.call(b'G', source.as_bytes()), UNKNOWN);
        assert_eq!(c.call(b'D', source.as_bytes()), b"\x01SYNTAX");
    }
    assert_eq!(
        c.call(b'P', sql::CALL.as_bytes()),
        b"\x01PACKAGE_FUNCTION_DISABLED"
    );
}

fn older_typed(mut c: Multi) {
    assert_eq!(c.call(b'H', &[12]), b"\x01ALREADY_OPEN");
    no_functions(&mut c);
    // Это та же самая база и та же опубликованная спецификация.
    check_procedure(&mut c);
    c.close();
}

#[test]
fn warehouse_v12_does_not_extend_older_sessions_or_enable_ddl_by_default() {
    let server = enabled();
    let mut owner = Multi::handshake(&server, 12, 4095);
    publish_warehouse(&mut owner);
    let p = free_qty(&mut owner);
    let mut legacy = server.connect();
    for version in 6..=7 {
        // Типизированная база не допускает этих клиентов даже к подготовке.
        assert_eq!(legacy.call(&[b'H', version]), b"\x01BAD_VERSION");
        assert_eq!(legacy.prepare(sql::CALL), b"\x01HANDSHAKE_REQUIRED");
    }
    drop(legacy);
    for version in 8..=10 {
        older_typed(Multi::handshake(&server, version, (1 << (version - 1)) - 1));
    }
    for mask in [0, 512, 1024, 1536u32] {
        let mut hello = vec![b'H', 11];
        hello.extend_from_slice(&mask.to_le_bytes());
        older_typed(Multi::negotiate(&server, &hello, 511 | mask));
    }
    owner.run_block(p, &ONE, &[Number(5)]);
    release(&mut owner, p);
    owner.close();
    drop(server);

    let plain = Server::start();
    let typed = Server::launch(Command::new(BIN).args(["--port", "0", "--typed-memory"]));
    for server in [&plain, &typed] {
        let mut legacy = server.connect();
        assert_eq!(legacy.call(b"H\x0c"), b"\x01BAD_VERSION");
        assert_eq!(legacy.prepare(sql::CALL), b"\x01HANDSHAKE_REQUIRED");
    }
    for version in 6..=8 {
        let host = if version < 8 { &plain } else { &typed };
        let mut c = Multi::handshake(host, version, (1 << (version - 1)) - 1);
        no_functions(&mut c);
        let ordinary = c.block("begin :p1 := 7; end;", &[("P1", 2, 0)]);
        c.run_block(ordinary, &[Out(4)], &[Number(7)]);
        release(&mut c, ordinary);
        c.close();
    }
}

#[test]
fn warehouse_v12_disk_refusal_preserves_the_savepoint_and_uncommitted_insert() {
    let db = Sandbox::new();
    let query = "select id from altora.stock order by id";
    {
        let server = db.start_with("--create-typed", &[DDL]);
        let mut a = Multi::handshake(&server, 12, 4095);
        let mut b = Multi::handshake(&server, 12, 4095);
        assert_eq!(a.call(b'D', sql::STOCK.as_bytes()), [0]);
        dml(&mut a, sql::SEED[0], 2);
        transaction(&mut a, "savepoint keep");
        dml(&mut a, sql::SEED[1], 2);
        for source in [sql::SPEC, sql::BODY] {
            assert_eq!(
                a.call(b'G', source.as_bytes()),
                b"\x01UNSUPPORTED_JOURNAL_METADATA"
            );
            rows(&mut a, query, &[[Number(1)], [Number(2)]]);
            rows::<1>(&mut b, query, &[]);
        }
        transaction(&mut a, "rollback to keep");
        rows(&mut a, query, &[[Number(1)]]);
        rows::<1>(&mut b, query, &[]);
        transaction(&mut a, "rollback");
        rows::<1>(&mut a, query, &[]);
        // На диске отказ касается только новых метаданных функций.
        assert_eq!(a.call(b'G', SPEC.as_bytes()), [0, 1, 0]);
        assert_eq!(a.call(b'G', BODY.as_bytes()), [0, 2, 0]);
        a.close();
        b.close();
    }
    let server = db.start_with("--open-typed", &[DDL]);
    let mut c = Multi::handshake(&server, 12, 4095);
    rows::<1>(&mut c, query, &[]);
    let tally = c.block(CALL, &[("P1", 1, 0), ("P2", 2, 0)]);
    c.run_block(tally, &[In(Number(3)), Out(8)], &[Number(3)]);
    release(&mut c, tally);
    c.close();
}
