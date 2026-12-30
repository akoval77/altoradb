use altora_core::{
    AccessPath::*,
    AccessReason::*,
    Checkpoint, Database, Execution, Instance, Operation, Session, TableStats,
    Value::{self, Null, Number, Text},
};

const CREATE: &str = "create table t (id number primary key, v number)";
const QUERY: &str = "select id from t where v = 1";

fn insert(s: &mut Session, id: i64, value: Value) {
    s.execute_insert("insert into t values (:id, :v)", &[Number(id), value])
        .unwrap();
}

fn change(s: &mut Session, sql: &str) {
    let dml = s.prepare_dml(sql).unwrap();
    assert_eq!(s.execute_dml(&dml, &[]), Ok(1));
}

#[test]
fn estimates_ranges_before_execution_even_with_forced_scan() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(CREATE).unwrap();
    let t = s.table("t").unwrap();
    for (i, v) in [
        Null,
        Number(i64::MIN),
        Number(0),
        Number(0),
        Number(i64::MAX),
    ]
    .into_iter()
    .enumerate()
    {
        insert(&mut s, i as i64, v);
    }
    assert_eq!(
        s.collect_stats(&t).unwrap(),
        TableStats {
            rows: 5,
            distinct: 3,
            nulls: 1
        }
    );
    for (op, value, k) in [
        ("=", 0, 2),
        ("=", 1, 0),
        ("<", 0, 1),
        ("<=", 0, 3),
        (">", 0, 1),
        (">=", 0, 3),
        (">", 1, 1),
        ("<=", -1, 1),
        ("<", i64::MIN, 0),
        (">=", i64::MIN, 4),
        ("<=", i64::MAX, 4),
        (">", i64::MAX, 0),
    ] {
        let sql = format!("select id from t where v {op} {value} order by id");
        let stmt = s.prepare(&sql).unwrap();
        for path in [Auto, TableScan, IndexRange] {
            let explain = s.explain_with_access(&sql, path).unwrap();
            assert!(explain.iter().all(|node| node.actual.is_none()));
            let decision = explain[0].access.unwrap();
            assert_eq!(decision.candidates, k);
            if op == ">=" && value == 0 {
                assert_eq!(decision.index_cost, 3 + 2 * 3 + 3 * 2);
            }
            // Равенство цен при пяти строках и одном совпадении проверяется ниже.
            assert_eq!(
                matches!(explain[0].operation, Operation::TableScan(_)),
                path == TableScan || (path == Auto && k > 0)
            );
            let (cursor, report) = s.analyze_with_access(stmt, &[], path).unwrap();
            assert_eq!(report[0].access, Some(decision));
            assert_eq!(report[0].operation, explain[0].operation);
            assert!(report[1..]
                .iter()
                .all(|node| node.estimated_rows == k && node.actual.unwrap().rows == k));
            assert_eq!(s.fetch(cursor, 10).unwrap().len(), k);
        }
    }
    let tie = s
        .explain("select id from t where v = -9223372036854775808")
        .unwrap();
    assert_eq!(tie[0].access.unwrap().index_cost, 5);
    assert!(matches!(tie[0].operation, Operation::TableScan(_)));
    for rhs in [":n", "1 / 0", ":n + 1"] {
        let sql = format!("select id from t where v = {rhs}");
        let plan = s.explain(&sql).unwrap();
        assert_eq!(plan[0].access.unwrap().reason, UnknownBound);
        assert_eq!(plan[0].estimated_rows, 3);
    }
    let expr = s.prepare("select id from t where v = :n + 1").unwrap();
    assert_eq!(s.analyze(expr, &[-1]).unwrap().1[1].estimated_rows, 2);
    for predicate in ["v <> 0", "id = 1"] {
        let sql = format!("select id from t where {predicate}");
        assert!(s.explain(&sql).unwrap()[0].access.is_none());
        assert_eq!(
            s.explain_with_access(&sql, IndexRange).unwrap_err().code(),
            "NO_INDEX_RANGE"
        );
    }
}

#[test]
fn empty_table_nulls_text_and_autocommit() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (id number primary key, v varchar2(8))")
        .unwrap();
    let t = s.table("t").unwrap();
    let sql = "select id from t where v >= 'а'";
    let check = |s: &Session, rows, distinct, nulls| {
        assert_eq!(
            s.collect_stats(&t).unwrap(),
            TableStats {
                rows,
                distinct,
                nulls
            }
        );
        assert_eq!(s.explain(sql).unwrap()[1].estimated_rows, rows - nulls);
    };
    check(&s, 0, 0, 0);
    insert(&mut s, 1, Null);
    check(&s, 1, 0, 1);
    insert(&mut s, 2, Text("ёж".into()));
    assert_eq!(
        s.explain(sql).unwrap()[0].access.unwrap().reason,
        NoStatistics
    );
    insert(&mut s, 3, Text("猫".into()));
    check(&s, 3, 2, 1);
    assert_eq!(
        s.explain("select id from t where v > 'ёж'").unwrap()[1].estimated_rows,
        1
    );
    assert_eq!(
        s.explain("select id from t where v < ''").unwrap()[1].estimated_rows,
        0
    );
    change(&mut s, "delete from t where id = 2");
    assert_eq!(
        s.explain(sql).unwrap()[0].access.unwrap().reason,
        NoStatistics
    );
    check(&s, 2, 1, 1);
    s.execute_ddl("create table u (id number primary key)")
        .unwrap();
    assert_eq!(
        s.collect_stats(&s.table("u").unwrap()).unwrap_err().code(),
        "NO_SECONDARY_INDEX"
    );
}

#[test]
fn statistics_belong_to_committed_rows_and_do_not_survive_reopen() {
    let dir = std::env::temp_dir().join(format!("altora-cost-{:016x}", getrandom::u64().unwrap()));
    let db = Instance::new(Database::create(&dir).unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    let t = a.table("t").unwrap();
    for i in 1..=6 {
        insert(&mut a, i, Number(1));
    }
    let decision = |s: &Session| s.explain(QUERY).unwrap()[0].access.unwrap();
    a.collect_stats(&t).unwrap();
    let plan = b.prepare(QUERY).unwrap();
    let old = b.execute(plan, &[]).unwrap();
    a.enable_transactions();
    a.savepoint("start_here").unwrap();
    let update = "update t set v=2 where id=1";
    change(&mut a, update);
    assert_eq!(decision(&a).reason, NoStatistics);
    assert_eq!(decision(&b).reason, Cost);
    assert_eq!(a.collect_stats(&t).unwrap_err().code(), "PENDING_CHANGES");
    assert_eq!(b.collect_stats(&t).unwrap().distinct, 1);
    a.rollback_to("start_here").unwrap();
    assert_eq!(decision(&a).reason, Cost);
    change(&mut a, update);
    a.rollback().unwrap();
    assert_eq!(decision(&a).reason, Cost);
    change(&mut a, update);
    a.commit().unwrap();
    assert_eq!(decision(&b).reason, NoStatistics);
    b.collect_stats(&t).unwrap();
    assert_eq!(decision(&a).candidates, 5);
    assert_eq!(b.fetch(old, 10).unwrap().len(), 6);
    change(&mut a, "delete from t where id=2");
    a.commit().unwrap();
    assert_eq!(decision(&b).reason, NoStatistics);
    a.collect_stats(&t).unwrap();
    assert_eq!(decision(&b).candidates, 4);
    drop((a, b, db));
    let db = Instance::new(Database::open(&dir).unwrap()).unwrap();
    let s = db.open_session().unwrap();
    assert_eq!(decision(&s).reason, NoStatistics);
    s.collect_stats(&s.table("t").unwrap()).unwrap();
    assert_eq!(decision(&s).candidates, 4);
    drop((s, db));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn execution_uses_bound_value_before_pinning_and_remains_cancellable() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(CREATE).unwrap();
    for id in 1..=512 {
        insert(&mut s, id, Number(if id == 1 { 2 } else { 1 }));
    }
    s.collect_stats(&s.table("t").unwrap()).unwrap();
    let plan = s.prepare("select id from t where v = :n").unwrap();
    let stop = |point| point == Checkpoint::Pin;
    let execution = Execution::new(&stop, &|| false);
    let first = s.execute_with(plan, &[2], &execution).unwrap();
    assert_eq!(s.fetch(first, 10).unwrap(), [[Number(1)]]);
    assert_eq!(
        s.execute_with(plan, &[1], &execution).unwrap_err().code(),
        "CANCELLED"
    );
    assert_eq!(s.current_cursor(plan), None);
}

#[test]
fn forced_path_is_validated_before_binding_or_arithmetic() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(CREATE).unwrap();
    for predicate in ["v <> 1 / :n", "id = 1 / :n"] {
        let stmt = s
            .prepare(&format!("select id from t where {predicate}"))
            .unwrap();
        assert_eq!(
            s.explain_with_access(&format!("select id from t where {predicate}"), IndexRange)
                .unwrap_err()
                .code(),
            "NO_INDEX_RANGE"
        );
        for args in [&[0][..], &[], &[1]] {
            assert_eq!(
                s.analyze_with_access(stmt, args, IndexRange)
                    .unwrap_err()
                    .code(),
                "NO_INDEX_RANGE"
            );
        }
        assert_eq!(
            s.analyze_with_access(stmt, &[0], Auto).unwrap_err().code(),
            "DIVISION_BY_ZERO"
        );
        assert_eq!(
            s.analyze_with_access(stmt, &[], TableScan)
                .unwrap_err()
                .code(),
            "BIND_COUNT"
        );
    }
}
