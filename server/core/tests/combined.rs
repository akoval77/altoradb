use altora_core::{
    Checkpoint, Database, Date, DecimalInput, Execution, Instance, Outcome, Parameter,
    PredicateOptions, Privilege, ResultValue,
    ResultValue::{Decimal, Null, Number},
    Session, StatementId, Value,
};

const CREATE: &str = "create table t (id number primary key, amount number(5,2), stamp date)";
const BOTH: PredicateOptions = PredicateOptions {
    date: true,
    number: true,
};
const PAIR: &str = "stamp<=:d and amount>=:v";
const TOTAL: &str = "select count(*),sum(amount) from t where stamp<=:d and amount>=:v";

fn db() -> std::sync::Arc<Instance> {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    db.open_session().unwrap().execute_ddl(CREATE).unwrap();
    db
}

fn date(second: u8) -> Parameter {
    Parameter::Value(Value::Date(Date::new(2028, 2, 29, 0, 0, second).unwrap()))
}

fn decimal(n: i128, scale: i32) -> Parameter {
    Parameter::Decimal(DecimalInput::new(n, scale).unwrap())
}

fn prepare(s: &mut Session, sql: &str) -> StatementId {
    s.prepare_with_predicates(sql, BOTH).unwrap().0
}

fn execute(s: &mut Session, id: StatementId, args: &[Parameter]) -> Vec<Vec<ResultValue>> {
    let Outcome::Cursor(c) = s.execute_parameters(id, args).unwrap() else {
        panic!()
    };
    let rows = s.fetch_result(c, 32).unwrap();
    assert!(s.fetch_result(c, 1).unwrap().is_empty());
    rows
}

fn insert(s: &mut Session, id: StatementId, key: i64, amount: Option<i128>, stamp: Option<u8>) {
    let null = || Parameter::Value(Value::Null);
    let args = [
        Parameter::Value(Value::Number(key)),
        amount.map_or_else(null, |n| decimal(n, 2)),
        stamp.map_or_else(null, date),
    ];
    assert_eq!(s.execute_parameters(id, &args), Ok(Outcome::Affected(1)));
}

#[test]
fn both_orders_rebind_against_an_independent_integer_reference() {
    let db = db();
    let mut s = db.open_session().unwrap();
    let add = prepare(&mut s, "insert into t values (:k,:a,:s)");
    let rows = [
        (3, Some(101), Some(10)),
        (5, Some(99), Some(9)),
        (1, Some(100), Some(10)),
        (6, None, Some(1)),
        (7, Some(102), None),
        (2, Some(200), Some(11)),
        (4, Some(-1), Some(10)),
    ];
    for (k, a, d) in rows {
        insert(&mut s, add, k, a, d);
    }
    for reversed in [false, true] {
        let clause = if reversed {
            "amount >= :v AnD stamp <= :d"
        } else {
            PAIR
        };
        let plan = |s: &mut Session, projection: &str, order: &str| {
            prepare(
                s,
                &format!("select {projection} from t where {clause}{order}"),
            )
        };
        let list = plan(&mut s, "id", " order by id desc");
        let total = plan(&mut s, "count(*),sum(amount)", "");
        let sum = plan(&mut s, "sum(amount)", "");
        let count = plan(&mut s, "count(*)", "");
        for stmt in [list, total, sum, count] {
            assert_eq!(
                s.describe_result(stmt).unwrap().params,
                if reversed { ["V", "D"] } else { ["D", "V"] }
            );
        }
        for second in [9, 10, 11] {
            for threshold in [-11, -9, 991, 1000, 1001, 2010] {
                let mut expected = vec![];
                let mut amount = 0;
                for (k, a, d) in rows {
                    if let (Some(n), Some(t)) = (a, d) {
                        if n * 10 >= threshold && t <= second {
                            expected.push(k);
                            amount += n;
                        }
                    }
                }
                expected.sort_unstable_by(|a, b| b.cmp(a));
                let mut args = [date(second), decimal(threshold, 3)];
                if reversed {
                    args.reverse();
                }
                let n = Number(expected.len() as i64);
                let value = if expected.is_empty() {
                    Null
                } else {
                    Decimal(amount)
                };
                assert!(
                    execute(&mut s, list, &args)
                        == expected
                            .into_iter()
                            .map(|k| vec![Number(k)])
                            .collect::<Vec<_>>()
                );
                assert_eq!(execute(&mut s, total, &args), [[n.clone(), value.clone()]]);
                assert_eq!(execute(&mut s, count, &args), [[n]]);
                assert_eq!(execute(&mut s, sum, &args), [[value]]);
            }
        }
    }
}

#[test]
fn both_extensions_required_and_both_inputs_checked_before_scan() {
    let db = db();
    let mut s = db.open_session().unwrap();
    for (date, number) in [(false, false), (true, false), (false, true)] {
        assert!(s
            .prepare_with_predicates(TOTAL, PredicateOptions { date, number })
            .is_err());
    }
    for suffix in [
        "stamp=:d and amount=:D",
        "stamp=:d or amount=:a",
        "stamp=:d and stamp=:e",
        "amount=:x and id=:k",
        "stamp=:d and amount=:v and id=:k",
        "stamp=:d and",
    ] {
        assert!(s
            .prepare_with_predicates(&format!("select id from t where {suffix}"), BOTH)
            .is_err());
    }
    let stmt = prepare(&mut s, TOTAL);
    let null = || Parameter::Value(Value::Null);
    for args in [[null(), date(0)], [decimal(0, 0), null()]] {
        assert_eq!(
            s.execute_parameters(stmt, &args).unwrap_err().code(),
            "TYPE_MISMATCH"
        );
    }
    assert_eq!(
        s.execute_parameters(stmt, &[date(0)]).unwrap_err().code(),
        "BIND_COUNT"
    );
    let add = prepare(&mut s, "insert into t values (:k,:a,:s)");
    insert(&mut s, add, 1, Some(100), Some(5));
    for args in [[null(), decimal(1, 0)], [date(5), null()]] {
        assert_eq!(execute(&mut s, stmt, &args), [[Number(0), Null]]);
    }
    assert_eq!(
        execute(&mut s, stmt, &[date(5), decimal(1, 0)]),
        [[Number(1), Decimal(100)]]
    );
}

#[test]
fn cursor_uses_one_snapshot_and_next_execution_sees_commit_or_rollback() {
    let db = db();
    let mut a = db.open_session().unwrap();
    a.enable_transactions();
    let mut b = db.open_session().unwrap();
    let add = prepare(&mut a, "insert into t values (:k,:a,:s)");
    let args = [date(1), decimal(1, 0)];
    let list = prepare(&mut b, "select id from t where amount>=:v and stamp<=:d");
    let own = prepare(&mut a, TOTAL);
    let read = prepare(&mut b, TOTAL);
    insert(&mut a, add, 1, Some(100), Some(1));
    let Outcome::Cursor(c) = b
        .execute_parameters(list, &[decimal(1, 0), date(1)])
        .unwrap()
    else {
        panic!()
    };
    let Outcome::Cursor(r) = b.execute_parameters(read, &args).unwrap() else {
        panic!()
    };
    a.commit().unwrap();
    assert!(b.fetch_result(c, 1).unwrap().is_empty());
    assert_eq!(b.fetch_result(r, 1).unwrap(), [[Number(0), Null]]);
    insert(&mut a, add, 2, Some(200), Some(1));
    assert_eq!(execute(&mut a, own, &args), [[Number(2), Decimal(300)]]);
    assert_eq!(execute(&mut b, read, &args), [[Number(1), Decimal(100)]]);
    a.rollback().unwrap();
    assert_eq!(execute(&mut a, own, &args), [[Number(1), Decimal(100)]]);
}

#[test]
fn rights_identity_and_cancellation() {
    let db = db();
    let mut s = db.open_session().unwrap();
    s.enable_transactions();
    let add = prepare(&mut s, "insert into t values (:k,:a,:s)");
    for i in 0..300 {
        insert(&mut s, add, i, Some(100), Some(1));
    }
    s.commit().unwrap();
    let id = prepare(&mut s, TOTAL);
    let args = [date(1), decimal(1, 0)];
    for point in [Checkpoint::Pin, Checkpoint::Scan, Checkpoint::Publish] {
        let stop = |p| p == point;
        assert_eq!(
            s.execute_parameters_with(id, &args, &Execution::new(&stop, &|| false))
                .unwrap_err()
                .code(),
            "CANCELLED"
        );
        assert_eq!(s.current_cursor(id), None);
    }
    assert_eq!(execute(&mut s, id, &args), [[Number(300), Decimal(30000)]]);
    db.create_principal("guest").unwrap();
    let mut reader = db.open_session_as("guest").unwrap();
    reader.set_current_schema("altora").unwrap();
    let table = s.table("t").unwrap();
    s.grant(&table, "guest", &[Privilege::Select]).unwrap();
    let query = prepare(&mut reader, TOTAL);
    s.revoke(&table, "guest", &[Privilege::Select]).unwrap();
    assert_eq!(
        reader.execute_parameters(query, &[]).unwrap_err().code(),
        "ACCESS_DENIED"
    );
    s.execute_ddl("drop table t").unwrap();
    s.execute_ddl(CREATE).unwrap();
    assert_eq!(
        reader.execute_parameters(query, &[]).unwrap_err().code(),
        "STALE_TABLE"
    );
}
