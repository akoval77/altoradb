#[path = "common/left_pairs.rs"]
mod left_pairs;
#[path = "common/ordered_pairs.rs"]
mod ordered_pairs;

use altora_core::{
    Counters, CursorId, Database, Date, DecimalInput, Instance,
    JoinMethod::{self, Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Operation, Parameter, PlanNode, Session,
    Value::{self, Null, Number, Text},
};
use left_pairs::{pairs, Key};
use ordered_pairs::{asc, desc, ordered, Kind, Pair};

// Сроки различаются только секундой. Соседние суммы нельзя различить через f64.
const LARGE: i128 = 100_000_000_000_000_000_000;
// id, ключ соединения, секунда, сумма в копейках.
const A: [(i64, Key, Option<u8>, i128); 7] = [
    (40, Some(1), Some(58), LARGE + 1),
    (70, Some(2), Some(57), -19),
    (20, Some(3), Some(58), LARGE),
    (50, Some(9), Some(57), 0),
    (30, Some(1), None, -20),
    (10, None, Some(58), LARGE),
    (60, Some(4), Some(56), -19),
];
// Две одинаковые строки, совпадение с пустым названием и ключ NULL.
const B: [(i64, Key, Option<&str>); 8] = [
    (11, Some(1), Some("beta")),
    (22, Some(2), None),
    (33, Some(3), Some("alpha")),
    (44, Some(1), Some("alpha")),
    (55, None, Some("gamma")),
    (77, Some(8), Some("delta")),
    (66, Some(4), Some("beta")),
    (44, Some(1), Some("alpha")),
];

fn date(second: u8) -> Value {
    Value::Date(Date::new(2028, 2, 29, 23, 59, second).unwrap())
}

fn fixture() -> Session {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table a (id number not null, k number, due date, amount number(24,2))")
        .unwrap();
    s.execute_ddl("create table b (rid number not null, k number, label varchar2(20))")
        .unwrap();
    let (a, _) = s.prepare_v7("insert into a values (:id,:k,:d,:v)").unwrap();
    for (id, key, second, cents) in A {
        s.execute_parameters(
            a,
            &[
                Parameter::Value(Number(id)),
                Parameter::Value(key.map_or(Null, Number)),
                Parameter::Value(second.map_or(Null, date)),
                Parameter::Decimal(DecimalInput::new(cents, 2).unwrap()),
            ],
        )
        .unwrap();
    }
    let (b, _) = s.prepare_v7("insert into b values (:id,:k,:name)").unwrap();
    for (id, key, label) in B {
        s.execute_prepared(
            b,
            &[
                Number(id),
                key.map_or(Null, Number),
                label.map_or(Null, |name| Text(name.into())),
            ],
        )
        .unwrap();
    }
    s
}

fn read(s: &mut Session, cursor: CursorId) -> Vec<Vec<Value>> {
    let mut rows = Vec::new();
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

fn check_sort(node: &PlanNode, estimate: usize, actual: Option<usize>) {
    assert!(node.operation == Operation::Sort);
    assert!(node.estimated_rows == estimate);
    assert!(
        node.actual
            == actual.map(|rows| Counters {
                starts: 1,
                rows,
                reads: rows
            })
    );
}

// В обоих планах без выходной сортировки остаются ровно те же операторы,
// включая стоимость, решение оптимизатора и счётчики сортировок входов.
fn check_plan(
    plain: &[PlanNode],
    mut sorted: Vec<PlanNode>,
    method: JoinMethod,
    actual_rows: Option<usize>,
) -> JoinMethod {
    let [inputs @ .., join, project] = plain else {
        panic!("missing join")
    };
    let Operation::Join(decision) = &join.operation else {
        panic!("unexpected join position")
    };
    assert!(project.operation == Operation::Project);
    assert!(method == Auto || decision.method == method);
    if decision.method == Merge {
        let [_, left, _, right] = inputs else {
            panic!("missing merge inputs")
        };
        for (sort, rows) in [(left, A.len()), (right, B.len())] {
            check_sort(sort, rows, actual_rows.map(|_| rows));
        }
    } else {
        assert!(inputs.iter().all(|node| node.operation != Operation::Sort));
    }
    assert!(join.actual.map(|c| c.rows) == actual_rows);
    if actual_rows.is_none() {
        assert!(plain.iter().all(|node| node.actual.is_none()));
    }
    assert_eq!(sorted.len(), plain.len() + 1);
    let sort = sorted.remove(inputs.len() + 1);
    check_sort(&sort, join.estimated_rows, actual_rows);
    assert!(sorted == plain);
    decision.method
}

fn check<K: Ord>(s: &mut Session, order: &str, key: impl Fn(Pair) -> K) {
    let left = A.map(|row| row.1);
    let right = B.map(|row| row.1);
    for (join, kind) in [("inner join", Kind::Inner), ("left outer join", Kind::Left)] {
        let count = pairs(&left, &right)
            .iter()
            .filter(|(_, j)| matches!(kind, Kind::Left) || j.is_some())
            .count();
        let expected = ordered(kind, &left, &right, &key);
        let plain = format!("select a.id,b.rid from a {join} b on b.k=a.k");
        let sorted = format!("{plain} order by {order}");
        let base = s.prepare(&plain).unwrap();
        let id = s.prepare_additional(&sorted).unwrap();
        let before = s.describe_result(base).unwrap();
        let after = s.describe_result(id).unwrap();
        assert!(before.columns == after.columns && before.columns.len() == 2);
        assert!(before.descriptors == after.descriptors);
        assert!(before.params == after.params);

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
            let chosen = check_plan(
                &s.explain_with_join(&plain, options).unwrap(),
                s.explain_with_join(&sorted, options).unwrap(),
                method,
                None,
            );
            let (cursor, plan) = s.analyze_with_join(base, &[], options).unwrap();
            assert!(s.close_cursor(cursor));
            let (cursor, ordered_plan) = s.analyze_with_join(id, &[], options).unwrap();
            assert!(check_plan(&plan, ordered_plan, method, Some(count)) == chosen);
            let rows = read(s, cursor);
            assert!(
                expected.matches(&rows, |(i, j)| vec![
                    Number(A[i].0),
                    j.map_or(Null, |j| Number(B[j].0))
                ]),
                "unexpected order for {method:?}"
            );
        }
    }
}

#[test]
fn deadlines_and_hidden_amounts() {
    let mut s = fixture();
    check(&mut s, "a.due, a.id", |(i, _)| {
        (asc(A[i].2), asc(Some(A[i].0)))
    });
    check(&mut s, "a.amount desc, a.due asc", |(i, _)| {
        (desc(Some(A[i].3)), asc(A[i].2))
    });
}

#[test]
fn right_text_nulls_and_equal_groups() {
    let mut s = fixture();
    check(&mut s, "a.id desc, b.rid", |(i, j)| {
        (desc(Some(A[i].0)), asc(j.map(|j| B[j].0)))
    });
    check(&mut s, "b.label", |(_, j)| asc(j.and_then(|j| B[j].2)));
    check(&mut s, "b.label desc, a.amount asc", |(i, j)| {
        (desc(j.and_then(|j| B[j].2)), asc(Some(A[i].3)))
    });
    check(&mut s, "a.due asc, b.label desc", |(i, j)| {
        (asc(A[i].2), desc(j.and_then(|j| B[j].2)))
    });
}

#[test]
fn single_table_column_and_position_remain_stable() {
    let mut s = fixture();
    for order in ["due", "2"] {
        let id = s
            .prepare(&format!("select id,due from a order by {order}"))
            .unwrap();
        let cursor = s.execute(id, &[]).unwrap();
        let expected =
            [6, 1, 3, 0, 2, 5, 4].map(|i| vec![Number(A[i].0), A[i].2.map_or(Null, date)]);
        assert!(read(&mut s, cursor) == expected);
    }
}
