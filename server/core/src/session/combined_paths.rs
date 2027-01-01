use super::*;
use crate::{
    AccessPath::{Auto, IndexRange, TableScan},
    AccessReason, Date, DecimalInput, Operation,
    ResultValue::{Decimal, Null, Number},
};

const BOTH: PredicateOptions = PredicateOptions {
    date: true,
    number: true,
};
fn second(n: u8) -> Parameter {
    Parameter::Value(Value::Date(Date::new(2028, 2, 29, 0, 0, n).unwrap()))
}
fn decimal(n: i128) -> Parameter {
    Parameter::Decimal(DecimalInput::new(n, 3).unwrap())
}

// Распределение по ключу отлично от порядка вставки. Из двух наибольших
// значений только одно проходит отбор по времени.
fn session() -> Session {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (id number primary key, amount number(5,2), stamp date)")
        .unwrap();
    let add = s.prepare_v7("insert into t values (:i,:n,:d)").unwrap().0;
    for i in 0..40 {
        s.execute_parameters(
            add,
            &[
                Parameter::Value(Value::Number(i)),
                decimal(i128::from(40 - i) * 10),
                second((i % 2) as u8),
            ],
        )
        .unwrap();
    }
    s
}

#[test]
fn candidate_estimate_uses_the_key_and_filter_counts_the_intersection() {
    let mut s = session();
    s.collect_stats(&s.table("t").unwrap()).unwrap();
    for date_first in [false, true] {
        let clause = if date_first {
            "stamp <= :d and amount >= :a"
        } else {
            "amount >= :a and stamp <= :d"
        };
        for totals in [false, true] {
            let cols = if totals { "count(*),sum(amount)" } else { "id" };
            let sql = format!("select {cols} from t where {clause}");
            let id = s.prepare_with_predicates(&sql, BOTH).unwrap().0;
            for (threshold, expected_candidates) in [(389, 2), (0, 40), (401, 0)] {
                let mut args = [second(0), decimal(threshold)];
                if !date_first {
                    args.reverse();
                }
                let mut expected = Vec::new();
                let mut sum = 0;
                for i in (0..40).step_by(2) {
                    let n = i128::from(40 - i);
                    if n * 10 >= threshold {
                        expected.push(vec![Number(i)]);
                        sum += n;
                    }
                }
                let matched = expected.len();
                if totals {
                    let total = if matched == 0 { Null } else { Decimal(sum) };
                    expected = vec![vec![Number(matched as i64), total]];
                }
                for path in [TableScan, IndexRange, Auto] {
                    let index = s.begin_execute(id).unwrap();
                    let (cursor, nodes) = s
                        .run_select(
                            index,
                            Inputs {
                                numbers: &[0, 0],
                                typed: Binds::Typed(&args),
                            },
                            SelectMode::Analyze(path, JoinOptions::default()),
                            &Execution::default(),
                        )
                        .unwrap();
                    let source = &nodes[0];
                    let decision = source.access.unwrap();
                    let index_used = matches!(source.operation, Operation::IndexRange { .. });
                    if path == Auto {
                        assert_eq!(decision.reason, AccessReason::Cost);
                        assert_eq!(index_used, decision.index_cost < decision.table_cost);
                        assert_eq!(index_used, expected_candidates < 40);
                    } else {
                        assert_eq!(decision.reason, AccessReason::Forced);
                        assert_eq!(index_used, path == IndexRange);
                    }
                    assert_eq!(decision.candidates, expected_candidates);
                    let reads = if index_used { expected_candidates } else { 40 };
                    assert_eq!(source.actual.unwrap().reads, reads);
                    assert_eq!(nodes[1].operation, Operation::Filter);
                    assert_eq!(nodes[1].actual.unwrap().reads, reads);
                    assert_eq!(nodes[1].actual.unwrap().rows, matched);
                    assert_eq!(nodes[2].actual.unwrap().rows, expected.len());
                    assert_eq!(
                        s.fetch(cursor, 64)
                            .unwrap()
                            .into_iter()
                            .map(convert)
                            .collect::<Vec<_>>(),
                        expected
                    );
                }
            }
        }
    }
}

#[test]
fn explain_uses_only_the_indexed_bound() {
    let mut s = session();
    let prepare = |s: &mut Session, clause: &str| {
        s.prepare_with_predicates(&format!("select id from t where {clause}"), BOTH)
            .unwrap()
            .0
    };
    let explain = |s: &Session, id, access| {
        let StatementPlan::Select(Plan::Table(plan)) = s.registered_plan(id).unwrap() else {
            panic!()
        };
        s.tables()
            .read_rows(s, &plan.table, |_, rows, _| plan.explain(rows, access))
            .map(|p| p.report())
    };
    let id = prepare(&mut s, "stamp <= :d and amount >= :a");
    assert_eq!(
        explain(&s, id, Auto).unwrap()[0].access.unwrap().reason,
        AccessReason::NoStatistics
    );
    s.collect_stats(&s.table("t").unwrap()).unwrap();
    assert_eq!(
        explain(&s, id, Auto).unwrap()[0].access.unwrap().reason,
        AccessReason::UnknownBound
    );
    let literal = prepare(
        &mut s,
        "stamp <= :d and amount >= cast(0.39 as number(5,2))",
    );
    let decision = explain(&s, literal, Auto).unwrap()[0].access.unwrap();
    assert_eq!(decision.reason, AccessReason::Cost);
    assert_eq!(decision.candidates, 2);
    let ne = prepare(&mut s, "stamp <= :d and amount <> :v");
    assert_eq!(
        explain(&s, ne, IndexRange).unwrap_err().code(),
        "NO_INDEX_RANGE"
    );
}

#[test]
fn range_may_use_date_after_an_unindexable_number() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table arrivals (id number primary key, stamp date, amount number(5,2))")
        .unwrap();
    let add = s
        .prepare_v7("insert into arrivals values (:i,:d,:a)")
        .unwrap()
        .0;
    for (id, stamp, amount) in [
        (1, second(2), 120),
        (2, second(0), 100),
        (3, second(1), 110),
        (4, Parameter::Value(Value::Null), 130),
    ] {
        s.execute_parameters(
            add,
            &[Parameter::Value(Value::Number(id)), stamp, decimal(amount)],
        )
        .unwrap();
    }
    let id = s
        .prepare_with_predicates(
            "select id from arrivals where amount <> :a and stamp <= :d",
            BOTH,
        )
        .unwrap()
        .0;
    for (bound, candidates, wanted) in [
        (second(2), 3, vec![vec![Number(1)], vec![Number(3)]]),
        (Parameter::Value(Value::Null), 0, vec![]),
    ] {
        let args = [decimal(100), bound];
        for path in [Auto, IndexRange, TableScan] {
            let index = s.begin_execute(id).unwrap();
            let (cursor, nodes) = s
                .run_select(
                    index,
                    Inputs {
                        numbers: &[0, 0],
                        typed: Binds::Typed(&args),
                    },
                    SelectMode::Analyze(path, JoinOptions::default()),
                    &Execution::default(),
                )
                .unwrap();
            if path != TableScan {
                assert!(
                    matches!(&nodes[0].operation, Operation::IndexRange{column,..} if column=="STAMP")
                );
                assert_eq!(nodes[0].actual.unwrap().reads, candidates);
            }
            assert_eq!(
                s.fetch(cursor, 8)
                    .unwrap()
                    .into_iter()
                    .map(convert)
                    .collect::<Vec<_>>(),
                wanted
            );
        }
    }
}
