#[path = "common/group_pairs.rs"]
mod group_pairs;
#[path = "common/left_pairs.rs"]
mod left_pairs;
#[allow(dead_code)]
#[path = "common/ordered_pairs.rs"]
mod ordered_pairs;

use altora_core::{
    Counters, CursorId, Database, Date, DecimalInput, Descriptor, Error, Instance,
    JoinMethod::{Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Nullability::{NotNull, Nullable},
    Operation, Outcome, Parameter, PredicateOptions,
    Privilege::Select,
    ResultType,
    ResultValue::{self, Decimal, Null, Number, Text},
    Session, Value,
};
use group_pairs::groups;
use left_pairs::Key;
use ordered_pairs::{Kind, Pair};
use std::sync::Arc;

const DUE: &str = "requests.due <= to_date('2024-03-01 00:00:01','YYYY-MM-DD HH24:MI:SS')";
const SOURCE: &str = "requests left join statuses on requests.id = statuses.request_id";
const FIELDS: &str = "statuses.label, count(*) as qty, sum(requests.amount) as total";
const BOUND: &str = "select statuses.label, count(*) as qty, sum(requests.amount) as total
    from requests left join statuses on requests.id = statuses.request_id
    where requests.due <= :deadline group by statuses.label";

// Две заявки с одним ключом, совпадения с пустым названием и без
// слагаемых, разные регистры, пропуск срока и NULL с обеих сторон ON.
const REQUESTS: [(Key, Option<i128>, Option<u8>, &str); 8] = [
    (Some(1), Some(1025), Some(0), "A"),
    (Some(2), None, Some(1), "a"),
    (Some(1), Some(275), Some(1), "B"),
    (Some(3), Some(-25), Some(1), "A"),
    (Some(4), Some(80), Some(1), "a"),
    (Some(5), Some(90), Some(2), "C"),
    (Some(6), Some(50), None, "D"),
    (None, Some(20), Some(1), "A"),
];
const STATUSES: [(Key, &str, Option<i128>); 9] = [
    (Some(1), "принято", Some(3)),
    (Some(2), "ожидание", None),
    (Some(1), "отказ", Some(-2)),
    (Some(3), "", Some(7)),
    (Some(1), "принято", None),
    (Some(5), "Принято", Some(9)),
    (Some(6), "отказ", None),
    (None, "нет", Some(90)),
    (Some(7), "нет", Some(1)),
];

fn date(second: Option<u8>) -> Value {
    second.map_or(Value::Null, |n| {
        Value::Date(Date::new(2024, 3, 1, 0, 0, n).unwrap())
    })
}

fn decimal(n: Option<i128>, scale: i32) -> Parameter {
    n.map_or(Parameter::Value(Value::Null), |v| {
        Parameter::Decimal(DecimalInput::new(v, scale).unwrap())
    })
}

fn tag(label: &str) -> &str {
    if label.is_empty() {
        "пусто"
    } else {
        label
    }
}

fn fixture() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    // Первый столбец каждого входа индексируется. Ключи соединения
    // ставим вторыми, чтобы Merge сортировал оба входа.
    s.execute_ddl(
        "create table requests (amount number(9,2), id number, due date, tag varchar2(7) not null)",
    )
    .unwrap();
    s.execute_ddl("create table statuses (label varchar2(32), request_id number, fee number(8,3), tag varchar2(23) not null)").unwrap();
    let (a, _) = s
        .prepare_v7("insert into requests values (:n, :i, :d, :t)")
        .unwrap();
    for (id, cents, due, tag) in REQUESTS {
        s.execute_parameters(
            a,
            &[
                decimal(cents, 2),
                Parameter::Value(id.map_or(Value::Null, Value::Number)),
                Parameter::Value(date(due)),
                Parameter::Value(Value::Text(tag.into())),
            ],
        )
        .unwrap();
    }
    let (b, _) = s
        .prepare_v7("insert into statuses values (:l, :i, :f, :t)")
        .unwrap();
    for (id, label, fee) in STATUSES {
        s.execute_parameters(
            b,
            &[
                Parameter::Value(Value::Text(label.into())),
                Parameter::Value(id.map_or(Value::Null, Value::Number)),
                decimal(fee, 3),
                Parameter::Value(Value::Text(tag(label).into())),
            ],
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
            s.fetch_result(cursor, 1).unwrap()
        } else {
            s.fetch(cursor, 1)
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

#[derive(Clone, Copy)]
enum Projection {
    LabelTotals,
    FeesByRequestTag,
    CountByStatusTag,
    AmountByLabel,
}

use Projection::*;

impl Projection {
    fn sql(self, source: &str, filter: &str) -> String {
        let (fields, key) = match self {
            LabelTotals => (FIELDS, "statuses.label"),
            FeesByRequestTag => ("requests.tag, sum(statuses.fee), count(*)", "requests.tag"),
            CountByStatusTag => ("statuses.tag, count(*)", "statuses.tag"),
            AmountByLabel => ("statuses.label, sum(requests.amount)", "statuses.label"),
        };
        format!("select {fields} from {source} {filter} group by {key}")
    }

    fn expected(self, kind: &Kind, keep: impl Fn(Pair) -> bool) -> Rows {
        groups(
            kind,
            &REQUESTS.map(|r| r.0),
            &STATUSES.map(|r| r.0),
            keep,
            |(i, j)| match self {
                FeesByRequestTag => Some(REQUESTS[i].3),
                CountByStatusTag => j.map(|j| tag(STATUSES[j].1)),
                LabelTotals | AmountByLabel => j.map(|j| STATUSES[j].1),
            },
            |(i, j)| match self {
                FeesByRequestTag => j.and_then(|j| STATUSES[j].2),
                CountByStatusTag => None,
                LabelTotals | AmountByLabel => REQUESTS[i].1,
            },
        )
        .into_iter()
        .map(|(key, count, sum)| {
            let key = key.map_or(Null, |k| Text(k.into()));
            let sum = sum.map_or(Null, Decimal);
            match self {
                LabelTotals => vec![key, Number(count), sum],
                FeesByRequestTag => vec![key, sum, Number(count)],
                CountByStatusTag => vec![key, Number(count)],
                AmountByLabel => vec![key, sum],
            }
        })
        .collect()
    }
}

#[track_caller]
fn check(mut actual: Rows, expected: &Rows) {
    assert!(actual.len() == expected.len());
    for row in expected {
        let Some(i) = actual.iter().position(|item| item == row) else {
            panic!("группа не совпала с эталоном")
        };
        actual.swap_remove(i);
    }
}

fn analyzed(s: &mut Session, sql: &str, kind: &Kind, expected: &Rows) {
    let id = s.prepare(sql).unwrap();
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
        let pos = plan
            .iter()
            .position(|n| matches!(n.operation, Operation::Join(_)))
            .unwrap();
        let Operation::Join(decision) = &plan[pos].operation else {
            unreachable!()
        };
        assert!(decision.left_outer == matches!(kind, Kind::Left));
        assert!(method == Auto || decision.method == method);
        assert!(plan.last().unwrap().operation == Operation::Aggregate);
        let mut sorts = plan.iter().filter(|n| n.operation == Operation::Sort);
        if decision.method == Merge {
            for rows in [REQUESTS.len(), STATUSES.len()] {
                let sort = sorts.next().unwrap();
                assert!(sort.estimated_rows == rows);
                assert!(
                    sort.actual
                        == Some(Counters {
                            starts: 1,
                            reads: rows,
                            rows
                        })
                );
            }
        }
        assert!(sorts.next().is_none());
        check(read(s, cursor, false), expected);
    }
    assert!(s.release_stmt(id));
}

fn in_time(i: usize, bound: Option<u8>) -> bool {
    REQUESTS[i]
        .2
        .zip(bound)
        .is_some_and(|(due, limit)| due <= limit)
}

#[test]
fn both_keys_and_filter_orders_match_pairs_in_all_methods() {
    let (_, mut s) = fixture();
    for (join, kind) in [("inner join", Kind::Inner), ("left outer join", Kind::Left)] {
        let source = format!("requests {join} statuses on requests.id = statuses.request_id");
        for projection in [
            LabelTotals,
            FeesByRequestTag,
            CountByStatusTag,
            AmountByLabel,
        ] {
            let mut run = |filter: &str, keep: &dyn Fn(Pair) -> bool| {
                let sql = projection.sql(&source, filter);
                analyzed(&mut s, &sql, &kind, &projection.expected(&kind, keep));
            };
            run("", &|_| true);
            run(&format!("where {DUE}"), &|(i, _)| in_time(i, Some(1)));
            run(
                "where requests.due < to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
                &|_| false,
            );
            // При отказе всем совпавшим парам LEFT не должен породить новую пару.
            for (test, missing) in [
                ("statuses.request_id is null", true),
                ("statuses.request_id is not null", false),
            ] {
                for filter in [
                    format!("where {DUE} and {test}"),
                    format!("where {test} and {DUE}"),
                ] {
                    run(&filter, &|(i, j)| {
                        in_time(i, Some(1)) && j.is_none() == missing
                    });
                }
            }
        }
    }
}

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert!(matches!(result, Err(e) if e.code() == code));
}

#[test]
fn same_plan_rebinds_date_after_null_and_invalid_binds() {
    let (_, mut s) = fixture();
    rejected(s.prepare_v7(BOUND), "TYPE_MISMATCH");
    for number in [true, false] {
        rejected(
            s.prepare_with_predicates(
                BOUND,
                PredicateOptions {
                    date: false,
                    number,
                },
            ),
            "TYPE_MISMATCH",
        );
        let (id, _) = s
            .prepare_with_predicates(BOUND, PredicateOptions { date: true, number })
            .unwrap();
        assert!(s.describe_result(id).unwrap().params == ["DEADLINE"]);
        for extended in [true, false] {
            rejected(s.execute_prepared(id, &[]), "BIND_COUNT");
            rejected(s.execute_prepared(id, &[Value::Number(1)]), "TYPE_MISMATCH");
            assert!(s.current_cursor(id).is_none());
            for bound in [Some(1), Some(2), None, Some(1)] {
                let result = if extended {
                    s.execute_parameters(id, &[Parameter::Value(date(bound))])
                } else {
                    s.execute_prepared(id, &[date(bound)])
                };
                let Outcome::Cursor(cursor) = result.unwrap() else {
                    panic!()
                };
                let rows = LabelTotals.expected(&Kind::Left, |(i, _)| in_time(i, bound));
                check(read(&mut s, cursor, extended), &rows);
            }
        }
        assert!(s.release_stmt(id));
    }
}

#[test]
fn descriptors_preserve_width_scale_and_outer_nullability() {
    let (_, mut s) = fixture();
    let count = Descriptor {
        data_type: ResultType::Number,
        nullability: NotNull,
    };
    let sum = |scale| Descriptor {
        data_type: ResultType::Decimal {
            precision: 38,
            scale,
        },
        nullability: Nullable,
    };
    let text = |width, nullability| Descriptor {
        data_type: ResultType::Varchar2(width),
        nullability,
    };
    for (join, right) in [("join", NotNull), ("left join", Nullable)] {
        let source = format!("requests {join} statuses on requests.id=statuses.request_id");
        for (projection, names, descriptors) in [
            (
                LabelTotals,
                vec!["LABEL", "QTY", "TOTAL"],
                vec![text(32, Nullable), count, sum(2)],
            ),
            (
                FeesByRequestTag,
                vec!["TAG", "SUM", "COUNT"],
                vec![text(7, NotNull), sum(3), count],
            ),
            (
                CountByStatusTag,
                vec!["TAG", "COUNT"],
                vec![text(23, right), count],
            ),
            (
                AmountByLabel,
                vec!["LABEL", "SUM"],
                vec![text(32, Nullable), sum(2)],
            ),
        ] {
            let sql = projection.sql(&source, "");
            let id = s.prepare(&sql).unwrap();
            let desc = s.describe_result(id).unwrap();
            assert!(
                desc.params.is_empty() && desc.columns == names && desc.descriptors == descriptors
            );
            let cursor = s.execute_result(id, &[]).unwrap();
            let desc = s.describe_cursor_result(cursor).unwrap();
            assert!(desc.columns == names && desc.descriptors == descriptors);
            let rows = read(&mut s, cursor, true);
            let kind = if right == NotNull {
                Kind::Inner
            } else {
                Kind::Left
            };
            let want = projection.expected(&kind, |_| true);
            check(rows, &want);
        }
    }
}

#[test]
fn rejects_invalid_keys_and_unsupported_group_syntax() {
    let (_, mut s) = fixture();
    for key in ["requests.id", "requests.due", "statuses.fee"] {
        let sql = format!("select {key}, count(*) from {SOURCE} group by {key}");
        rejected(s.prepare(&sql), "TYPE_MISMATCH");
    }
    for (fields, tail) in [
        (FIELDS, ""),
        (FIELDS, "group by statuses.tag"),
        ("requests.tag, count(*)", "group by statuses.tag"),
        (FIELDS, "group by label"),
        (FIELDS, "group by statuses.label, requests.tag"),
        (FIELDS, "group by statuses.label order by statuses.label"),
        (FIELDS, "group by statuses.label having count(*) > 0"),
        ("count(*)", "group by statuses.label"),
        ("statuses.label", "group by statuses.label"),
        ("label, count(*)", "group by statuses.label"),
        (
            "distinct statuses.label, count(*)",
            "group by statuses.label",
        ),
        (
            "statuses.label, requests.tag, count(*)",
            "group by statuses.label",
        ),
        (
            "statuses.label, count(*), requests.tag",
            "group by statuses.label",
        ),
        (
            "statuses.label, count(*), count(*)",
            "group by statuses.label",
        ),
        (
            "statuses.label, sum(requests.amount), sum(statuses.fee)",
            "group by statuses.label",
        ),
        ("statuses.label, sum(amount)", "group by statuses.label"),
        (
            "statuses.label, count(statuses.label)",
            "group by statuses.label",
        ),
        (
            "statuses.label, sum(distinct requests.amount)",
            "group by statuses.label",
        ),
    ] {
        let sql = format!("select {fields} from {SOURCE} {tail}");
        rejected(s.prepare(&sql), "SYNTAX");
    }
    let bad = format!("select {FIELDS} from {SOURCE} group by statuses.unknown_field");
    rejected(s.prepare(&bad), "UNKNOWN_NAME");
}

#[test]
fn totals_single_table_and_nested_queries_keep_previous_behavior() {
    let (_, mut s) = fixture();
    let sql =
        format!("select count(*), sum(requests.amount) from {SOURCE} where requests.tag is null");
    let id = s.prepare(&sql).unwrap();
    let cursor = s.execute_result(id, &[]).unwrap();
    assert!(read(&mut s, cursor, true) == [vec![Number(0), Null]]);
    let id = s.prepare("select count(*) from requests").unwrap();
    let cursor = s.execute_result(id, &[]).unwrap();
    assert!(read(&mut s, cursor, true) == [vec![Number(REQUESTS.len() as i64)]]);
    rejected(
        s.prepare("select requests.tag, count(*) from requests group by requests.tag"),
        "SYNTAX",
    );
    let block = format!("begin select {FIELDS} from {SOURCE} group by statuses.label; end;");
    rejected(s.prepare_output(&block), "SYNTAX");
}

#[test]
fn both_grants_are_required_and_open_cursor_survives_revoke() {
    for (first, second) in [("requests", "statuses"), ("statuses", "requests")] {
        let (db, mut owner) = fixture();
        db.create_principal("reader").unwrap();
        let mut reader = db.open_session_as("reader").unwrap();
        reader.set_current_schema(owner.user()).unwrap();
        owner
            .grant(&owner.table(first).unwrap(), "reader", &[Select])
            .unwrap();
        rejected(reader.prepare_with_date_predicates(BOUND), "NO_TABLE");
        let table = owner.table(second).unwrap();
        owner.grant(&table, "reader", &[Select]).unwrap();
        let (id, _) = reader.prepare_with_date_predicates(BOUND).unwrap();
        let Outcome::Cursor(cursor) = reader.execute_prepared(id, &[date(Some(1))]).unwrap() else {
            panic!()
        };
        owner.revoke(&table, "reader", &[Select]).unwrap();
        rejected(reader.describe_result(id), "ACCESS_DENIED");
        check(
            read(&mut reader, cursor, false),
            &LabelTotals.expected(&Kind::Left, |(i, _)| in_time(i, Some(1))),
        );
        rejected(
            reader.execute_prepared(id, &[Value::Number(1)]),
            "ACCESS_DENIED",
        );
        assert!(reader.current_cursor(id).is_none());
    }
}
