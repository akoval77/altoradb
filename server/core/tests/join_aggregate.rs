#[path = "common/aggregate_pairs.rs"]
mod aggregate_pairs;
#[path = "common/left_pairs.rs"]
mod left_pairs;

use aggregate_pairs::{aggregate, Kind, Pair};
use altora_core::{
    Checkpoint, CursorId, Database, DecimalInput, Descriptor, Error, Execution, Instance,
    JoinMethod::{self, Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Nullability::{NotNull, Nullable},
    Operation, Parameter,
    Privilege::Select,
    ResultType,
    ResultValue::{self, Decimal, Null, Number},
    Session, Value,
};
use left_pairs::Key;
use std::{cell::Cell, sync::Arc};

const METHODS: [JoinMethod; 6] = [
    Auto,
    NestedLoops(Left),
    NestedLoops(Right),
    Hash(Left),
    Hash(Right),
    Merge,
];
const REQUESTS: [(Key, Option<i128>); 6] = [
    (Some(1), Some(125)),
    (Some(2), None),
    (Some(1), Some(-25)),
    (None, Some(41)),
    (Some(3), Some(70)),
    (Some(4), Some(-70)),
];
const STATUSES: [(Key, Option<i128>, Option<&str>); 6] = [
    (Some(1), Some(6001), Some("ok")),
    (Some(2), Some(-10), None),
    (Some(1), None, Some("ok")),
    (None, Some(99), None),
    (Some(1), Some(-4000), None),
    (Some(3), Some(10), Some("ok")),
];

fn decimal(n: Option<i128>, scale: i32) -> Parameter {
    n.map_or(Parameter::Value(Value::Null), |v| {
        Parameter::Decimal(DecimalInput::new(v, scale).unwrap())
    })
}

fn tables() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table requests (k number, amount number(7,2), due date)")
        .unwrap();
    s.execute_ddl("create table statuses (k number, amount number(9,3), label varchar2(8))")
        .unwrap();
    (db, s)
}

fn fixture() -> Session {
    let (_, mut s) = tables();
    let (a, _) = s
        .prepare_v7("insert into requests values (:k, :v, null)")
        .unwrap();
    for (k, n) in REQUESTS {
        s.execute_parameters(
            a,
            &[
                Parameter::Value(k.map_or(Value::Null, Value::Number)),
                decimal(n, 2),
            ],
        )
        .unwrap();
    }
    let (b, _) = s
        .prepare_v7("insert into statuses values (:k, :v, :label)")
        .unwrap();
    for (k, n, label) in STATUSES {
        let text = Value::Text(label.unwrap_or_default().into());
        s.execute_parameters(
            b,
            &[
                Parameter::Value(k.map_or(Value::Null, Value::Number)),
                decimal(n, 3),
                Parameter::Value(text),
            ],
        )
        .unwrap();
    }
    s
}

fn one_row(s: &mut Session, cursor: CursorId, expected: &[ResultValue]) {
    let rows = s.fetch(cursor, 2).unwrap();
    assert!(rows.len() == 1);
    assert!(rows
        .into_iter()
        .flatten()
        .map(ResultValue::from)
        .eq(expected.iter().cloned()));
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
    assert!(s.close_cursor(cursor));
}

fn check(
    s: &mut Session,
    sql: &str,
    names: &[&str],
    descriptors: &[Descriptor],
    expected: &[ResultValue],
) {
    let id = s.prepare(sql).unwrap();
    let desc = s.describe_result(id).unwrap();
    assert!(desc.params.is_empty() && desc.columns == names && desc.descriptors == descriptors);
    let cursor = s.execute_result(id, &[]).unwrap();
    let rows = s.fetch_result(cursor, 2).unwrap();
    assert!(rows.len() == 1 && rows[0] == expected);
    assert!(s.fetch_result(cursor, 1).unwrap().is_empty());
    assert!(s.close_cursor(cursor));
    for method in METHODS {
        let options = JoinOptions {
            method,
            ..Default::default()
        };
        let (cursor, plan) = s.analyze_with_join(id, &[], options).unwrap();
        assert!(plan.iter().any(
            |n| matches!(&n.operation, Operation::Join(d) if method == Auto || method == d.method)
        ));
        one_row(s, cursor, expected);
    }
}

const COUNT: Descriptor = Descriptor {
    data_type: ResultType::Number,
    nullability: NotNull,
};
fn sum(scale: u8) -> Descriptor {
    Descriptor {
        data_type: ResultType::Decimal {
            precision: 38,
            scale,
        },
        nullability: Nullable,
    }
}

type Filter = (&'static str, fn(Pair) -> bool);
const FILTERS: [Filter; 5] = [
    ("", |_| true),
    ("where requests.amount is null", |(i, _)| {
        REQUESTS[i].1.is_none()
    }),
    ("where requests.amount is not null", |(i, _)| {
        REQUESTS[i].1.is_some()
    }),
    ("where statuses.label is null", |(_, j)| {
        j.and_then(|i| STATUSES[i].2).is_none()
    }),
    ("where statuses.label is not null", |(_, j)| {
        j.and_then(|i| STATUSES[i].2).is_some()
    }),
];

#[test]
fn both_sides_match_the_pair_reference() {
    let mut s = fixture();
    // При отборе по названию в сумму входят и совпадения с пустой меткой.
    check(
        &mut s,
        &format!("select sum(requests.amount) as total {FROM} where statuses.label is null"),
        &["TOTAL"],
        &[sum(2)],
        &[Decimal(71)],
    );
    let left = REQUESTS.map(|r| r.0);
    let right = STATUSES.map(|r| r.0);
    for (join, kind) in [
        ("join", Kind::Inner),
        ("inner join", Kind::Inner),
        ("left join", Kind::Left),
        ("left outer join", Kind::Left),
    ] {
        for on in ["statuses.k = requests.k", "requests.k = statuses.k"] {
            for (filter, keep) in FILTERS {
                let from = format!("from requests {join} statuses on {on} {filter}");
                let (count, a) = aggregate(kind, &left, &right, keep, |(i, _)| REQUESTS[i].1);
                let (_, b) = aggregate(kind, &left, &right, keep, |(_, j)| {
                    j.and_then(|i| STATUSES[i].1)
                });
                check(
                    &mut s,
                    &format!("select count(*), sum(requests.amount) {from}"),
                    &["COUNT", "SUM"],
                    &[COUNT, sum(2)],
                    &[Number(count), a.map_or(Null, Decimal)],
                );
                check(
                    &mut s,
                    &format!("select sum(statuses.amount) as total, count(*) as qty {from}"),
                    &["TOTAL", "QTY"],
                    &[sum(3), COUNT],
                    &[b.map_or(Null, Decimal), Number(count)],
                );
            }
        }
    }
}

const FROM: &str = "from requests left join statuses on requests.k = statuses.k";

#[test]
fn empty_filtered_and_null_only_inputs_still_produce_one_row() {
    let (_, mut s) = tables();
    let query = format!("select count(*), sum(statuses.amount) {FROM}");
    check(
        &mut s,
        &query,
        &["COUNT", "SUM"],
        &[COUNT, sum(3)],
        &[Number(0), Null],
    );
    s.execute_insert("insert into requests values (1, null, null)", &[])
        .unwrap();
    check(
        &mut s,
        &format!("select sum(statuses.amount) {FROM}"),
        &["SUM"],
        &[sum(3)],
        &[Null],
    );
    s.execute_insert("insert into statuses values (1, null, 'ok')", &[])
        .unwrap();
    check(
        &mut s,
        &format!("{query} where statuses.label is null"),
        &["COUNT", "SUM"],
        &[COUNT, sum(3)],
        &[Number(0), Null],
    );
    check(
        &mut s,
        &format!("select count(*) as qty {FROM}"),
        &["QTY"],
        &[COUNT],
        &[Number(1)],
    );
}

fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert!(matches!(result, Err(e) if e.code() == code));
}

#[test]
fn only_qualified_decimal_sums_and_count_star() {
    let mut s = fixture();
    for (arg, code) in [
        ("amount", "SYNTAX"),
        ("absent.amount", "UNKNOWN_NAME"),
        ("requests.unknown_field", "UNKNOWN_NAME"),
        ("statuses.k", "TYPE_MISMATCH"),
        ("requests.due", "TYPE_MISMATCH"),
        ("statuses.label", "TYPE_MISMATCH"),
    ] {
        rejected(
            s.prepare(&format!("select count(*), sum({arg}) {FROM}")),
            code,
        );
    }
    for list in [
        "count(requests.k)",
        "count(*), count(*)",
        "sum(requests.amount), sum(statuses.amount)",
        "requests.k, count(*)",
        "sum(requests.amount), statuses.k",
        "distinct count(*)",
        "sum(distinct requests.amount)",
        "count(distinct statuses.k)",
    ] {
        assert!(s.prepare(&format!("select {list} {FROM}")).is_err());
    }
    for suffix in ["group by requests.k", "order by statuses.k", "order by 1"] {
        assert!(s
            .prepare(&format!("select count(*) {FROM} {suffix}"))
            .is_err());
    }
    assert!(s
        .prepare_output(&format!("begin select count(*) into :n {FROM}; end;"))
        .is_err());
}

#[test]
fn single_table_and_legacy_profile_keep_their_grammar() {
    let mut s = fixture();
    let id = s
        .prepare("select sum(amount), count(*) from requests")
        .unwrap();
    let cursor = s.execute(id, &[]).unwrap();
    one_row(&mut s, cursor, &[Decimal(141), Number(6)]);
    assert!(s
        .prepare("select sum(requests.amount) from requests")
        .is_err());

    let mut ordinary = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    for name in ["requests", "statuses"] {
        ordinary
            .execute_ddl(&format!("create table {name} (k number, amount number)"))
            .unwrap();
    }
    ordinary
        .prepare(&format!("select requests.k {FROM}"))
        .unwrap();
    for list in ["count(*)", "sum(requests.amount)"] {
        assert!(ordinary
            .prepare_v7(&format!("select {list} {FROM}"))
            .is_err());
    }
}

#[test]
fn count_requires_both_grants_even_without_projected_columns() {
    let query = format!("select count(*) {FROM}");
    for (first, second) in [("requests", "statuses"), ("statuses", "requests")] {
        let (db, mut owner) = tables();
        db.create_principal("reader").unwrap();
        let mut reader = db.open_session_as("reader").unwrap();
        reader.set_current_schema(owner.user()).unwrap();
        owner
            .grant(&owner.table(first).unwrap(), "reader", &[Select])
            .unwrap();
        rejected(reader.prepare(&query), "NO_TABLE");
        let table = owner.table(second).unwrap();
        owner.grant(&table, "reader", &[Select]).unwrap();
        let id = reader.prepare(&query).unwrap();
        let cursor = reader.execute_result(id, &[]).unwrap();
        owner.revoke(&table, "reader", &[Select]).unwrap();
        rejected(reader.describe_result(id), "ACCESS_DENIED");
        rejected(reader.execute_result(id, &[]), "ACCESS_DENIED");
        assert!(reader.current_cursor(id).is_none());
        rejected(reader.fetch_result(cursor, 1), "NO_CURSOR");
    }
}

#[test]
fn wide_partial_sum_and_final_overflow_allow_retry_after_rollback() {
    const MAX: i128 = 10i128.pow(38) - 1;
    for sign in [1, -1] {
        let db = Instance::new(Database::new_typed().unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl("create table requests (k number, amount number(38,38) not null)")
            .unwrap();
        s.execute_ddl("create table statuses (k number)").unwrap();
        s.execute_insert("insert into statuses values (1)", &[])
            .unwrap();
        let (insert, _) = s.prepare_v7("insert into requests values (1, :v)").unwrap();
        // При прямом обходе первые два слагаемых уже выходят за i128.
        for n in [sign * MAX, sign * MAX, -sign * MAX] {
            s.execute_parameters(insert, &[decimal(Some(n), 38)])
                .unwrap();
        }
        let query = format!("select count(*), sum(requests.amount) {FROM}");
        let id = s.prepare_additional(&query).unwrap();
        assert!(s.describe_result(id).unwrap().descriptors == [COUNT, sum(38)]);
        s.enable_transactions();
        for method in METHODS {
            let options = JoinOptions {
                method,
                ..Default::default()
            };
            let (old, _) = s.analyze_with_join(id, &[], options).unwrap();
            s.execute_parameters(insert, &[decimal(Some(sign), 38)])
                .unwrap();
            rejected(s.analyze_with_join(id, &[], options), "NUMERIC_OVERFLOW");
            assert!(s.current_cursor(id).is_none());
            rejected(s.fetch(old, 1), "NO_CURSOR");
            s.rollback().unwrap();
            let (cursor, _) = s.analyze_with_join(id, &[], options).unwrap();
            one_row(&mut s, cursor, &[Number(3), Decimal(sign * MAX)]);
        }
    }
}

#[test]
fn interrupt_during_accumulation_or_publication_and_reuse_plan() {
    let (_, mut s) = tables();
    let (insert, _) = s
        .prepare_v7("insert into requests values (1, :v, null)")
        .unwrap();
    for _ in 0..32 {
        s.execute_parameters(insert, &[decimal(Some(1), 2)])
            .unwrap();
        s.execute_insert("insert into statuses values (1, null, null)", &[])
            .unwrap();
    }
    let id = s
        .prepare(&format!("select count(*), sum(requests.amount) {FROM}"))
        .unwrap();
    for method in METHODS {
        let options = JoinOptions {
            method,
            ..Default::default()
        };
        for point in [Checkpoint::Scan, Checkpoint::Publish] {
            for disconnect in [false, true] {
                let old = s.execute(id, &[]).unwrap();
                let scans = Cell::new(0);
                let dropped = Cell::new(false);
                let stop = |p| {
                    if p == Checkpoint::Scan {
                        scans.set(scans.get() + 1);
                    }
                    if p != point || (p == Checkpoint::Scan && scans.get() < 2) {
                        return false;
                    }
                    dropped.set(disconnect);
                    !disconnect
                };
                let disconnected = || dropped.get();
                let execution = Execution::new(&stop, &disconnected);
                rejected(
                    s.analyze_join_with(id, &[], options, &execution),
                    "CANCELLED",
                );
                assert!(s.current_cursor(id).is_none());
                rejected(s.fetch(old, 1), "NO_CURSOR");
                let (cursor, _) = s.analyze_with_join(id, &[], options).unwrap();
                one_row(&mut s, cursor, &[Number(1024), Decimal(1024)]);
            }
        }
    }
}
