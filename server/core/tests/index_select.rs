//! Сравниваем пути доступа к одному SQL и одному набору видимых строк.
use altora_core::{
    AccessPath::{IndexRange, TableScan},
    Checkpoint, Counters, CursorId, Database, Execution, Instance, Operation, Privilege, Session,
    Value::{self, Null, Number, Text},
};

const CREATE: &str = "create table t (id number primary key, v number)";
const INSERT: &str = "insert into t values (:id, :v)";
const QUERY: &str = "select id from t where v >= :n order by id";

fn populate(s: &mut Session) {
    s.execute_ddl(CREATE).unwrap();
    for (id, value) in [
        (1, Number(10)),
        (5, Number(30)),
        (3, Number(20)),
        (4, Null),
        (2, Number(20)),
    ] {
        s.execute_insert(INSERT, &[Number(id), value]).unwrap();
    }
}

fn fetch(s: &mut Session, cursor: CursorId) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
    loop {
        let batch = s.fetch(cursor, 2).unwrap();
        if batch.is_empty() {
            return rows;
        }
        rows.extend(batch);
    }
}

#[track_caller]
fn compare(s: &mut Session, sql: &str, binds: &[i64], total: usize, ids: &[i64]) {
    let stmt = s.prepare_additional(sql).unwrap();
    let expected: Vec<_> = ids.iter().map(|&id| vec![Number(id)]).collect();
    let count = ids.len();
    let indexed = Operation::IndexRange {
        table: "ALTORA.T".into(),
        column: "V".into(),
    };
    for path in [TableScan, IndexRange] {
        let explain = s.explain_with_access(sql, path).unwrap();
        let (cursor, report) = s.analyze_with_access(stmt, binds, path).unwrap();
        let (source, reads) = if path == TableScan {
            (Operation::TableScan("ALTORA.T".into()), total)
        } else {
            let mut auto = s.explain(sql).unwrap();
            let decision = auto[0].access.as_mut().unwrap();
            assert_eq!(decision.reason, altora_core::AccessReason::NoStatistics);
            decision.reason = altora_core::AccessReason::Forced;
            assert_eq!(auto, explain);
            (indexed.clone(), count)
        };
        let mut operations = vec![source, Operation::Filter];
        if sql.contains("order by") {
            operations.push(Operation::Sort);
        }
        operations.push(Operation::Project);
        assert_eq!(explain.len(), operations.len());
        assert_eq!(report.len(), operations.len());
        for (i, op) in operations.into_iter().enumerate() {
            let estimated = if i == 0 && path == TableScan {
                total
            } else {
                total.div_ceil(2)
            };
            assert_eq!(explain[i].operation, op);
            assert_eq!(explain[i].estimated_rows, estimated);
            assert_eq!(explain[i].actual, None);
            assert_eq!(report[i].operation, op);
            assert_eq!(report[i].estimated_rows, estimated);
            assert_eq!(
                report[i].actual,
                Some(Counters {
                    starts: 1,
                    rows: if i == 0 { reads } else { count },
                    reads: if i <= 1 { reads } else { count },
                })
            );
        }
        assert_eq!(fetch(s, cursor), expected);
    }
    let (cursor, plan) = s.analyze(stmt, binds).unwrap();
    assert_eq!(plan[0].operation, indexed);
    assert_eq!(fetch(s, cursor), expected);
    let cursor = s.execute(stmt, binds).unwrap();
    assert_eq!(fetch(s, cursor), expected);
    assert!(s.release_stmt(stmt));
}

#[test]
fn numeric_bounds_duplicates_empty_ranges_and_fallback() {
    let mut s = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    populate(&mut s);
    for (op, ids) in [
        ("=", &[3, 2][..]),
        ("<", &[1]),
        ("<=", &[1, 3, 2]),
        (">", &[5]),
        (">=", &[5, 3, 2]),
    ] {
        compare(
            &mut s,
            &format!("select id from t where v {op} :n + 1"),
            &[19],
            5,
            ids,
        );
    }
    compare(&mut s, QUERY, &[i64::MAX], 5, &[]);
    compare(&mut s, QUERY, &[i64::MIN], 5, &[1, 2, 3, 5]);
    compare(
        &mut s,
        "select id from t where v >= 10 order by v desc",
        &[],
        5,
        &[5, 3, 2, 1],
    );
    for sql in [
        "select id from t",
        "select id from t where id = 2",
        "select id from t where v <> 10",
        "select id from t where v != 10",
    ] {
        assert_eq!(
            s.explain(sql).unwrap()[0].operation,
            Operation::TableScan("ALTORA.T".into())
        );
        assert_eq!(
            s.explain_with_access(sql, IndexRange).unwrap_err().code(),
            "NO_INDEX_RANGE"
        );
        let stmt = s.prepare(sql).unwrap();
        let (old, plan) = s.analyze(stmt, &[]).unwrap();
        assert_eq!(plan[0].actual.unwrap().reads, 5);
        assert_eq!(
            s.analyze_with_access(stmt, &[], IndexRange)
                .unwrap_err()
                .code(),
            "NO_INDEX_RANGE"
        );
        assert_eq!(s.fetch(old, 1).unwrap_err().code(), "NO_CURSOR");
    }
    let sql = "select 1 from dual";
    assert_eq!(
        s.explain_with_access(sql, TableScan).unwrap_err().code(),
        "NO_TABLE_ACCESS"
    );
    let stmt = s.prepare(sql).unwrap();
    assert_eq!(
        s.analyze_with_access(stmt, &[], IndexRange)
            .unwrap_err()
            .code(),
        "NO_TABLE_ACCESS"
    );
}

#[test]
fn text_null_and_stable_order_on_a_column_outside_projection() {
    let mut s = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table t (v varchar2(8), id number primary key, g number)")
        .unwrap();
    for (id, label, group) in [
        (1, "猫", Number(1)),
        (2, "ёж", Null),
        (3, "a", Number(1)),
        (4, "", Null),
        (5, "ёж", Number(1)),
    ] {
        s.execute_insert(
            "insert into t values (:v, :id, :g)",
            &[Text(label.into()), Number(id), group],
        )
        .unwrap();
    }
    for (predicate, ids) in [
        ("= ''", &[][..]),
        ("< ''", &[]),
        (">= ''", &[]),
        ("= 'ёж'", &[2, 5]),
        ("< 'ёж'", &[3]),
        (">= 'ёж'", &[1, 2, 5]),
        ("> 'ёжики'", &[1]),
        (">= 'a' order by g asc", &[1, 3, 5, 2]),
        (">= 'a' order by g desc", &[2, 1, 3, 5]),
    ] {
        compare(
            &mut s,
            &format!("select id from t where v {predicate}"),
            &[],
            5,
            ids,
        );
    }
}

fn change(s: &mut Session, sql: &str) {
    let stmt = s.prepare_dml(sql).unwrap();
    assert_eq!(s.execute_dml(&stmt, &[]), Ok(1));
}

#[test]
fn own_changes_rollback_old_cursors_and_two_reopens() {
    let dir = std::env::temp_dir().join(format!(
        "altora-index-sql-{:016x}",
        getrandom::u64().unwrap()
    ));
    let db = Instance::new(Database::create(&dir).unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    populate(&mut a);
    let check = |s: &mut Session, total, ids: &[i64]| compare(s, QUERY, &[20], total, ids);
    check(&mut a, 5, &[2, 3, 5]);
    let stmt = b.prepare(QUERY).unwrap();
    let old = b.execute(stmt, &[20]).unwrap();
    assert_eq!(b.fetch(old, 1).unwrap(), [[Number(2)]]);
    a.enable_transactions();
    change(&mut a, "update t set v=10 where id=3");
    check(&mut a, 5, &[2, 5]);
    change(&mut a, "delete from t where id=5");
    check(&mut a, 4, &[2]);
    a.savepoint("keep").unwrap();
    a.execute_insert(INSERT, &[Number(6), Number(20)]).unwrap();
    check(&mut a, 5, &[2, 6]);
    assert_eq!(
        a.execute_insert(INSERT, &[Number(6), Number(30)])
            .unwrap_err()
            .code(),
        "DUPLICATE_KEY"
    );
    change(&mut a, "update t set v=30 where id=4");
    check(&mut a, 5, &[2, 4, 6]);
    check(&mut b, 5, &[2, 3, 5]);
    a.rollback_to("keep").unwrap();
    check(&mut a, 4, &[2]);
    let own = a.prepare(QUERY).unwrap();
    let before_undo = a.execute(own, &[20]).unwrap();
    a.rollback().unwrap();
    check(&mut a, 5, &[2, 3, 5]);
    assert_eq!(fetch(&mut a, before_undo), [[Number(2)]]);
    change(&mut a, "update t set v=10 where id=3");
    change(&mut a, "delete from t where id=5");
    a.execute_insert(INSERT, &[Number(6), Number(20)]).unwrap();
    a.commit().unwrap();
    assert_eq!(fetch(&mut b, old), [[Number(3)], [Number(5)]]);
    check(&mut b, 5, &[2, 6]);
    a.execute_insert(INSERT, &[Number(7), Number(20)]).unwrap();
    drop((a, b, db));
    for _ in 0..2 {
        let db = Instance::new(Database::open(&dir).unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        check(&mut s, 5, &[2, 6]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn authorizes_before_evaluating_bounds_and_rechecks_table_identity() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    populate(&mut a);
    db.create_principal("guest").unwrap();
    let mut b = db.open_session_as("guest").unwrap();
    let t = a.table("t").unwrap();
    a.grant(&t, "guest", &[Privilege::Select]).unwrap();
    b.collect_stats(&t).unwrap();
    let sql = "select id from altora.t where v = 20 / :n";
    let stmt = b.prepare(sql).unwrap();
    assert!(b.explain(sql).is_ok());
    assert_eq!(
        b.execute(stmt, &[0]).unwrap_err().code(),
        "DIVISION_BY_ZERO"
    );
    let old = b.execute(stmt, &[1]).unwrap();
    a.revoke(&t, "guest", &[Privilege::Select]).unwrap();
    assert_eq!(b.collect_stats(&t).unwrap_err().code(), "ACCESS_DENIED");
    assert_eq!(b.explain(sql).unwrap_err().code(), "NO_TABLE");
    assert_eq!(fetch(&mut b, old), [[Number(3)], [Number(2)]]);
    for access in [TableScan, IndexRange] {
        assert_eq!(
            b.analyze_with_access(stmt, &[0], access)
                .unwrap_err()
                .code(),
            "ACCESS_DENIED"
        );
    }
    a.execute_ddl("drop table t").unwrap();
    populate(&mut a);
    assert_eq!(b.collect_stats(&t).unwrap_err().code(), "STALE_TABLE");
    assert_eq!(
        a.explain("select id from t where v=20").unwrap()[0]
            .access
            .unwrap()
            .reason,
        altora_core::AccessReason::NoStatistics
    );
    assert_eq!(b.execute(stmt, &[0]).unwrap_err().code(), "STALE_TABLE");
}

#[test]
fn narrow_probe_skips_full_pin_and_wide_range_is_cancellable() {
    let mut s = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl(CREATE).unwrap();
    for i in 0..1031 {
        s.execute_insert(INSERT, &[Number(i), Number((i * 31) % 1031)])
            .unwrap();
    }
    let stmt = s.prepare("select id from t where v >= :n").unwrap();
    let stop = |point| matches!(point, Checkpoint::Pin | Checkpoint::Scan);
    let one = s
        .execute_with(stmt, &[1030], &Execution::new(&stop, &|| false))
        .unwrap();
    assert_eq!(fetch(&mut s, one).len(), 1);
    for target in [
        Checkpoint::Pin,
        Checkpoint::Sort,
        Checkpoint::Merge,
        Checkpoint::Scan,
        Checkpoint::Publish,
    ] {
        let stop = |point| point == target;
        assert_eq!(
            s.execute_prepared_with(stmt, &[Number(0)], &Execution::new(&stop, &|| false))
                .unwrap_err()
                .code(),
            "CANCELLED"
        );
        assert_eq!(s.current_cursor(stmt), None);
    }
    let all = s.execute(stmt, &[0]).unwrap();
    let rows = fetch(&mut s, all);
    assert_eq!(rows.len(), 1031);
    assert!(rows
        .iter()
        .enumerate()
        .all(|(i, r)| r == &[Number(i as i64)]));
}

#[test]
fn amount_index_orders_negative_coefficients_and_duplicates() {
    compare_exact(
        "number(38,2)",
        "cast(-184467440737095516.17 as number(38,2))",
        "cast(-0.01 as number(4,2))",
        "cast(0 as number(2,2))",
    );
}

#[test]
fn date_index_orders_seconds_across_leap_day_midnight() {
    compare_exact(
        "date",
        "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')",
        "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
        "to_date('2024-03-01 00:00:01','YYYY-MM-DD HH24:MI:SS')",
    );
}

fn compare_exact(ty: &str, low: &str, mid: &str, high: &str) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(&format!(
        "create table t (id number primary key, v {ty}, tail number)"
    ))
    .unwrap();
    for (id, key) in [
        (4, mid),
        (1, "null"),
        (3, high),
        (2, mid),
        (6, low),
        (5, "null"),
    ] {
        a.execute_insert(&format!("insert into t values ({id},{key},1)"), &[])
            .unwrap();
    }

    // У строк с одинаковыми ключами сохраняется порядок вставки.
    for (predicate, ids) in [
        (format!("= {mid}"), &[4, 2][..]),
        (format!("< {mid}"), &[6]),
        (format!("<= {mid} order by v"), &[6, 4, 2]),
        (format!("> {mid}"), &[3]),
        (format!(">= {mid}"), &[4, 3, 2]),
        (format!(">= {low} order by v desc"), &[3, 4, 2, 6]),
        (format!("< {low}"), &[]),
        ("= null".into(), &[]),
    ] {
        compare(
            &mut a,
            &format!("select id from t where v {predicate}"),
            &[],
            6,
            ids,
        );
    }
    for (order, ids) in [("asc", [6, 4, 2, 3, 1, 5]), ("desc", [1, 5, 3, 4, 2, 6])] {
        let stmt = a
            .prepare(&format!("select id from t order by v {order}"))
            .unwrap();
        let cursor = a.execute(stmt, &[]).unwrap();
        assert_eq!(fetch(&mut a, cursor), ids.map(|id| [Number(id)]));
    }
    assert_eq!(
        a.explain_with_access("select id from t where tail=1", IndexRange)
            .unwrap_err()
            .code(),
        "NO_INDEX_RANGE"
    );

    let query = format!("select id from t where v = {mid}");
    let check = |s: &mut Session, ids: &[i64]| compare(s, &query, &[], 6, ids);
    a.enable_transactions();
    change(&mut a, &format!("update t set v={mid} where id=6"));
    a.savepoint("moved").unwrap();
    change(&mut a, "update t set v=null where id=4");
    change(&mut a, &format!("update t set v={mid} where id=1"));
    check(&mut a, &[1, 2, 6]);
    check(&mut b, &[4, 2]);
    a.rollback_to("moved").unwrap();
    check(&mut a, &[4, 2, 6]);
    a.rollback().unwrap();
    check(&mut a, &[4, 2]);

    // При шести строках цена равенства 3 + 2K. Для одного совпадения
    // выбирается индекс, для двух — полный обход.
    let table = a.table("t").unwrap();
    let stats = a.collect_stats(&table).unwrap();
    assert_eq!((stats.rows, stats.distinct, stats.nulls), (6, 3, 2));
    let stmt = b.prepare(&query).unwrap();
    let (cursor, plan) = b.analyze(stmt, &[]).unwrap();
    assert!(matches!(plan[0].operation, Operation::TableScan(_)));
    assert_eq!(plan[0].access.unwrap().candidates, 2);
    assert_eq!(fetch(&mut b, cursor), [[Number(4)], [Number(2)]]);
    change(&mut a, &format!("update t set v={high} where id=4"));
    a.commit().unwrap();
    check(&mut a, &[2]);
    a.collect_stats(&table).unwrap();
    let (cursor, plan) = b.analyze(stmt, &[]).unwrap();
    assert!(matches!(plan[0].operation, Operation::IndexRange { .. }));
    assert_eq!(plan[0].access.unwrap().candidates, 1);
    assert_eq!(plan[0].actual.unwrap().reads, 1);
    assert_eq!(fetch(&mut b, cursor), [[Number(2)]]);
}
