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
    Operation, Outcome, Parameter, PlanNode, PredicateOptions,
    Privilege::Select,
    ResultType,
    ResultValue::{self, Decimal, Null, Number, Text},
    Session, Value,
};
use group_pairs::{groups, Group};
use left_pairs::Key;
use ordered_pairs::{asc, desc, Kind, Pair};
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
    fn key(self) -> &'static str {
        match self {
            LabelTotals | AmountByLabel => "statuses.label",
            FeesByRequestTag => "requests.tag",
            CountByStatusTag => "statuses.tag",
        }
    }

    fn sql(self, source: &str, filter: &str) -> String {
        let fields = match self {
            LabelTotals => FIELDS,
            FeesByRequestTag => "requests.tag, sum(statuses.fee), count(*)",
            CountByStatusTag => "statuses.tag, count(*)",
            AmountByLabel => "statuses.label, sum(requests.amount)",
        };
        format!(
            "select {fields} from {source} {filter} group by {}",
            self.key()
        )
    }

    fn grouped(self, kind: &Kind, keep: impl Fn(Pair) -> bool) -> Vec<Group<'static>> {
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
    }

    fn row(self, (key, count, sum): Group<'_>) -> Vec<ResultValue> {
        let key = key.map_or(Null, |k| Text(k.into()));
        let sum = sum.map_or(Null, Decimal);
        match self {
            LabelTotals => vec![key, Number(count), sum],
            FeesByRequestTag => vec![key, sum, Number(count)],
            CountByStatusTag => vec![key, Number(count)],
            AmountByLabel => vec![key, sum],
        }
    }

    fn expected(self, kind: &Kind, keep: impl Fn(Pair) -> bool) -> Rows {
        self.grouped(kind, keep)
            .into_iter()
            .map(|g| self.row(g))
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

fn analyzed(s: &mut Session, sql: &str, kind: &Kind, verify: impl Fn(&[PlanNode], Rows)) {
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
        let mut sorts = plan[..pos]
            .iter()
            .filter(|n| n.operation == Operation::Sort);
        assert!(decision.sort_comparisons.is_some() == (decision.method == Merge));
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
        let rows = read(s, cursor, false);
        assert!((decision.result_bytes.unwrap() == 0) == rows.is_empty());
        verify(&plan[pos..], rows);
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
                let expected = projection.expected(&kind, keep);
                analyzed(&mut s, &sql, &kind, |plan, rows| {
                    assert!(plan.iter().all(|n| n.operation != Operation::Sort));
                    assert!(plan.last().unwrap().operation == Operation::Aggregate);
                    check(rows, &expected);
                });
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

fn group_case<K: Ord>(
    s: &mut Session,
    kind: &Kind,
    projection: Projection,
    minimum: Option<i64>,
    order: &str,
    key: impl Fn(Group<'static>) -> K,
) {
    let join = match kind {
        Kind::Inner => "inner join",
        Kind::Left => "left outer join",
    };
    let source = format!("requests {join} statuses on requests.id = statuses.request_id");
    let joined = left_pairs::pairs(&REQUESTS.map(|r| r.0), &STATUSES.map(|r| r.0))
        .into_iter()
        .filter(|(_, j)| matches!(kind, Kind::Left) || j.is_some())
        .count();
    for filter in [String::new(), format!("where {DUE}")] {
        let mut sql = projection.sql(&source, &filter);
        if let Some(n) = minimum {
            sql.push_str(&format!(" having count(*)>={n}"));
        }
        if !order.is_empty() {
            sql.push_str(&format!(" order by {order}"));
        }

        let mut expected =
            projection.grouped(kind, |(i, _)| filter.is_empty() || in_time(i, Some(1)));
        let pairs = expected.iter().map(|g| g.1 as usize).sum();
        let groups = expected.len();
        if let Some(n) = minimum {
            expected.retain(|g| g.1 >= n);
        }
        expected.sort_by_key(|&g| key(g));

        analyzed(s, &sql, kind, |plan, rows| {
            let join = &plan[0];
            assert!(join.actual.unwrap().rows == joined);
            let mut tail = plan[1..].iter();
            let mut step = |operation, reads, rows| {
                let node = tail.next().unwrap();
                assert!(node.operation == operation && node.estimated_rows == join.estimated_rows);
                assert!(
                    node.actual
                        == Some(Counters {
                            starts: 1,
                            reads,
                            rows
                        })
                );
            };
            if !filter.is_empty() {
                step(Operation::Filter, joined, pairs);
            }
            step(Operation::Aggregate, pairs, groups);
            if minimum.is_some() {
                step(Operation::Filter, groups, expected.len());
            }
            if !order.is_empty() {
                step(Operation::Sort, expected.len(), expected.len());
            }
            assert!(tail.next().is_none());

            // Перестановки допустимы только внутри одинаковых ключей сортировки.
            let mut rows = rows.into_iter();
            for tied in expected.chunk_by(|&a, &b| key(a) == key(b)) {
                let want = tied.iter().map(|&g| projection.row(g)).collect();
                check(rows.by_ref().take(tied.len()).collect(), &want);
            }
            assert!(rows.next().is_none());
        });
    }
}

#[test]
fn having_and_order_match_finished_groups_in_all_methods() {
    let (_, mut s) = fixture();
    for kind in [Kind::Inner, Kind::Left] {
        for p in [
            LabelTotals,
            FeesByRequestTag,
            CountByStatusTag,
            AmountByLabel,
        ] {
            let name = p.key();
            group_case(&mut s, &kind, p, None, name, |(k, _, _)| asc(k));
            group_case(
                &mut s,
                &kind,
                p,
                None,
                &format!("{name} desc"),
                |(k, _, _)| desc(k),
            );
            if matches!(p, AmountByLabel) {
                continue;
            }
            group_case(&mut s, &kind, p, Some(2), "", |_| ());
            group_case(&mut s, &kind, p, None, "count(*)", |(_, n, _)| n);
            group_case(&mut s, &kind, p, Some(2), "count(*) desc", |(_, n, _)| -n);
            group_case(
                &mut s,
                &kind,
                p,
                Some(0),
                &format!("count(*) asc, {name} desc"),
                |(k, n, _)| (n, desc(k)),
            );
            for minimum in [2, 3, 4, 5, i64::MAX] {
                group_case(
                    &mut s,
                    &kind,
                    p,
                    Some(minimum),
                    &format!("count(*) desc, {name} asc"),
                    |(k, n, _)| (-n, asc(k)),
                );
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
            if !matches!(projection, AmountByLabel) {
                let sql = format!("{sql} having count(*) >= {} order by count(*)", i64::MAX);
                let id = s.prepare(&sql).unwrap();
                let cursor = s.execute_result(id, &[]).unwrap();
                let desc = s.describe_cursor_result(cursor).unwrap();
                assert!(desc.columns == names && desc.descriptors == descriptors);
                assert!(read(&mut s, cursor, true).is_empty());
            }
        }
    }
}

#[test]
fn group_and_total_resolve_only_visible_source_names() {
    let (_, mut s) = fixture();
    let mut rows = |sql: &str| {
        let id = s.prepare(sql).unwrap();
        let cursor = s.execute_result(id, &[]).unwrap();
        read(&mut s, cursor, true)
    };
    let expected = rows(&format!(
        "select {FIELDS} from {SOURCE} where {DUE}
         group by statuses.label having count(*) >= 1 order by count(*) desc,statuses.label"
    ));
    assert!(expected.len() > 1);
    let aliased = format!(
        "select st.label, count(*) as qty, sum(r.amount) as total
         from altora.requests R left join statuses St on ST.request_id=r.id
         where {} group by st.label having count(*) >= 1 order by count(*) desc,st.label",
        DUE.replace("requests.", "R.")
    );
    assert!(rows(&aliased) == expected);
    let total = rows(&format!(
        "select count(*), sum(requests.amount) from {SOURCE}"
    ));
    assert!(
        rows(
            "select count(*), sum(r.amount) from requests R
                  left join statuses on r.id=statuses.request_id"
        ) == total
    );

    for hidden in [
        aliased.replace("select st.label", "select statuses.label"),
        aliased.replace("r.amount", "requests.amount"),
        aliased.replace("R.due", "requests.due"),
        aliased.replace("group by st.label", "group by statuses.label"),
        aliased.replace("desc,st.label", "desc,statuses.label"),
    ] {
        rejected(s.prepare(&hidden), "UNKNOWN_NAME");
    }
    for sql in [
        "select count(*) from requests r",
        "select sum(amount) from requests r",
        "select count(*) from requests as r join statuses st on r.id=st.request_id",
        "select count(*) from requests r join statuses as st on r.id=st.request_id",
        "select sum(amount) from requests r join statuses st on r.id=st.request_id",
    ] {
        rejected(s.prepare(sql), "SYNTAX");
    }
}

#[test]
fn count_as_table_qualifier_does_not_require_a_count_metric() {
    let (_, mut s) = fixture();
    s.execute_ddl("create table count (id number, tag varchar2(7))")
        .unwrap();
    let id = s
        .prepare(
            "select count.tag, sum(requests.amount) from requests
        left join count on requests.id = count.id group by count.tag order by count.tag",
        )
        .unwrap();
    let cursor = s.execute_result(id, &[]).unwrap();
    let sum = REQUESTS.iter().filter_map(|r| r.1).sum();
    assert!(read(&mut s, cursor, true) == [vec![Null, Decimal(sum)]]);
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
fn rejects_invalid_having_and_group_order() {
    let (_, mut s) = fixture();
    for tail in [
        "having sum(requests.amount) >= 1",
        "having count(statuses.label) >= 1",
        "having count(*) = 1",
        "having count(*) <= 1",
        "having count(*) >= -1",
        "having count(*) >= +1",
        "having count(*) >= 1.0",
        "having count(*) >= :n",
        "having count(*) >= 9223372036854775808",
        "having count(*) >= 1 having count(*) >= 2",
        "order by label",
        "order by qty",
        "order by 1",
        "order by statuses.tag",
        "order by sum(requests.amount)",
        "order by count(statuses.label)",
        "order by count(*), requests.tag",
        "order by count(*), count(*)",
        "order by statuses.label, count(*)",
        "order by count(*), statuses.label, statuses.label",
        "order by statuses.label having count(*) >= 1",
    ] {
        let sql = format!("{} {tail}", LabelTotals.sql(SOURCE, ""));
        rejected(s.prepare(&sql), "SYNTAX");
    }
    // Одноимённый столбец другой стороны не является ключом группы.
    let by_tag = FeesByRequestTag.sql(SOURCE, "");
    rejected(
        s.prepare(&format!("{by_tag} order by statuses.tag")),
        "SYNTAX",
    );
    rejected(
        s.prepare(&format!("{by_tag} order by requests.unknown_field")),
        "UNKNOWN_NAME",
    );
    for base in [
        AmountByLabel.sql(SOURCE, ""),
        format!("select count(*) from {SOURCE}"),
        format!("select requests.tag from {SOURCE}"),
    ] {
        for tail in ["having count(*) >= 1", "order by count(*)"] {
            rejected(s.prepare(&format!("{base} {tail}")), "SYNTAX");
        }
    }
    rejected(
        s.prepare(&format!(
            "select count(*) from {SOURCE} order by requests.tag"
        )),
        "SYNTAX",
    );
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

#[test]
fn self_join_group_uses_the_managers_department() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(
        "create table staff(id number primary key, manager_id number,
                  dept varchar2(12),pay number(12,2),hired date)",
    )
    .unwrap();
    for (id, manager, dept, pay, second) in [
        (1, "null", "A", 1, 0),
        (2, "1", "B", 2, 1),
        (3, "1", "C", 3, 1),
        (4, "9", "D", 7, 1),
        (5, "1", "E", 5, 2),
        (6, "2", "F", 6, 1),
    ] {
        s.execute_insert(&format!("insert into staff values({id},{manager},'{dept}',
            cast({pay}.25 as number(12,2)),to_date('2024-03-01 00:00:0{second}','YYYY-MM-DD HH24:MI:SS'))"),&[]).unwrap();
    }
    let sql = "select m.dept,count(*) as qty,sum(e.pay) as total
          from staff e left join staff m on e.manager_id=m.id
          where e.hired <= to_date('2024-03-01 00:00:01','YYYY-MM-DD HH24:MI:SS')
          group by m.dept having count(*) >= 2 order by count(*) desc,m.dept";
    let id = s.prepare(sql).unwrap();
    let c = s.execute_result(id, &[]).unwrap();
    assert!(
        read(&mut s, c, true)
            == [
                vec![Text("A".into()), Number(2), Decimal(550)],
                vec![Null, Number(2), Decimal(850)],
            ]
    );
    rejected(
        s.prepare(&sql.replace("group by m.dept", "group by e.dept")),
        "SYNTAX",
    );
}
