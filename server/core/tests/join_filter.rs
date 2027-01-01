#[path = "common/left_pairs.rs"]
mod left_pairs;
#[path = "common/ordered_pairs.rs"]
mod ordered_pairs;

use altora_core::{
    Counters, CursorId, Database, Date, Descriptor, Error, Instance,
    JoinMethod::{Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Nullability::{NotNull, Nullable},
    Operation, PlanNode,
    Privilege::Select,
    ResultType, Session,
    Value::{self, Null, Number, Text},
};
use left_pairs::{pairs, Key};
use ordered_pairs::{asc, desc, filtered, ordered, Kind, Pair};
use std::sync::Arc;

// Номер заявки, ключ соединения, секунда срока исполнения.
const REQUESTS: [(i64, Key, Option<u8>); 7] = [
    (40, Some(1), Some(58)),
    (30, Some(2), None),
    (10, Some(3), Some(58)),
    (50, Some(1), None),
    (70, None, Some(56)),
    (20, Some(8), Some(58)),
    (60, Some(9), None),
];
// У ключа 1 смешанная группа с повторами через границу порции.
// У ключа 2 есть совпадения, но ни одного пустого названия.
const STATUSES: [(i64, i64, Option<&str>); 8] = [
    (11, 1, None),
    (12, 2, Some("new")),
    (13, 1, Some("done")),
    (14, 3, None),
    (11, 1, None),
    (15, 2, Some("done")),
    (16, 4, None),
    (17, 1, None),
];

fn fixture() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table requests (id number not null, k number, due date)")
        .unwrap();
    s.execute_ddl("create table statuses (sid number not null, request_id number not null, status varchar2(12))").unwrap();
    let (a, _) = s
        .prepare_v7("insert into requests values (:id,:k,:d)")
        .unwrap();
    for (id, k, due) in REQUESTS {
        let date = due.map_or(Null, |sec| {
            Value::Date(Date::new(2028, 2, 29, 23, 59, sec).unwrap())
        });
        s.execute_prepared(a, &[Number(id), k.map_or(Null, Number), date])
            .unwrap();
    }
    let (b, _) = s
        .prepare_v7("insert into statuses values (:sid,:k,:label)")
        .unwrap();
    for (sid, k, label) in STATUSES {
        // Одна группа приходит с пустой строкой, остальные — с явным NULL.
        let status = match label {
            Some(v) => Text(v.into()),
            None if k == 3 => Text(String::new()),
            None => Null,
        };
        s.execute_prepared(b, &[Number(sid), Number(k), status])
            .unwrap();
    }
    (db, s)
}

fn read(s: &mut Session, cursor: CursorId) -> Vec<Vec<Value>> {
    let mut rows = vec![];
    loop {
        let batch = s.fetch(cursor, 2).unwrap();
        if batch.is_empty() {
            break;
        }
        rows.extend(batch);
    }
    assert!(s.close_cursor(cursor));
    rows
}

fn project((i, j): Pair) -> Vec<Value> {
    vec![
        Number(REQUESTS[i].0),
        j.map_or(Null, |j| Number(STATUSES[j].1)),
        j.map_or(Null, |j| Number(STATUSES[j].0)),
    ]
}

fn check_report(plan: &[PlanNode], joined: usize, passed: usize, has_filter: bool, sorted: bool) {
    let pos = plan
        .iter()
        .position(|n| matches!(n.operation, Operation::Join(_)))
        .unwrap();
    assert!(plan[..pos].iter().all(|n| n.operation != Operation::Filter));
    let join = &plan[pos];
    assert!(join.actual.unwrap().rows == joined);
    let mut tail = plan[pos + 1..].iter();
    let mut check = |op, reads| {
        let node = tail.next().unwrap();
        assert!(node.operation == op && node.estimated_rows == join.estimated_rows);
        assert!(
            node.actual
                == Some(Counters {
                    starts: 1,
                    rows: passed,
                    reads
                })
        );
    };
    if has_filter {
        check(Operation::Filter, joined);
    }
    if sorted {
        check(Operation::Sort, passed);
    }
    check(Operation::Project, passed);
    assert!(tail.next().is_none());
}

type Predicate = (&'static str, fn(Pair) -> bool);
const CASES: [Predicate; 8] = [
    ("", |_| true),
    ("where statuses.request_id is null", |(_, j)| j.is_none()),
    ("where statuses.request_id is not null", |(_, j)| {
        j.is_some()
    }),
    ("where statuses.status is null", |(_, j)| {
        j.and_then(|j| STATUSES[j].2).is_none()
    }),
    ("where statuses.status is not null", |(_, j)| {
        j.and_then(|j| STATUSES[j].2).is_some()
    }),
    ("where requests.due is null", |(i, _)| {
        REQUESTS[i].2.is_none()
    }),
    ("where requests.due is not null", |(i, _)| {
        REQUESTS[i].2.is_some()
    }),
    ("where requests.id is null", |_| false),
];

fn check<K: Ord>(s: &mut Session, order: &str, key: impl Fn(Pair) -> K) {
    let left = REQUESTS.map(|r| r.1);
    let right = STATUSES.map(|r| Some(r.1));
    for (join, outer) in [
        ("join", false),
        ("inner join", false),
        ("left join", true),
        ("left outer join", true),
    ] {
        let joined = pairs(&left, &right)
            .iter()
            .filter(|(_, j)| outer || j.is_some())
            .count();
        for on in [
            "requests.k=statuses.request_id",
            "statuses.request_id=requests.k",
        ] {
            let base = format!("select requests.id,statuses.request_id,statuses.sid from requests {join} statuses on {on}");
            for (case, (clause, keep)) in CASES.into_iter().enumerate() {
                let kind = if outer { Kind::Left } else { Kind::Inner };
                let expected = if clause.is_empty() {
                    ordered(kind, &left, &right, &key)
                } else {
                    filtered(kind, &left, &right, keep, &key)
                };
                let sql = format!("{base} {clause} {order}");
                let id = s.prepare(&sql).unwrap();
                let desc = s.describe_result(id).unwrap();
                assert!(desc.params.is_empty());
                assert!(desc.columns == ["ID", "REQUEST_ID", "SID"]);
                let number = |nullability| Descriptor {
                    data_type: ResultType::Number,
                    nullability,
                };
                let rhs = number(if outer { Nullable } else { NotNull });
                assert!(desc.descriptors == [number(NotNull), rhs, rhs]);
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
                    let explained = s.explain_with_join(&sql, options).unwrap();
                    let (cursor, mut plan) = s.analyze_with_join(id, &[], options).unwrap();
                    let rows = read(s, cursor);
                    assert!(
                        expected.matches(&rows, project),
                        "case {case}, outer={outer}, {method:?}"
                    );
                    check_report(
                        &plan,
                        joined,
                        rows.len(),
                        !clause.is_empty(),
                        !order.is_empty(),
                    );
                    for node in &mut plan {
                        if let Operation::Join(decision) = &mut node.operation {
                            assert!(method == Auto || decision.method == method);
                            assert!(decision.left_outer == outer);
                            let row_bytes = size_of::<Vec<Value>>() + 3 * size_of::<Value>();
                            assert!(decision.result_bytes.take() == Some(rows.len() * row_bytes));
                            decision.comparisons = None;
                            decision.sort_comparisons = None;
                        }
                        node.actual = None;
                    }
                    assert!(plan == explained);
                    if !clause.is_empty() {
                        // Фильтр не меняет оценки, цены и выбор метода соединения.
                        plan.retain(|n| n.operation != Operation::Filter);
                        assert!(
                            plan == s
                                .explain_with_join(&format!("{base} {order}"), options)
                                .unwrap()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn unordered_multiplicities() {
    check(&mut fixture().1, "", |_| ());
}

#[test]
fn deadlines_and_hidden_status_groups() {
    let (_, mut s) = fixture();
    check(&mut s, "order by requests.due, requests.id", |(i, _)| {
        (asc(REQUESTS[i].2), asc(Some(REQUESTS[i].0)))
    });
    check(
        &mut s,
        "order by statuses.status desc, requests.due asc",
        |(i, j)| (desc(j.and_then(|j| STATUSES[j].2)), asc(REQUESTS[i].2)),
    );
}

fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert!(matches!(result,Err(e) if e.code()==code), "expected {code}");
}

const BASE: &str =
    "select requests.id from requests left join statuses on requests.k=statuses.request_id";

#[test]
fn one_qualified_null_test_between_on_and_order() {
    let (_, mut s) = fixture();
    for name in ["other.status", "requests.status", "statuses.missing"] {
        rejected(
            s.prepare(&format!("{BASE} where {name} is null")),
            "UNKNOWN_NAME",
        );
    }
    for tail in [
        "where status is null",
        "where statuses.status = null",
        "where requests.k <> 1",
        "where requests.k = statuses.request_id",
        "where statuses.status is not",
        "where statuses.status is null and requests.k is null",
        "where statuses.status is null or requests.k is null",
        "where requests.k is null where statuses.status is null",
        "order by requests.id where statuses.status is null",
        "and statuses.status is null",
    ] {
        rejected(s.prepare(&format!("{BASE} {tail}")), "SYNTAX");
    }
    rejected(s.prepare("select requests.id from requests join statuses where statuses.status is null on requests.k=statuses.request_id"),"SYNTAX");
}

#[test]
fn single_table_keeps_comparison_grammar() {
    let (_, mut s) = fixture();
    let id = s
        .prepare("select id from requests where k = 1 order by id")
        .unwrap();
    let cursor = s.execute(id, &[]).unwrap();
    assert!(read(&mut s, cursor) == [vec![Number(40)], vec![Number(50)]]);
    rejected(
        s.prepare("select id from requests where k is null"),
        "SYNTAX",
    );
}

#[test]
fn both_tables_required_even_with_hidden_right_side() {
    let sql = format!("{BASE} where statuses.request_id is null order by requests.id");
    for (first, second) in [("requests", "statuses"), ("statuses", "requests")] {
        let (db, mut owner) = fixture();
        db.create_principal("reader").unwrap();
        let mut reader = db.open_session_as("reader").unwrap();
        reader.set_current_schema("altora").unwrap();
        owner
            .grant(&owner.table(first).unwrap(), "reader", &[Select])
            .unwrap();
        rejected(reader.prepare(&sql), "NO_TABLE");
        let table = owner.table(second).unwrap();
        owner.grant(&table, "reader", &[Select]).unwrap();
        let id = reader.prepare(&sql).unwrap();
        let cursor = reader.execute(id, &[]).unwrap();
        owner.revoke(&table, "reader", &[Select]).unwrap();
        rejected(reader.describe_result(id), "ACCESS_DENIED");
        rejected(reader.explain(&sql), "NO_TABLE");
        assert!(
            read(&mut reader, cursor) == [vec![Number(20)], vec![Number(60)], vec![Number(70)]]
        );
        rejected(reader.execute(id, &[]), "ACCESS_DENIED");
    }
}
