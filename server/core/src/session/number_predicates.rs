use super::*;
use crate::{
    AccessPath::{Auto, IndexRange, TableScan},
    AccessReason, Date, DecimalInput, DecimalType, Operation,
    Value::{Null, Number},
};
use std::cmp::Ordering;

const OPTIONS: PredicateOptions = PredicateOptions {
    date: false,
    number: true,
};
const CREATE: &str = "create table items (id number primary key, amount number(3,1), stamp date)";
const SELECT: &str = "select id from items";
const UPDATE: &str = "update items set stamp=null";
const DELETE: &str = "delete from items";
const OPS: [&str; 6] = ["=", "<>", "<", "<=", ">", ">="];

fn session(ddl: &str) -> Session {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(ddl).unwrap();
    s
}

fn decimal(n: i128, scale: i32) -> Parameter {
    Parameter::Decimal(DecimalInput::new(n, scale).unwrap())
}

fn prepare(s: &mut Session, sql: &str) -> StatementId {
    s.prepare_with_predicates(sql, OPTIONS).unwrap().0
}

fn fill(s: &mut Session, keys: &[Option<i128>], scale: i32) {
    let id = prepare(s, "insert into items values (:i, :v, null)");
    for (i, key) in keys.iter().enumerate() {
        let value = key.map_or(Parameter::Value(Null), |n| decimal(n, scale));
        s.execute_parameters(id, &[Parameter::Value(Number(i as i64)), value])
            .unwrap();
    }
    assert!(s.release_stmt(id));
}

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert_eq!(result.err().map(|e| e.code()), Some(code));
}

// Независимый эталон сравнивает знак, десятичный порядок и значащие цифры.
fn compare(n: i128, scale: i32, rhs: &Parameter) -> Option<Ordering> {
    let (m, t) = match rhs {
        Parameter::Decimal(d) => (d.coefficient(), d.scale()),
        Parameter::Value(Number(v)) => (i128::from(*v), 0),
        Parameter::Value(Null) => return None,
        _ => unreachable!(),
    };
    if n.signum() != m.signum() || n == 0 {
        return Some(n.signum().cmp(&m.signum()));
    }
    let magnitude = |n: i128, scale: i32| {
        let digits = n.unsigned_abs().to_string();
        (
            digits.len() as i64 - i64::from(scale),
            format!("{digits:0<38}"),
        )
    };
    let order = magnitude(n, scale).cmp(&magnitude(m, t));
    Some(if n < 0 { order.reverse() } else { order })
}

fn analyze(
    s: &mut Session,
    id: StatementId,
    input: &Parameter,
    path: AccessPath,
    expected: &[Vec<Value>],
) -> Result<(), Error> {
    let index = s.begin_execute(id)?;
    let (c, nodes) = s.run_select(
        index,
        Inputs {
            numbers: &[0],
            typed: Binds::Typed(std::slice::from_ref(input)),
        },
        SelectMode::Analyze(path, JoinOptions::default()),
        &Execution::default(),
    )?;
    let source = &nodes[0];
    if let Some(decision) = source.access {
        assert_eq!(decision.candidates, expected.len());
        if path == Auto {
            assert_eq!(decision.reason, AccessReason::Cost);
            assert_eq!(
                matches!(source.operation, Operation::IndexRange { .. }),
                decision.index_cost < decision.table_cost
            );
        }
    }
    if path == IndexRange {
        assert!(matches!(source.operation, Operation::IndexRange { .. }));
        assert_eq!(source.actual.unwrap().reads, expected.len());
    }
    if path == TableScan {
        assert!(matches!(source.operation, Operation::TableScan(_)));
    }
    assert!(s.fetch(c, 64)? == expected);
    Ok(())
}

#[test]
fn exact_filter_rebinds_without_rounding_on_all_paths_and_changes() {
    let max = 10i128.pow(38) - 1;
    for (p, scale, end) in [(3, 1, 999), (38, 38, max)] {
        let mut s = session(&format!(
            "create table items (id number primary key, amount number({p},{scale}), stamp date)"
        ));
        let keys = [
            Some(-14),
            None,
            Some(end),
            Some(0),
            Some(-end),
            Some(1),
            Some(-15),
            Some(0),
            Some(-1),
            Some(-14),
            Some(10),
        ];
        fill(&mut s, &keys, scale);
        s.collect_stats(&s.table("items").unwrap()).unwrap();
        s.enable_transactions();
        for op in OPS {
            let [query, update, delete] = [SELECT, UPDATE, DELETE]
                .map(|stmt| prepare(&mut s, &format!("{stmt} where amount {op} :p")));
            let StatementPlan::Select(Plan::Table(plan)) = s.registered_plan(query).unwrap() else {
                panic!()
            };
            let report = s
                .tables()
                .read_rows(&s, &plan.table, |_, rows, _| plan.explain(rows, Auto))
                .unwrap()
                .report();
            assert_eq!(
                report[0].access.map(|a| a.reason),
                (op != "<>").then_some(AccessReason::UnknownBound)
            );
            for input in [
                Parameter::Value(Null),
                Parameter::Value(Number(1)),
                Parameter::Value(Number(i64::MIN)),
                decimal(-14, scale),
                decimal(-145, scale + 1),
                decimal(149, scale + 1),
                decimal(-140, scale + 1),
                decimal(1, scale - 1),
                decimal(max, scale + 37),
                decimal(-max, scale + 38),
                decimal(0, i32::MIN),
                decimal(-1, i32::MIN),
                decimal(1, i32::MIN),
                decimal(max, i32::MAX),
                decimal(-max, i32::MAX),
                decimal(-end, scale),
                decimal(end, scale),
                decimal(-9991, 2),
                decimal(9991, 2),
            ] {
                let expected: Vec<_> = keys
                    .iter()
                    .enumerate()
                    .filter_map(|(i, key)| {
                        let cmp = compare((*key)?, scale, &input)?;
                        let matched = match op {
                            "=" => cmp.is_eq(),
                            "<>" => cmp.is_ne(),
                            "<" => cmp.is_lt(),
                            "<=" => cmp.is_le(),
                            ">" => cmp.is_gt(),
                            ">=" => cmp.is_ge(),
                            _ => unreachable!(),
                        };
                        matched.then_some(vec![Number(i as i64)])
                    })
                    .collect();
                analyze(&mut s, query, &input, TableScan, &expected).unwrap();
                analyze(&mut s, query, &input, Auto, &expected).unwrap();
                let indexed = analyze(&mut s, query, &input, IndexRange, &expected);
                if op == "<>" {
                    rejected(indexed, "NO_INDEX_RANGE");
                } else {
                    indexed.unwrap();
                }
                for id in [update, delete] {
                    assert!(
                        s.execute_parameters(id, std::slice::from_ref(&input))
                            == Ok(Outcome::Affected(expected.len() as u64))
                    );
                    s.rollback().unwrap();
                }
            }
            for id in [query, update, delete] {
                assert!(s.release_stmt(id));
            }
        }
    }
}

#[test]
fn options_are_independent_and_local_to_one_plan() {
    let mut s = session(CREATE);
    for stmt in [SELECT, UPDATE, DELETE] {
        for op in OPS {
            let sql = format!("{stmt} where amount {op} :p");
            rejected(s.prepare_statement(&sql), "TYPE_MISMATCH");
            rejected(s.prepare_with_output(&sql), "TYPE_MISMATCH");
            rejected(s.prepare_v7(&sql), "TYPE_MISMATCH");
            rejected(s.prepare_with_date_predicates(&sql), "TYPE_MISMATCH");
            if stmt == SELECT {
                rejected(s.prepare_additional(&sql), "TYPE_MISMATCH");
            } else {
                rejected(s.prepare_dml(&sql), "TYPE_MISMATCH");
            }
            for date in [true, false] {
                for number in [true, false] {
                    let options = PredicateOptions { date, number };
                    let date_sql = format!("{stmt} where stamp {op} :d");
                    for (sql, allowed) in [(&sql, number), (&date_sql, date)] {
                        let result = s.prepare_with_predicates(sql, options);
                        if allowed {
                            assert!(s.release_stmt(result.unwrap().0));
                        } else {
                            rejected(result, "TYPE_MISMATCH");
                        }
                    }
                }
            }
        }
    }
    for stmt in [
        "select id from items where amount=:p + 1",
        "select id from items where :p=amount",
        "select id from items where amount=cast(1 as number(3,2))",
        "begin delete from items where amount=:p; end;",
    ] {
        assert!(s.prepare_with_predicates(stmt, OPTIONS).is_err());
    }
    let id = prepare(
        &mut s,
        "select id from items where amount=cast(1 as number(4,1))",
    );
    assert!(s.release_stmt(id));
    let id = prepare(&mut s, "select id from items where id=:p");
    rejected(
        s.execute_parameters(id, &[decimal(1, 1)]),
        "NUMERIC_OVERFLOW",
    );
}

#[test]
fn bind_failures_preserve_pending_changes_and_neighbor_cursor() {
    let mut s = session(CREATE);
    s.enable_transactions();
    let plans =
        [SELECT, UPDATE, DELETE].map(|stmt| prepare(&mut s, &format!("{stmt} where amount=:p")));
    let other = prepare(&mut s, SELECT);
    let shared = prepare(&mut s, "update items set amount=:p where amount < :P");
    let duplicate = prepare(&mut s, "update items set id=9 where amount=:p");
    let table = s.table("items").unwrap();
    for populated in [false, true] {
        if populated {
            fill(&mut s, &[Some(10), None, Some(10)], 1);
        }
        let neighbor = s.execute(other, &[]).unwrap();
        let original = s.row_snapshot(&table).unwrap();
        for id in plans {
            for bad in [
                Value::Date(Date::new(2024, 1, 1, 0, 0, 0).unwrap()),
                Value::Text(String::new()),
                Value::Text("1".into()),
                Value::Decimal(DecimalType::new(3, 1).unwrap().coefficient(10).unwrap()),
            ] {
                rejected(
                    s.execute_parameters(id, &[Parameter::Value(bad)]),
                    "TYPE_MISMATCH",
                );
            }
            rejected(s.execute_parameters(id, &[]), "BIND_COUNT");
            rejected(
                s.execute_parameters(id, &[decimal(1, 0), decimal(1, 0)]),
                "BIND_COUNT",
            );
            rejected(s.execute_prepared(id, &[Number(1)]), "TYPE_MISMATCH");
            rejected(s.execute_prepared(id, &[Null]), "TYPE_MISMATCH");
        }
        rejected(
            s.execute_parameters(shared, &[decimal(-9995, 2)]),
            "NUMERIC_OVERFLOW",
        );
        if populated {
            rejected(
                s.execute_parameters(duplicate, &[decimal(1, 0)]),
                "DUPLICATE_KEY",
            );
        }
        assert!(original.scan().eq(s.row_snapshot(&table).unwrap().scan()));
        assert_eq!(s.has_pending_writes().unwrap(), populated);
        let id = plans[0];
        rejected(s.execute(id, &[1]), "TYPE_MISMATCH");
        rejected(s.execute_result(id, &[Null]), "TYPE_MISMATCH");
        for input in [Parameter::Value(Number(1)), decimal(100, 2)] {
            let Outcome::Cursor(c) = s.execute_parameters(id, &[input]).unwrap() else {
                panic!()
            };
            let rows = s.fetch_result(c, 8).unwrap();
            if populated {
                assert!(rows == [[ResultValue::Number(0)], [ResultValue::Number(2)]]);
            } else {
                assert!(rows.is_empty());
            }
        }
        assert_eq!(s.fetch(neighbor, 8).unwrap().len(), original.scan().len());
    }
}

#[test]
fn shared_assignment_rounds_once_and_filter_uses_original() {
    let mut s = session(CREATE);
    fill(&mut s, &[Some(14), Some(15), Some(-15), None], 1);
    let id = prepare(&mut s, "update items set amount=:a where amount < :A");
    assert!(s.describe(id).unwrap().params == ["A"]);
    let input = decimal(1449, 3);
    assert!(s.execute_parameters(id, &[input]) == Ok(Outcome::Affected(2)));
    let table = s.table("items").unwrap();
    let after = s.row_snapshot(&table).unwrap();
    let keys = after.scan().map(|row| match &row[1] {
        Value::Decimal(n) => Some(i128::from(n)),
        Null => None,
        _ => unreachable!(),
    });
    assert!(keys.eq([Some(14), Some(15), Some(14), None]));
    let mixed = prepare(&mut s, "update items set stamp=:a where amount=:A");
    rejected(
        s.execute_parameters(mixed, &[decimal(14, 1)]),
        "TYPE_MISMATCH",
    );
    assert!(after.scan().eq(s.row_snapshot(&table).unwrap().scan()));
}

#[test]
fn stale_plan_and_revoke_precede_bind_validation() {
    let mut owner = session(CREATE);
    owner.instance.create_principal("reader").unwrap();
    let mut s = owner.instance.open_session_as("reader").unwrap();
    s.set_current_schema("altora").unwrap();
    let table = owner.table("items").unwrap();
    let rights = [Privilege::Select, Privilege::Update, Privilege::Delete];
    owner.grant(&table, "reader", &rights).unwrap();
    let plans =
        [SELECT, UPDATE, DELETE].map(|stmt| prepare(&mut s, &format!("{stmt} where amount=:p")));
    owner.revoke(&table, "reader", &rights).unwrap();
    for id in plans {
        rejected(s.execute_parameters(id, &[]), "ACCESS_DENIED");
    }
    owner.execute_ddl("drop table items").unwrap();
    owner.execute_ddl(CREATE).unwrap();
    for id in plans {
        rejected(s.execute_parameters(id, &[]), "STALE_TABLE");
    }
}
