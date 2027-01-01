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
    open_cursor(c, &execution(plan, &[]))
}

fn open_cursor(c: &mut Multi, payload: &[u8]) -> u64 {
    let reply = c.call(b'E', payload);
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
    // При убывании правого ключа пустые значения идут первыми.
    if outer {
        for (i, left) in a.iter().enumerate() {
            if left.is_none() || !b.contains(left) {
                rows.push((i as i64 + 1, None));
            }
        }
    }
    for (j, right) in b.iter().enumerate().rev() {
        for (i, left) in a.iter().enumerate() {
            if left.is_some() && left == right {
                rows.push((i as i64 + 1, Some(j as i64 + 1)));
            }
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
    ordered: bool,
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
    if ordered {
        assert!(actual == expected, "JOIN нарушил порядок пар");
    } else {
        // Обе позиции — PK, поэтому каждая ожидаемая пара уникальна.
        assert!(expected.iter().all(|pair| actual.contains(pair)));
    }
}

fn query(c: &mut Multi, version: u8, sql: &str, outer: bool) -> u64 {
    named_query(c, version, sql, outer, &["ID"; 2])
}

fn named_query(c: &mut Multi, version: u8, sql: &str, outer: bool, names: &[&str; 2]) -> u64 {
    let keys = match version {
        4..=6 => return prepare(c, sql, 1, names, &[], &[0; 8]),
        7 => [NUM; 2],
        _ if outer => [KEY, OPTIONAL_KEY],
        _ => [KEY; 2],
    };
    prepare(c, sql, 1, names, &[], keys.as_flattened())
}

fn scenario(server: &Server, mut reader: Multi, version: u8, outer: bool, ordered: bool) {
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
    if version < 8 && !ordered {
        let join = if outer { "left join" } else { "inner join" };
        // В v7 предварительная проверка констант отклоняет TO_DATE вне DUAL
        // ещё до разбора JOIN. Параметр доходит до прежней грамматики.
        let literal_error = if version == 7 {
            b"\x01TYPE_MISMATCH".as_slice()
        } else {
            b"\x01SYNTAX"
        };
        let groups = format!("select b.k,count(*) from a {join} b on b.k=a.k");
        let plain = format!("{groups} group by b.k");
        assert!(reader.call(b'P', plain.as_bytes()) == b"\x01SYNTAX");
        for (rhs, error) in [
            (MIDNIGHT_LITERAL, literal_error),
            (":cutoff", b"\x01SYNTAX"),
        ] {
            let grouped = format!("{groups} where a.k <= {rhs} group by b.k");
            assert!(reader.call(b'P', grouped.as_bytes()) == error);
            let ranked = format!("{grouped} having count(*) >= 2 order by count(*) desc, b.k");
            assert!(reader.call(b'P', ranked.as_bytes()) == error);
            let sql = format!("{forward_sql} where a.k <= {rhs}");
            assert!(
                reader.call(b'P', sql.as_bytes()) == error,
                "Прежний профиль принял сравнение в JOIN или вернул другую ошибку"
            );
        }
        for fields in ["count(*)", "sum(a.k)", "count(*),sum(a.k)"] {
            let sql = format!("select {fields} from a {join} b on b.k=a.k where b.k is null");
            assert!(
                reader.call(b'P', sql.as_bytes()) == b"\x01SYNTAX",
                "Прежний профиль принял итог или вернул другую ошибку"
            );
        }
    }
    let initial = pairs(A, B, outer);
    let suffix = if ordered {
        " order by b.id desc, a.id"
    } else {
        ""
    };
    let sql = format!("{forward_sql}{suffix}");
    // Столбцы k отсутствуют в проекции. Для INNER обе проверки IS NULL дают
    // пустой курсор, но описание результата всё равно должно быть полным.
    for (predicate, expected) in [
        (
            "b.id is null",
            initial
                .iter()
                .copied()
                .filter(|p| p.1.is_none())
                .collect::<Vec<_>>(),
        ),
        ("b.k is not null", pairs(A, B, false)),
        ("a.k is null", if outer { vec![(4, None)] } else { vec![] }),
        (
            "a.k is not null",
            initial.iter().copied().filter(|p| p.0 != 4).collect(),
        ),
    ] {
        let filtered = format!("{forward_sql} where {predicate}{suffix}");
        let plan = query(&mut reader, version, &filtered, outer);
        check_cursor(&mut reader, plan, 1, &expected, ordered, |_| {});
    }
    let forward = query(&mut reader, version, &sql, outer);
    let reverse = query(&mut reader, version, reverse_sql, outer);
    check_cursor(&mut reader, reverse, 1, &initial, false, |_| {});
    // Для LEFT одна строка теряет все совпадения, другая получает их.
    let changed = if outer { 4 } else { 0 };
    check_cursor(&mut reader, forward, 2, &initial, ordered, |_| {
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
    check_cursor(&mut reader, forward, 5, &committed, ordered, |reader| {
        for (table, count) in [("a", 3), ("b", 4)] {
            let sql = format!("delete from {table} where k=1");
            let delete = prepare(&mut writer, &sql, 4, &[], &[], &[]);
            affected(&mut writer, delete, &[], count);
        }
        // Владелец видит свои удаления, читатель ещё видит обе таблицы.
        let own = query(&mut writer, writer_version, &sql, outer);
        let remaining: &[Pair] = if outer { &[(1, None), (4, None)] } else { &[] };
        check_cursor(&mut writer, own, 3, remaining, ordered, |_| {});
        check_cursor(reader, reverse, 3, &committed, false, |_| {});
        assert!(writer.call(b'T', b"rollback") == [0]);
    });
    check_cursor(&mut reader, forward, 1024, &committed, ordered, |_| {});
    reader.close();
    writer.close();
}

fn v11_reader(server: &Server, extensions: u32) -> Multi {
    let mut hello = vec![b'H', 11];
    hello.extend_from_slice(&extensions.to_le_bytes());
    Multi::negotiate(server, &hello, 511 | extensions)
}

fn profiles_and_snapshot(outer: bool, ordered: bool) {
    for version in 4..=10 {
        let server = if version < 8 {
            Server::start()
        } else {
            typed_server()
        };
        let reader = Multi::handshake(&server, version, (1 << (version - 1)) - 1);
        scenario(&server, reader, version, outer, ordered);
    }
    for extensions in [0u32, 512, 1024, 1536] {
        let server = typed_server();
        scenario(&server, v11_reader(&server, extensions), 11, outer, ordered);
    }
}

#[test]
fn join_profiles_and_snapshot() {
    profiles_and_snapshot(false, false);
    profiles_and_snapshot(false, true);
}

#[test]
fn left_join_profiles_and_snapshot() {
    profiles_and_snapshot(true, false);
    profiles_and_snapshot(true, true);
}

fn seed_staff(server: &Server, version: u8) {
    // В v4 запись выполняет отдельный клиент v5.
    let mut c = Multi::handshake(server, version, (1 << (version - 1)) - 1);
    let ddl = b"create table app.staff(id number primary key, manager_id number)";
    assert!(c.call(b'D', ddl) == [0]);
    let insert = prepare(
        &mut c,
        "insert into app.staff values (:id,:manager)",
        2,
        &[],
        &["ID", "MANAGER"],
        &[],
    );
    for (id, manager) in [(1, Null), (2, Number(1)), (3, Number(1)), (4, Number(9))] {
        affected(&mut c, insert, &[Number(id), manager], 1);
    }
    assert!(c.call(b'T', b"commit") == [0]);
    c.close();
}

fn read_ids(
    reader: &mut Multi,
    plan: u64,
    cutoff: Cutoff,
    expected: &[i64],
    after_first: impl FnOnce(),
) {
    let id = cutoff.open(reader, plan);
    let mut change = Some(after_first);
    for &key in expected {
        let mut frame = vec![0, 1, 0, 0, 0];
        encode(&mut frame, &[Number(key)]);
        assert!(
            fetch(reader, id, 1) == frame,
            "Неверная строка внешней таблицы"
        );
        if let Some(action) = change.take() {
            action();
        }
    }
    assert!(
        fetch(reader, id, 1) == [0; 5],
        "Лишние строки внешней таблицы"
    );
}

fn staff_exists(c: &mut Multi, version: u8) {
    let descriptor: &[u8] = match version {
        4..=6 => &[0; 4],
        7 => &NUM,
        _ => &KEY,
    };
    for (prefix, expected) in [("", &[1][..]), ("not ", &[2, 3, 4][..])] {
        let query = format!(
            "select m.id from app.staff m where {prefix}exists \
             (select 1 from app.staff e where m.id=e.manager_id"
        );
        let sql = format!("{query}) order by m.id");
        let plan = prepare(c, &sql, 1, &["ID"], &[], descriptor);
        read_ids(c, plan, Cutoff::Literal, expected, || {});
        if version < 8 {
            let literal_error: &[u8] = if version == 7 {
                b"\x01TYPE_MISMATCH"
            } else {
                b"\x01SYNTAX"
            };
            for (rhs, error) in [
                (MIDNIGHT_LITERAL, literal_error),
                (":cutoff", b"\x01SYNTAX"),
            ] {
                let sql = format!("{query} and e.id <= {rhs}) order by m.id");
                assert!(c.call(b'P', sql.as_bytes()) == error);
            }
        }
    }
}

fn staff_pairs(mut c: Multi, version: u8) {
    staff_exists(&mut c, version);
    let rows = [(1, None), (2, Some(1)), (3, Some(1)), (4, None)];
    let missing = [rows[0], rows[3]];
    let fields = "select e.id as employee_id, m.id as manager_id";
    let left = " from app.staff e left join app.staff m on e.manager_id=m.id";
    let inner = " from app.staff e inner join app.staff m on e.manager_id=m.id";
    for (join, filter, expected) in [
        (left, "", &rows[..]),
        (inner, "", &rows[1..3]),
        (left, " where m.id is null", &missing[..]),
    ] {
        let sql = format!("{fields}{join}{filter} order by e.id");
        let plan = named_query(
            &mut c,
            version,
            &sql,
            join == left,
            &["EMPLOYEE_ID", "MANAGER_ID"],
        );
        check_cursor(&mut c, plan, 1, expected, true, |_| {});
    }
    let sql = format!("select e.id,m.id{left} order by e.id");
    let plan = query(&mut c, version, &sql, true);
    check_cursor(&mut c, plan, 1, &rows, true, |_| {});
    if version < 8 {
        let error: &[u8] = if version == 7 {
            b"\x01TYPE_MISMATCH"
        } else {
            b"\x01SYNTAX"
        };
        let total = format!("select count(*),sum(e.manager_id){left}");
        assert!(c.call(b'P', total.as_bytes()) == b"\x01SYNTAX");
        for (rhs, expected) in [(MIDNIGHT_LITERAL, error), (":cutoff", b"\x01SYNTAX")] {
            let sql = format!("{fields}{left} where e.manager_id <= {rhs}");
            assert!(c.call(b'P', sql.as_bytes()) == expected);
        }
    }
    c.close();
}

#[test]
fn staff_aliases_and_duplicate_ids() {
    let server = Server::start();
    seed_staff(&server, 5);
    for version in 4..=7 {
        staff_pairs(
            Multi::handshake(&server, version, (1 << (version - 1)) - 1),
            version,
        );
    }
    let typed = typed_server();
    seed_staff(&typed, 8);
    typed_readers(&typed, |reader, _| staff_pairs(reader, 8));
}

fn status_insert(c: &mut Multi) -> u64 {
    prepare(
        c,
        "insert into app.statuses values (:id,:s)",
        2,
        &[],
        &["ID", "S"],
        &[],
    )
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
    let labels = b"create table app.labels(request_id number primary key, status varchar2(12))";
    assert!(c.call(b'D', labels) == [0]);
    let empty = label_plan(&mut c, true, "labels.request_id is null");
    read_requests(&mut c, empty, &[], |_| {});
    for (id, amount, due) in [
        (1, "120.20", "2028-02-29 23:59:59"),
        (2, "120.24", "2028-02-29 12:00:00"),
        (3, "121.00", "2028-03-01 00:00:00"),
        (4, "120.21", "2028-02-29 23:59:59"),
    ] {
        let sql = format!(
            "insert into app.requests values ({id}, cast({amount} as number(12,2)),
             to_date('{due}','YYYY-MM-DD HH24:MI:SS'))"
        );
        let add = prepare(&mut c, &sql, 2, &[], &[], &[]);
        affected(&mut c, add, &[], 1);
    }
    let add = status_insert(&mut c);
    affected(&mut c, add, &[Number(4), Text("WAIT")], 1);
    affected(&mut c, add, &[Number(3), Text("DONE")], 1);
    affected(&mut c, add, &[Number(1), Text("NEW")], 1);
    let empty = label_plan(&mut c, false, "labels.status is null");
    read_requests(&mut c, empty, &[], |_| {});
    let add_label = label_insert(&mut c);
    affected(&mut c, add_label, &[Number(1), Null], 1);
    affected(&mut c, add_label, &[Number(2), Text("OLD")], 1);
    affected(&mut c, add_label, &[Number(3), Text("DONE")], 1);
    assert!(
        c.call(b'T', b"commit") == [0],
        "Не удалось зафиксировать изменения"
    );
    c.close();
}

fn request_row(id: i64, cents: i128, due: [u8; 7], status: Option<&str>) -> Vec<u8> {
    let mut frame = due_frame(id, cents, due);
    encode(&mut frame, &[status.map_or(Null, Text)]);
    frame
}

fn due_frame(id: i64, cents: i128, due: [u8; 7]) -> Vec<u8> {
    let mut frame = vec![0, 1, 0, 0, 0];
    encode(&mut frame, &[Number(id)]);
    frame.push(3);
    frame.extend_from_slice(&cents.to_le_bytes());
    frame.push(4);
    frame.extend_from_slice(&due);
    frame
}

const BY_DUE: &str = " order by requests.due, requests.id";
const TIED: [u8; 7] = [0xec, 7, 2, 29, 23, 59, 59];
const EARLY: [u8; 7] = [0xec, 7, 2, 29, 11, 59, 59];

fn request_plan(c: &mut Multi, outer: bool, order: &str) -> u64 {
    let join = if outer { "left outer join" } else { "join" };
    let sql = format!(
        "select requests.id,requests.amount,requests.due,statuses.status
           from app.requests {join} app.statuses on requests.id=statuses.request_id{order}"
    );
    let descriptors = [
        KEY,
        [3, 1, 12, 2, 16, 0, 0, 0],
        DATE,
        [2, if outer { 2 } else { 1 }, 0, 0, 12, 0, 0, 0],
    ];
    prepare(
        c,
        &sql,
        1,
        &["ID", "AMOUNT", "DUE", "STATUS"],
        &[],
        descriptors.as_flattened(),
    )
}

enum RequestOrder {
    Initial,
    Committed,
    ByAmount,
}
use RequestOrder::*;

// Порядок задан вручную. Две заявки с одинаковой секундой разделены границей порции.
fn request_frames(outer: bool, order: RequestOrder) -> Vec<Vec<u8>> {
    let first = request_row(1, 12020, TIED, Some("NEW"));
    let missing = request_row(2, 12024, [0xec, 7, 2, 29, 12, 0, 0], None);
    let last = request_row(3, 12100, [0xec, 7, 3, 1, 0, 0, 0], Some("DONE"));
    let changed = request_row(
        4,
        12021,
        if matches!(order, Initial) {
            TIED
        } else {
            EARLY
        },
        Some("WAIT"),
    );
    match (outer, order) {
        (true, Initial) => vec![missing, first, changed, last],
        (false, Initial) => vec![first, changed, last],
        (true, Committed) => vec![changed, missing, first, last],
        (false, Committed) => vec![changed, first, last],
        (true, ByAmount) => vec![last, missing, changed, first],
        (false, ByAmount) => vec![last, changed, first],
    }
}

fn read_requests(
    reader: &mut Multi,
    plan: u64,
    expected: &[Vec<u8>],
    after_first: impl FnOnce(&mut Multi),
) {
    let id = cursor(reader, plan);
    let mut change = Some(after_first);
    for frame in expected {
        assert!(
            &fetch(reader, id, 1) == frame,
            "Порядок или содержимое журнала"
        );
        if let Some(action) = change.take() {
            action(reader);
        }
    }
    assert!(fetch(reader, id, 1) == [0; 5], "Лишние строки журнала");
}

// Для читателя v8 входной тег DATE недоступен. Пишем из независимой сессии v9.
fn change_due(writer: &mut Multi, update: u64, due: [u8; 7]) {
    let mut args = execution(update, &[Null]);
    args.pop();
    args.push(4);
    args.extend_from_slice(&due);
    assert!(writer.call(b'E', &args) == [0, 2, 1, 0, 0, 0, 0, 0, 0, 0]);
}

fn snapshot(server: &Server, reader: &mut Multi, left: u64, inner: u64) {
    let mut writer = Multi::handshake(server, 9, 255);
    let update = prepare(
        &mut writer,
        "update app.requests set due=:d where id=4",
        3,
        &[],
        &["D"],
        &[],
    );
    let own = request_plan(&mut writer, true, BY_DUE);
    let initial = request_frames(true, Initial);
    let committed = request_frames(true, Committed);
    // Восстанавливаем начальное состояние для каждого профиля до открытия курсора.
    change_due(&mut writer, update, TIED);
    assert!(writer.call(b'T', b"commit") == [0]);
    read_requests(reader, left, &initial, |reader| {
        change_due(&mut writer, update, EARLY);
        read_requests(&mut writer, own, &committed, |_| {});
        read_requests(reader, inner, &request_frames(false, Initial), |_| {});
        assert!(writer.call(b'T', b"commit") == [0]);
    });
    read_requests(reader, left, &committed, |reader| {
        change_due(&mut writer, update, TIED);
        read_requests(&mut writer, own, &initial, |_| {});
        read_requests(reader, inner, &request_frames(false, Committed), |_| {});
        assert!(writer.call(b'T', b"rollback") == [0]);
    });
    writer.close();
}

fn label_insert(c: &mut Multi) -> u64 {
    prepare(
        c,
        "insert into app.labels values (:id,:s)",
        2,
        &[],
        &["ID", "S"],
        &[],
    )
}

fn label_plan(c: &mut Multi, outer: bool, predicate: &str) -> u64 {
    let join = if outer {
        "left outer join"
    } else {
        "inner join"
    };
    let sql = format!(
        "select requests.id,requests.amount,requests.due,labels.status,labels.request_id
         from app.requests {join} app.labels on labels.request_id=requests.id
         where {predicate}{BY_DUE}"
    );
    let descriptors = [
        KEY,
        [3, 1, 12, 2, 16, 0, 0, 0],
        DATE,
        [2, 2, 0, 0, 12, 0, 0, 0],
        if outer { OPTIONAL_KEY } else { KEY },
    ];
    prepare(
        c,
        &sql,
        1,
        &["ID", "AMOUNT", "DUE", "STATUS", "REQUEST_ID"],
        &[],
        descriptors.as_flattened(),
    )
}

fn check_labels(server: &Server, reader: &mut Multi, reopened: bool) {
    // После snapshot сроки уже изменены. В отдельной таблице название
    // допускает NULL, поэтому выводим также первичный ключ правой строки.
    let row = |id, cents, due, status, key| {
        let mut frame = request_row(id, cents, due, status);
        encode(&mut frame, &[key]);
        frame
    };
    let due = [0xec, 7, 2, 29, 12, 0, 0];
    let absent = row(4, 12021, EARLY, None, Null);
    let pending = row(2, 12024, due, None, Null);
    let unnamed = row(1, 12020, TIED, None, Number(1));
    let ready = row(2, 12024, due, Some("READY"), Number(2));
    let done = row(3, 12100, [0xec, 7, 3, 1, 0, 0, 0], Some("DONE"), Number(3));

    let by_key = label_plan(reader, true, "labels.request_id is null");
    let by_name = label_plan(reader, true, "labels.status is null");
    let before = [absent.clone(), pending, unnamed.clone()];
    let after = [absent, unnamed];
    let missing = &after[..1];
    if !reopened {
        let mut writer = Multi::handshake(server, 8, 127);
        let remove = prepare(
            &mut writer,
            "delete from app.labels where request_id=2",
            4,
            &[],
            &[],
            &[],
        );
        let add = label_insert(&mut writer);
        let own = label_plan(&mut writer, true, "labels.request_id is null");
        affected(&mut writer, remove, &[], 1);
        assert!(writer.call(b'T', b"commit") == [0]);
        read_requests(reader, by_key, &before[..2], |reader| {
            affected(&mut writer, add, &[Number(2), Text("READY")], 1);
            read_requests(&mut writer, own, missing, |_| {});
            read_requests(reader, by_name, &before, |_| {});
            assert!(writer.call(b'T', b"commit") == [0]);
        });
        read_requests(reader, by_key, missing, |_| {});
        read_requests(reader, by_name, &after, |reader| {
            affected(&mut writer, add, &[Number(4), Text("WAIT")], 1);
            read_requests(&mut writer, own, &[], |_| {});
            read_requests(reader, by_key, missing, |_| {});
            assert!(writer.call(b'T', b"rollback") == [0]);
        });
        writer.close();
    }
    read_requests(reader, by_key, missing, |_| {});
    read_requests(reader, by_name, &after, |_| {});
    let inner = label_plan(reader, false, "labels.status is null");
    read_requests(reader, inner, &after[1..], |_| {});
    let empty = label_plan(reader, false, "labels.request_id is null");
    read_requests(reader, empty, &[], |_| {});
    let named = label_plan(reader, true, "labels.status is not null");
    read_requests(reader, named, &[ready, done], |_| {});
}

fn check_requests(server: &Server, mut reader: Multi, reopened: bool) {
    let left = request_plan(&mut reader, true, BY_DUE);
    let inner = request_plan(&mut reader, false, BY_DUE);
    if !reopened {
        snapshot(server, &mut reader, left, inner);
    }
    for (outer, plan) in [(false, inner), (true, left)] {
        let expected = request_frames(outer, Committed);
        read_requests(&mut reader, plan, &expected, |_| {});
        // Суммы с общей целой частью различаются только сотыми.
        let by_amount = request_plan(&mut reader, outer, " order by requests.amount desc");
        read_requests(
            &mut reader,
            by_amount,
            &request_frames(outer, ByAmount),
            |_| {},
        );
        // Без сортировки сверяем те же уникальные строки в произвольном порядке.
        let unordered = request_plan(&mut reader, outer, "");
        let id = cursor(&mut reader, unordered);
        let rows: Vec<_> = expected.iter().map(|_| fetch(&mut reader, id, 1)).collect();
        assert!(fetch(&mut reader, id, 1) == [0; 5]);
        assert!(expected.iter().all(|row| rows.contains(row)));
    }
    check_labels(server, &mut reader, reopened);
    label_totals(&mut reader);
    reader.close();
}

fn request_profiles(server: &Server, reopened: bool, check: fn(&Server, Multi, bool)) {
    typed_readers(server, |reader, _| check(server, reader, reopened));
}

fn typed_readers(server: &Server, check: impl Fn(Multi, bool)) {
    reject_legacy(server);
    for version in 8..=10 {
        check(
            Multi::handshake(server, version, (1 << (version - 1)) - 1),
            false,
        );
    }
    // Биты H11 управляют сравнениями с параметрами. Выдача сохранена и при нулевой маске.
    for extensions in [0, 512, 1024, 1536] {
        check(v11_reader(server, extensions), extensions & 0x200 != 0);
    }
}

#[test]
fn join_requests_keeps_typed_output_on_every_profile() {
    let db = Sandbox::new();
    let server = db.start("--create-typed");
    seed_requests(&server);
    request_profiles(&server, false, check_requests);
    drop(server);
    request_profiles(&db.start("--open-typed"), true, check_requests);
}

const SUM: [u8; 8] = [3, 2, 38, 2, 16, 0, 0, 0];
const MISSING: &str = "select count(*),sum(requests.amount)
    from app.requests left join app.statuses on requests.id=statuses.request_id
    where statuses.request_id is null";

fn totals_plan(c: &mut Multi, sql: &str) -> u64 {
    prepare(c, sql, 1, &["COUNT", "SUM"], &[], [KEY, SUM].as_flattened())
}

fn encode_total(row: &mut Vec<u8>, count: i64, cents: Option<i128>, sum_first: bool) {
    if !sum_first {
        encode(row, &[Number(count)]);
    }
    if let Some(value) = cents {
        row.push(3);
        row.extend_from_slice(&value.to_le_bytes());
    } else {
        encode(row, &[Null]);
    }
    if sum_first {
        encode(row, &[Number(count)]);
    }
}

fn read_total(c: &mut Multi, id: u64, count: i64, cents: Option<i128>, sum_first: bool) {
    let mut row = vec![0, 1, 0, 0, 0];
    encode_total(&mut row, count, cents, sum_first);
    assert!(fetch(c, id, 1) == row, "Неверная строка итога");
    assert!(fetch(c, id, 1) == [0; 5], "Лишняя строка итога");
}

fn total(c: &mut Multi, plan: u64, count: i64, cents: Option<i128>) {
    let id = cursor(c, plan);
    read_total(c, id, count, cents, false);
}

fn label_totals(c: &mut Multi) {
    // Нет метки у четвёртой заявки, у первой есть метка без названия.
    for (field, count, cents) in [("request_id", 1, 12021), ("status", 2, 24041)] {
        let sql = format!(
            "select count(*),sum(requests.amount) from app.requests left outer join app.labels
             on labels.request_id=requests.id where labels.{field} is null"
        );
        let plan = totals_plan(c, &sql);
        total(c, plan, count, Some(cents));
    }
    // Слагаемые справа, имена и порядок обоих столбцов заданы явно.
    let plan = prepare(
        c,
        "select sum(requests.amount) as total,count(*) as n
        from app.labels inner join app.requests on labels.request_id=requests.id",
        1,
        &["TOTAL", "N"],
        &[],
        [SUM, KEY].as_flattened(),
    );
    let id = cursor(c, plan);
    read_total(c, id, 3, Some(36144), true);
}

fn check_totals(server: &Server, mut reader: Multi, reopened: bool) {
    // Проверяем и совпадения: утрата журнала тоже дала бы ноль пропусков.
    let matched = totals_plan(
        &mut reader,
        "select count(*),sum(requests.amount)
        from app.requests inner join app.statuses on requests.id=statuses.request_id",
    );
    total(&mut reader, matched, 4, Some(48165));
    let plan = totals_plan(&mut reader, MISSING);
    total(&mut reader, plan, 0, None);
    if !reopened {
        let mut writer = Multi::handshake(server, 8, 127);
        let remove = prepare(
            &mut writer,
            "delete from app.statuses where request_id=2",
            4,
            &[],
            &[],
            &[],
        );
        let add = status_insert(&mut writer);
        let own = totals_plan(&mut writer, MISSING);
        // Перед каждым профилем оставляем одну заявку без статуса.
        affected(&mut writer, remove, &[], 1);
        assert!(writer.call(b'T', b"commit") == [0]);
        let opened = cursor(&mut reader, plan);
        affected(&mut writer, add, &[Number(2), Text("READY")], 1);
        total(&mut writer, own, 0, None);
        assert!(writer.call(b'T', b"commit") == [0]);
        read_total(&mut reader, opened, 1, Some(12024), false);
        total(&mut reader, plan, 0, None);

        affected(&mut writer, remove, &[], 1);
        total(&mut writer, own, 1, Some(12024));
        total(&mut reader, plan, 0, None);
        assert!(writer.call(b'T', b"rollback") == [0]);
        total(&mut writer, own, 0, None);
        total(&mut reader, plan, 0, None);
        writer.close();
    }
    reader.close();
}

#[test]
fn join_total_snapshot_rollback_and_reopen() {
    let db = Sandbox::new();
    let server = db.start("--create-typed");
    seed_requests(&server);
    let mut writer = Multi::handshake(&server, 8, 127);
    let add = status_insert(&mut writer);
    affected(&mut writer, add, &[Number(2), Text("READY")], 1);
    assert!(writer.call(b'T', b"commit") == [0]);
    writer.close();
    request_profiles(&server, false, check_totals);
    drop(server);
    request_profiles(&db.start("--open-typed"), true, check_totals);
}

const MIDNIGHT_LITERAL: &str = "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')";
const JUST_BEFORE: [u8; 7] = [0xe8, 7, 2, 29, 23, 59, 59];
const MIDNIGHT: [u8; 7] = [0xe8, 7, 3, 1, 0, 0, 0];
const JUST_AFTER: [u8; 7] = [0xe8, 7, 3, 1, 0, 0, 1];

fn seed_deadlines(server: &Server) {
    let mut c = Multi::handshake(server, 8, 127);
    for ddl in [
        "create table app.requests(id number primary key, amount number(12,2) not null, due date not null)",
        "create table app.labels(request_id number primary key, status varchar2(12))",
    ] {
        assert!(c.call(b'D', ddl.as_bytes()) == [0]);
    }
    for (id, amount, due) in [
        (2, "2.75", "2024-03-01 00:00:00"),
        (1, "5.00", "2024-03-01 00:00:01"),
        (3, "10.25", "2024-02-29 23:59:59"),
        (4, "1.00", "2024-02-29 23:59:59"),
    ] {
        let sql = format!(
            "insert into app.requests values ({id}, cast({amount} as number(12,2)),
             to_date('{due}','YYYY-MM-DD HH24:MI:SS'))"
        );
        let insert = prepare(&mut c, &sql, 2, &[], &[], &[]);
        affected(&mut c, insert, &[], 1);
    }
    // У последней заявки есть ключ статуса, но нет названия.
    let insert = label_insert(&mut c);
    affected(&mut c, insert, &[Number(4), Null], 1);
    assert!(c.call(b'T', b"commit") == [0]);
    c.close();
}

#[derive(Clone, Copy)]
struct DeadlinePlans {
    list: u64,
    summary: u64,
}

fn deadlines(c: &mut Multi, parameter: bool, permitted: bool) -> Option<DeadlinePlans> {
    let rhs = if parameter {
        ":cutoff"
    } else {
        MIDNIGHT_LITERAL
    };
    let filter = format!(
        " from app.requests left join app.labels on requests.id=labels.request_id
          where requests.due <= {rhs} and labels.request_id is null"
    );
    let list = format!("select requests.id,requests.amount,requests.due{filter}{BY_DUE}");
    let summary = format!("select count(*),sum(requests.amount){filter}");
    if parameter && !permitted {
        for sql in [&list, &summary] {
            assert!(
                c.call(b'P', sql.as_bytes()) == b"\x01TYPE_MISMATCH",
                "Сравнение DATE с параметром требует расширения H11"
            );
        }
        return None;
    }
    let params: &[&str] = if parameter { &["CUTOFF"] } else { &[] };
    let columns = [KEY, [3, 1, 12, 2, 16, 0, 0, 0], DATE];
    Some(DeadlinePlans {
        list: prepare(
            c,
            &list,
            1,
            &["ID", "AMOUNT", "DUE"],
            params,
            columns.as_flattened(),
        ),
        summary: prepare(
            c,
            &summary,
            1,
            &["COUNT", "SUM"],
            params,
            [KEY, SUM].as_flattened(),
        ),
    })
}

#[derive(Clone, Copy)]
enum Cutoff {
    Literal,
    Bound([u8; 7]),
    Absent,
}

impl Cutoff {
    fn open(self, c: &mut Multi, plan: u64) -> u64 {
        match self {
            Self::Literal => cursor(c, plan),
            Self::Absent => open_cursor(c, &execution(plan, &[Null])),
            Self::Bound(due) => {
                let mut args = execution(plan, &[Null]);
                args.pop();
                args.push(4);
                args.extend_from_slice(&due);
                open_cursor(c, &args)
            }
        }
    }
}

type DueRow = (i64, i128, [u8; 7]);
const BEFORE_CHANGE: &[DueRow] = &[(3, 1025, JUST_BEFORE), (2, 275, MIDNIGHT)];
const AFTER_CHANGE: &[DueRow] = &[
    (3, 1025, JUST_BEFORE),
    (1, 500, MIDNIGHT),
    (2, 275, MIDNIGHT),
];

fn check_deadlines(
    c: &mut Multi,
    plans: DeadlinePlans,
    cutoff: Cutoff,
    expected: &[DueRow],
    before_fetch: impl FnOnce(),
) {
    let list = cutoff.open(c, plans.list);
    let summary = cutoff.open(c, plans.summary);
    before_fetch();
    for &(id, cents, due) in expected {
        assert!(
            fetch(c, list, 1) == due_frame(id, cents, due),
            "Строка списка по сроку"
        );
    }
    assert!(fetch(c, list, 1) == [0; 5], "Конец списка по сроку");
    let sum = expected.iter().map(|row| row.1).reduce(|a, b| a + b);
    read_total(c, summary, expected.len() as i64, sum, false);
}

fn deadline_profiles(server: &Server, reopened: bool) {
    typed_readers(server, |mut reader, permitted| {
        let literal = deadlines(&mut reader, false, permitted).unwrap();
        let parameter = deadlines(&mut reader, true, permitted);
        let (plans, cutoff) =
            parameter.map_or((literal, Cutoff::Literal), |p| (p, Cutoff::Bound(MIDNIGHT)));
        let mut writer = Multi::handshake(server, 9, 255);
        let update = prepare(
            &mut writer,
            "update app.requests set due=:d where id=1",
            3,
            &[],
            &["D"],
            &[],
        );
        if !reopened {
            change_due(&mut writer, update, JUST_AFTER);
            assert!(writer.call(b'T', b"commit") == [0]);
        }
        let expected = if reopened {
            AFTER_CHANGE
        } else {
            BEFORE_CHANGE
        };
        check_deadlines(&mut reader, literal, Cutoff::Literal, expected, || {});
        if let Some(bound) = parameter {
            check_deadlines(
                &mut reader,
                bound,
                Cutoff::Bound(JUST_BEFORE),
                &expected[..1],
                || {},
            );
            check_deadlines(&mut reader, bound, Cutoff::Absent, &[], || {});
            check_deadlines(&mut reader, bound, cutoff, expected, || {});
        }
        if !reopened {
            let own = deadlines(&mut writer, false, false).unwrap();
            check_deadlines(&mut reader, plans, cutoff, BEFORE_CHANGE, || {
                change_due(&mut writer, update, MIDNIGHT);
                check_deadlines(&mut writer, own, Cutoff::Literal, AFTER_CHANGE, || {});
                assert!(writer.call(b'T', b"commit") == [0]);
            });
            check_deadlines(&mut reader, plans, cutoff, AFTER_CHANGE, || {});
            change_due(&mut writer, update, JUST_AFTER);
            check_deadlines(&mut writer, own, Cutoff::Literal, BEFORE_CHANGE, || {});
            check_deadlines(&mut reader, plans, cutoff, AFTER_CHANGE, || {});
            assert!(writer.call(b'T', b"rollback") == [0]);
            check_deadlines(&mut writer, own, Cutoff::Literal, AFTER_CHANGE, || {});
            check_deadlines(&mut reader, plans, cutoff, AFTER_CHANGE, || {});
        }
        writer.close();
        reader.close();
    });
}

#[test]
fn join_deadline_profiles_snapshot_rollback_and_reopen() {
    let db = Sandbox::new();
    let server = db.start("--create-typed");
    seed_deadlines(&server);
    deadline_profiles(&server, false);
    drop(server);
    deadline_profiles(&db.start("--open-typed"), true);
}

const REVIEW_LIMIT: &str = "to_date('2028-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";

fn insert_review(c: &mut Multi, id: i64, request: Cell<'_>, date: &str) {
    let sql = format!("insert into app.reviews values (:id,:request_id,{date})");
    let insert = prepare(c, &sql, 2, &[], &["ID", "REQUEST_ID"], &[]);
    affected(c, insert, &[Number(id), request], 1);
}

fn seed_reviews(server: &Server) {
    let mut c = Multi::handshake(server, 8, 127);
    for ddl in [
        "create table app.requests(id number primary key)",
        "create table app.reviews(id number primary key, request_id number, checked_at date)",
    ] {
        assert!(c.call(b'D', ddl.as_bytes()) == [0]);
    }
    let add = prepare(
        &mut c,
        "insert into app.requests values (:id)",
        2,
        &[],
        &["ID"],
        &[],
    );
    for id in [4, 1, 3, 2] {
        affected(&mut c, add, &[Number(id)], 1);
    }
    let before = "to_date('2028-02-29 23:59:58','YYYY-MM-DD HH24:MI:SS')";
    let after = "to_date('2028-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')";
    insert_review(&mut c, 1, Number(1), before);
    insert_review(&mut c, 2, Number(1), REVIEW_LIMIT);
    insert_review(&mut c, 3, Number(2), after);
    insert_review(&mut c, 4, Number(3), "null");
    insert_review(&mut c, 5, Null, REVIEW_LIMIT);
    // Перед каждым профилем удаляем эту проверку и возвращаем её между порциями.
    insert_review(&mut c, 6, Number(4), REVIEW_LIMIT);
    assert!(c.call(b'T', b"commit") == [0]);
    c.close();
}

fn review_sql(prefix: &str, filter: &str) -> String {
    format!(
        "select r.id from app.requests r where {prefix}exists \
         (select 1 from app.reviews v where v.request_id=r.id{filter}) order by r.id"
    )
}

fn review_profiles(server: &Server, reopened: bool) {
    typed_readers(server, |mut c, dates| {
        if !reopened {
            let remove = prepare(
                &mut c,
                "delete from app.reviews where id=6",
                4,
                &[],
                &[],
                &[],
            );
            affected(&mut c, remove, &[], 1);
            assert!(c.call(b'T', b"commit") == [0]);
        }
        let all: &[i64] = &[1, 2, 3, 4];
        for negated in [false, true] {
            let prefix = if negated { "not " } else { "" };
            let (any, timely, absent): (&[i64], &[i64], &[i64]) = match (negated, reopened) {
                (false, false) => (&[1, 2, 3], &[1], &[]),
                (false, true) => (all, &[1, 4], &[]),
                (true, false) => (&[4], &[2, 3, 4], all),
                (true, true) => (&[], &[2, 3], all),
            };
            let unbounded = prepare(&mut c, &review_sql(prefix, ""), 1, &["ID"], &[], &KEY);
            read_ids(&mut c, unbounded, Cutoff::Literal, any, || {});
            let sql = review_sql(prefix, &format!(" and v.checked_at <= {REVIEW_LIMIT}"));
            let literal = prepare(&mut c, &sql, 1, &["ID"], &[], &KEY);
            read_ids(&mut c, literal, Cutoff::Literal, timely, || {});
            let sql = review_sql(prefix, " and v.checked_at <= null");
            let null = prepare(&mut c, &sql, 1, &["ID"], &[], &KEY);
            read_ids(&mut c, null, Cutoff::Literal, absent, || {});
            let sql = review_sql(prefix, " and v.checked_at <= :cutoff");
            let (plan, cutoff) = if dates {
                let bound = prepare(&mut c, &sql, 1, &["ID"], &["CUTOFF"], &KEY);
                // У первой заявки только одна проверка на этой границе.
                let earlier = Cutoff::Bound([0xec, 7, 2, 29, 23, 59, 58]);
                let expected: &[i64] = if negated { &[2, 3, 4] } else { &[1] };
                read_ids(&mut c, bound, earlier, expected, || {});
                read_ids(&mut c, bound, Cutoff::Absent, absent, || {});
                read_ids(&mut c, bound, Cutoff::Bound(TIED), timely, || {});
                (bound, Cutoff::Bound(TIED))
            } else {
                assert!(c.call(b'P', sql.as_bytes()) == b"\x01TYPE_MISMATCH");
                (literal, Cutoff::Literal)
            };
            if !reopened && negated {
                read_ids(&mut c, plan, cutoff, timely, || {
                    let mut writer = Multi::handshake(server, 8, 127);
                    insert_review(&mut writer, 6, Number(4), REVIEW_LIMIT);
                    assert!(writer.call(b'T', b"commit") == [0]);
                    writer.close();
                });
                read_ids(&mut c, plan, cutoff, &[2, 3], || {});
            }
        }
        c.close();
    });
}

#[test]
fn exists_profiles_snapshot_and_reopen() {
    let db = Sandbox::new();
    let server = db.start("--create-typed");
    seed_reviews(&server);
    review_profiles(&server, false);
    drop(server);
    review_profiles(&db.start("--open-typed"), true);
}

fn seed_groups(server: &Server, ranked: bool) {
    let mut c = Multi::handshake(server, 8, 127);
    for ddl in [
        "create table app.requests(id number primary key, k number, amount number(12,2), due date)",
        "create table app.statuses(id number primary key, k number, status varchar2(12) not null)",
    ] {
        assert!(c.call(b'D', ddl.as_bytes()) == [0]);
    }
    let rows: &[&str] = if ranked {
        &[
            "1,1,cast(10.25 as number(12,2)),to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')",
            "2,2,cast(8.50 as number(12,2)),to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
            "3,3,cast(0.95 as number(12,2)),to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
            "4,4,cast(2.75 as number(12,2)),to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')",
            "5,5,cast(1.20 as number(12,2)),to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')",
            "6,6,cast(5.00 as number(12,2)),to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
            "7,7,cast(4.75 as number(12,2)),to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
        ]
    } else {
        &[
            "1,1,cast(10.25 as number(12,2)),to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')",
            "2,1,cast(2.75 as number(12,2)),to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
            "3,1,cast(5.00 as number(12,2)),to_date('2024-03-01 00:00:01','YYYY-MM-DD HH24:MI:SS')",
            "4,1,cast(8.00 as number(12,2)),null",
            "5,2,null,to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
            "6,3,cast(1.20 as number(12,2)),to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
        ]
    };
    for row in rows {
        let sql = format!("insert into app.requests values ({row})");
        let insert = prepare(&mut c, &sql, 2, &[], &[], &[]);
        affected(&mut c, insert, &[], 1);
    }
    let add = prepare(
        &mut c,
        "insert into app.statuses values (:id,:k,:s)",
        2,
        &[],
        &["ID", "K", "S"],
        &[],
    );
    let statuses: &[(i64, i64, &str)] = if ranked {
        &[
            (1, 1, "WAIT"),
            (2, 2, "REFUSE"),
            (3, 3, "HOLD"),
            (4, 4, "WAIT"),
            (5, 5, "WAIT"),
            (6, 6, "WAIT"),
            (7, 7, "REFUSE"),
        ]
    } else {
        &[
            (1, 1, "ACCEPT"),
            (2, 1, "ACCEPT"),
            (3, 1, "REFUSE"),
            (4, 2, "HOLD"),
        ]
    };
    for &(id, key, status) in statuses {
        affected(&mut c, add, &[Number(id), Number(key), Text(status)], 1);
    }
    assert!(c.call(b'T', b"commit") == [0]);
    c.close();
}

// При смене одного статуса в другую группу переходят две пары. Порядок групп не задан.
type Group = (Option<&'static str>, i64, Option<i128>);
const INITIAL_GROUPS: &[Group] = &[
    (Some("ACCEPT"), 4, Some(2600)),
    (Some("REFUSE"), 2, Some(1300)),
    (Some("HOLD"), 1, None),
    (None, 1, Some(120)),
];
const COMMITTED_GROUPS: &[Group] = &[
    (Some("ACCEPT"), 2, Some(1300)),
    (Some("REFUSE"), 4, Some(2600)),
    (Some("HOLD"), 1, None),
    (None, 1, Some(120)),
];

// Здесь у каждой заявки свой ключ. После переноса заявки № 2 через порог
// проходят WAIT и HOLD вместо WAIT и REFUSE.
const INITIAL_RANKING: &[Group] = &[
    (Some("WAIT"), 4, Some(1920)),
    (Some("REFUSE"), 2, Some(1325)),
];
const COMMITTED_RANKING: &[Group] = &[(Some("WAIT"), 4, Some(1920)), (Some("HOLD"), 2, Some(945))];
const RANKING: &str = " having count(*) >= 2 order by count(*) desc, statuses.status";

fn group_sql(rhs: &str, tail: &str) -> String {
    format!(
        "select statuses.status,count(*),sum(requests.amount)
             from app.requests left outer join app.statuses on requests.k=statuses.k
             where requests.due <= {rhs} and requests.id is not null group by statuses.status{tail}"
    )
}

fn group_plan(c: &mut Multi, bound: bool, tail: &str) -> u64 {
    let rhs = if bound { ":cutoff" } else { MIDNIGHT_LITERAL };
    prepare(
        c,
        &group_sql(rhs, tail),
        1,
        &["STATUS", "COUNT", "SUM"],
        if bound { &["CUTOFF"] } else { &[] },
        [[2, 2, 0, 0, 12, 0, 0, 0], KEY, SUM].as_flattened(),
    )
}

fn read_groups(
    c: &mut Multi,
    id: u64,
    expected: &[Group],
    sum_first: bool,
    ordered: bool,
    after_first: impl FnOnce(),
) {
    let mut frames = Vec::new();
    for &(status, count, cents) in expected {
        let mut row = vec![0, 1, 0, 0, 0];
        encode(&mut row, &[status.map_or(Null, Text)]);
        encode_total(&mut row, count, cents, sum_first);
        frames.push(row);
    }
    let mut change = Some(after_first);
    while !frames.is_empty() {
        let row = fetch(c, id, 1);
        let index = frames
            .iter()
            .position(|frame| *frame == row)
            .expect("Неожиданная строка группы");
        if ordered {
            assert_eq!(index, 0, "Нарушен порядок групп");
        }
        frames.remove(index);
        if let Some(apply) = change.take() {
            apply();
        }
    }
    assert!(fetch(c, id, 1) == [0; 5], "Лишняя группа");
}

fn check_group_order(c: &mut Multi, expected: &[Group], reopened: bool) {
    let [accept, refuse, hold, missing] = *expected else {
        unreachable!()
    };
    let (first, second) = if reopened {
        (refuse, accept)
    } else {
        (accept, refuse)
    };
    for (tail, rows) in [
        (
            " order by count(*) desc, statuses.status",
            &[first, second, hold, missing][..],
        ),
        (
            " order by count(*) asc, statuses.status desc",
            &[missing, hold, second, first][..],
        ),
        (
            " order by statuses.status",
            &[accept, hold, refuse, missing][..],
        ),
        (
            " order by statuses.status desc",
            &[missing, refuse, hold, accept][..],
        ),
        (" having count(*) >= 5 order by count(*)", &[][..]),
    ] {
        let plan = group_plan(c, false, tail);
        let id = cursor(c, plan);
        read_groups(c, id, rows, false, true, || {});
    }
    // Ключ слева в INNER остаётся обязательным, слагаемые справа.
    let sql = format!(
        "select statuses.status,sum(requests.amount) as total,count(*) as n
         from app.statuses inner join app.requests on requests.k=statuses.k
         where statuses.id is not null and requests.due <= {MIDNIGHT_LITERAL} group by statuses.status"
    );
    for (tail, rows) in [("", &expected[..3]), (RANKING, &[first, second][..])] {
        let plan = prepare(
            c,
            &format!("{sql}{tail}"),
            1,
            &["STATUS", "TOTAL", "N"],
            &[],
            [[2, 1, 0, 0, 12, 0, 0, 0], SUM, KEY].as_flattened(),
        );
        let id = cursor(c, plan);
        read_groups(c, id, rows, true, !tail.is_empty(), || {});
    }
}

fn group_profiles(server: &Server, reopened: bool, ranked: bool) {
    let (initial, committed, from, to, tail) = if ranked {
        (
            INITIAL_RANKING,
            COMMITTED_RANKING,
            "REFUSE",
            "HOLD",
            RANKING,
        )
    } else {
        (INITIAL_GROUPS, COMMITTED_GROUPS, "ACCEPT", "REFUSE", "")
    };
    let groups = |c: &mut Multi, plan, cutoff: Cutoff, expected: &[Group]| {
        let id = cutoff.open(c, plan);
        read_groups(c, id, expected, false, ranked, || {});
    };
    typed_readers(server, |mut reader, dates| {
        let mut writer = Multi::handshake(server, 8, 127);
        let update = prepare(
            &mut writer,
            "update app.statuses set status=:s where id=2",
            3,
            &[],
            &["S"],
            &[],
        );
        if !reopened {
            affected(&mut writer, update, &[Text(from)], 1);
            assert!(writer.call(b'T', b"commit") == [0]);
        }
        let expected = if reopened { committed } else { initial };
        let literal = group_plan(&mut reader, false, tail);
        groups(&mut reader, literal, Cutoff::Literal, expected);
        if ranked {
            let single = if reopened {
                (Some("REFUSE"), 1, Some(475))
            } else {
                (Some("HOLD"), 1, Some(95))
            };
            let all = group_plan(&mut reader, false, " order by count(*) desc");
            groups(
                &mut reader,
                all,
                Cutoff::Literal,
                &[expected[0], expected[1], single],
            );
        } else {
            check_group_order(&mut reader, expected, reopened);
        }
        let (plan, cutoff) = if dates {
            let plan = group_plan(&mut reader, true, tail);
            groups(&mut reader, plan, Cutoff::Bound(MIDNIGHT), expected);
            let earlier: &[Group] = if ranked {
                &[(Some("WAIT"), 3, Some(1420))]
            } else if reopened {
                &[
                    (Some("ACCEPT"), 1, Some(1025)),
                    (Some("REFUSE"), 2, Some(2050)),
                ]
            } else {
                &[
                    (Some("ACCEPT"), 2, Some(2050)),
                    (Some("REFUSE"), 1, Some(1025)),
                ]
            };
            groups(&mut reader, plan, Cutoff::Bound(JUST_BEFORE), earlier);
            groups(&mut reader, plan, Cutoff::Absent, &[]);
            groups(&mut reader, plan, Cutoff::Bound(MIDNIGHT), expected);
            (plan, Cutoff::Bound(MIDNIGHT))
        } else {
            assert!(
                reader.call(b'P', group_sql(":cutoff", tail).as_bytes()) == b"\x01TYPE_MISMATCH"
            );
            (literal, Cutoff::Literal)
        };
        if !reopened {
            let own = group_plan(&mut writer, false, tail);
            let id = cutoff.open(&mut reader, plan);
            read_groups(&mut reader, id, initial, false, ranked, || {
                affected(&mut writer, update, &[Text(to)], 1);
                groups(&mut writer, own, Cutoff::Literal, committed);
                assert!(writer.call(b'T', b"commit") == [0]);
            });
            groups(&mut reader, plan, cutoff, committed);
            affected(&mut writer, update, &[Text(from)], 1);
            groups(&mut writer, own, Cutoff::Literal, initial);
            groups(&mut reader, plan, cutoff, committed);
            assert!(writer.call(b'T', b"rollback") == [0]);
            groups(&mut writer, own, Cutoff::Literal, committed);
            groups(&mut reader, plan, cutoff, committed);
        }
        writer.close();
        reader.close();
    });
}

#[test]
fn join_group_profiles_snapshot_rollback_and_reopen() {
    for ranked in [false, true] {
        let db = Sandbox::new();
        let server = db.start("--create-typed");
        seed_groups(&server, ranked);
        group_profiles(&server, false, ranked);
        drop(server);
        group_profiles(&db.start("--open-typed"), true, ranked);
    }
}

#[test]
fn staff_groups_after_reopen() {
    let db = Sandbox::new();
    {
        let server = db.start("--create-typed");
        let mut c = Multi::handshake(&server, 8, 127);
        let ddl = b"create table app.staff(id number primary key, manager_id number,
                     dept varchar2(12), pay number(12,2), hired date)";
        assert!(c.call(b'D', ddl) == [0]);
        for (id, manager, dept, pay, hired) in [
            (1, "null", "HQ", "10.25", "2024-02-29 23:59:59"),
            (2, "1", "DEV", "2.75", "2024-02-29 23:59:59"),
            (3, "1", "OPS", "5.00", "2024-03-01 00:00:00"),
            (4, "9", "OPS", "1.20", "2024-02-29 23:59:59"),
            (5, "1", "DEV", "99.99", "2024-03-01 00:00:01"),
            (6, "2", "OPS", "4.75", "2024-02-29 23:59:59"),
        ] {
            let sql = format!(
                "insert into app.staff values ({id},{manager},'{dept}',cast({pay} as number(12,2)),
                 to_date('{hired}','YYYY-MM-DD HH24:MI:SS'))"
            );
            let add = prepare(&mut c, &sql, 2, &[], &[], &[]);
            affected(&mut c, add, &[], 1);
        }
        assert!(c.call(b'T', b"commit") == [0]);
        c.close();
    }
    // 1 и 4 входят в общую группу NULL, у руководителя 2 лишь один сотрудник.
    let midnight = [(Some("HQ"), 2, Some(775)), (None, 2, Some(1145))];
    let sql = |rhs: &str| {
        format!(
            "select m.dept,count(*),sum(e.pay) from app.staff e left join app.staff m
          on e.manager_id=m.id where e.hired <= {rhs} group by m.dept
          having count(*) >= 2 order by count(*) desc, m.dept"
        )
    };
    let names = ["DEPT", "COUNT", "SUM"];
    let descriptors = [[2, 2, 0, 0, 12, 0, 0, 0], KEY, SUM];
    typed_readers(&db.start("--open-typed"), |mut c, dates| {
        let plan = prepare(
            &mut c,
            &sql(MIDNIGHT_LITERAL),
            1,
            &names,
            &[],
            descriptors.as_flattened(),
        );
        let id = cursor(&mut c, plan);
        read_groups(&mut c, id, &midnight, false, true, || {});
        let bound = sql(":cutoff");
        if dates {
            let plan = prepare(
                &mut c,
                &bound,
                1,
                &names,
                &["CUTOFF"],
                descriptors.as_flattened(),
            );
            for (cutoff, expected) in [
                (Cutoff::Bound(MIDNIGHT), &midnight[..]),
                (Cutoff::Bound(JUST_BEFORE), &midnight[1..]),
                (Cutoff::Absent, &[]),
            ] {
                let id = cutoff.open(&mut c, plan);
                read_groups(&mut c, id, expected, false, true, || {});
            }
        } else {
            assert!(c.call(b'P', bound.as_bytes()) == b"\x01TYPE_MISMATCH");
        }
        c.close();
    });
}
