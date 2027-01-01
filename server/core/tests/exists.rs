use altora_core::{
    CursorId, Database, Date, Error, Instance,
    JoinMethod::{self, Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Nullability, Operation, Outcome, Parameter, PlanNode, PredicateOptions,
    Privilege::Select,
    ResultValue, Session, Value,
    Value::{Null, Number},
};
use std::sync::Arc;

#[path = "common/exists.rs"]
mod exists;

use exists::{
    positions, Calendar,
    Deadline::{self, Any, Through},
    Mode::{self, Exists, NotExists},
};

type Key = Option<i64>;
type Review = (Key, Option<Calendar>);

const EARLY: Calendar = (2028, 2, 29, 23, 59, 58);
const CUTOFF: Calendar = (2028, 2, 29, 23, 59, 59);
const LATE: Calendar = (2028, 3, 1, 0, 0, 0);
const REQUESTS: [Key; 4] = [Some(1), Some(2), Some(3), Some(4)];
const REVIEWS: [Review; 5] = [
    (Some(1), Some(EARLY)),
    (Some(1), Some(CUTOFF)),
    (Some(2), Some(LATE)),
    (Some(3), None),
    (None, Some(EARLY)),
];

#[track_caller]
fn check_ids(ids: &[Key], inner: &[Review], deadline: Deadline, present: &[i64], absent: &[i64]) {
    for (mode, expected) in [(Exists, present), (NotExists, absent)] {
        let actual: Vec<_> = positions(ids, inner, deadline, mode)
            .into_iter()
            .map(|i| ids[i].unwrap())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn reviews_at_the_deadline_without_a_deadline_and_with_a_null_bound() {
    check_ids(&REQUESTS, &REVIEWS, Through(Some(CUTOFF)), &[1], &[2, 3, 4]);
    check_ids(&REQUESTS, &REVIEWS, Any, &[1, 2, 3], &[4]);
    check_ids(&REQUESTS, &REVIEWS, Through(None), &[], &[1, 2, 3, 4]);
}

#[test]
fn either_or_both_inputs_can_be_empty() {
    check_ids(&[], &REVIEWS, Any, &[], &[]);
    check_ids(&REQUESTS, &[], Any, &[], &[1, 2, 3, 4]);
    check_ids(&[], &[], Any, &[], &[]);
}

#[test]
fn a_late_review_does_not_hide_a_match_exactly_at_the_deadline() {
    let reviews = [
        (Some(1), Some(LATE)),
        (Some(1), None),
        (Some(1), Some(CUTOFF)),
    ];
    check_ids(&[Some(1)], &reviews, Through(Some(CUTOFF)), &[1], &[]);
    check_ids(&[Some(1)], &reviews, Through(Some(EARLY)), &[], &[1]);
}

#[test]
fn repeated_outer_keys_and_identical_projections_keep_their_multiplicity() {
    let keys = [Some(1), None, Some(1), Some(2), None, Some(2)];
    let projection = ["a", "b", "a", "c", "b", "c"];
    let deadline = Through(Some(CUTOFF));
    let present = positions(&keys, &REVIEWS, deadline, Exists);
    let absent = positions(&keys, &REVIEWS, deadline, NotExists);
    assert_eq!(present, [0, 2]);
    assert_eq!(absent, [1, 3, 4, 5]);
    let project = |rows: Vec<usize>| rows.into_iter().map(|i| projection[i]).collect::<Vec<_>>();
    assert_eq!(project(present), ["a", "a"]);
    assert_eq!(project(absent), ["b", "c", "b", "c"]);
    assert_eq!(positions(&keys, &REVIEWS, Any, NotExists), [1, 4]);
}

#[test]
fn each_manager_is_returned_once_regardless_of_the_number_of_reports() {
    // Те же сотрудники, что в join_alias.rs, с руководителем во внешней роли.
    let ids = [Some(1), Some(2), Some(3), Some(4)];
    let managers = [None, Some(1), Some(1), Some(9)];
    let employees = managers.map(|manager| (manager, None));
    check_ids(&ids, &employees, Any, &[1], &[2, 3, 4]);
}

const CREATE_REQUESTS: &str = "create table app.requests(id number primary key)";
const CREATE_REVIEWS: &str =
    "create table app.reviews(id number primary key, request_id number, checked_at date)";
const IN_TIME: &str = " and v.checked_at <= to_date('2028-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";
const BOUND: &str = " and v.checked_at <= :cutoff";
const MODES: [(Mode, &str); 2] = [(Exists, "exists"), (NotExists, "not exists")];

fn date(value: Option<Calendar>) -> Value {
    value.map_or(Null, |(y, m, d, h, min, sec)| {
        Value::Date(Date::new(y, m, d, h, min, sec).unwrap())
    })
}

fn fixture() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(CREATE_REQUESTS).unwrap();
    s.execute_ddl(CREATE_REVIEWS).unwrap();
    // Порядок вставки не совпадает с запрошенной сортировкой.
    for id in REQUESTS.into_iter().rev() {
        s.execute_insert(
            "insert into app.requests values(:id)",
            &[Number(id.unwrap())],
        )
        .unwrap();
    }
    for (i, (key, stamp)) in REVIEWS.into_iter().enumerate() {
        s.execute_insert(
            "insert into app.reviews values(:id,:request_id,:checked_at)",
            &[Number(i as i64 + 1), key.map_or(Null, Number), date(stamp)],
        )
        .unwrap();
    }
    (db, s)
}

fn query(predicate: &str, key: &str, filter: &str) -> String {
    format!(
        "select r.id from app.requests r where {predicate}
        (select 1 from app.reviews v where {key}{filter}) order by r.id"
    )
}

fn expected(mode: Mode, deadline: Deadline) -> Vec<Vec<Value>> {
    positions(&REQUESTS, &REVIEWS, deadline, mode)
        .into_iter()
        .map(|i| vec![Number(REQUESTS[i].unwrap())])
        .collect()
}

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert!(matches!(result,Err(e) if e.code()==code));
}

#[track_caller]
fn check_cursor(s: &mut Session, cursor: CursorId, rows: &[Vec<Value>]) {
    for row in rows {
        assert!(s.fetch(cursor, 1).unwrap() == std::slice::from_ref(row));
    }
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
    assert!(s.close_cursor(cursor));
}

fn check_plan(plan: &[PlanNode], mode: Mode, method: JoinMethod, actual: Option<usize>) {
    let (node, decision) = plan
        .iter()
        .find_map(|node| match &node.operation {
            Operation::Join(decision) => Some((node, decision)),
            _ => None,
        })
        .unwrap();
    let expected = match mode {
        Exists => altora_core::Existence::Exists,
        NotExists => altora_core::Existence::NotExists,
    };
    assert_eq!(decision.existence, Some(expected));
    assert!(!decision.left_outer);
    assert!(matches!(decision.method, NestedLoops(Left) | Hash(Right)));
    assert!(method == Auto || method == decision.method);
    assert!(decision.estimated_rows <= decision.input_rows[0]);
    assert!(node.estimated_rows <= decision.input_rows[0]);
    assert_eq!(node.actual.map(|c| c.rows), actual);
}

#[track_caller]
fn check_methods(s: &mut Session, mode: Mode, sql: &str, rows: &[Vec<Value>]) {
    let id = s.prepare(sql).unwrap();
    for method in [Auto, NestedLoops(Left), Hash(Right)] {
        let opts = JoinOptions {
            method,
            ..Default::default()
        };
        check_plan(&s.explain_with_join(sql, opts).unwrap(), mode, method, None);
        let (cursor, plan) = s.analyze_with_join(id, &[], opts).unwrap();
        check_plan(&plan, mode, method, Some(rows.len()));
        check_cursor(s, cursor, rows);
    }
    assert!(s.release_stmt(id));
}

#[test]
fn both_key_orders_and_deadlines_match_reference_in_each_plan() {
    let (_, mut s) = fixture();
    for (mode, predicate) in MODES {
        for key in ["v.request_id=r.id", "r.id=v.request_id"] {
            for (filter, bound) in [
                ("", Any),
                (IN_TIME, Through(Some(CUTOFF))),
                (" and v.checked_at <= null", Through(None)),
            ] {
                check_methods(
                    &mut s,
                    mode,
                    &query(predicate, key, filter),
                    &expected(mode, bound),
                );
            }
        }
    }
}

#[test]
fn search_continues_after_a_late_review_and_handles_empty_sources() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(CREATE_REQUESTS).unwrap();
    s.execute_ddl(CREATE_REVIEWS).unwrap();
    let check = |s: &mut Session, keys: &[Key], reviews: &[Review]| {
        for (mode, predicate) in MODES {
            let rows: Vec<_> = positions(keys, reviews, Through(Some(CUTOFF)), mode)
                .into_iter()
                .map(|i| vec![Number(keys[i].unwrap())])
                .collect();
            check_methods(
                s,
                mode,
                &query(predicate, "v.request_id=r.id", IN_TIME),
                &rows,
            );
        }
    };
    check(&mut s, &[], &[]);
    s.execute_insert("insert into app.requests values(1)", &[])
        .unwrap();
    let keys = [Some(1)];
    check(&mut s, &keys, &[]);
    let reviews = [(Some(1), Some(LATE)), (Some(1), Some(CUTOFF))];
    for (i, (_, stamp)) in reviews.into_iter().enumerate() {
        s.execute_insert(
            "insert into app.reviews values(:id,1,:stamp)",
            &[Number(i as i64 + 1), date(stamp)],
        )
        .unwrap();
        check(&mut s, &keys, &reviews[..=i]);
    }
}

#[test]
fn incompatible_forced_methods_do_not_poison_the_plan() {
    let (_, mut s) = fixture();
    for (mode, predicate) in MODES {
        let sql = query(predicate, "v.request_id=r.id", "");
        let id = s.prepare(&sql).unwrap();
        for method in [NestedLoops(Right), Hash(Left), Merge] {
            let options = JoinOptions {
                method,
                ..Default::default()
            };
            rejected(
                s.explain_with_join(&sql, options),
                "UNSUPPORTED_JOIN_METHOD",
            );
            rejected(
                s.analyze_with_join(id, &[], options),
                "UNSUPPORTED_JOIN_METHOD",
            );
            assert!(s.current_cursor(id).is_none());
        }
        let cursor = s.execute(id, &[]).unwrap();
        check_cursor(&mut s, cursor, &expected(mode, Any));
    }
}

#[test]
fn date_parameter_rebinds_after_null_and_invalid_inputs() {
    let (_, mut s) = fixture();
    for (mode, predicate) in MODES {
        let sql = query(predicate, "v.request_id=r.id", BOUND);
        rejected(s.prepare_v7(&sql), "TYPE_MISMATCH");
        for number in [false, true] {
            rejected(
                s.prepare_with_predicates(
                    &sql,
                    PredicateOptions {
                        date: false,
                        number,
                    },
                ),
                "TYPE_MISMATCH",
            );
            let (id, _) = s
                .prepare_with_predicates(&sql, PredicateOptions { date: true, number })
                .unwrap();
            let desc = s.describe_result(id).unwrap();
            assert!(desc.params == ["CUTOFF"]);
            assert!(desc.columns == ["ID"]);
            assert!(desc.descriptors[0].nullability == Nullability::NotNull);
            for bound in [Some(CUTOFF), None, Some(LATE), Some(CUTOFF)] {
                if bound == Some(LATE) {
                    rejected(s.execute_prepared(id, &[]), "BIND_COUNT");
                    rejected(s.execute_prepared(id, &[Number(1)]), "TYPE_MISMATCH");
                    assert!(s.current_cursor(id).is_none());
                }
                let rows = expected(mode, Through(bound));
                let Outcome::Cursor(c) = s.execute_prepared(id, &[date(bound)]).unwrap() else {
                    panic!()
                };
                check_cursor(&mut s, c, &rows);
                let Outcome::Cursor(c) = s
                    .execute_parameters(id, &[Parameter::Value(date(bound))])
                    .unwrap()
                else {
                    panic!()
                };
                let extended: Vec<Vec<_>> = rows
                    .into_iter()
                    .map(|row| row.into_iter().map(ResultValue::from).collect())
                    .collect();
                assert!(s.fetch_result(c, 8).unwrap() == extended);
                assert!(s.close_cursor(c));
            }
            assert!(s.release_stmt(id));
        }
    }
}

#[test]
fn self_correlation_and_duplicate_projections_also_work_in_an_untyped_database() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.staff(id number primary key, manager_id number)")
        .unwrap();
    let managers = [None, Some(1), Some(1), Some(9)];
    let ids = [Some(1), Some(2), Some(3), Some(4)];
    for (id, key) in ids.into_iter().zip(managers) {
        s.execute_insert(
            "insert into app.staff values(:id,:manager)",
            &[Number(id.unwrap()), key.map_or(Null, Number)],
        )
        .unwrap();
    }
    for (mode, predicate) in MODES {
        let sql = format!(
            "select m.id from app.staff m where {predicate}
            (select 1 from app.staff e where e.manager_id=m.id) order by m.id desc"
        );
        let rows: Vec<_> = positions(&ids, &managers.map(|key| (key, None)), Any, mode)
            .into_iter()
            .rev()
            .map(|i| vec![Number(ids[i].unwrap())])
            .collect();
        check_methods(&mut s, mode, &sql, &rows);

        let sql = format!(
            "select e.manager_id from app.staff e where {predicate}
            (select 1 from app.staff m where m.manager_id=e.manager_id) order by e.manager_id"
        );
        let mut rows: Vec<_> = positions(&managers, &managers.map(|key| (key, None)), Any, mode)
            .into_iter()
            .map(|i| vec![managers[i].map_or(Null, Number)])
            .collect();
        rows.sort();
        check_methods(&mut s, mode, &sql, &rows);
    }
}

#[test]
fn decimal_keys_require_equal_scale_but_allow_different_precision() {
    let (_, mut s) = fixture();
    s.execute_ddl(
        "create table app.amounts(id number, x number(5,2), y number(12,2), z number(5,3))",
    )
    .unwrap();
    s.execute_insert(
        "insert into app.amounts values(1,cast(1.23 as number(5,2)),
           cast(1.23 as number(12,2)),cast(0.123 as number(5,3)))",
        &[],
    )
    .unwrap();
    s.execute_insert(
        "insert into app.amounts values(2,cast(1.24 as number(5,2)),null,null)",
        &[],
    )
    .unwrap();
    for (mode, predicate) in MODES {
        let sql = format!(
            "select a.id from app.amounts a where {predicate}
            (select 1 from app.amounts b where a.x=b.y) order by a.id"
        );
        let rows: Vec<_> = positions(
            &[Some(123), Some(124)],
            &[(Some(123), None), (None, None)],
            Any,
            mode,
        )
        .into_iter()
        .map(|i| vec![Number(i as i64 + 1)])
        .collect();
        check_methods(&mut s, mode, &sql, &rows);
        rejected(s.prepare(&sql.replace("b.y", "b.z")), "TYPE_MISMATCH");
    }
}

#[test]
fn only_one_correlated_subquery_with_two_explicit_visible_names() {
    let (_, mut s) = fixture();
    let sql = query("exists", "v.request_id=r.id", "");
    s.prepare(&sql).unwrap();
    for (case, (from, to)) in [
        ("select r.id", "select v.id"),
        ("select r.id", "select id"),
        ("select r.id", "select *"),
        ("select r.id", "select count(*)"),
        ("order by r.id", "order by v.id"),
        ("order by r.id", "order by id"),
        ("requests r", "requests as r"),
        ("reviews v", "reviews as v"),
        ("requests r", "requests"),
        ("reviews v", "reviews"),
        ("reviews v", "reviews R"),
        ("v.request_id", "reviews.request_id"),
        ("r.id", "requests.id"),
        ("select 1", "select v.id"),
        ("v.request_id=r.id", "v.request_id=v.id"),
        ("v.request_id=r.id", "r.id=r.id"),
        ("v.request_id=r.id", "v.request_id=1"),
        ("v.request_id=r.id", "v.request_id<>r.id"),
        (
            "v.request_id=r.id",
            "v.request_id=r.id and v.checked_at < null",
        ),
        (
            "v.request_id=r.id",
            "v.request_id=r.id and v.checked_at <= null and v.checked_at <= null",
        ),
        (
            "v.request_id=r.id",
            "v.request_id=r.id and v.request_id <= null",
        ),
        (
            "v.request_id=r.id",
            "v.request_id=r.id and exists (select 1 from app.requests t where t.id=v.id)",
        ),
        (
            "order by r.id",
            "and exists (select 1 from app.reviews w where w.request_id=r.id)",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let changed = sql.replace(from, to);
        assert!(
            changed != sql && s.prepare(&changed).is_err(),
            "case {case}"
        );
    }
    for invalid in [
        "select r.id from app.requests r where exists (select 1 from app.reviews v)",
        "select r.id from app.requests r where exists (select 1 from user_tables v where v.table_name=r.id)",
        "select r.id from app.reviews r where exists (select 1 from app.requests v where v.id=r.request_id and r.checked_at <= null)",
        "select r.id from app.requests r join app.reviews v on r.id=v.request_id where exists (select 1 from app.requests t where t.id=v.id)",
    ] {
        assert!(s.prepare(invalid).is_err());
    }
}

#[test]
fn select_into_and_package_bodies_keep_their_previous_grammar() {
    let (_, s) = fixture();
    let spec = s
        .compile_package_specification(
            "create or replace package app.p as procedure get_id(x out number); end p;",
        )
        .unwrap();
    let body = |sql: &str| {
        format!(
            "create or replace package body app.p as
           procedure get_id(x out number) as begin {sql}; end get_id; end p;"
        )
    };
    let block = |sql: &str| format!("declare x number; begin {sql}; end;");
    let plain = "select id into x from app.requests";
    s.prepare_output(&block(plain)).unwrap();
    s.compile_package_body(&body(plain), &spec).unwrap();
    let correlated = "select r.id into x from app.requests r where exists
        (select 1 from app.reviews v where v.request_id=r.id)";
    assert!(s.prepare_output(&block(correlated)).is_err());
    assert!(s.compile_package_body(&body(correlated), &spec).is_err());
}

#[test]
fn own_update_rollback_and_commit_only_affect_new_snapshots() {
    let (db, mut writer) = fixture();
    let mut reader = db.open_session().unwrap();
    writer.enable_transactions();
    let sql = query("not exists", "v.request_id=r.id", IN_TIME);
    let own = writer.prepare(&sql).unwrap();
    let other = reader.prepare(&sql).unwrap();
    let change = writer
        .prepare_dml("update app.reviews set checked_at=:d where request_id=2")
        .unwrap();
    let old = expected(NotExists, Through(Some(CUTOFF)));
    let changed = &old[1..];
    assert_eq!(
        writer.execute_dml(&change, &[date(Some(CUTOFF))]).unwrap(),
        1
    );
    let pending = writer.execute(own, &[]).unwrap();
    let outside = reader.execute(other, &[]).unwrap();
    check_cursor(&mut reader, outside, &old);
    writer.rollback().unwrap();
    check_cursor(&mut writer, pending, changed);
    let restored = writer.execute(own, &[]).unwrap();
    check_cursor(&mut writer, restored, &old);

    let open = reader.execute(other, &[]).unwrap();
    assert!(reader.fetch(open, 1).unwrap() == old[..1]);
    writer
        .execute_insert(
            "insert into app.reviews values(6,4,:d)",
            &[date(Some(EARLY))],
        )
        .unwrap();
    writer.commit().unwrap();
    check_cursor(&mut reader, open, &old[1..]);
    let fresh = reader.execute(other, &[]).unwrap();
    check_cursor(&mut reader, fresh, &old[..2]);
}

#[test]
fn both_sources_recheck_grants_and_table_identity_without_changing_open_rows() {
    for (name, ddl) in [
        ("app.requests", CREATE_REQUESTS),
        ("app.reviews", CREATE_REVIEWS),
    ] {
        let (db, mut owner) = fixture();
        db.create_principal("reader").unwrap();
        let mut reader = db.open_session_as("reader").unwrap();
        for source in ["app.requests", "app.reviews"] {
            owner
                .grant(&owner.table(source).unwrap(), "reader", &[Select])
                .unwrap();
        }
        let table = owner.table(name).unwrap();
        let sql = query("not exists", "v.request_id=r.id", BOUND);
        let (id, _) = reader.prepare_with_date_predicates(&sql).unwrap();
        let bound = [date(Some(CUTOFF))];
        let rows = expected(NotExists, Through(Some(CUTOFF)));
        let Outcome::Cursor(open) = reader.execute_prepared(id, &bound).unwrap() else {
            panic!()
        };
        owner.revoke(&table, "reader", &[Select]).unwrap();
        rejected(reader.prepare_with_date_predicates(&sql), "NO_TABLE");
        rejected(reader.describe(id), "ACCESS_DENIED");
        rejected(reader.describe_result(id), "ACCESS_DENIED");
        check_cursor(&mut reader, open, &rows);
        rejected(reader.execute_prepared(id, &bound), "ACCESS_DENIED");
        rejected(reader.execute_prepared(id, &[Number(1)]), "ACCESS_DENIED");

        owner.grant(&table, "reader", &[Select]).unwrap();
        let Outcome::Cursor(open) = reader.execute_prepared(id, &bound).unwrap() else {
            panic!()
        };
        owner.execute_ddl(&format!("drop table {name}")).unwrap();
        owner.execute_ddl(ddl).unwrap();
        owner
            .grant(&owner.table(name).unwrap(), "reader", &[Select])
            .unwrap();
        rejected(reader.describe(id), "STALE_TABLE");
        rejected(reader.describe_result(id), "STALE_TABLE");
        check_cursor(&mut reader, open, &rows);
        rejected(reader.execute_prepared(id, &bound), "STALE_TABLE");
        let (fresh, _) = reader.prepare_with_date_predicates(&sql).unwrap();
        let Outcome::Cursor(c) = reader.execute_prepared(fresh, &bound).unwrap() else {
            panic!()
        };
        if name == "app.requests" {
            check_cursor(&mut reader, c, &[]);
        } else {
            check_cursor(&mut reader, c, &expected(NotExists, Through(None)));
        }
    }
}
