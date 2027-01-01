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
const KEY: [u8; 8] = [1, 1, 19, 0, 8, 0, 0, 0];
const OPTIONAL_KEY: [u8; 8] = [1, 2, 19, 0, 8, 0, 0, 0];

// Общие помощники plan/select выводят кадры при ошибках. Сравниваем их целиком без вывода.
fn prepare(
    c: &mut Multi,
    sql: &str,
    kind: u8,
    names: &[&str],
    params: &[&str],
    descriptors: &[u8],
) -> u64 {
    let mut expected = vec![kind];
    for list in [names, params] {
        expected.extend_from_slice(&(list.len() as u32).to_le_bytes());
        for name in list {
            expected.push(name.len() as u8);
            expected.extend_from_slice(name.as_bytes());
        }
    }
    expected.extend_from_slice(descriptors);
    let reply = c.call(b'P', sql.as_bytes());
    assert!(
        reply.starts_with(&[0]) && reply.get(9..) == Some(&expected[..]),
        "Ошибка подготовки или описания результата"
    );
    let id = u64::from_le_bytes(reply[1..9].try_into().unwrap());
    assert!(id != 0, "Нет идентификатора плана");
    id
}

fn cursor(c: &mut Multi, plan: u64) -> u64 {
    let reply = c.call(b'E', &execution(plan, &[]));
    assert!(
        reply.len() == 10 && reply.starts_with(&[0, 1]),
        "Не удалось открыть курсор"
    );
    let id = u64::from_le_bytes(reply[2..].try_into().unwrap());
    assert!(id != 0, "Нет идентификатора курсора");
    id
}

fn affected(c: &mut Multi, plan: u64, binds: &[Cell<'_>], count: u64) {
    let mut expected = vec![0, 2];
    expected.extend_from_slice(&count.to_le_bytes());
    assert!(
        c.call(b'E', &execution(plan, binds)) == expected,
        "Неожиданный результат записи"
    );
}

fn seed(writer: &mut Multi) {
    for (table, keys) in [("a", A), ("b", B)] {
        let ddl = format!("create table {table}(id number primary key,k number)");
        assert!(writer.call(b'D', ddl.as_bytes()) == [0]);
        let sql = format!("insert into {table} values(:id,:k)");
        let insert = prepare(writer, &sql, 2, &[], &["ID", "K"], &[]);
        for (i, key) in keys.iter().enumerate() {
            affected(
                writer,
                insert,
                &[Number(i as i64 + 1), key.map_or(Null, Number)],
                1,
            );
        }
    }
    assert!(writer.call(b'T', b"commit") == [0]);
}

type Pair = (i64, Option<i64>);

fn pairs(a: &[Option<i64>], b: &[Option<i64>], outer: bool) -> Vec<Pair> {
    let mut rows = vec![];
    for (i, left) in a.iter().enumerate() {
        let before = rows.len();
        for (j, right) in b.iter().enumerate() {
            if left.is_some() && left == right {
                rows.push((i as i64 + 1, Some(j as i64 + 1)));
            }
        }
        if outer && rows.len() == before {
            rows.push((i as i64 + 1, None));
        }
    }
    rows
}

fn number(data: &mut &[u8]) -> Option<i64> {
    match data.split_first() {
        Some((0, rest)) => {
            *data = rest;
            None
        }
        Some((1, rest)) if rest.len() >= 8 => {
            *data = &rest[8..];
            Some(i64::from_le_bytes(rest[..8].try_into().unwrap()))
        }
        _ => panic!("Неверное поле результата"),
    }
}

fn check_cursor(
    reader: &mut Multi,
    plan: u64,
    limit: u32,
    expected: &[Pair],
    after_first: impl FnOnce(&mut Multi),
) {
    let cursor = cursor(reader, plan);
    let mut actual = vec![];
    let mut change = Some(after_first);
    for chunk in expected.chunks(limit as usize) {
        let frame = fetch(reader, cursor, limit);
        assert!(
            frame.starts_with(&[0])
                && frame.get(1..5) == Some(&(chunk.len() as u32).to_le_bytes()[..]),
            "Неверная порция"
        );
        let mut data = &frame[5..];
        for _ in chunk {
            let left = number(&mut data).expect("Отсутствует левая строка");
            actual.push((left, number(&mut data)));
        }
        assert!(data.is_empty(), "Лишние поля в порции");
        if let Some(action) = change.take() {
            action(reader);
        }
    }
    assert!(fetch(reader, cursor, limit) == [0; 5]);
    assert!(fetch(reader, cursor, 1) == [0; 5]);
    actual.sort_unstable();
    assert!(actual == expected, "Нарушено мультимножество пар");
}

fn query(c: &mut Multi, version: u8, sql: &str, outer: bool) -> u64 {
    let keys = match version {
        4..=6 => return prepare(c, sql, 1, &["ID"; 2], &[], &[0; 8]),
        7 => [NUM; 2],
        _ if outer => [KEY, OPTIONAL_KEY],
        _ => [KEY; 2],
    };
    prepare(c, sql, 1, &["ID"; 2], &[], keys.as_flattened())
}

fn scenario(server: &Server, mut reader: Multi, version: u8, outer: bool) {
    let (forward_sql, reverse_sql) = if outer {
        (
            "select a.id,b.id from a left join b on b.k=a.k",
            "select a.id,b.id from a left outer join b on a.k=b.k",
        )
    } else {
        (
            "select a.id,b.id from a inner join b on b.k=a.k",
            "select a.id,b.id from b join a on b.k=a.k",
        )
    };
    // В v4 транзакции недоступны. Пишем через v5 также для этого читателя.
    let writer_version = if version < 8 { 5 } else { 8 };
    let mut writer = Multi::handshake(server, writer_version, (1 << (writer_version - 1)) - 1);
    seed(&mut writer);
    let initial = pairs(A, B, outer);
    let forward = query(&mut reader, version, forward_sql, outer);
    let reverse = query(&mut reader, version, reverse_sql, outer);
    check_cursor(&mut reader, reverse, 1, &initial, |_| {});
    // Для LEFT одна строка теряет все совпадения, другая получает их.
    let changed = if outer { 4 } else { 0 };
    check_cursor(&mut reader, forward, 2, &initial, |_| {
        for (table, key) in [("a", A[changed].unwrap()), ("b", 0)] {
            let sql = format!("update {table} set k=1 where k={key}");
            let update = prepare(&mut writer, &sql, 3, &[], &[], &[]);
            affected(&mut writer, update, &[], 1);
        }
        assert!(writer.call(b'T', b"commit") == [0]);
    });
    let mut a = A.to_vec();
    let mut b = B.to_vec();
    a[changed] = Some(1);
    b[1] = Some(1);
    let committed = pairs(&a, &b, outer);
    check_cursor(&mut reader, forward, 5, &committed, |reader| {
        for (table, count) in [("a", 3), ("b", 4)] {
            let sql = format!("delete from {table} where k=1");
            let delete = prepare(&mut writer, &sql, 4, &[], &[], &[]);
            affected(&mut writer, delete, &[], count);
        }
        // Владелец видит свои удаления, читатель ещё видит обе таблицы.
        let own = query(&mut writer, writer_version, forward_sql, outer);
        let remaining: &[Pair] = if outer { &[(1, None), (4, None)] } else { &[] };
        check_cursor(&mut writer, own, 3, remaining, |_| {});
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

fn profiles_and_snapshot(outer: bool) {
    for version in 4..=10 {
        let server = if version < 8 {
            Server::start()
        } else {
            typed_server()
        };
        let reader = Multi::handshake(&server, version, (1 << (version - 1)) - 1);
        scenario(&server, reader, version, outer);
    }
    for extensions in [0u32, 512, 1024, 1536] {
        let server = typed_server();
        scenario(&server, v11_reader(&server, extensions), 11, outer);
    }
}

#[test]
fn join_profiles_and_snapshot() {
    profiles_and_snapshot(false);
}

#[test]
fn left_join_profiles_and_snapshot() {
    profiles_and_snapshot(true);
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
        let add = prepare(&mut c, &sql, 2, &[], &[], &[]);
        affected(&mut c, add, &[], 1);
    }
    let add = prepare(
        &mut c,
        "insert into app.statuses values (:id,:s)",
        2,
        &[],
        &["ID", "S"],
        &[],
    );
    affected(&mut c, add, &[Number(3), Text("DONE")], 1);
    affected(&mut c, add, &[Number(1), Text("NEW")], 1);
    assert!(
        c.call(b'T', b"commit") == [0],
        "Не удалось зафиксировать изменения"
    );
    c.close();
}

fn request_row(id: i64, cents: i128, due: [u8; 7], status: Option<&str>) -> Vec<u8> {
    let mut frame = vec![0, 1, 0, 0, 0];
    encode(&mut frame, &[Number(id)]);
    frame.push(3);
    frame.extend_from_slice(&cents.to_le_bytes());
    frame.push(4);
    frame.extend_from_slice(&due);
    encode(&mut frame, &[status.map_or(Null, Text)]);
    frame
}

fn check_requests(mut c: Multi) {
    for outer in [false, true] {
        let join = if outer { "left outer join" } else { "join" };
        let sql = format!(
            "select requests.id,requests.amount,requests.due,statuses.status
           from app.requests {join} app.statuses on requests.id=statuses.request_id"
        );
        let descriptors = [
            KEY,
            [3, 1, 12, 2, 16, 0, 0, 0],
            DATE,
            [2, if outer { 2 } else { 1 }, 0, 0, 12, 0, 0, 0],
        ];
        let plan = prepare(
            &mut c,
            &sql,
            1,
            &["ID", "AMOUNT", "DUE", "STATUS"],
            &[],
            descriptors.as_flattened(),
        );
        let cursor = cursor(&mut c, plan);
        let mut expected = vec![
            request_row(1, 12020, [0xec, 7, 2, 29, 23, 59, 59], Some("NEW")),
            request_row(3, 12100, [0xec, 7, 3, 1, 0, 0, 0], Some("DONE")),
        ];
        if outer {
            expected.push(request_row(2, 12024, [0xec, 7, 2, 29, 12, 0, 0], None));
        }
        let mut rows: Vec<_> = expected.iter().map(|_| fetch(&mut c, cursor, 1)).collect();
        assert!(
            fetch(&mut c, cursor, 1) == [0; 5],
            "Неверное завершение выдачи заявок"
        );
        expected.sort_unstable();
        rows.sort_unstable();
        assert!(rows == expected, "Не совпали строки заявок со статусами");
    }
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
