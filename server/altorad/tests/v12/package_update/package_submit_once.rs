//! Один и тот же текст пакета в ядре и на клиенте протокола.
//! Повтор существующего номера тоже требует разрешения на процедуру с INSERT.
use super::*;

mod sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../core/tests/common/submit_sql.rs"
    ));
}

const A_ROW: [Cell<'static>; 4] = [Number(101), Number(1), Number(5), Text("юг")];
const B_ROW: [Cell<'static>; 4] = [Number(102), Number(2), Number(8), Text("север")];
const PRIOR: [Cell<'static>; 4] = [Number(90), Number(1), Number(1), Text("юг")];
const DUPLICATE: &[u8] = b"\x01DUPLICATE_KEY";
const A_INPUT: [i64; 3] = [101, 1, 5];
const B_INPUT: [i64; 3] = [102, 2, 8];

fn publish(c: &mut Multi, local: bool) {
    for ddl in [sql::STOCK, sql::QUEUE] {
        assert_eq!(c.call(b'D', ddl.as_bytes()), [0]);
    }
    for seed in sql::SEED {
        dml(c, seed, 2);
    }
    transaction(c, "commit");
    let (spec, body) = sql::package(local);
    assert_eq!(c.call(b'G', spec.as_bytes()), [0, 1, 0]);

    // Координаты G считаются по символам даже после CRLF и кириллицы.
    let source = body.replace('\n', "\r\n");
    let bad = source.replace("/* ёж */ v_missing := 1", "/* ёж */ v_misssing := 1");
    let before = bad.split_once("v_misssing").unwrap().0;
    let line = u32::try_from(before.lines().count()).unwrap();
    let column = u32::try_from(before.lines().last().unwrap().chars().count() + 1).unwrap();
    let mut error = vec![0, 2, 1];
    error.extend_from_slice(&line.to_le_bytes());
    error.extend_from_slice(&column.to_le_bytes());
    error.extend_from_slice(b"UNKNOWN_NAME");
    assert_eq!(c.call(b'G', bad.as_bytes()), error);
    assert_eq!(c.call(b'P', sql::ONCE.as_bytes()), b"\x01INVALID_PACKAGE");
    assert_eq!(c.call(b'G', source.as_bytes()), [0, 2, 0]);
}

fn pick(c: &mut Multi, sql: &str) -> u64 {
    c.block(
        sql,
        &[
            ("REQ", 1, 0),
            ("ID", 1, 0),
            ("NEED", 1, 0),
            ("STATUS", 2, LINE),
        ],
    )
}

fn input([request, id, need]: [i64; 3]) -> [Slot<'static>; 4] {
    [
        In(Number(request)),
        In(Number(id)),
        In(Number(need)),
        Out(16),
    ]
}

fn requests(c: &mut Multi, expected: &[[Cell<'_>; 4]]) {
    rows(
        c,
        "select * from altora.pick_request order by request_id",
        expected,
    );
    rows(
        c,
        "select * from altora.stock order by id",
        &[
            [Number(1), Number(7), Number(2), Text("юг")],
            [Number(2), Number(8), Number(0), Text("север")],
        ],
    );
}

fn conflicts(c: &mut Multi, plan: u64) {
    for changed in [[101, 1, 4], [101, 2, 5]] {
        // Сверяется весь ответ E. При ошибке нет ни OUT, ни хвоста прежнего ответа.
        assert_eq!(c.call(b'E', &packet(plan, &input(changed))), DUPLICATE);
        requests(c, &[A_ROW]);
        c.run_block(plan, &input(A_INPUT), &[Text("повтор")]);
    }
    let legacy = pick(c, sql::SUBMIT);
    assert_eq!(c.call(b'E', &packet(legacy, &input(A_INPUT))), DUPLICATE);
    release(c, legacy);
    requests(c, &[A_ROW]);
}

#[test]
fn submit_once_v12_reuses_the_plan_after_conflicts_and_recovers_only_committed_requests() {
    let db = Sandbox::new();
    {
        let server = db.start_with("--create-typed", &[DDL, DICT, ALLOW_INSERT]);
        let mut a = Multi::handshake(&server, 12, 4095);
        let mut b = Multi::handshake(&server, 12, 4095);
        publish(&mut a, false);
        let left = pick(&mut a, sql::ONCE);
        let right = pick(&mut b, sql::ONCE);
        a.run_block(left, &input(A_INPUT), &[Text("очередь")]);
        transaction(&mut a, "savepoint keep");
        a.run_block(left, &input(A_INPUT), &[Text("повтор")]);
        let mut short = input(B_INPUT);
        short[3] = Out(1);
        assert_eq!(a.call(b'E', &packet(left, &short)), b"\x01OUT_CAPACITY");
        requests(&mut a, &[A_ROW]);
        a.run_block(left, &input(B_INPUT), &[Text("очередь")]);
        requests(&mut a, &[A_ROW, B_ROW]);
        requests(&mut b, &[]);
        transaction(&mut a, "rollback to keep");
        conflicts(&mut a, left);
        requests(&mut b, &[]);
        transaction(&mut a, "commit");
        requests(&mut b, &[A_ROW]);
        b.run_block(right, &input(A_INPUT), &[Text("повтор")]);
        b.run_block(right, &input(B_INPUT), &[Text("очередь")]);
        requests(&mut b, &[A_ROW, B_ROW]);
        requests(&mut a, &[A_ROW]);
        b.close();
        requests(&mut a, &[A_ROW]);
        release(&mut a, left);
        assert_eq!(
            a.call(b'E', &packet(left, &input(A_INPUT))),
            b"\x01NO_STATEMENT"
        );
        a.close();
    }
    let server = db.start_with("--open-typed", &[DDL, DICT, ALLOW_INSERT]);
    let mut c = Multi::handshake(&server, 12, 4095);
    requests(&mut c, &[A_ROW]);
    let plan = pick(&mut c, sql::ONCE);
    c.run_block(plan, &input(A_INPUT), &[Text("повтор")]);
    conflicts(&mut c, plan);
    c.run_block(plan, &input(B_INPUT), &[Text("очередь")]);
    requests(&mut c, &[A_ROW, B_ROW]);
    transaction(&mut c, "rollback");
    requests(&mut c, &[A_ROW]);
    c.close();
}

fn denied(mut c: Multi) {
    requests(&mut c, &[A_ROW]);
    dml(
        &mut c,
        "insert into altora.pick_request values (90,1,1,'юг')",
        2,
    );
    transaction(&mut c, "savepoint keep");
    for sql in [sql::ONCE, sql::SUBMIT] {
        // Вызов компилируется, право проверяется при выполнении, в том
        // числе на пути «повтор», когда сама вставка больше не нужна.
        let plan = pick(&mut c, sql);
        for args in [A_INPUT, B_INPUT, [101, 2, 5]] {
            assert_eq!(c.call(b'E', &packet(plan, &input(args))), NO_INSERT);
            requests(&mut c, &[PRIOR, A_ROW]);
        }
        release(&mut c, plan);
    }
    transaction(&mut c, "rollback to keep");
    requests(&mut c, &[PRIOR, A_ROW]);
    transaction(&mut c, "rollback");
    requests(&mut c, &[A_ROW]);
    c.close();
}

fn older(mut c: Multi) {
    assert_eq!(c.call(b'H', &[12]), b"\x01ALREADY_OPEN");
    assert_eq!(
        c.call(b'G', b"alter package altora.pick_api compile body"),
        UNKNOWN
    );
    denied(c);
}

#[test]
fn submit_once_requires_v12_and_explicit_insert_even_for_a_visible_duplicate() {
    let db = Sandbox::new();
    {
        let server = db.start_with("--create-typed", &[DDL]);
        let mut c = Multi::handshake(&server, 12, 4095);
        // Публикация помощника и обычный SQL прав на вызов не добавляют.
        publish(&mut c, true);
        dml(
            &mut c,
            "insert into altora.pick_request values (101,1,5,'юг')",
            2,
        );
        transaction(&mut c, "commit");
        denied(c);
    }
    for flags in [
        &[DDL][..],
        &[DDL, DICT],
        &[DDL, ALLOW_UPDATE, "--allow-package-delete"],
    ] {
        let server = db.start_with("--open-typed", flags);
        denied(Multi::handshake(&server, 12, 4095));
    }
    {
        let server = db.start("--open-typed");
        assert_eq!(server.connect().call(b"H\x0c"), b"\x01BAD_VERSION");
        older(Multi::handshake(&server, 8, 127));
    }
    let server = db.start_with("--open-typed", &[DDL, ALLOW_INSERT]);
    let mut a = Multi::handshake(&server, 12, 4095);
    let plan = pick(&mut a, sql::ONCE);
    let mut legacy = server.connect();
    for version in 1..=7 {
        assert_eq!(legacy.call(&[b'H', version]), b"\x01BAD_VERSION");
        assert_eq!(legacy.prepare(sql::ONCE), b"\x01HANDSHAKE_REQUIRED");
    }
    drop(legacy);
    for version in 8..=10 {
        older(Multi::handshake(&server, version, (1 << (version - 1)) - 1));
    }
    for mask in [0, 512, 1024, 1536u32] {
        let mut hello = vec![b'H', 11];
        hello.extend_from_slice(&mask.to_le_bytes());
        older(Multi::negotiate(&server, &hello, 511 | mask));
    }
    // Открытый до старых клиентов v12 сохраняет свой план и свои права.
    a.run_block(plan, &input(A_INPUT), &[Text("повтор")]);
    a.run_block(plan, &input(B_INPUT), &[Text("очередь")]);
    requests(&mut a, &[A_ROW, B_ROW]);
    transaction(&mut a, "rollback");
    requests(&mut a, &[A_ROW]);
    a.close();
}
