use super::*;
use crate::{
    AccessPath::{Auto, IndexRange, TableScan},
    Date, DecimalInput, Operation,
    Value::{Null, Number, Text},
};

const CREATE: &str = "create table events (id number primary key, stamp date, amount number(6,2))";
const SELECT: &str = "select id from events";
const UPDATE: &str = "update events set stamp=null";
const DELETE: &str = "delete from events";
const COMPARISONS: [(&str, &[i64]); 6] = [
    ("=", &[1, 5]),
    ("<>", &[3, 4]),
    ("<", &[4]),
    ("<=", &[1, 4, 5]),
    (">", &[3]),
    (">=", &[1, 3, 5]),
];

fn session() -> Session {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(CREATE).unwrap();
    s
}

fn midnight() -> Value {
    Value::Date(Date::new(2024, 3, 1, 0, 0, 0).unwrap())
}

fn before() -> Value {
    Value::Date(Date::new(2024, 2, 29, 23, 59, 59).unwrap())
}

fn fill(s: &mut Session) {
    let after = Value::Date(Date::new(2024, 3, 1, 0, 0, 1).unwrap());
    for (i, stamp) in [midnight(), Null, after, before(), midnight()]
        .into_iter()
        .enumerate()
    {
        s.execute_insert(
            "insert into events values (:id,:stamp,null)",
            &[Number(i as i64 + 1), stamp],
        )
        .unwrap();
    }
}

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert_eq!(result.err().map(|e| e.code()), Some(code));
}

fn analyze(
    s: &mut Session,
    id: StatementId,
    boundary: &Value,
    path: AccessPath,
) -> Result<Vec<Vec<Value>>, Error> {
    let index = s.begin_execute(id)?;
    let (c, nodes) = s.run_select(
        index,
        Inputs {
            numbers: &[0],
            typed: Binds::Legacy(std::slice::from_ref(boundary)),
        },
        SelectMode::Analyze(path, JoinOptions::default()),
        &Execution::default(),
    )?;
    assert!(matches!(
        (&nodes[0].operation, path),
        (Operation::IndexRange { .. }, IndexRange) | (Operation::TableScan(_), TableScan | Auto)
    ));
    s.fetch(c, 8)
}

#[test]
fn scan_and_range_keep_row_order_when_rebinding_across_midnight() {
    let mut s = session();
    for populated in [false, true] {
        if populated {
            fill(&mut s);
        }
        for (op, expected) in COMPARISONS {
            let sql = format!("{SELECT} where stamp {op} :d");
            let (id, _) = s.prepare_with_date_predicates(&sql).unwrap();
            for boundary in [midnight(), Null, before(), midnight()] {
                let rows = analyze(&mut s, id, &boundary, TableScan).unwrap();
                if !populated || boundary == Null {
                    assert!(rows.is_empty());
                } else if boundary == midnight() {
                    assert!(
                        rows == expected
                            .iter()
                            .map(|&n| vec![Number(n)])
                            .collect::<Vec<_>>()
                    );
                } else if op == "=" {
                    assert!(rows == [[Number(4)]]);
                }
                let path = if op == "<>" {
                    rejected(analyze(&mut s, id, &boundary, IndexRange), "NO_INDEX_RANGE");
                    Auto
                } else {
                    IndexRange
                };
                assert!(analyze(&mut s, id, &boundary, path).unwrap() == rows);
                let Outcome::Cursor(c) = s.execute_prepared(id, &[boundary]).unwrap() else {
                    panic!()
                };
                assert!(s.fetch(c, 8).unwrap() == rows);
            }
            assert!(s.release_stmt(id));
        }
    }
}

#[test]
fn dml_compares_at_second_precision_and_null_never_matches() {
    let mut s = session();
    fill(&mut s);
    s.enable_transactions();
    for (op, expected) in COMPARISONS {
        for stmt in [UPDATE, DELETE] {
            let sql = format!("{stmt} where stamp {op} :d");
            let (id, _) = s.prepare_with_date_predicates(&sql).unwrap();
            for (boundary, count) in [(Null, 0), (midnight(), expected.len() as u64)] {
                assert_eq!(
                    s.execute_parameters(id, &[Parameter::Value(boundary)]),
                    Ok(Outcome::Affected(count))
                );
            }
            s.rollback().unwrap();
            assert!(s.release_stmt(id));
        }
    }
}

#[test]
fn only_explicit_top_level_date_predicates_accept_binds() {
    let mut s = session();
    for (op, _) in COMPARISONS {
        for stmt in [SELECT, UPDATE, DELETE] {
            let sql = format!("{stmt} where stamp {op} :d");
            rejected(s.prepare_statement(&sql), "TYPE_MISMATCH");
            rejected(s.prepare_with_output(&sql), "TYPE_MISMATCH");
            rejected(s.prepare_v7(&sql), "TYPE_MISMATCH");
            if stmt == SELECT {
                rejected(s.prepare_additional(&sql), "TYPE_MISMATCH");
            } else {
                rejected(s.prepare_dml(&sql), "TYPE_MISMATCH");
            }
            rejected(
                s.prepare_with_date_predicates(&format!("{stmt} where amount {op} :n")),
                "TYPE_MISMATCH",
            );
            for rhs in [
                "null",
                "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
            ] {
                let literal = format!("{stmt} where stamp {op} {rhs}");
                let (id, _) = s.prepare_v7(&literal).unwrap();
                assert!(s.release_stmt(id));
                let (id, _) = s.prepare_with_date_predicates(&literal).unwrap();
                assert!(s.release_stmt(id));
            }
        }
    }
    let block = "begin select id into :out_id from events where stamp=:d; end;";
    rejected(s.prepare_with_date_predicates(block), "TYPE_MISMATCH");
    assert!(s
        .prepare_with_date_predicates("select id from events where stamp=:d + 1")
        .is_err());
    assert!(s
        .prepare_with_date_predicates("select id from events where :d=stamp")
        .is_err());
}

#[test]
fn bad_bindings_leave_pending_changes_and_other_cursors_intact() {
    let mut s = session();
    s.enable_transactions();
    let plans = [SELECT, UPDATE, DELETE].map(|stmt| {
        s.prepare_with_date_predicates(&format!("{stmt} where stamp=:p"))
            .unwrap()
            .0
    });
    let (other, _) = s.prepare_v7(SELECT).unwrap();
    for populated in [false, true] {
        if populated {
            fill(&mut s);
        }
        let table = s.table("events").unwrap();
        let original = s.row_snapshot(&table).unwrap();
        let neighbor = s.execute(other, &[]).unwrap();
        for id in plans {
            let wrong = [
                Parameter::Value(Number(1)),
                Parameter::Value(Text(String::new())),
                Parameter::Value(Text("2024-03-01 00:00:00".into())),
                Parameter::Decimal(DecimalInput::new(1, i32::MIN).unwrap()),
            ];
            for bad in wrong {
                rejected(s.execute_parameters(id, &[bad]), "TYPE_MISMATCH");
            }
            rejected(s.execute_parameters(id, &[]), "BIND_COUNT");
            rejected(s.execute_prepared(id, &[Null, Null]), "BIND_COUNT");
        }
        assert!(original.scan().eq(s.row_snapshot(&table).unwrap().scan()));
        let query = plans[0];
        let old = s.execute_result(query, &[midnight()]).unwrap();
        rejected(s.execute(query, &[1]), "TYPE_MISMATCH");
        rejected(s.fetch_result(old, 1), "NO_CURSOR");
        let Outcome::Cursor(c) = s
            .execute_parameters(query, &[Parameter::Value(midnight())])
            .unwrap()
        else {
            panic!()
        };
        let result = s.fetch_result(c, 8).unwrap();
        if populated {
            assert!(result == [[ResultValue::Number(1)], [ResultValue::Number(5)]]);
        } else {
            assert!(result.is_empty());
        }
        assert_eq!(
            s.fetch(neighbor, 8).unwrap().len(),
            if populated { 5 } else { 0 }
        );
    }
}

#[test]
fn assignment_and_predicate_share_original_parameter_by_name() {
    let mut s = session();
    fill(&mut s);
    let (id, _) = s
        .prepare_with_date_predicates("update events set stamp=:d where stamp<:D")
        .unwrap();
    assert!(s.describe(id).unwrap().params == ["D"]);
    rejected(s.execute_prepared(id, &[Number(1)]), "TYPE_MISMATCH");
    assert_eq!(s.execute_prepared(id, &[Null]), Ok(Outcome::Affected(0)));
    assert_eq!(
        s.execute_prepared(id, &[midnight()]),
        Ok(Outcome::Affected(1))
    );
    assert_eq!(
        s.execute_prepared(id, &[midnight()]),
        Ok(Outcome::Affected(0))
    );
    let (mixed, _) = s
        .prepare_with_date_predicates("update events set amount=:d where stamp=:D")
        .unwrap();
    rejected(s.execute_prepared(mixed, &[midnight()]), "TYPE_MISMATCH");
    let amount = Parameter::Decimal(DecimalInput::new(123, 2).unwrap());
    rejected(s.execute_parameters(mixed, &[amount]), "TYPE_MISMATCH");
    let (id, _) = s
        .prepare_with_date_predicates("update events set stamp=:next where stamp=:prior")
        .unwrap();
    assert!(s.describe(id).unwrap().params == ["NEXT", "PRIOR"]);
    rejected(s.execute_prepared(id, &[Null, Number(1)]), "TYPE_MISMATCH");
    rejected(
        s.execute_prepared(id, &[Number(1), midnight()]),
        "TYPE_MISMATCH",
    );
    assert_eq!(
        s.execute_prepared(id, &[before(), midnight()]),
        Ok(Outcome::Affected(3))
    );
}

#[test]
fn rights_and_stale_plans_take_precedence_over_bind_errors() {
    let mut owner = session();
    let db = &owner.instance;
    db.create_principal("reader").unwrap();
    let mut s = db.open_session_as("reader").unwrap();
    s.set_current_schema("altora").unwrap();
    let table = owner.table("events").unwrap();
    let rights = [Privilege::Select, Privilege::Update, Privilege::Delete];
    owner.grant(&table, "reader", &rights).unwrap();
    let plans = [SELECT, UPDATE, DELETE].map(|stmt| {
        s.prepare_with_date_predicates(&format!("{stmt} where stamp=:p"))
            .unwrap()
            .0
    });
    owner.revoke(&table, "reader", &rights).unwrap();
    for id in plans {
        rejected(s.execute_parameters(id, &[]), "ACCESS_DENIED");
    }
    owner.execute_ddl("drop table events").unwrap();
    owner.execute_ddl(CREATE).unwrap();
    for id in plans {
        rejected(s.execute_parameters(id, &[]), "STALE_TABLE");
    }
}
