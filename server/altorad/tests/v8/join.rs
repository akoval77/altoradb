//! JOIN через TCP. Метод выполнения наблюдаем только в ядре.
use super::super::super::client_v5::disk::Sandbox;
use super::*;

// Первый числовой набор duplicates_nulls_and_collisions в core/tests/join_comparison.rs.
// PK — позиция с единицы. Оба ключа получают автоматический вторичный индекс.
const A: &[Option<i64>] = &[Some(0), Some(1), Some(1), None, Some(9)];
const B: &[Option<i64>] = &[
    Some(1),
    Some(0),
    Some(1),
    Some(1),
    None,
    None,
    Some(7),
    Some(8),
];
const FORWARD: &str = "select a.id,b.id from a inner join b on b.k=a.k";
const REVERSE: &str = "select a.id,b.id from b join a on b.k=a.k";

fn seed(writer: &mut Multi) {
    for (table, keys) in [("a", A), ("b", B)] {
        let ddl = format!("create table {table}(id number primary key,k number)");
        assert!(writer.call(b'D', ddl.as_bytes()) == [0]);
        let sql = format!("insert into {table} values(:id,:k)");
        let insert = writer.plan(&sql, 2, &[], &["ID", "K"]);
        for (i, key) in keys.iter().enumerate() {
            writer.affected(insert, &[Number(i as i64 + 1), key.map_or(Null, Number)], 1);
        }
    }
    assert!(writer.call(b'T', b"commit") == [0]);
}

fn pairs(a: &[Option<i64>], b: &[Option<i64>]) -> Vec<[i64; 2]> {
    let mut rows = vec![];
    for (i, left) in a.iter().enumerate() {
        for (j, right) in b.iter().enumerate() {
            if left.is_some() && left == right {
                rows.push([i as i64 + 1, j as i64 + 1]);
            }
        }
    }
    rows
}

fn check_cursor(
    reader: &mut Multi,
    plan: u64,
    limit: u32,
    expected: &[[i64; 2]],
    after_first: impl FnOnce(&mut Multi),
) {
    let cursor = reader.cursor(plan, &[]);
    let mut actual = vec![];
    let mut change = Some(after_first);
    for chunk in expected.chunks(limit as usize) {
        let frame = fetch(reader, cursor, limit);
        assert_eq!(frame[0], 0);
        assert_eq!(
            u32::from_le_bytes(frame[1..5].try_into().unwrap()) as usize,
            chunk.len()
        );
        assert_eq!(frame.len(), 5 + 18 * chunk.len());
        for row in frame[5..].chunks_exact(18) {
            assert!(row[0] == 1 && row[9] == 1);
            actual.push([
                i64::from_le_bytes(row[1..9].try_into().unwrap()),
                i64::from_le_bytes(row[10..].try_into().unwrap()),
            ]);
        }
        if let Some(action) = change.take() {
            action(reader);
        }
    }
    assert!(fetch(reader, cursor, limit) == [0; 5]);
    assert!(fetch(reader, cursor, 1) == [0; 5]);
    actual.sort_unstable();
    assert!(actual == expected, "Нарушено мультимножество пар");
}

fn query(c: &mut Multi, version: u8, sql: &str) -> u64 {
    if version < 7 {
        return c.plan(sql, 1, &[("ID", 0); 2], &[]);
    }
    let key = if version == 7 {
        NUM
    } else {
        [1, 1, 19, 0, 8, 0, 0, 0]
    };
    select(c, sql, &["ID"; 2], &[], &[key; 2])
}

fn scenario(server: &Server, mut reader: Multi, version: u8) {
    // В v4 транзакции недоступны. Пишем через v5 также для этого читателя.
    let mut writer = if version < 8 {
        Multi::handshake(server, 5, 15)
    } else {
        Multi::handshake(server, 8, 127)
    };
    seed(&mut writer);
    let initial = pairs(A, B);
    let forward = query(&mut reader, version, FORWARD);
    let reverse = query(&mut reader, version, REVERSE);
    check_cursor(&mut reader, reverse, 1, &initial, |_| {});
    check_cursor(&mut reader, forward, 2, &initial, |_| {
        for table in ["a", "b"] {
            let sql = format!("update {table} set k=1 where k=0");
            let update = writer.plan(&sql, 3, &[], &[]);
            writer.affected(update, &[], 1);
        }
        assert!(writer.call(b'T', b"commit") == [0]);
    });
    let mut a = A.to_vec();
    let mut b = B.to_vec();
    a[0] = Some(1);
    b[1] = Some(1);
    let committed = pairs(&a, &b);
    check_cursor(&mut reader, forward, 5, &committed, |reader| {
        for (table, count) in [("a", 3), ("b", 4)] {
            let sql = format!("delete from {table} where k=1");
            let delete = writer.plan(&sql, 4, &[], &[]);
            writer.affected(delete, &[], count);
        }
        // Владелец видит свои удаления, читатель ещё видит обе таблицы.
        let own = query(&mut writer, if version < 8 { 5 } else { 8 }, FORWARD);
        check_cursor(&mut writer, own, 3, &[], |_| {});
        check_cursor(reader, reverse, 3, &committed, |_| {});
        assert!(writer.call(b'T', b"rollback") == [0]);
    });
    check_cursor(&mut reader, forward, 1024, &committed, |_| {});
    reader.close();
    writer.close();
}

fn v11_reader(server: &Server, extensions: u32) -> Multi {
    let mut hello = vec![b'H', 11];
    hello.extend_from_slice(&extensions.to_le_bytes());
    Multi::negotiate(server, &hello, 511 | extensions)
}

#[test]
fn join_profiles_and_snapshot() {
    for version in 4..=10 {
        let server = if version < 8 {
            Server::start()
        } else {
            typed_server()
        };
        let reader = Multi::handshake(&server, version, (1 << (version - 1)) - 1);
        scenario(&server, reader, version);
    }
    for extensions in [0u32, 512, 1024, 1536] {
        let server = typed_server();
        scenario(&server, v11_reader(&server, extensions), 11);
    }
}

fn seed_requests(server: &Server) {
    // В v8 точные значения можно записать константами, без новых входных тегов.
    let mut c = Multi::handshake(server, 8, 127);
    let requests = b"create table app.requests(id number primary key,
        amount number(12,2) not null, due date not null)";
    let statuses = b"create table app.statuses(request_id number primary key,
        status varchar2(12) not null)";
    assert!(c.call(b'D', requests) == [0], "Не удалось создать журнал");
    assert!(
        c.call(b'D', statuses) == [0],
        "Не удалось создать таблицу статусов"
    );
    for (id, amount, due) in [
        (1, "120.20", "2028-02-29 23:59:59"),
        (2, "120.24", "2028-02-29 12:00:00"),
        (3, "121.00", "2028-03-01 00:00:00"),
    ] {
        let sql = format!(
            "insert into app.requests values ({id}, cast({amount} as number(12,2)),
             to_date('{due}','YYYY-MM-DD HH24:MI:SS'))"
        );
        let add = c.plan(&sql, 2, &[], &[]);
        c.affected(add, &[], 1);
    }
    let add = c.plan(
        "insert into app.statuses values (:id,:s)",
        2,
        &[],
        &["ID", "S"],
    );
    c.affected(add, &[Number(3), Text("DONE")], 1);
    c.affected(add, &[Number(1), Text("NEW")], 1);
    assert!(
        c.call(b'T', b"commit") == [0],
        "Не удалось зафиксировать изменения"
    );
    c.close();
}

fn request_row(id: i64, cents: i128, due: [u8; 7], status: &str) -> Vec<u8> {
    let mut frame = vec![0, 1, 0, 0, 0];
    encode(&mut frame, &[Number(id)]);
    frame.push(3);
    frame.extend_from_slice(&cents.to_le_bytes());
    frame.push(4);
    frame.extend_from_slice(&due);
    encode(&mut frame, &[Text(status)]);
    frame
}

fn check_requests(mut c: Multi) {
    let plan = select(
        &mut c,
        "select requests.id,requests.amount,requests.due,statuses.status
         from app.requests join app.statuses on requests.id=statuses.request_id",
        &["ID", "AMOUNT", "DUE", "STATUS"],
        &[],
        &[
            [1, 1, 19, 0, 8, 0, 0, 0],
            [3, 1, 12, 2, 16, 0, 0, 0],
            DATE,
            [2, 1, 0, 0, 12, 0, 0, 0],
        ],
    );
    let cursor = c.cursor(plan, &[]);
    let mut rows = [fetch(&mut c, cursor, 1), fetch(&mut c, cursor, 1)];
    assert!(
        fetch(&mut c, cursor, 1) == [0; 5],
        "Неверное завершение выдачи заявок"
    );
    rows.sort_unstable();
    let expected = [
        request_row(1, 12020, [0xec, 7, 2, 29, 23, 59, 59], "NEW"),
        request_row(3, 12100, [0xec, 7, 3, 1, 0, 0, 0], "DONE"),
    ];
    assert!(rows == expected, "Не совпали строки заявок со статусами");
    c.close();
}

fn request_profiles(server: &Server) {
    reject_legacy(server);
    for version in 8..=10 {
        check_requests(Multi::handshake(server, version, (1 << (version - 1)) - 1));
    }
    // Биты H11 управляют сравнениями с параметрами. Выдача сохранена и при нулевой маске.
    for extensions in [0, 512, 1024, 1536] {
        check_requests(v11_reader(server, extensions));
    }
}

#[test]
fn join_requests_keeps_typed_output_on_every_profile() {
    let db = Sandbox::new();
    let server = db.start("--create-typed");
    seed_requests(&server);
    request_profiles(&server);
    drop(server);
    request_profiles(&db.start("--open-typed"));
}
