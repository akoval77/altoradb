//! Диапазон читаем только через публичный API, эталон — полный снимок.
use altora_core::{Database, Instance, Privilege, RowSnapshot, Session, Table, Value, Value::*};
use std::{
    env, fs,
    ops::{Bound::*, RangeBounds},
};

const CREATE: &str = "create table t (id number primary key, v number)";
const INSERT: &str = "insert into t values (:id, :v)";

fn compare(s: &Session, table: &Table, column: usize, points: &[Value]) {
    let all = s.row_snapshot(table).unwrap();
    let mut bounds = vec![Unbounded];
    for point in points {
        bounds.extend([Included(point), Excluded(point)]);
    }
    for &lower in &bounds {
        for &upper in &bounds {
            let range = (lower, upper);
            let expected = all.scan().filter(|row| {
                row[column] != Null && RangeBounds::<Value>::contains(&range, &row[column])
            });
            let actual = s.index_range(table, column, lower, upper).unwrap();
            assert!(actual.scan().eq(expected), "{range:?}");
        }
    }
}

fn numbers(s: &Session, t: &Table) {
    compare(s, t, 1, &[i64::MIN, 10, 15, 20, 30, i64::MAX].map(Number));
}

fn ids(snapshot: &RowSnapshot) -> Vec<Value> {
    snapshot.scan().map(|row| row[0].clone()).collect()
}

fn at_least_twenty(s: &Session, t: &Table) -> RowSnapshot {
    s.index_range(t, 1, Included(&Number(20)), Unbounded)
        .unwrap()
}

fn change(s: &mut Session, sql: &str) {
    let plan = s.prepare_dml(sql).unwrap();
    assert_eq!(s.execute_dml(&plan, &[]), Ok(1));
}

#[test]
fn ranges_follow_auto_manual_undo_and_commit_while_snapshots_hold_their_versions() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let b = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    let t = a.table("t").unwrap();
    numbers(&b, &t);
    for (id, value) in [
        (1, Number(10)),
        (2, Number(20)),
        (3, Number(20)),
        (4, Null),
        (5, Number(30)),
        (6, Number(i64::MAX)),
        (7, Number(i64::MIN)),
        (8, Number(10)),
    ] {
        a.execute_insert(INSERT, &[Number(id), value]).unwrap();
        numbers(&b, &t);
    }
    change(&mut a, "update t set v=null where id=6");
    numbers(&b, &t);
    change(&mut a, "delete from t where id=8");
    numbers(&b, &t);

    let old = at_least_twenty(&b, &t);
    let mut reader = old.scan();
    assert_eq!(reader.next().unwrap(), [Number(2), Number(20)]);
    a.enable_transactions();
    let both = |a: &Session| {
        numbers(a, &t);
        numbers(&b, &t);
        assert_eq!(
            ids(&at_least_twenty(&b, &t)),
            [Number(2), Number(3), Number(5)]
        );
    };
    change(&mut a, "update t set v=10 where id=3");
    both(&a);
    change(&mut a, "delete from t where id=5");
    both(&a);
    a.savepoint("keep").unwrap();
    change(&mut a, "delete from t where id=2");
    both(&a);
    change(&mut a, "update t set v=20 where id=4");
    both(&a);
    a.execute_insert(INSERT, &[Number(9), Number(20)]).unwrap();
    both(&a);
    assert_eq!(
        a.execute_insert(INSERT, &[Number(1), Number(30)])
            .unwrap_err()
            .code(),
        "DUPLICATE_KEY"
    );
    both(&a);
    let own = at_least_twenty(&a, &t);
    a.rollback_to("keep").unwrap();
    assert_eq!(ids(&own), [Number(4), Number(9)]);
    both(&a);
    a.commit().unwrap();
    assert_eq!(reader.next().unwrap(), [Number(3), Number(20)]);
    assert_eq!(reader.next().unwrap(), [Number(5), Number(30)]);
    assert_eq!(reader.next(), None);
    numbers(&b, &t);
    assert_eq!(ids(&at_least_twenty(&b, &t)), [Number(2)]);
    change(&mut a, "update t set v=null where id=2");
    let own = at_least_twenty(&a, &t);
    numbers(&a, &t);
    a.rollback().unwrap();
    assert_eq!(own.scan().len(), 0);
    numbers(&a, &t);
    assert_eq!(ids(&at_least_twenty(&a, &t)), [Number(2)]);
}

#[test]
fn first_non_key_column_only_and_sql_null_semantics() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (v varchar2(8), id number primary key, n number)")
        .unwrap();
    let t = s.table("t").unwrap();
    for (id, text) in ["猫", "ёж", "a", "ёжик", "", "ёж"].into_iter().enumerate() {
        s.execute_insert(
            "insert into t values (:v,:id,1)",
            &[Text(text.into()), Number(id as i64)],
        )
        .unwrap();
    }
    compare(
        &s,
        &t,
        0,
        &["a", "z", "е", "ёж", "ёжик", "ёжики", "猫"].map(|v| Text(v.into())),
    );
    for col in [1, 2, usize::MAX] {
        assert_eq!(
            s.index_range(&t, col, Unbounded, Unbounded)
                .unwrap_err()
                .code(),
            "NO_SECONDARY_INDEX"
        );
    }
    assert_eq!(
        s.index_range(&t, 0, Unbounded, Included(&Number(1)))
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
    for null in [Null, Text(String::new())] {
        assert_eq!(
            s.index_range(&t, 0, Included(&null), Unbounded)
                .unwrap()
                .scan()
                .len(),
            0
        );
        assert_eq!(
            s.index_range(&t, 0, Unbounded, Excluded(&null))
                .unwrap()
                .scan()
                .len(),
            0
        );
    }
    s.execute_ddl("create table u (id number primary key)")
        .unwrap();
    assert_eq!(
        s.index_range(&s.table("u").unwrap(), 0, Unbounded, Unbounded)
            .unwrap_err()
            .code(),
        "NO_SECONDARY_INDEX"
    );
}

#[test]
fn range_checks_select_and_table_binding_before_access() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("beta").unwrap();
    let mut a = db.open_session().unwrap();
    let b = db.open_session_as("beta").unwrap();
    a.execute_ddl(CREATE).unwrap();
    let t = a.table("t").unwrap();
    a.execute_insert(INSERT, &[Number(1), Number(20)]).unwrap();
    a.grant(&t, "beta", &[Privilege::Select]).unwrap();
    let saved = at_least_twenty(&b, &t);
    a.revoke(&t, "beta", &[Privilege::Select]).unwrap();
    for col in [0, 1] {
        assert_eq!(
            b.index_range(&t, col, Unbounded, Unbounded)
                .unwrap_err()
                .code(),
            "ACCESS_DENIED"
        );
    }
    a.execute_ddl("drop table t").unwrap();
    a.execute_ddl(CREATE).unwrap();
    assert_eq!(
        a.index_range(&t, 1, Unbounded, Unbounded)
            .unwrap_err()
            .code(),
        "STALE_TABLE"
    );
    assert_eq!(ids(&saved), [Number(1)]);
    assert!(ids(&at_least_twenty(&a, &a.table("t").unwrap())).is_empty());
}

#[test]
fn reopen_twice_ignores_a_torn_tail_then_rebuilds_for_a_recreated_table() {
    let dir = env::temp_dir().join(format!("altora-range-{:016x}", getrandom::u64().unwrap()));
    let wal = dir.join("altora.wal");
    let db = Instance::new(Database::create(&dir).unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    for (id, value) in [(1, 10), (2, 20), (3, 20), (4, 20)] {
        a.execute_insert(INSERT, &[Number(id), Number(value)])
            .unwrap();
    }
    a.enable_transactions();
    change(&mut a, "update t set v=20 where id=1");
    change(&mut a, "delete from t where id=3");
    change(&mut a, "update t set v=null where id=4");
    a.commit().unwrap();
    let prefix = fs::read(&wal).unwrap();
    a.execute_insert(INSERT, &[Number(5), Number(20)]).unwrap();
    a.commit().unwrap();
    drop((a, db));
    let mut bytes = fs::read(&wal).unwrap();
    assert!(bytes.starts_with(&prefix) && bytes.len() > prefix.len() + 1);
    bytes.pop();
    fs::write(&wal, bytes).unwrap();
    let reopen = || {
        Instance::new(Database::open(&dir).unwrap())
            .unwrap()
            .open_session()
            .unwrap()
    };
    for _ in 0..2 {
        let s = reopen();
        let t = s.table("t").unwrap();
        numbers(&s, &t);
        assert_eq!(ids(&at_least_twenty(&s, &t)), [Number(1), Number(2)]);
        assert_eq!(fs::read(&wal).unwrap(), prefix);
    }
    let mut s = reopen();
    s.execute_insert(INSERT, &[Number(5), Number(20)]).unwrap();
    numbers(&s, &s.table("t").unwrap());
    s.execute_ddl("drop table t").unwrap();
    s.execute_ddl("create table t (v number)").unwrap();
    for _ in 0..2 {
        s.execute_insert("insert into t values (20)", &[]).unwrap();
    }
    drop(s);
    let s = reopen();
    let t = s.table("t").unwrap();
    compare(&s, &t, 0, &[Number(20)]);
    assert_eq!(
        s.index_range(&t, 0, Unbounded, Unbounded)
            .unwrap()
            .scan()
            .len(),
        2
    );
    drop(s);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn date_bounds_are_self_contained_but_bare_coefficients_have_no_scale() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table times (d date)").unwrap();
    let times = s.table("times").unwrap();
    let dates = ["2024-02-29 23:59:59", "2024-03-01 00:00:00"];
    let mask = "YYYY-MM-DD HH24:MI:SS";
    for date in dates {
        s.execute_insert(
            &format!("insert into times values (to_date('{date}','{mask}'))"),
            &[],
        )
        .unwrap();
    }
    compare(
        &s,
        &times,
        0,
        &dates.map(|d| Date(altora_core::Date::parse(d, mask).unwrap())),
    );

    s.execute_ddl("create table amounts (v number(5,2))")
        .unwrap();
    s.execute_insert(
        "insert into amounts values (cast(1.20 as number(5,2)))",
        &[],
    )
    .unwrap();
    let table = s.table("amounts").unwrap();
    assert_eq!(
        s.index_range(&table, 0, Unbounded, Unbounded)
            .unwrap()
            .scan()
            .len(),
        1
    );
    let raw = Decimal(
        altora_core::DecimalType::new(5, 1)
            .unwrap()
            .coefficient(120)
            .unwrap(),
    );
    for (lower, upper) in [(Included(&raw), Unbounded), (Unbounded, Excluded(&raw))] {
        assert_eq!(
            s.index_range(&table, 0, lower, upper).unwrap_err().code(),
            "TYPE_MISMATCH"
        );
    }
}
