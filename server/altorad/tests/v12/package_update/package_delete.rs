// Проверки прав реального сервера на сохранённом теле. У отдельной
// процедуры нет UPDATE, поэтому отказ именно DELETE виден и старым клиентам.
use super::*;

mod sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../core/tests/common/release_sql.rs"
    ));
}

const ALLOW_DELETE: &str = "--allow-package-delete";
const NO_DELETE: &[u8] = b"\x01PACKAGE_DELETE_DISABLED";
const OTHER: [Cell<'static>; 4] = [Number(202), Number(1), Number(2), Text("юг")];
const BOTH: [[Cell<'static>; 4]; 2] = [FIRST, OTHER];

fn install_release(c: &mut Multi) {
    for ddl in [
        "create table altora.stock_balance(id number primary key, qty number,
                                          held number, zone varchar2(16))",
        "create table altora.stock_hold(request_id number primary key, stock_id number not null,
                                        need number not null, zone varchar2(16) not null)",
        "create table altora.pick_request(request_id number primary key, need number not null)",
    ] {
        assert_eq!(c.call(b'D', ddl.as_bytes()), [0]);
    }
    dml(c, "insert into altora.stock_balance values (1,7,0,'юг')", 2);
    transaction(c, "commit");

    let spec = format!(
        "create package altora.reserve_api as {}; {};
         procedure set_miss(n in number); procedure read_calls(n out number); end;",
        sql::PLACE_HEADER,
        sql::RELEASE_HEADER
    );
    let body = sql::BODY
        .replace("@place@", sql::PLACE_HEADER)
        .replace("@release@", sql::RELEASE_HEADER)
        .replace("@helper@", "")
        .replace("@delete@", sql::DELETE);
    assert_eq!(c.call(b'G', spec.as_bytes()), [0, 1, 0]);
    assert_eq!(c.call(b'G', body.as_bytes()), [0, 2, 0]);

    let header = "procedure cut(k in number, v in number, n out number)";
    let spec = format!("create package altora.only_delete as {header}; end;");
    let body = format!(
        "create package body altora.only_delete as {header} as begin
           delete from altora.stock_hold where request_id = k and need = v;
           n := sql%rowcount;
         end cut; end only_delete;"
    );
    assert_eq!(c.call(b'G', spec.as_bytes()), [0, 1, 0]);
    assert_eq!(c.call(b'G', body.as_bytes()), [0, 2, 0]);
}

fn release_plan(c: &mut Multi) -> u64 {
    c.block(
        sql::RELEASE,
        &[
            ("REQ", 1, 0),
            ("ID", 1, 0),
            ("CHANGED", 2, 0),
            ("FREE", 2, 0),
            ("STATUS", 2, LINE),
        ],
    )
}

fn input(req: i64) -> [Slot<'static>; 5] {
    [In(Number(req)), In(Number(1)), Out(8), Out(8), Out(16)]
}

// Результат DELETE не зависит от прав на UPDATE и INSERT или словаря.
// Состояние с удалённой заявкой без изменения остатка никогда не фиксируем.
fn isolated_delete(c: &mut Multi, allowed: bool) {
    let plan = c.block(
        "begin altora.only_delete.cut(:k,:v,:n); end;",
        &[("K", 1, 0), ("V", 1, 0), ("N", 2, 0)],
    );
    let slots = [In(Number(201)), In(Number(3)), Out(8)];
    if allowed {
        c.run_block(plan, &slots, &[Number(1)]);
        stock(c, 5, &[OTHER]);
        c.run_block(plan, &slots, &[Number(0)]);
    } else {
        assert_eq!(c.call(b'E', &packet(plan, &slots)), NO_DELETE);
        stock(c, 5, &BOTH);
    }
    release(c, plan);
    transaction(c, "rollback");
    stock(c, 5, &BOTH);
}

fn old_delete_client(mut c: Multi) {
    assert_eq!(c.call(b'H', &[12]), b"\x01ALREADY_OPEN");
    assert_eq!(
        c.call(b'G', b"alter package altora.only_delete compile body"),
        UNKNOWN
    );
    isolated_delete(&mut c, false);
    let plan = release_plan(&mut c);
    assert_eq!(c.call(b'E', &packet(plan, &input(201))), NO_UPDATE);
    stock(&mut c, 5, &BOTH);
    release(&mut c, plan);
    c.close();
}

fn older_versions(server: &Server) {
    let mut legacy = server.connect();
    for version in 1..=7 {
        assert_eq!(legacy.call(&[b'H', version]), b"\x01BAD_VERSION");
        assert_eq!(legacy.prepare(sql::RELEASE), b"\x01HANDSHAKE_REQUIRED");
    }
    assert_eq!(legacy.call(b"H\x0b\0\x10\0\0"), b"\x01BAD_VERSION");
    assert_eq!(legacy.call(b"H\x0c\0\x10\0\0"), b"\x01BAD_VERSION");
    drop(legacy);
    for version in 8..=10 {
        old_delete_client(Multi::handshake(server, version, (1 << (version - 1)) - 1));
    }
    for mask in [0, 512, 1024, 1536u32] {
        let mut hello = vec![b'H', 11];
        hello.extend_from_slice(&mask.to_le_bytes());
        old_delete_client(Multi::negotiate(server, &hello, 511 | mask));
    }
}

#[test]
fn delete_flag_requires_typed_package_ddl_and_cannot_repeat() {
    for flags in [
        &[ALLOW_DELETE][..],
        &[DDL, ALLOW_DELETE],
        &["--typed-memory", ALLOW_DELETE],
        &["--typed-memory", DICT, ALLOW_DELETE],
        &["--typed-memory", ALLOW_DELETE, DDL],
        &["--typed-memory", DDL, ALLOW_DELETE, ALLOW_DELETE],
        &[
            "--typed-memory",
            DDL,
            ALLOW_DELETE,
            ALLOW_UPDATE,
            DICT,
            ALLOW_INSERT,
            ALLOW_DELETE,
        ],
    ] {
        let mut cmd = Command::new(BIN);
        cmd.args(["--port", "0"]).args(flags);
        assert!(rejected(&mut cmd, 2).starts_with("usage:"), "{flags:?}");
    }
}

// В каждой комбинации прав сохраняем старое изменение и проверяем отсутствие
// частичных результатов в обеих сессиях до первого клиентского отката.
fn permissions(server: &Server, flags: &[&str]) {
    let mut a = Multi::handshake(server, 12, 4095);
    let mut b = Multi::handshake(server, 12, 4095);
    let update = flags.contains(&ALLOW_UPDATE);
    let delete = flags.contains(&ALLOW_DELETE);
    let insert = flags.contains(&ALLOW_INSERT);
    stock(&mut a, 5, &BOTH);
    isolated_delete(&mut a, delete);
    dml(&mut a, "insert into altora.pick_request values (90,3)", 2);
    transaction(&mut a, "savepoint keep");
    let plan = release_plan(&mut a);
    if update && delete {
        a.run_block(plan, &input(201), &[Number(1), Number(5), Text("снято")]);
        stock(&mut a, 2, &[OTHER]);
    } else {
        let error = if update { NO_DELETE } else { NO_UPDATE };
        assert_eq!(a.call(b'E', &packet(plan, &input(201))), error);
        stock(&mut a, 5, &BOTH);
        // Даже при отказе после UPDATE обе строки доступны конкуренту.
        dml(
            &mut b,
            "update altora.stock_balance set held=6 where id=1",
            3,
        );
        dml(
            &mut b,
            "delete from altora.stock_hold where request_id=201",
            4,
        );
        stock(&mut b, 6, &[OTHER]);
        stock(&mut a, 5, &BOTH);
        transaction(&mut b, "rollback");
    }
    stock(&mut b, 5, &BOTH);
    queue(&mut a, &[EARLIER]);
    queue(&mut b, &[]);
    release(&mut a, plan);
    transaction(&mut a, "rollback to keep");
    stock(&mut a, 5, &BOTH);
    let place = place_plan(&mut a);
    if update && insert {
        a.run_block(
            place,
            &args(203, 1),
            &[Number(1), Number(1), Text("резерв")],
        );
        stock(
            &mut a,
            6,
            &[
                FIRST,
                OTHER,
                [Number(203), Number(1), Number(1), Text("юг")],
            ],
        );
    } else {
        let error = if update { NO_INSERT } else { NO_UPDATE };
        assert_eq!(a.call(b'E', &packet(place, &args(203, 1))), error);
        stock(&mut a, 5, &BOTH);
    }
    release(&mut a, place);
    stock(&mut b, 5, &BOTH);
    transaction(&mut a, "rollback to keep");
    queue(&mut a, &[EARLIER]);
    stock(&mut a, 5, &BOTH);
    transaction(&mut a, "rollback");
    queue(&mut a, &[]);
    a.close();
    b.close();
}

#[test]
fn restored_delete_is_v12_only_and_independent_of_dictionary_insert_and_update() {
    let db = Sandbox::new();
    {
        // Публикация и привычный place возможны без флага DELETE.
        let server = db.start_with("--create-typed", &[DDL, ALLOW_INSERT, ALLOW_UPDATE]);
        let mut a = Multi::handshake(&server, 12, 4095);
        install_release(&mut a);
        let plan = place_plan(&mut a);
        for (req, need, free) in [(201, 3, 4), (202, 2, 2)] {
            a.run_block(
                plan,
                &args(req, need),
                &[Number(1), Number(free), Text("резерв")],
            );
        }
        release(&mut a, plan);
        transaction(&mut a, "commit");
        stock(&mut a, 5, &BOTH);
        isolated_delete(&mut a, false);
        a.close();
    }
    {
        let server = db.start("--open-typed");
        assert_eq!(server.connect().call(b"H\x0c"), b"\x01BAD_VERSION");
        old_delete_client(Multi::handshake(&server, 8, 127));
    }
    for flags in [
        &[DDL][..],
        &[DDL, ALLOW_INSERT],
        &[DDL, ALLOW_UPDATE],
        &[DDL, ALLOW_INSERT, ALLOW_UPDATE],
        &[DDL, ALLOW_DELETE],
        &[DDL, ALLOW_DELETE, ALLOW_INSERT],
        &[DDL, ALLOW_DELETE, ALLOW_UPDATE],
        &[DDL, ALLOW_DELETE, ALLOW_INSERT, ALLOW_UPDATE],
        &[DDL, DICT, ALLOW_INSERT, ALLOW_UPDATE],
        &[DDL, ALLOW_UPDATE, DICT, ALLOW_DELETE, ALLOW_INSERT],
    ] {
        let server = db.start_with("--open-typed", flags);
        permissions(&server, flags);
    }
    {
        let server = db.start_with(
            "--open-typed",
            &[DDL, ALLOW_DELETE, ALLOW_INSERT, ALLOW_UPDATE],
        );
        let mut a = Multi::handshake(&server, 12, 4095);
        let plan = release_plan(&mut a);
        older_versions(&server);
        let mut b = Multi::handshake(&server, 12, 4095);
        assert_eq!(
            a.call(b'P', b"select status from user_objects"),
            b"\x01UNKNOWN_NAME"
        );
        let control = a.block(
            "begin altora.reserve_api.set_miss(:n); end;",
            &[("N", 1, 0)],
        );
        a.run_block(control, &[In(Number(1))], &[]);
        assert_eq!(
            a.call(b'E', &packet(plan, &input(201))),
            b"\x01NO_DATA_FOUND"
        );
        stock(&mut a, 5, &BOTH);
        stock(&mut b, 5, &BOTH);
        a.run_block(control, &[In(Number(0))], &[]);
        release(&mut a, control);
        a.run_block(plan, &input(201), &[Number(1), Number(5), Text("снято")]);
        stock(&mut a, 2, &[OTHER]);
        stock(&mut b, 5, &BOTH);
        transaction(&mut a, "commit");
        stock(&mut b, 2, &[OTHER]);
        a.run_block(plan, &input(201), &[Number(0), Null, Text("нет")]);
        release(&mut a, plan);
        assert_eq!(
            a.call(b'E', &packet(plan, &input(201))),
            b"\x01NO_STATEMENT"
        );
        let other = release_plan(&mut b);
        b.run_block(other, &input(202), &[Number(1), Number(7), Text("снято")]);
        stock(&mut b, 0, &[]);
        b.close();
        a.close();
    }
    let server = db.start_with("--open-typed", &[DDL, ALLOW_DELETE, ALLOW_UPDATE]);
    let mut c = Multi::handshake(&server, 12, 4095);
    stock(&mut c, 2, &[OTHER]);
    let plan = release_plan(&mut c);
    c.run_block(plan, &input(202), &[Number(1), Number(7), Text("снято")]);
    transaction(&mut c, "rollback");
    stock(&mut c, 2, &[OTHER]);
    c.close();
}
