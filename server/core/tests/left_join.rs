use altora_core::{
    Checkpoint, CursorId, Database, Date, Descriptor, Error, Execution, Instance,
    JoinMethod::{Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Nullability::{self, NotNull, Nullable, Unknown},
    Operation,
    Privilege::Select,
    ResultType, ResultValue,
    ResultValue::{Date as Time, Decimal, Null, Number, Text},
    Session, Value,
};
use std::{cell::RefCell, sync::Arc};

type Row = Vec<ResultValue>;

// Номера позиций записаны как ID. Не используем сравнение ключей ядра,
// порядок выдачи или значение поля статуса для определения совпадения.
fn reference<K: Eq>(
    left: &[Option<K>],
    right: &[Option<K>],
    project: impl Fn(usize, Option<usize>) -> Row,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for (i, key) in left.iter().enumerate() {
        let start = rows.len();
        for (j, other) in right.iter().enumerate() {
            if key.is_some() && key == other {
                rows.push(project(i, Some(j)));
            }
        }
        if rows.len() == start {
            rows.push(project(i, None));
        }
    }
    rows
}

fn check_rows(s: &mut Session, cursor: CursorId, extended: bool, expected: &[Row]) {
    let mut missing = expected.to_vec();
    loop {
        let batch = if extended {
            s.fetch_result(cursor, 2).unwrap()
        } else {
            s.fetch(cursor, 2)
                .unwrap()
                .into_iter()
                .map(|row| row.into_iter().map(ResultValue::from).collect())
                .collect()
        };
        if batch.is_empty() {
            break;
        }
        for row in batch {
            let i = missing
                .iter()
                .position(|r| *r == row)
                .expect("лишняя или неверная строка");
            missing.swap_remove(i);
        }
    }
    assert!(missing.is_empty(), "неполная выдача");
    assert!(s.close_cursor(cursor));
}

fn check_forms(
    s: &mut Session,
    projection: &str,
    key: &str,
    columns: &[(&str, ResultType, Nullability)],
    expected: &[Row],
) {
    for join in ["left join", "LEFT OUTER JOIN"] {
        for (x, y) in [("a", "b"), ("b", "a")] {
            let sql = format!("select {projection} from altora.a {join} b on {x}.{key}={y}.{key};");
            let id = s.prepare(&sql).unwrap();
            let desc = s.describe_result(id).unwrap();
            assert!(desc.params.is_empty());
            assert!(desc.columns.len() == columns.len());
            assert!(desc.descriptors.len() == columns.len());
            for (i, &(name, data_type, nullability)) in columns.iter().enumerate() {
                assert!(desc.columns[i] == name, "неверное имя в проекции");
                assert!(
                    desc.descriptors[i]
                        == Descriptor {
                            data_type,
                            nullability
                        },
                    "неверное описание столбца"
                );
            }
            for method in [
                Auto,
                NestedLoops(Left),
                NestedLoops(Right),
                Hash(Left),
                Hash(Right),
                Merge,
            ] {
                let options = JoinOptions {
                    method,
                    ..Default::default()
                };
                let (cursor, plan) = s.analyze_with_join(id, &[], options).unwrap();
                let (actual, chosen) = plan
                    .iter()
                    .find_map(|n| match &n.operation {
                        Operation::Join(d) => Some((n.actual.unwrap().rows, d.method)),
                        _ => None,
                    })
                    .unwrap();
                assert!(method == Auto || method == chosen);
                assert!(actual == expected.len());
                check_rows(s, cursor, false, expected);
            }
            let cursor = s.execute_result(id, &[]).unwrap();
            check_rows(s, cursor, true, expected);
        }
    }
}

#[test]
fn ordinary_projection_keeps_unknown_even_when_empty() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table a(id number primary key, k number)")
        .unwrap();
    s.execute_ddl("create table b(id number primary key, label varchar2(8), k number)")
        .unwrap();
    let columns = [
        ("ID", ResultType::Number, Unknown),
        ("K", ResultType::Number, Unknown),
        ("ID", ResultType::Number, Unknown),
        ("LABEL", ResultType::Varchar2(8), Unknown),
        ("ID", ResultType::Number, Unknown),
    ];
    let projection = "b.id,a.k,a.id,b.label,b.id";
    check_forms(&mut s, projection, "k", &columns, &[]);
    let left = [Some(2), None, Some(7), Some(2), Some(7)];
    let right = [None, Some(2), Some(9), Some(2), Some(2)];
    for (i, k) in left.iter().enumerate() {
        s.execute_insert(
            &format!("insert into a values({i},:k)"),
            &[k.map_or(Value::Null, Value::Number)],
        )
        .unwrap();
    }
    let project = |i: usize, j: Option<usize>| {
        let id = j.map_or(Null, |n| Number(n as i64));
        let label = match j {
            Some(1) | None => Null,
            Some(_) => Text("ready".into()),
        };
        vec![
            id.clone(),
            left[i].map_or(Null, Number),
            Number(i as i64),
            label,
            id,
        ]
    };
    check_forms(
        &mut s,
        projection,
        "k",
        &columns,
        &reference(&left, &[], project),
    );
    for (j, k) in right.iter().enumerate() {
        let label = if j == 1 { "null" } else { "'ready'" };
        s.execute_insert(
            &format!("insert into b values({j},{label},:k)"),
            &[k.map_or(Value::Null, Value::Number)],
        )
        .unwrap();
    }
    let expected = reference(&left, &right, project);
    check_forms(&mut s, projection, "k", &columns, &expected);
    // Без ID совпавшие строки и строки без пары дают повторяющиеся проекции.
    let repeated: Vec<_> = expected
        .iter()
        .map(|r| vec![r[1].clone(), r[3].clone()])
        .collect();
    check_forms(
        &mut s,
        "a.k,b.label",
        "k",
        &[columns[1], columns[3]],
        &repeated,
    );
}

#[test]
fn typed_projection_marks_each_right_position_before_reading() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table a(id number primary key, amount number(9,3) not null, d date)")
        .unwrap();
    s.execute_ddl(
        "create table b(id number primary key, amount number(12,3) not null, d date not null)",
    )
    .unwrap();
    let projection = "b.id,a.id,b.d,a.amount,b.amount,a.d,b.id,b.amount";
    let a = ResultType::Decimal {
        precision: 9,
        scale: 3,
    };
    let b = ResultType::Decimal {
        precision: 12,
        scale: 3,
    };
    let columns = [
        ("ID", ResultType::Number, Nullable),
        ("ID", ResultType::Number, NotNull),
        ("D", ResultType::Date, Nullable),
        ("AMOUNT", a, NotNull),
        ("AMOUNT", b, Nullable),
        ("D", ResultType::Date, Nullable),
        ("ID", ResultType::Number, Nullable),
        ("AMOUNT", b, Nullable),
    ];
    let amount_a = [Some(-7120), Some(10), Some(-7120), Some(0)];
    let amount_b = [Some(-7120), Some(2000), Some(-7120)];
    let time_a = [Some(57), None, Some(58), Some(57)];
    let time_b = [Some(58), Some(57), Some(59)];
    for (table, precision, amounts, seconds) in [
        ("b", 12, &["-7.120", "2.000", "-7.120"][..], &time_b[..]),
        (
            "a",
            9,
            &["-7.120", "0.010", "-7.120", "0.000"][..],
            &time_a[..],
        ),
    ] {
        for (i, (amount, second)) in amounts.iter().zip(seconds).enumerate() {
            let d = second.map_or_else(
                || "null".into(),
                |t| format!("to_date('2028-02-29 23:59:{t}','YYYY-MM-DD HH24:MI:SS')"),
            );
            let sql = format!(
                "insert into {table} values({i},cast({amount} as number({precision},3)),{d})"
            );
            s.execute_insert(&sql, &[]).unwrap();
        }
        if table == "b" {
            check_forms(&mut s, projection, "id", &columns, &[]);
        }
    }

    let time = |second| Time(Date::new(2028, 2, 29, 23, 59, second).unwrap());
    let project = |i: usize, j: Option<usize>| {
        let id = j.map_or(Null, |n| Number(n as i64));
        let amount = j.and_then(|n| amount_b[n]).map_or(Null, Decimal);
        vec![
            id.clone(),
            Number(i as i64),
            j.and_then(|n| time_b[n]).map_or(Null, time),
            amount_a[i].map_or(Null, Decimal),
            amount.clone(),
            time_a[i].map_or(Null, time),
            id,
            amount,
        ]
    };
    let ids = [Some(0), Some(1), Some(2), Some(3)];
    for (key, expected) in [
        ("id", reference(&ids, &ids[..3], project)),
        ("amount", reference(&amount_a, &amount_b, project)),
        ("d", reference(&time_a, &time_b, project)),
    ] {
        check_forms(&mut s, projection, key, &columns, &expected);
    }
}

const QUERY: &str = "select a.k,b.k from a left outer join b on b.k=a.k";
const TABLES: [(&str, &str); 2] = [
    ("a", "create table a(id number primary key, k number)"),
    ("b", "create table b(id number primary key, k number)"),
];

fn fixture() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut owner = db.open_session().unwrap();
    for (_, ddl) in TABLES {
        owner.execute_ddl(ddl).unwrap();
    }
    for sql in [
        "insert into a values(0,1)",
        "insert into a values(1,2)",
        "insert into b values(0,1)",
    ] {
        owner.execute_insert(sql, &[]).unwrap();
    }
    (db, owner)
}

fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert!(
        matches!(result, Err(e) if e.code() == code),
        "ожидалась ошибка {code}"
    );
}

#[test]
fn both_tables_are_revalidated_without_invalidating_open_rows() {
    let expected = [vec![Number(1), Number(1)], vec![Number(2), Null]];
    for (side, ddl) in TABLES {
        let (db, mut owner) = fixture();
        db.create_principal("reader").unwrap();
        let mut reader = db.open_session_as("reader").unwrap();
        reader.set_current_schema("altora").unwrap();
        for (name, _) in TABLES {
            if name != side {
                owner
                    .grant(&owner.table(name).unwrap(), "reader", &[Select])
                    .unwrap();
            }
        }
        rejected(reader.prepare(QUERY), "NO_TABLE");
        let table = owner.table(side).unwrap();
        owner.grant(&table, "reader", &[Select]).unwrap();
        let id = reader.prepare(QUERY).unwrap();
        let old = reader.execute_result(id, &[]).unwrap();
        owner.revoke(&table, "reader", &[Select]).unwrap();
        rejected(reader.describe_result(id), "ACCESS_DENIED");
        rejected(reader.explain(QUERY), "NO_TABLE");
        check_rows(&mut reader, old, true, &expected);
        rejected(reader.execute_result(id, &[]), "ACCESS_DENIED");
        owner.grant(&table, "reader", &[Select]).unwrap();
        let old = reader.execute_result(id, &[]).unwrap();
        owner.execute_ddl(&format!("drop table {side}")).unwrap();
        owner.execute_ddl(ddl).unwrap();
        owner
            .grant(&owner.table(side).unwrap(), "reader", &[Select])
            .unwrap();
        rejected(reader.describe_result(id), "STALE_TABLE");
        check_rows(&mut reader, old, true, &expected);
        rejected(reader.analyze(id, &[]), "STALE_TABLE");
        let fresh = reader.prepare(QUERY).unwrap();
        let cursor = reader.execute_result(fresh, &[]).unwrap();
        let mut rows = vec![];
        if side == "b" {
            rows = vec![vec![Number(1), Null], vec![Number(2), Null]];
        }
        check_rows(&mut reader, cursor, true, &rows);
    }
}

#[test]
fn commit_after_pinning_changes_only_the_next_execution() {
    let (db, mut writer) = fixture();
    let mut reader = db.open_session().unwrap();
    let id = reader.prepare(QUERY).unwrap();
    writer.enable_transactions();
    for sql in ["update a set k=3 where id=0", "update b set k=2 where id=0"] {
        let stmt = writer.prepare_dml(sql).unwrap();
        assert!(writer.execute_dml(&stmt, &[]).unwrap() == 1);
    }
    // Первая Scan уже вне блокировки каталога, до обхода пар.
    let pending = RefCell::new(Some(&mut writer));
    let commit = |point| {
        if point == Checkpoint::Scan {
            if let Some(session) = pending.borrow_mut().take() {
                session.commit().unwrap();
            }
        }
        false
    };
    let old = reader
        .execute_result_with(id, &[], &Execution::new(&commit, &|| false))
        .unwrap();
    assert!(pending.borrow().is_none());
    check_rows(
        &mut reader,
        old,
        true,
        &[vec![Number(1), Number(1)], vec![Number(2), Null]],
    );
    let new = reader.execute_result(id, &[]).unwrap();
    check_rows(
        &mut reader,
        new,
        true,
        &[vec![Number(3), Null], vec![Number(2), Number(2)]],
    );
}

#[test]
fn aliases_preserve_left_join_null_filter_and_projection() {
    let (_, mut s) = fixture();
    let mut rows = |sql: &str| {
        let id = s.prepare(sql).unwrap();
        let cursor = s.execute_result(id, &[]).unwrap();
        let result = s.fetch_result(cursor, 3).unwrap();
        assert!(s.close_cursor(cursor));
        result
    };
    let expected = rows("select b.id,a.id from a left join b on a.k=b.k where b.id is null");
    assert!(expected.len() == 1 && expected[0][0] == Null);
    for sql in [
        "select b.id,x.id from a X left join b on x.k=b.k where b.id is null",
        "select y.id,a.id from a left outer join b Y on y.k=a.k where Y.id is null",
        "select y.id,x.id from a X left join b Y on x.k=Y.k where y.id is null",
    ] {
        assert!(rows(sql) == expected);
    }
    for sql in [
        "select a.id from a x left join b on x.k=b.k",
        "select x.id from a x left join b y on a.k=y.k",
        "select x.id from a x left join b y on x.k=y.k where b.id is null",
    ] {
        rejected(s.prepare(sql), "UNKNOWN_NAME");
    }
}

#[test]
fn grammar_still_requires_two_distinct_tables_and_one_qualified_equality() {
    let (_, mut s) = fixture();
    let id = s
        .prepare("select a.id from a left join b on a.k=b.k order by a.id")
        .unwrap();
    let cursor = s.execute(id, &[]).unwrap();
    assert!(s.fetch(cursor, 3).unwrap() == [vec![Value::Number(0)], vec![Value::Number(1)]]);
    for term in ["c.id", "a.missing", "a.id desc,b.missing"] {
        let sql = format!("select a.id from a left join b on a.k=b.k order by {term}");
        rejected(s.prepare(&sql), "UNKNOWN_NAME");
    }
    for join in [
        "left",
        "left outer",
        "outer join",
        "right join",
        "full outer join",
        "outer left join",
        "left inner join",
        "inner left join",
        "left outer outer join",
    ] {
        let sql = format!("select a.id from a {join} b on a.k=b.k");
        rejected(s.prepare(&sql), "SYNTAX");
    }
    for sql in [
        "select * from a left join b on a.k=b.k",
        "select id from a left outer join b on a.k=b.k",
        "select a.id from a left join a on a.k=a.id",
        "select a.id from a left join b",
        "select a.id from a left outer join b using(k)",
        "select a.id from a left join b on a.k=k",
        "select a.id from a left join b on b.k=b.id",
        "select a.id from a left join b on a.k=:v",
        "select a.id from a left outer join b on b.k<>a.k",
        "select a.id from a left join b on a.k=b.k and a.id=b.id",
        "select a.id from a left join b on a.k=b.k where a.id=1",
        "select a.id from a left join b on a.k=b.k order by id",
        "select a.id from a left join b on a.k=b.k order by a.id,b.id,a.k",
        "select a.id from a left join b on a.k=b.k order by a.id,",
        "select a.id from a left join b on a.k=b.k order by 1",
        "select a.id from a left join b on a.k=b.k order by a.id nulls first",
        "select a.id from a left join b on a.k=b.k join a on a.id=b.id",
    ] {
        rejected(s.prepare(sql), "SYNTAX");
    }
    s.execute_ddl("create table c(x number(5,2),y number(6,3),d date)")
        .unwrap();
    s.execute_ddl("create table e(x number(6,2))").unwrap();
    for key in ["c.y=e.x", "e.x=c.d"] {
        let sql = format!("select c.x from c left outer join e on {key}");
        rejected(s.prepare(&sql), "TYPE_MISMATCH");
    }
    rejected(
        s.prepare("select a.id from a left join c on c.x=a.k"),
        "TYPE_MISMATCH",
    );
    rejected(
        s.prepare("select a.id from a left join b on b.x=a.k"),
        "UNKNOWN_NAME",
    );
}
