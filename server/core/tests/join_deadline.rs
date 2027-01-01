#[path = "common/aggregate_pairs.rs"]
mod aggregate_pairs;
#[path = "common/deadline_pairs.rs"]
mod deadline_pairs;
#[path = "common/left_pairs.rs"]
mod left_pairs;
#[allow(dead_code)]
#[path = "common/ordered_pairs.rs"]
mod ordered_pairs;

use altora_core::{
    CursorId, Database, Date, DecimalInput, Error, Instance,
    JoinMethod::{Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Operation, Outcome, Parameter, PredicateOptions,
    Privilege::Select,
    ResultType,
    ResultValue::{self, Decimal, Null, Number},
    Session, StatementId, Value,
};
use deadline_pairs::{compare, expected, Calendar};
use ordered_pairs::{asc, Kind, Pair};
use std::sync::Arc;

const BEFORE: Calendar = (2024, 2, 29, 23, 59, 59);
const MIDNIGHT: Calendar = (2024, 3, 1, 0, 0, 0);
const AFTER: Calendar = (2024, 3, 1, 0, 0, 1);
const LITERAL: &str = "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')";

// Сначала три заявки без статуса, затем произведение 2 × 3,
// статус без названия и пустые даты с совпадением и без него.
const REQUESTS: [(i64, i128, Option<Calendar>); 8] = [
    (3, 500, Some(AFTER)),
    (2, 275, Some(MIDNIGHT)),
    (1, 1025, Some(BEFORE)),
    (4, 15, Some(AFTER)),
    (4, -5, Some(BEFORE)),
    (5, 80, Some(MIDNIGHT)),
    (6, 75, None),
    (7, 60, None),
];
const STATUSES: [(i64, Option<Calendar>, &str); 5] = [
    (4, Some(MIDNIGHT), ""),
    (5, Some(BEFORE), ""),
    (4, Some(AFTER), "a"),
    (4, Some(BEFORE), "b"),
    (6, None, "c"),
];

fn date(value: Option<Calendar>) -> Value {
    value.map_or(Value::Null, |(y, m, d, h, min, s)| {
        Value::Date(Date::new(y, m, d, h, min, s).unwrap())
    })
}

fn fixture() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table requests (id number, amount number(12,2), due date)")
        .unwrap();
    s.execute_ddl("create table statuses (request_id number, stamp date, label varchar2(8))")
        .unwrap();
    let (a, _) = s
        .prepare_v7("insert into requests values (:i,:n,:d)")
        .unwrap();
    for (id, cents, due) in REQUESTS {
        s.execute_parameters(
            a,
            &[
                Parameter::Value(Value::Number(id)),
                Parameter::Decimal(DecimalInput::new(cents, 2).unwrap()),
                Parameter::Value(date(due)),
            ],
        )
        .unwrap();
    }
    let (b, _) = s
        .prepare_v7("insert into statuses values (:i,:d,:s)")
        .unwrap();
    for (id, stamp, label) in STATUSES {
        s.execute_prepared(
            b,
            &[Value::Number(id), date(stamp), Value::Text(label.into())],
        )
        .unwrap();
    }
    (db, s)
}

type Rows = Vec<Vec<ResultValue>>;

fn read(s: &mut Session, cursor: CursorId, extended: bool) -> Rows {
    let mut rows = vec![];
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
        rows.extend(batch);
    }
    assert!(s.close_cursor(cursor));
    rows
}

fn statements(join: &str, condition: &str) -> [String; 2] {
    let from = format!(
        "from requests {join} statuses on requests.id=statuses.request_id where {condition}"
    );
    [
        format!("select requests.id,requests.amount,requests.due,statuses.stamp {from} order by requests.due,requests.id"),
        format!("select count(*),sum(requests.amount) {from}"),
    ]
}

fn check(kind: Kind, keep: impl Fn(Pair) -> bool, [list, totals]: &[Rows; 2]) {
    let (rows, (count, sum)) = expected(
        kind,
        &REQUESTS.map(|r| Some(r.0)),
        &STATUSES.map(|r| Some(r.0)),
        keep,
        |(i, _)| (asc(REQUESTS[i].2), REQUESTS[i].0),
        |(i, _)| Some(REQUESTS[i].1),
    );
    assert!(rows.matches(list, |(i, j)| {
        let (id, cents, due) = REQUESTS[i];
        vec![
            Number(id),
            Decimal(cents),
            date(due).into(),
            date(j.and_then(|j| STATUSES[j].1)).into(),
        ]
    }));
    assert!(*totals == [vec![Number(count), sum.map_or(Null, Decimal)]]);
}

fn analyzed(s: &mut Session, outer: bool, queries: &[String; 2], keep: impl Fn(Pair) -> bool) {
    let ids = queries
        .each_ref()
        .map(|sql| s.prepare_additional(sql).unwrap());
    assert!(
        s.describe_result(ids[1]).unwrap().descriptors[1].data_type
            == ResultType::Decimal {
                precision: 38,
                scale: 2
            }
    );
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
        let results = ids.map(|id| {
            let (cursor, plan) = s.analyze_with_join(id, &[], options).unwrap();
            assert!(plan.iter().any(|node| matches!(&node.operation,
                Operation::Join(d) if d.left_outer == outer && (method == Auto || d.method == method))));
            read(s, cursor, false)
        });
        check(
            if outer { Kind::Left } else { Kind::Inner },
            &keep,
            &results,
        );
    }
    for id in ids {
        assert!(s.release_stmt(id));
    }
}

#[test]
fn literals_match_pairs_across_methods() {
    let (_, mut s) = fixture();
    for (join, outer) in [("inner join", false), ("left outer join", true)] {
        for (column, right) in [("requests.due", false), ("statuses.stamp", true)] {
            for op in ["=", "<>", "!=", "<", "<=", ">", ">="] {
                let test = format!("{column}{op}{LITERAL}");
                let matches = |(i, j): Pair| {
                    let stamp = if right {
                        j.and_then(|j| STATUSES[j].1)
                    } else {
                        REQUESTS[i].2
                    };
                    compare(stamp, op, Some(MIDNIGHT))
                };
                analyzed(&mut s, outer, &statements(join, &test), matches);
                for null in [true, false] {
                    let label = if null {
                        "statuses.label is null"
                    } else {
                        "statuses.label is not null"
                    };
                    for clause in [format!("{test} and {label}"), format!("{label} and {test}")] {
                        analyzed(&mut s, outer, &statements(join, &clause), |pair| {
                            matches(pair) && pair.1.is_none_or(|j| STATUSES[j].2.is_empty()) == null
                        });
                    }
                }
            }
            analyzed(
                &mut s,
                outer,
                &statements(join, &format!("{column} != null")),
                |_| false,
            );
        }
    }
}

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert!(matches!(result, Err(e) if e.code() == code));
}

fn check_bind_errors(s: &mut Session, id: StatementId) {
    rejected(s.execute_prepared(id, &[]), "BIND_COUNT");
    rejected(s.execute_prepared(id, &[Value::Number(1)]), "TYPE_MISMATCH");
    let null = Parameter::Value(Value::Null);
    rejected(
        s.execute_parameters(id, &[null.clone(), null]),
        "BIND_COUNT",
    );
    let decimal = Parameter::Decimal(DecimalInput::new(1, 0).unwrap());
    rejected(s.execute_parameters(id, &[decimal]), "TYPE_MISMATCH");
    assert!(s.current_cursor(id).is_none());
}

fn rebind(s: &mut Session, ids: [StatementId; 2], extended: bool, right: bool) {
    for boundary in [
        Some(MIDNIGHT),
        None,
        Some(AFTER),
        Some(BEFORE),
        Some(MIDNIGHT),
    ] {
        let results = ids.map(|id| {
            if boundary == Some(BEFORE) {
                check_bind_errors(s, id);
            }
            let value = date(boundary);
            let outcome = if extended {
                s.execute_parameters(id, &[Parameter::Value(value)])
            } else {
                s.execute_prepared(id, &[value])
            };
            let Outcome::Cursor(cursor) = outcome.unwrap() else {
                panic!()
            };
            read(s, cursor, extended)
        });
        if right {
            check(
                Kind::Inner,
                |(i, j)| {
                    REQUESTS[i].2.is_some()
                        && compare(j.and_then(|j| STATUSES[j].1), "<=", boundary)
                },
                &results,
            );
        } else {
            check(
                Kind::Left,
                |(i, j)| j.is_none() && compare(REQUESTS[i].2, "<=", boundary),
                &results,
            );
        }
    }
}

#[test]
fn both_apis_rebind_list_and_totals_after_null_and_errors() {
    let (_, mut s) = fixture();
    for (join, right, condition) in [
        (
            "left join",
            false,
            "statuses.request_id is null and requests.due<=:deadline",
        ),
        (
            "join",
            true,
            "statuses.stamp<=:deadline and requests.due is not null",
        ),
    ] {
        let queries = statements(join, condition);
        for number in [false, true] {
            let denied = PredicateOptions {
                date: false,
                number,
            };
            let allowed = PredicateOptions { date: true, number };
            let ids = queries.each_ref().map(|sql| {
                rejected(s.prepare_v7(sql), "TYPE_MISMATCH");
                rejected(s.prepare_with_predicates(sql, denied), "TYPE_MISMATCH");
                let (id, _) = s.prepare_with_predicates(sql, allowed).unwrap();
                assert!(s.describe_result(id).unwrap().params == ["DEADLINE"]);
                id
            });
            for extended in [false, true] {
                rebind(&mut s, ids, extended, right);
            }
            for id in ids {
                assert!(s.release_stmt(id));
            }
        }
    }
}

#[test]
fn only_one_qualified_date_comparison_and_one_null_test() {
    let (_, mut s) = fixture();
    let options = PredicateOptions {
        date: true,
        number: true,
    };
    for (code, clauses) in [
        (
            "SYNTAX",
            &[
                "due=:d",
                "requests.due=:d and label is null",
                "requests.id=:d",
                "requests.amount=:n",
                "statuses.label='a'",
                "requests.due=:d and statuses.stamp=:d",
                "requests.due is null and statuses.label is not null",
                "requests.due=:d or statuses.label is null",
                "requests.due=:d and statuses.label is null and requests.id is not null",
                "statuses.label is null and requests.due=:d and statuses.stamp=:e",
                "requests.due=:d + 1",
            ][..],
        ),
        (
            "TYPE_MISMATCH",
            &[
                "requests.due=1",
                "requests.due='2024-03-01 00:00:00'",
                "requests.due=cast(1 as number(12,2))",
                "requests.due=statuses.stamp",
            ][..],
        ),
        ("UNKNOWN_NAME", &["missing.due=:d", "statuses.due=:d"][..]),
        (
            "INVALID_DATE",
            &["requests.due=to_date('2024-03-01 00:00:60','YYYY-MM-DD HH24:MI:SS')"][..],
        ),
    ] {
        for clause in clauses {
            for sql in statements("left join", clause) {
                rejected(s.prepare_with_predicates(&sql, options), code);
            }
        }
    }
    let [_, totals] = statements("left join", "requests.due=:d");
    rejected(
        s.prepare_with_predicates(&format!("{totals} order by requests.id"), options),
        "SYNTAX",
    );
}

#[test]
fn single_table_and_nested_queries_keep_their_grammar() {
    let (_, mut s) = fixture();
    let sql = "select id from requests where due<=:d order by id";
    rejected(s.prepare_v7(sql), "TYPE_MISMATCH");
    let (id, _) = s.prepare_with_date_predicates(sql).unwrap();
    let Outcome::Cursor(cursor) = s.execute_prepared(id, &[date(Some(MIDNIGHT))]).unwrap() else {
        panic!()
    };
    assert!(read(&mut s, cursor, false) == [1, 2, 4, 5].map(|id| vec![Number(id)]));
    rejected(
        s.prepare_with_date_predicates(
            "select id from requests where due<=:d and amount is not null",
        ),
        "SYNTAX",
    );
    rejected(
        s.prepare_with_date_predicates(
            "begin select id into :out_id from requests where due<=:d; end;",
        ),
        "TYPE_MISMATCH",
    );
    // В профиле v7 константа TO_DATE запрещена во всём блоке.
    for (bound, code) in [(":d", "SYNTAX"), (LITERAL, "TYPE_MISMATCH")] {
        let block = format!("begin select requests.id into :out_id from requests left join statuses on requests.id=statuses.request_id where requests.due<={bound}; end;");
        rejected(s.prepare_output(&block), "SYNTAX");
        rejected(s.prepare_with_date_predicates(&block), code);
    }
}

#[test]
fn both_grants_are_checked_before_binding() {
    let [_, totals] = statements(
        "left join",
        "statuses.request_id is null and requests.due<=:d",
    );
    for (first, second) in [("requests", "statuses"), ("statuses", "requests")] {
        let (db, mut owner) = fixture();
        db.create_principal("reader").unwrap();
        let mut reader = db.open_session_as("reader").unwrap();
        reader.set_current_schema(owner.user()).unwrap();
        owner
            .grant(&owner.table(first).unwrap(), "reader", &[Select])
            .unwrap();
        rejected(reader.prepare_with_date_predicates(&totals), "NO_TABLE");
        let table = owner.table(second).unwrap();
        owner.grant(&table, "reader", &[Select]).unwrap();
        let (id, _) = reader.prepare_with_date_predicates(&totals).unwrap();
        let Outcome::Cursor(cursor) = reader
            .execute_prepared(id, &[date(Some(MIDNIGHT))])
            .unwrap()
        else {
            panic!()
        };
        owner.revoke(&table, "reader", &[Select]).unwrap();
        rejected(reader.describe_result(id), "ACCESS_DENIED");
        assert!(read(&mut reader, cursor, false) == [vec![Number(2), Decimal(1300)]]);
        rejected(
            reader.execute_prepared(id, &[Value::Number(1)]),
            "ACCESS_DENIED",
        );
        rejected(reader.execute_parameters(id, &[]), "ACCESS_DENIED");
        assert!(reader.current_cursor(id).is_none());
    }
}
