//! Транзакции через TCP. Используем те же проверки кадров P/E/F, что и в v4.
use super::*;

pub(super) mod disk;

impl Multi {
    fn open_v5(server: &Server) -> Self {
        Self::handshake(server, 5, 15)
    }

    fn tx(&mut self, sql: &str) {
        assert_eq!(self.call(b'T', sql.as_bytes()), [0], "{sql}");
    }

    fn app_insert(&mut self) -> u64 {
        self.plan(INSERT, 2, &[], &["ID", "LABEL", "GRP"])
    }
}

#[test]
fn v5_table_lifecycle_with_explicit_commits() {
    let server = Server::start();
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    table_lifecycle(&mut a, &mut b, |writer| writer.tx("commit"));
    a.close();
    b.close();
}

#[test]
fn v5_visibility_savepoints_stable_cursors_and_disconnect() {
    let server = Server::start();
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let left = a.table_select(8);
    let right = b.table_select(8);
    let insert = a.app_insert();
    let update = a.plan(UPDATE, 3, &[], &["V", "G"]);
    let conflict = a.plan("update app.t set id = 9 where grp = 7", 3, &[], &[]);
    let delete = a.plan(DELETE, 4, &[], &["ID"]);

    let initial = [
        [Number(1), Text("ёж"), Number(7)],
        [Number(2), Null, Number(7)],
        [Number(3), Text("x"), Number(8)],
    ];
    let mut changed = initial;
    changed[0][1] = Text("y");
    changed[1][1] = Text("y");
    let remaining = [changed[0], changed[2]];
    for row in initial {
        a.affected(insert, &row, 1);
    }
    a.check_rows(left, &initial);
    b.check_rows::<3>(right, &[]);
    a.tx("commit");
    a.check_rows(left, &initial);
    b.check_rows(right, &initial);
    let reader_plan = b.table_select(8);
    let old = b.cursor(reader_plan, &[]);
    b.fetch_typed(old, 1, &initial[..1]);
    a.affected(update, &[Text("y"), Number(9)], 0);
    a.affected(update, &[Text("y"), Number(7)], 2);
    a.check_rows(left, &changed);
    b.check_rows(right, &initial);
    for args in [execution(insert, &initial[0]), execution(conflict, &[])] {
        assert_eq!(a.call(b'E', &args), b"\x01DUPLICATE_KEY");
        a.check_rows(left, &changed);
        b.check_rows(right, &initial);
    }
    a.tx("savepoint keep");
    for count in [1, 0] {
        a.affected(delete, &[Number(2)], count);
    }
    a.check_rows(left, &remaining);
    b.check_rows(right, &initial);
    let writer_plan = a.table_select(8);
    let own = a.cursor(writer_plan, &[]);
    a.tx("savepoint later");
    a.affected(insert, &[Number(2), Text("new"), Number(9)], 1);
    a.tx("rollback to keep");
    a.check_rows(left, &changed);
    b.check_rows(right, &initial);
    a.fetch_typed(own, 3, &remaining);
    a.fetch_typed::<3>(own, 1, &[]);
    assert_eq!(a.call(b'T', b"rollback to later"), b"\x01NO_SAVEPOINT");
    a.tx("RollBack /* again */ to SAVEPOINT Keep;");
    a.tx("commit");
    b.fetch_typed(old, 2, &initial[1..]);
    b.fetch_typed::<3>(old, 1, &[]);
    for (command, state) in [("rollback", &changed[..]), ("commit", &remaining[..])] {
        a.check_rows(left, &changed);
        b.check_rows(right, &changed);
        a.affected(delete, &[Number(2)], 1);
        a.tx(command);
        a.check_rows(left, state);
        b.check_rows(right, state);
    }
    a.affected(delete, &[Number(1)], 1);
    a.check_rows(left, &remaining[1..]);
    b.check_rows(right, &remaining);
    // Тот же ключ. После разрыва одно выполнение видит отмену удаления.
    let remove = b.plan(DELETE, 4, &[], &["ID"]);
    let pending = b.send_request(b'E', &execution(remove, &[Number(1)]));
    drop(a);
    assert_eq!(b.receive(pending), b"\x00\x02\x01\0\0\0\0\0\0\0");
    b.check_rows(right, &remaining[1..]);
    b.tx("rollback");
    b.check_rows(right, &remaining);
    b.close();
}

#[test]
fn v5_writer_conflicts_and_v4_autocommit() {
    let server = Server::start();
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    let mut old = Multi::open_v4(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    assert_eq!(a.call(b'D', b"create table other (n number)"), [0]);
    let left = a.table_select(8);
    let insert = a.app_insert();
    let first = [Number(1), Null, Number(1)];
    let second = [Number(2), Null, Number(2)];
    a.tx("savepoint start_here");
    a.affected(insert, &first, 1);
    b.tx("savepoint before_ddl");
    for peer in [&mut b, &mut old] {
        let read = peer.table_select(8);
        peer.check_rows::<3>(read, &[]);
        let write = peer.plan("insert into other values (1)", 2, &[], &[]);
        peer.affected(write, &[], 1);
        assert_eq!(peer.call(b'D', b"drop table other"), b"\x01WRITE_BUSY");
    }
    assert_eq!(b.call(b'T', b"rollback to before_ddl"), b"\x01NO_SAVEPOINT");
    assert_eq!(b.call(b'T', b"rollback to start_here"), b"\x01NO_SAVEPOINT");
    a.tx("rollback to start_here");
    let auto = old.app_insert();
    old.affected(auto, &first, 1);
    a.check_rows(left, &[first]);
    a.affected(insert, &second, 1);
    a.tx("rollback");
    let other = b.app_insert();
    b.affected(other, &second, 1);
    b.tx("commit");
    a.check_rows(left, &[first, second]);
    a.affected(insert, &[Number(3), Null, Number(3)], 1);
    a.close();
    old.affected(auto, &[Number(3), Null, Number(3)], 1);
    b.close();
    old.close();
}

#[test]
fn v5_ddl_commits_after_parse_before_catalog_checks() {
    let server = Server::start();
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let insert = a.app_insert();
    let read = b.table_select(8);
    let mut published = vec![];
    for (sql, expected, exists) in [
        (CREATE, b"\x01TABLE_EXISTS".as_slice(), false),
        ("drop table other", b"\x01NO_TABLE", false),
        ("create table other (n number)", b"\x00", true),
        ("drop table other", b"\x00", false),
    ] {
        let row = [Number(published.len() as i64), Null, Number(7)];
        a.affected(insert, &row, 1);
        a.tx("savepoint keep");
        assert_eq!(a.call(b'D', b"create table bad ("), b"\x01SYNTAX");
        a.tx("rollback to keep");
        b.check_rows(read, &published);
        assert_eq!(a.call(b'D', sql.as_bytes()), expected);
        assert_eq!(a.call(b'T', b"rollback to keep"), b"\x01NO_SAVEPOINT");
        a.tx("rollback");
        published.push(row);
        b.check_rows(read, &published);
        if exists {
            b.plan("select * from other", 1, &[("N", 0)], &[]);
        } else {
            assert_eq!(b.call(b'P', b"select * from other"), b"\x01NO_TABLE");
        }
    }
    a.close();
    b.close();
}

#[test]
fn v5_rejected_commands_preserve_transaction() {
    let server = Server::start();
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let left = a.table_select(8);
    let right = b.table_select(8);
    let insert = a.app_insert();
    let row = [Number(1), Null, Number(1)];
    a.affected(insert, &row, 1);
    a.tx("savepoint keep");
    a.request -= 1;
    for (op, args, error) in [
        (b'T', b"commit".as_slice(), "BAD_REQUEST_ID"),
        (b'T', b"commit\xff", "BAD_ENCODING"),
        (b'T', b"commit; rollback", "SYNTAX"),
        (b'T', b"commit\0", "SYNTAX"),
        (b'T', b"", "SYNTAX"),
        (b'T', &[b' '; 65_537], "SQL_LENGTH"),
        (b'T', b"drop table app.t", "SYNTAX"),
        (b'D', b"commit", "SYNTAX"),
        (b'P', b"rollback", "SYNTAX"),
        (b'C', &[1], "BAD_REQUEST"),
        (b'E', &insert.to_le_bytes(), "BAD_REQUEST"),
        (
            b'E',
            &execution(insert, &[Text("2"), Null, Number(1)]),
            "TYPE_MISMATCH",
        ),
        (
            b'E',
            &execution(insert, &[Number(2), Text("123456789"), Number(1)]),
            "STRING_LENGTH",
        ),
        (
            b'E',
            &execution(insert, &[Number(2), Null, Null]),
            "NOT_NULL",
        ),
    ] {
        assert_eq!(a.call(op, args), format!("\x01{error}").as_bytes());
        a.check_rows(left, &[row]);
        b.check_rows::<3>(right, &[]);
        a.tx("rollback to keep");
    }
    a.tx("rollback");
    a.check_rows::<3>(left, &[]);
    a.close();
    b.close();
}

#[test]
fn v5_transaction_control_is_independent_of_plans_and_cursors() {
    let server = Server::start();
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let read = b.table_select(8);
    let insert = a.app_insert();
    let select = a.table_select(8);
    for _ in 2..16 {
        a.plan(DELETE, 4, &[], &["ID"]);
    }
    assert_eq!(a.call(b'P', UPDATE.as_bytes()), b"\x01STATEMENT_LIMIT");
    a.tx("savepoint savepoint");
    let row = [Number(1), Text("value"), Number(1)];
    a.affected(insert, &row, 1);
    let cursor = a.cursor(select, &[]);
    a.tx("rollback to savepoint;");
    a.fetch_typed(cursor, 1, &[row]);
    a.affected(insert, &row, 1);
    assert_eq!(a.call(b'X', &cursor.to_le_bytes()), [0]);
    assert_eq!(a.call(b'R', &insert.to_le_bytes()), [0]);
    b.check_rows::<3>(read, &[]);
    a.tx("commit");
    assert_eq!(a.cancel(a.request), b"\x01NO_REQUEST");
    b.check_rows(read, &[row]);
    a.close();
    b.close();
}

#[test]
fn v5_transaction_opcode_is_not_available_before_negotiation() {
    let server = Server::start();
    for version in [1, 2] {
        let mut old = server.connect();
        assert_eq!(old.call(b"Tcommit"), b"\x01HANDSHAKE_REQUIRED");
        assert_eq!(old.call(&[b'H', version]), [0, version]);
        assert_eq!(old.call(b"Tcommit"), b"\x01UNKNOWN_OPCODE");
        old.close();
    }
    for mut old in [Multi::open(&server), Multi::open_v4(&server)] {
        assert_eq!(old.call(b'T', b"commit"), b"\x01UNKNOWN_OPCODE");
        old.close();
    }
}

#[test]
fn v5_read_committed_across_fetches() {
    read_committed(false);
}

#[test]
fn v5_read_committed_with_v4_auto_writer() {
    read_committed(true);
}

fn read_committed(auto: bool) {
    let server = Server::start();
    let mut a = if auto {
        Multi::open_v4(&server)
    } else {
        Multi::open_v5(&server)
    };
    let mut b = Multi::open_v5(&server);
    assert_eq!(
        a.call(b'D', b"create table t (id number primary key, v number)"),
        [0]
    );
    let insert = a.plan("insert into t values (:id,:v)", 2, &[], &["ID", "V"]);
    let update = a.plan("update t set v = 200 where id = 2", 3, &[], &[]);
    for id in 1..=3 {
        a.affected(insert, &[Number(id), Number(id * 10)], 1);
    }
    if !auto {
        a.tx("commit");
    }
    let scan = b.plan(
        "select id,v from t where id <= 2 order by id",
        1,
        &[("ID", 0), ("V", 0)],
        &[],
    );
    let lookup = b.plan("select v from t where id = 2", 1, &[("V", 0)], &[]);
    let old = b.cursor(scan, &[]);
    b.fetch_typed(old, 1, &[[Number(1), Number(10)]]);
    a.affected(update, &[], 1);
    if !auto {
        let before = b.cursor(lookup, &[]);
        b.fetch_typed(before, 1, &[[Number(20)]]);
        assert_eq!(b.call(b'X', &before.to_le_bytes()), [0]);
        a.tx("commit");
    }
    b.fetch_typed(old, 1, &[[Number(2), Number(20)]]);
    b.fetch_typed::<2>(old, 1, &[]);
    let fresh = b.cursor(lookup, &[]);
    b.fetch_typed(fresh, 1, &[[Number(200)]]);
    assert_eq!(b.call(b'X', &old.to_le_bytes()), [0]);
    let mut args = old.to_le_bytes().to_vec();
    args.extend_from_slice(&1u32.to_le_bytes());
    assert_eq!(b.call(b'F', &args), b"\x01NO_CURSOR");
    b.fetch_typed::<1>(fresh, 1, &[]);
    a.close();
    b.close();
}

#[test]
fn v5_v6_deadlock_rechecks_predicate_when_owner_releases_row() {
    for release in [
        Some("commit"),
        Some("rollback"),
        Some("rollback to prior"),
        None,
    ] {
        for order in [[0, 1], [1, 0]] {
            writer_cycle(release, order);
        }
    }
}

fn writer_cycle(release: Option<&str>, order: [usize; 2]) {
    let server = Server::start();
    let mut auto = Multi::open_v4(&server);
    let mut writers = [Multi::open_v5(&server), Multi::handshake(&server, 6, 31)];
    assert_eq!(auto.call(b'D', CREATE.as_bytes()), [0]);
    let read = auto.table_select(8);
    let initial = [
        [Number(1), Text("a"), Number(1)],
        [Number(2), Text("b"), Number(2)],
        [Number(3), Text("v4"), Number(3)],
    ];
    for (i, writer) in writers.iter_mut().enumerate() {
        let insert = writer.app_insert();
        writer.affected(insert, &initial[i], 1);
    }
    auto.check_rows::<3>(read, &[]);
    writers[1].tx("commit");
    auto.check_rows(read, &initial[1..2]);
    writers[0].tx("commit");
    let scan = auto.table_select(8);
    let old = auto.cursor(scan, &[]);
    auto.fetch_typed(old, 1, &initial[..1]);

    // Обе строки заняты до отправки встречных E. У каждого оператора
    // предикат по опубликованной группе другой строки.
    let mut updates = [0; 2];
    for (i, writer) in writers.iter_mut().enumerate() {
        let change = writer.plan("update app.t set grp = 10 where id = :id", 3, &[], &["ID"]);
        updates[i] = writer.plan(UPDATE, 3, &[], &["V", "G"]);
        writer.tx("savepoint prior");
        writer.affected(change, &initial[i][..1], 1);
    }
    let mut requests = [0; 2];
    for i in order {
        let args = execution(updates[i], &[Text("new"), initial[1 - i][2]]);
        requests[i] = writers[i].send_request(b'E', &args);
    }

    // Сервер может обработать два сокета в любом порядке. Первый ответ
    // доказывает цикл. Оставшийся E читаем ровно один раз, без повтора.
    std::thread::scope(|scope| {
        let (send, replies) = std::sync::mpsc::channel();
        for (i, mut writer) in writers.into_iter().enumerate() {
            let send = send.clone();
            let id = requests[i];
            scope.spawn(move || {
                let reply = writer.receive(id);
                send.send((i, writer, reply)).unwrap();
            });
        }
        drop(send);
        let next = || replies.recv_timeout(Duration::from_secs(5)).unwrap();
        let (victim, mut owner, error) = next();
        assert_eq!(error, b"\x01DEADLOCK");

        // Пока владелец сохраняет первую правку, v4 свободно публикует третью строку.
        let insert = auto.app_insert();
        auto.affected(insert, &initial[2], 1);
        auto.check_rows(read, &initial);
        let mut own = initial;
        own[victim][2] = Number(10);
        let owner_read = owner.table_select(8);
        owner.check_rows(owner_read, &own);
        assert!(matches!(
            replies.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));

        let owner = if let Some(sql) = release {
            owner.tx(sql);
            Some(owner)
        } else {
            drop(owner);
            None
        };
        let (other, mut waiter, reply) = next();
        assert_ne!(victim, other);
        let committed = release == Some("commit");
        let mut expected = vec![0, 2];
        expected.extend_from_slice(&u64::from(!committed).to_le_bytes());
        assert_eq!(reply, expected, "{release:?}");
        let mut visible = if committed { own } else { initial };
        auto.check_rows(read, &visible);
        visible[other][2] = Number(10);
        if !committed {
            visible[victim][1] = Text("new");
        }
        let waiter_read = waiter.table_select(8);
        waiter.check_rows(waiter_read, &visible);
        waiter.tx("commit");
        auto.check_rows(read, &visible);
        if let Some(mut owner) = owner {
            if release == Some("rollback to prior") {
                // Частичный откат сохраняет саму точку.
                owner.tx("rollback to prior");
            }
            owner.check_rows(owner_read, &visible);
            owner.close();
        }
        waiter.close();
    });
    auto.fetch_typed(old, 2, &initial[1..2]);
    auto.fetch_typed::<3>(old, 1, &[]);
    auto.close();
}
