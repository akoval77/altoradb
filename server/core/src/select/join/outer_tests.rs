use super::*;
use crate::{
    select::Plan,
    Database, Instance,
    Value::{Null, Number},
};
#[path = "../../../tests/common/left_pairs.rs"]
mod left_pairs;
use left_pairs::{pairs, Key};

pub(super) fn setup(left: &[Key], right: &[Key]) -> (Session, JoinPlan) {
    setup_ordered(left, right, [true; 2], true)
}

fn setup_ordered(
    left: &[Key],
    right: &[Key],
    indexed: [bool; 2],
    nullable: bool,
) -> (Session, JoinPlan) {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    for (side, (table, values)) in [("a", left), ("b", right)].into_iter().enumerate() {
        let constraint = if side == 0 && !nullable {
            " not null"
        } else {
            ""
        };
        let (cols, args) = if indexed[side] {
            (format!("k number{constraint},note varchar2(8)"), ":k,null")
        } else {
            (format!("note varchar2(8),k number{constraint}"), "null,:k")
        };
        s.execute_ddl(&format!(
            "create table {table}(id number primary key,{cols})"
        ))
        .unwrap();
        let insert = format!("insert into {table} values(:id,{args})");
        for (i, k) in values.iter().enumerate() {
            s.execute_insert(&insert, &[Number(i as i64), k.map_or(Null, Number)])
                .unwrap();
        }
    }
    let Plan::Join(q) =
        crate::parser::select::prepare(&s, "select b.note,a.id,b.id,b.id from a join b on a.k=b.k")
            .unwrap()
    else {
        panic!()
    };
    (s, q)
}

fn expected(left: &[Key], right: &[Key]) -> Vec<Vec<Value>> {
    pairs(left, right)
        .into_iter()
        .map(|(i, j)| {
            let r = j.map_or(Null, |k| Number(k as i64));
            vec![Null, Number(i as i64), r.clone(), r]
        })
        .collect()
}

pub(super) fn fetch(cursor: ResultCursor) -> Vec<Vec<Value>> {
    let ResultCursor::Join(mut cursor) = cursor else {
        panic!()
    };
    let mut out = Vec::new();
    loop {
        let batch = cursor.fetch(17).unwrap();
        if batch.is_empty() {
            break;
        }
        out.extend(batch);
    }
    assert!(cursor.fetch(1).unwrap().is_empty());
    out
}

#[test]
fn reference_and_cursor_keep_unmatched_rows_and_reserve_every_position() {
    let left = [Some(2), None, Some(1), Some(2), Some(3)];
    let right = [Some(2), None, Some(2), Some(3)];
    assert!(
        pairs(&left, &right)
            == [
                (0, Some(0)),
                (0, Some(2)),
                (1, None),
                (2, None),
                (3, Some(0)),
                (3, Some(2)),
                (4, Some(3))
            ]
    );
    let skew = vec![Some(2); 257];
    for (a, b) in [
        (&left[..], &right[..]),
        (&[], &right),
        (&left, &[]),
        (&[], &[]),
        (&skew, &right),
    ] {
        let (s, q) = setup(a, b);
        let (_, data) = q
            .read(
                &s,
                [].as_slice().into(),
                JoinOptions::default(),
                &Execution::default(),
            )
            .unwrap();
        let oracle = expected(a, b);
        let build = |mut budget: usize| -> Result<JoinCursor, Error> {
            let crate::select::Projection::Columns(cols) = &q.projection else {
                panic!()
            };
            let mut cursor = JoinCursor::new(data[0].view, cols);
            for (i, j) in pairs(a, b) {
                cursor.append(
                    Pair {
                        left: data[0].rows[i].clone(),
                        right: j.map(|k| data[1].rows[k].clone()),
                    },
                    &mut budget,
                )?;
            }
            Ok(cursor)
        };
        let need = oracle.len() * (size_of::<Vec<Value>>() + 4 * size_of::<Value>());
        if need > 0 {
            assert!(matches!(build(need - 1), Err(Error("RESULT_LIMIT"))));
        }
        let cursor = build(need).unwrap();
        drop(data);
        assert!(fetch(ResultCursor::Join(cursor)) == oracle);
    }
}

use JoinMethod::{Hash, NestedLoops};
use JoinSide::{Left, Right};

pub(super) fn execute(
    q: &JoinPlan,
    s: &Session,
    method: JoinMethod,
    memory_limit: usize,
    budget: usize,
    execution: &Execution<'_>,
) -> Result<(Vec<Vec<Value>>, JoinDecision), Error> {
    let (mut physical, snapshots) = q.read(
        s,
        [].as_slice().into(),
        JoinOptions {
            method,
            memory_limit,
        },
        execution,
    )?;
    let (cursor, _) = physical.execute(snapshots, budget, execution)?;
    let mut out = fetch(cursor);
    out.sort_unstable();
    Ok((out, physical.decision))
}

#[test]
fn directions_preserve_left_and_cover_exact_workspace_boundaries() {
    let a = [Some(0), Some(2), None, Some(2), Some(3)];
    let b = [None, Some(2), Some(2), Some(8)];
    let skew = vec![Some(2); 257];
    for (left, right) in [
        (&a[..], &b[..]),
        (&[], &b),
        (&a, &[]),
        (&[], &[]),
        (&skew, &b),
        (&a, &skew),
    ] {
        let (s, mut q) = setup(left, right);
        q.left_outer = true;
        let mut oracle = expected(left, right);
        oracle.sort_unstable();
        let budget = oracle.len() * (size_of::<Vec<Value>>() + 4 * size_of::<Value>());
        let marks = left.len();
        let hash = [
            2 * left.len() * size_of::<usize>() + marks,
            2 * right.len() * size_of::<usize>(),
        ];
        let e = Execution::default();
        for (method, need) in [
            (NestedLoops(Left), 0),
            (NestedLoops(Right), marks),
            (Hash(Left), hash[0]),
            (Hash(Right), hash[1]),
        ] {
            for limit in [need, need + 1] {
                let (rows, d) = execute(&q, &s, method, limit, budget, &e).unwrap();
                assert!(rows == oracle);
                assert_eq!(d.method, method);
                assert!(d.left_outer);
                assert_eq!(d.hash_bytes, hash.map(Some));
                assert_eq!(d.nested_bytes, [0, marks]);
                assert_eq!(d.result_bytes, Some(budget));
            }
            if need > 0 {
                assert!(matches!(
                    execute(&q, &s, method, need - 1, budget, &e),
                    Err(MEMORY_LIMIT)
                ));
            }
            if budget > 0 {
                assert!(matches!(
                    execute(&q, &s, method, need, budget - 1, &e),
                    Err(Error("RESULT_LIMIT"))
                ));
            }
        }
    }
}

#[test]
fn reject_impossible_workspace_and_cancel_the_last_pass() {
    assert!(matches!(
        workspace(Hash(Right), true, [0, usize::MAX]),
        Err(MEMORY_LIMIT)
    ));
    assert!(matches!(
        workspace(NestedLoops(Right), true, [usize::MAX, 0]),
        Err(MEMORY_LIMIT)
    ));
    let (s, mut q) = setup(&vec![None; BATCH], &[]);
    q.left_outer = true;
    let scans = std::cell::Cell::new(0);
    let stop = |p| {
        if p == Checkpoint::Scan {
            scans.set(scans.get() + 1);
        }
        scans.get() == 3
    };
    // Вход в execute, инициализация отметок, проход левой стороны.
    assert!(matches!(
        execute(
            &q,
            &s,
            NestedLoops(Right),
            BATCH,
            usize::MAX,
            &Execution::new(&stop, &|| false)
        ),
        Err(Error("CANCELLED"))
    ));
}

#[test]
fn merge_keeps_left_nulls_gaps_tail_and_equal_runs() {
    let plain = [Some(5), Some(2), Some(-1), Some(2), Some(9)];
    let nullable = [None, Some(5), None, Some(-1), Some(9), Some(2)];
    let right = [Some(2), Some(2), Some(1), None, Some(7)];
    let skew = vec![Some(2); 257];
    let e = Execution::default();
    for a in [&plain[..], &nullable, &skew, &[]] {
        for b in [&right[..], &[]] {
            let mut oracle = expected(a, b);
            oracle.sort_unstable();
            let may_null = a.contains(&None);
            for indexed in [[true, true], [false, true], [true, false], [false, false]] {
                let (s, mut q) = setup_ordered(a, b, indexed, may_null);
                q.left_outer = true;
                let ordered = [indexed[0] && !may_null, indexed[1]];
                let count = usize::from(!ordered[0]) * a.len() + usize::from(!ordered[1]) * b.len();
                let bytes = count * size_of::<usize>();
                let run = |limit| execute(&q, &s, JoinMethod::Merge, limit, usize::MAX, &e);
                if bytes > 0 {
                    assert!(matches!(run(bytes - 1), Err(MEMORY_LIMIT)));
                }
                let (out, d) = run(bytes).unwrap();
                assert!(out == oracle);
                assert_eq!(d.merge_ordered, ordered);
                assert_eq!(d.merge_bytes, Some(bytes));
            }
        }
    }
}

#[test]
fn cancel_sort_equal_run_and_unmatched_merge_tail() {
    let a = vec![Some(2); BATCH + 1];
    for (right, point) in [
        (&[][..], Checkpoint::Sort),
        (&[][..], Checkpoint::Scan),
        (&[Some(2), Some(2)][..], Checkpoint::Scan),
    ] {
        let (s, mut q) = setup(&a, right);
        q.left_outer = true;
        let merging = std::cell::Cell::new(false);
        let stop = |p| {
            if p == Checkpoint::Merge {
                merging.set(true);
            }
            p == point && (point == Checkpoint::Sort || merging.get())
        };
        assert!(matches!(
            execute(
                &q,
                &s,
                JoinMethod::Merge,
                usize::MAX,
                usize::MAX,
                &Execution::new(&stop, &|| false)
            ),
            Err(Error("CANCELLED"))
        ));
    }
}

#[test]
fn estimates_count_matched_pairs_unmatched_left_and_nulls() {
    let a = [Some(1), None, Some(2), Some(3), Some(1), None];
    let b = [Some(1), Some(1), None, Some(1), Some(2)];
    let (mut s, mut q) = setup(&a, &b);
    q.left_outer = true;
    let e = Execution::default();
    let mut oracle = expected(&a, &b);
    oracle.sort_unstable();
    assert_eq!(oracle.len(), 10);
    for collected in 0..=2 {
        if collected > 0 {
            let table = s.table(["a", "b"][collected - 1]).unwrap();
            s.collect_stats(&table).unwrap();
        }
        for limit in [
            0,
            5,
            6,
            10 * size_of::<usize>(),
            12 * size_of::<usize>() + 6,
        ] {
            let options = JoinOptions {
                method: JoinMethod::Auto,
                memory_limit: limit,
            };
            let report = q.explain(&s, options).unwrap();
            let (mut physical, snapshots) = q.read(&s, [].as_slice().into(), options, &e).unwrap();
            let (cursor, _) = physical.execute(snapshots, usize::MAX, &e).unwrap();
            let mut actual = fetch(cursor);
            actual.sort_unstable();
            assert!(actual == oracle);
            let out = if collected == 2 { 10 } else { 6 };
            let analyzed = physical.report();
            let [.., join, project] = analyzed.as_slice() else {
                panic!()
            };
            let Operation::Join(d) = &join.operation else {
                panic!()
            };
            assert!(matches!(project.operation, Operation::Project));
            for node in [join, project] {
                assert_eq!(node.estimated_rows, out);
                let counters = node.actual.as_ref().unwrap();
                assert_eq!(counters.starts, 1);
                assert_eq!(counters.rows, oracle.len());
            }
            assert_eq!(project.actual.as_ref().unwrap().reads, oracle.len());
            assert_eq!(d.memory_limit, limit);
            assert_eq!(d.nested_bytes, [0, a.len()]);
            assert_eq!(
                d.hash_bytes,
                [
                    Some(12 * size_of::<usize>() + 6),
                    Some(10 * size_of::<usize>())
                ]
            );
            assert!(d.result_bytes.is_some());
            assert_eq!(d.estimated_rows, out);
            let base = 11 + out;
            let valid_a = if collected > 0 { 4 } else { 6 };
            let valid_b = if collected == 2 { 4 } else { 5 };
            let nl = [base + 6 + valid_a * 5, base + 5 + valid_b * 6 + 12];
            let hash = [base + 3 * 6 + 2 * 5 + 12, base + 3 * 5 + 2 * 6];
            assert_eq!(d.nested_cost, nl);
            assert_eq!(d.hash_cost, hash);
            let candidates = [
                (nl[0], 0, NestedLoops(Left)),
                (nl[1], 6, NestedLoops(Right)),
                (hash[0], 12 * size_of::<usize>() + 6, Hash(Left)),
                (hash[1], 10 * size_of::<usize>(), Hash(Right)),
            ];
            let best = candidates
                .iter()
                .filter(|(_, bytes, _)| *bytes <= limit)
                .min_by_key(|(cost, _, _)| *cost)
                .unwrap();
            assert_eq!(d.method, best.2);
            assert_eq!(
                d.reason,
                if candidates.iter().any(|c| c.0 < best.0) {
                    JoinReason::MemoryLimit
                } else {
                    JoinReason::Cost
                }
            );
            assert!(report.iter().any(|n|matches!(&n.operation,Operation::Join(plan) if plan.method==d.method && plan.estimated_rows==out && n.actual.is_none())));
        }
    }
    s.execute_insert("insert into b values(9,3,null)", &[])
        .unwrap();
    let (rows, d) = execute(&q, &s, JoinMethod::Auto, 0, usize::MAX, &e).unwrap();
    assert_eq!(d.statistics, [true, false]);
    assert_eq!(d.estimated_rows, a.len());
    assert_eq!(rows.len(), 10);
}

#[test]
fn auto_merge_only_with_two_safe_orders_and_no_hash() {
    let a: Vec<_> = (0..64).map(Some).collect();
    let b: Vec<_> = (32..96).map(Some).collect();
    for nullable in [true, false] {
        let (s, mut q) = setup_ordered(&a, &b, [true; 2], nullable);
        q.left_outer = true;
        for name in ["a", "b"] {
            s.collect_stats(&s.table(name).unwrap()).unwrap();
        }
        let (actual, d) = execute(
            &q,
            &s,
            JoinMethod::Auto,
            0,
            usize::MAX,
            &Execution::default(),
        )
        .unwrap();
        assert!(actual == expected(&a, &b));
        assert_eq!(
            d.method,
            if nullable {
                NestedLoops(Left)
            } else {
                JoinMethod::Merge
            }
        );
        assert_eq!(d.merge_ordered, [!nullable, true]);
        assert_eq!(d.estimated_rows, 64);
        assert_eq!(d.reason, JoinReason::MemoryLimit);
    }
}

#[test]
fn reverse_loops_respect_marks_even_when_cheaper() {
    let a = vec![Some(1); 64];
    let b = vec![None; 64];
    let (s, mut q) = setup(&a, &b);
    q.left_outer = true;
    s.collect_stats(&s.table("b").unwrap()).unwrap();
    for limit in [0, 63, 64] {
        let (out, d) = execute(
            &q,
            &s,
            JoinMethod::Auto,
            limit,
            usize::MAX,
            &Execution::default(),
        )
        .unwrap();
        assert!(out == expected(&a, &b));
        assert_eq!(
            d.method,
            if limit < 64 {
                NestedLoops(Left)
            } else {
                NestedLoops(Right)
            }
        );
        assert_eq!(
            d.reason,
            if limit < 64 {
                JoinReason::MemoryLimit
            } else {
                JoinReason::Cost
            }
        );
    }
}

#[test]
fn sort_pairs_uses_the_same_workspace_and_projection_budget() {
    let (s, mut q) = setup(
        &[Some(4), Some(1), None, Some(1)],
        &[Some(1), Some(1), Some(4)],
    );
    q.left_outer = true;
    // Правый ключ не входит в проекцию. При равенстве сравниваем
    // левый идентификатор по убыванию. Внутри группы порядок свободный.
    q.order = vec![
        (
            1,
            crate::Order {
                column: 1,
                descending: false,
            },
        ),
        (
            0,
            crate::Order {
                column: 0,
                descending: true,
            },
        ),
    ];
    let e = Execution::default();
    let word = size_of::<usize>();
    let budget = 6 * (size_of::<Vec<Value>>() + 4 * size_of::<Value>());
    for (method, need) in [
        (NestedLoops(Left), 0),
        (NestedLoops(Right), 4),
        (Hash(Left), 8 * word + 4),
        (Hash(Right), 6 * word),
        (JoinMethod::Merge, 4 * word),
    ] {
        let run = |limit, bytes| {
            let (mut plan, rows) = q.read(
                &s,
                [].as_slice().into(),
                JoinOptions {
                    method,
                    memory_limit: limit,
                },
                &e,
            )?;
            plan.execute(rows, bytes, &e)
        };
        if need > 0 {
            assert!(matches!(run(need - 1, budget), Err(MEMORY_LIMIT)));
        }
        assert!(matches!(run(need, budget - 1), Err(Error("RESULT_LIMIT"))));
        let (cursor, bytes) = run(need, budget).unwrap();
        assert_eq!(bytes, budget);
        let rows = fetch(cursor);
        assert_eq!(rows.len(), 6);
        for (row, id) in rows.iter().zip([3, 3, 1, 1, 0, 2]) {
            assert!(row[1] == Number(id));
        }
        for pair in rows[..4].chunks_exact(2) {
            assert!([0, 1]
                .into_iter()
                .all(|k| pair.iter().any(|r| r[2] == Number(k))));
        }
        assert!(rows[4][2] == Number(2) && rows[5][2] == Null);
    }
}

#[test]
fn filter_after_join_before_reservation_and_order() {
    // Два совпадения, два пропуска и ещё одно совпадение.
    let (s, mut q) = setup(
        &[Some(1), None, Some(2), Some(3)],
        &[Some(1), Some(1), Some(3)],
    );
    q.left_outer = true;
    q.order.push((
        0,
        crate::Order {
            column: 0,
            descending: true,
        },
    ));
    let e = Execution::default();
    let word = size_of::<usize>();
    let width = size_of::<Vec<Value>>() + 4 * size_of::<Value>();
    for (method, need) in [
        (NestedLoops(Left), 0),
        (NestedLoops(Right), 4),
        (Hash(Left), 8 * word + 4),
        (Hash(Right), 6 * word),
        (JoinMethod::Merge, 4 * word),
        (JoinMethod::Auto, usize::MAX),
    ] {
        let options = JoinOptions {
            method,
            memory_limit: need,
        };
        q.filter = None;
        let plain = q.explain(&s, options).unwrap();
        assert!(!plain.iter().any(|n| n.operation == Operation::Filter));
        for (column, is_null, ids) in [
            ((1, 0), true, &[2, 1][..]),
            ((1, 0), false, &[3, 0, 0]),
            ((0, 1), true, &[1]),
            ((1, 2), false, &[]),
            ((1, 2), true, &[3, 2, 1, 0, 0]),
        ] {
            q.filter = Some(NullFilter { column, is_null });
            let mut explain = q.explain(&s, options).unwrap();
            let index = explain.len() - 3;
            assert!(explain.remove(index).operation == Operation::Filter);
            assert!(plain == explain);
            let run = |memory_limit, bytes| {
                let (mut physical, rows) = q.read(
                    &s,
                    [].as_slice().into(),
                    JoinOptions {
                        method,
                        memory_limit,
                    },
                    &e,
                )?;
                let (cursor, used) = physical.execute(rows, bytes, &e)?;
                Ok::<_, Error>((fetch(cursor), used, physical.report()))
            };
            let budget = ids.len() * width;
            if need > 0 && method != JoinMethod::Auto {
                assert!(matches!(run(need - 1, budget), Err(MEMORY_LIMIT)));
            }
            if budget > 0 {
                assert!(matches!(run(need, budget - 1), Err(Error("RESULT_LIMIT"))));
            }
            let (rows, used, report) = run(need, budget).unwrap();
            assert_eq!(used, budget);
            assert_eq!(rows.len(), ids.len());
            for (row, id) in rows.iter().zip(ids) {
                assert!(row[1] == Number(*id));
            }
            let [.., join, filter, sort, project] = report.as_slice() else {
                panic!()
            };
            let Operation::Join(d) = &join.operation else {
                panic!()
            };
            assert_eq!(d.result_bytes, Some(budget));
            assert_eq!(join.actual.unwrap().rows, 5);
            for (node, op, reads) in [
                (filter, Operation::Filter, 5),
                (sort, Operation::Sort, ids.len()),
                (project, Operation::Project, ids.len()),
            ] {
                assert!(node.operation == op);
                assert_eq!(node.estimated_rows, join.estimated_rows);
                assert_eq!(
                    node.actual,
                    Some(Counters {
                        starts: 1,
                        reads,
                        rows: ids.len()
                    })
                );
            }
        }
    }
}

#[test]
fn rejected_pairs_still_poll_for_cancellation() {
    let (s, mut q) = setup(&[Some(1); 16], &[Some(1); 16]);
    q.left_outer = true;
    q.filter = Some(NullFilter {
        column: (1, 0),
        is_null: true,
    });
    for method in [
        NestedLoops(Left),
        NestedLoops(Right),
        Hash(Left),
        Hash(Right),
        JoinMethod::Merge,
        JoinMethod::Auto,
    ] {
        let scans = std::cell::Cell::new(0);
        let stop = |p| {
            if p == Checkpoint::Scan {
                scans.set(scans.get() + 1);
            }
            scans.get() == 2
        };
        assert!(matches!(
            execute(
                &q,
                &s,
                method,
                usize::MAX,
                0,
                &Execution::new(&stop, &|| false)
            ),
            Err(Error("CANCELLED"))
        ));
        let (rows, d) = execute(&q, &s, method, usize::MAX, 0, &Execution::default()).unwrap();
        assert!(rows.is_empty());
        assert_eq!(d.result_bytes, Some(0));
    }
}

#[test]
fn aggregate_budget_and_plan_count_pairs_but_reserve_one_row() {
    let (s, mut q) = setup(&[Some(1); 16], &[Some(1); 16]);
    q.left_outer = true;
    q.projection = crate::select::Projection::Aggregates(vec![Aggregate::CountStar]);
    let e = Execution::default();
    let budget = size_of::<Vec<Value>>() + size_of::<Value>();
    for method in [
        NestedLoops(Left),
        NestedLoops(Right),
        Hash(Left),
        Hash(Right),
        JoinMethod::Merge,
        JoinMethod::Auto,
    ] {
        for (filter, count) in [(None, 256), (Some(true), 0), (Some(false), 256)] {
            q.filter = filter.map(|is_null| NullFilter {
                column: (1, 0),
                is_null,
            });
            let options = JoinOptions {
                method,
                memory_limit: usize::MAX,
            };
            let explain = q.explain(&s, options).unwrap();
            let last = explain.last().unwrap();
            assert!(last.operation == Operation::Aggregate && last.actual.is_none());
            assert_eq!(last.estimated_rows, 1);
            let run = |bytes| {
                let (mut plan, rows) = q.read(&s, [].as_slice().into(), options, &e)?;
                let (cursor, used) = plan.execute(rows, bytes, &e)?;
                Ok::<_, Error>((cursor, used, plan.report()))
            };
            assert!(matches!(run(budget - 1), Err(Error("RESULT_LIMIT"))));
            let (ResultCursor::Materialized(cursor), used, report) = run(budget).unwrap() else {
                panic!()
            };
            assert_eq!(used, budget);
            assert!(cursor.rows.as_slice() == [vec![Number(count as i64)]]);
            let last = report.last().unwrap();
            assert!(last.operation == Operation::Aggregate);
            assert_eq!(
                last.actual,
                Some(Counters {
                    starts: 1,
                    reads: count,
                    rows: 1
                })
            );
            let join = &report[report.len() - 2 - usize::from(filter.is_some())];
            let Operation::Join(d) = &join.operation else {
                panic!()
            };
            assert_eq!(join.actual.unwrap().rows, 256);
            assert_eq!(d.result_bytes, Some(budget));
            if filter.is_some() {
                let node = &report[report.len() - 2];
                assert!(node.operation == Operation::Filter);
                assert_eq!(
                    node.actual,
                    Some(Counters {
                        starts: 1,
                        reads: 256,
                        rows: count
                    })
                );
            }
        }
    }
}

#[test]
fn total_reserves_decimal_only_if_present_and_keeps_hash_limit() {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table a (k number)").unwrap();
    s.execute_ddl("create table b (k number, fee number(5,2))")
        .unwrap();
    s.execute_insert("insert into a values(1)", &[]).unwrap();
    s.execute_insert("insert into b values(1,cast(1.25 as number(5,2)))", &[])
        .unwrap();
    let Plan::Join(mut q) =
        crate::parser::select::prepare(&s, "select b.fee from a join b on a.k=b.k").unwrap()
    else {
        panic!()
    };
    let result = crate::DecimalType::new(38, 2).unwrap();
    q.projection = crate::select::Projection::Aggregates(vec![Aggregate::Sum {
        column: (1, 1),
        result,
    }]);
    let e = Execution::default();
    for is_null in [true, false] {
        q.filter = Some(NullFilter {
            column: (1, 1),
            is_null,
        });
        let run = |memory_limit, budget| {
            let (mut plan, rows) = q.read(
                &s,
                [].as_slice().into(),
                JoinOptions {
                    method: Hash(Right),
                    memory_limit,
                },
                &e,
            )?;
            plan.execute(rows, budget, &e)
        };
        let need = 2 * size_of::<usize>();
        let mut budget = size_of::<Vec<Value>>() + size_of::<Value>();
        if cfg!(target_pointer_width = "32") && !is_null {
            budget += size_of::<i128>();
        }
        assert!(matches!(run(need - 1, budget), Err(MEMORY_LIMIT)));
        assert!(matches!(run(need, budget - 1), Err(Error("RESULT_LIMIT"))));
        let (ResultCursor::Materialized(cursor), used) = run(need, budget).unwrap() else {
            panic!()
        };
        assert_eq!(used, budget);
        let value = if is_null {
            Null
        } else {
            Value::Decimal(result.coefficient(125).unwrap())
        };
        assert!(cursor.rows.as_slice() == [vec![value]]);
    }
}

fn dated_plan() -> (Session, JoinPlan) {
    use crate::{
        exact::{ExactParam, ExactType},
        parser::select::Comparison,
        select::{Condition, Operand},
    };
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table a(id number, due date)")
        .unwrap();
    s.execute_ddl("create table b(id number, due date)")
        .unwrap();
    let Plan::Join(mut q) =
        crate::parser::select::prepare(&s, "select a.id,b.id from a left join b on a.id=b.id")
            .unwrap()
    else {
        panic!()
    };
    q.deadline = Some((
        0,
        Condition {
            column: 1,
            op: Comparison::Le,
            rhs: Operand::ExactParam(ExactParam {
                slot: 0,
                ty: ExactType::Date,
            }),
        },
    ));
    q.params.push("DEADLINE".into());
    q.bind_types.push(crate::ColumnType::Date);
    (s, q)
}

#[test]
fn bind_date_before_pinning_even_when_both_inputs_are_empty() {
    use crate::{builtin::Inputs, parameter::Binds};
    let (s, q) = dated_plan();
    let options = JoinOptions::default();
    let e = Execution::default();
    assert!(q.explain(&s, options).is_ok());
    for numbers in [&[][..], &[0, 0][..]] {
        assert!(matches!(
            q.read(&s, numbers.into(), options, &e),
            Err(Error("BIND_COUNT"))
        ));
    }
    assert!(matches!(
        q.read(&s, [0].as_slice().into(), options, &e),
        Err(crate::TYPE_MISMATCH)
    ));
    let bind = |value: Value| {
        let inputs = Inputs {
            numbers: &[0],
            typed: Binds::Legacy(std::slice::from_ref(&value)),
        };
        let (physical, _) = q.read(&s, inputs, options, &e)?;
        Ok::<_, Error>(physical.deadline.unwrap())
    };
    assert!(matches!(bind(Number(1)), Err(crate::TYPE_MISMATCH)));
    let stamp = Value::Date(crate::Date::new(2024, 3, 1, 0, 0, 0).unwrap());
    // Фиксируем левую дату, чтобы прежняя граница при привязке NULL
    // не могла дать тот же ответ, что и заново вычисленное условие.
    let later = Value::Date(crate::Date::new(2024, 3, 1, 0, 0, 1).unwrap());
    for (value, expected) in [(stamp.clone(), true), (Null, false), (stamp.clone(), true)] {
        let (column, predicate) = bind(value).unwrap();
        assert_eq!(column, (0, 1));
        assert_eq!(predicate.matches(&stamp), expected);
        assert!(!predicate.matches(&later));
        assert!(!predicate.matches(&Null));
    }
    let plan = Plan::Join(q);
    assert_eq!(plan.describe().unwrap().params, ["DEADLINE"]);
}

fn date_input(value: &Value) -> crate::builtin::Inputs<'_> {
    crate::builtin::Inputs {
        numbers: &[0],
        typed: crate::parameter::Binds::Legacy(std::slice::from_ref(value)),
    }
}

#[test]
fn deadline_and_missing_status_share_one_filter_and_budget() {
    let (mut s, mut q) = dated_plan();
    let stamp = |sec| Value::Date(crate::Date::new(2024, 3, 1, 0, 0, sec).unwrap());
    for (table, k, due) in [
        ("a", 1, stamp(1)),
        ("a", 2, stamp(2)),
        ("a", 3, Null),
        ("a", 4, stamp(4)),
        ("b", 1, stamp(1)),
        ("b", 1, Null),
        ("b", 3, stamp(4)),
    ] {
        s.execute_insert(
            &format!("insert into {table} values(:k,:d)"),
            &[Number(k), due],
        )
        .unwrap();
    }
    let e = Execution::default();
    let word = size_of::<usize>();
    for (method, need) in [
        (NestedLoops(Left), 0),
        (NestedLoops(Right), 4),
        (Hash(Left), 8 * word + 4),
        (Hash(Right), 6 * word),
        (JoinMethod::Merge, 4 * word),
        (JoinMethod::Auto, usize::MAX),
    ] {
        let options = JoinOptions {
            method,
            memory_limit: need,
        };
        let Plan::Join(base) =
            crate::parser::select::prepare(&s, "select a.id from a left join b on a.id=b.id")
                .unwrap()
        else {
            panic!()
        };
        let plain = base.explain(&s, options).unwrap();
        for (side, test, ids) in [
            (0, None, &[1, 1, 2][..]),
            (0, Some(true), &[2]),
            (1, None, &[1]),
            (1, Some(true), &[]),
        ] {
            q.deadline.as_mut().unwrap().0 = side;
            q.filter = test.map(|is_null| NullFilter {
                column: (1, 0),
                is_null,
            });
            for totals in [false, true] {
                q.projection = if totals {
                    crate::select::Projection::Aggregates(vec![Aggregate::CountStar])
                } else {
                    crate::select::Projection::Columns(vec![(0, 0)])
                };
                let explain = q.explain(&s, options).unwrap();
                let [.., join, filter, _] = explain.as_slice() else {
                    panic!()
                };
                assert!(filter.operation == Operation::Filter);
                assert_eq!(
                    explain
                        .iter()
                        .filter(|x| x.operation == Operation::Filter)
                        .count(),
                    1
                );
                // Источники, входные сортировки и решение о методе не меняются.
                assert!(matches!(join.operation, Operation::Join(_)));
                assert!(plain[..plain.len() - 1] == explain[..explain.len() - 2]);
                let run = |memory_limit, bytes| {
                    let (mut plan, rows) = q.read(
                        &s,
                        date_input(&stamp(2)),
                        JoinOptions {
                            method,
                            memory_limit,
                        },
                        &e,
                    )?;
                    let (cursor, used) = plan.execute(rows, bytes, &e)?;
                    Ok::<_, Error>((cursor, used, plan.report()))
                };
                let out = if totals { 1 } else { ids.len() };
                let budget = out * (size_of::<Vec<Value>>() + size_of::<Value>());
                if method != JoinMethod::Auto && need > 0 {
                    assert!(matches!(run(need - 1, budget), Err(MEMORY_LIMIT)));
                }
                if budget > 0 {
                    assert!(matches!(run(need, budget - 1), Err(Error("RESULT_LIMIT"))));
                }
                let (cursor, used, report) = run(need, budget).unwrap();
                let [.., join, filter, last] = report.as_slice() else {
                    panic!()
                };
                let Operation::Join(d) = &join.operation else {
                    panic!()
                };
                assert_eq!(d.result_bytes, Some(budget));
                assert_eq!(used, budget);
                assert_eq!(join.actual.unwrap().rows, 5);
                assert_eq!(
                    filter.actual,
                    Some(Counters {
                        starts: 1,
                        reads: 5,
                        rows: ids.len()
                    })
                );
                assert_eq!(
                    last.actual,
                    Some(Counters {
                        starts: 1,
                        reads: ids.len(),
                        rows: out
                    })
                );
                if totals {
                    let ResultCursor::Materialized(c) = cursor else {
                        panic!()
                    };
                    assert!(c.rows.as_slice() == [vec![Number(ids.len() as i64)]]);
                } else {
                    let mut rows = fetch(cursor);
                    rows.sort_unstable();
                    assert!(rows == ids.iter().map(|&id| vec![Number(id)]).collect::<Vec<_>>());
                }
            }
        }
    }
}

#[test]
fn empty_date_filter_cancels_and_allows_a_new_run() {
    let (mut s, q) = dated_plan();
    for _ in 0..32 {
        for table in ["a", "b"] {
            s.execute_insert(&format!("insert into {table} values(1,null)"), &[])
                .unwrap();
        }
    }
    for method in [
        NestedLoops(Left),
        NestedLoops(Right),
        Hash(Left),
        Hash(Right),
        JoinMethod::Merge,
        JoinMethod::Auto,
    ] {
        let run = |e: &Execution<'_>| {
            let (mut plan, rows) = q.read(
                &s,
                date_input(&Null),
                JoinOptions {
                    method,
                    ..Default::default()
                },
                e,
            )?;
            plan.execute(rows, 0, e)
        };
        for disconnect in [false, true] {
            let checks = std::cell::Cell::new(0);
            let stop = |point| {
                if point == Checkpoint::Scan {
                    checks.set(checks.get() + 1);
                }
                !disconnect && checks.get() == 2
            };
            assert!(matches!(
                run(&Execution::new(&stop, &|| disconnect && checks.get() == 2)),
                Err(Error("CANCELLED"))
            ));
            let (cursor, used) = run(&Execution::default()).unwrap();
            assert_eq!(used, 0);
            assert!(fetch(cursor).is_empty());
        }
    }
}

#[test]
fn parsed_date_binds_match_for_all_join_methods() {
    use crate::parser::{statement, PredicateOptions, PrepareMode, StatementPlan};
    let (mut s, _) = dated_plan();
    let stamp = |second| Value::Date(crate::Date::new(2024, 3, 1, 0, 0, second).unwrap());
    for i in 0..3 {
        s.execute_insert("insert into a values(:id,:d)", &[Number(i), stamp(i as u8)])
            .unwrap();
    }
    s.execute_insert("insert into b values(0,null)", &[])
        .unwrap();
    for sql in [
        "select count(*) from a left join b on a.id=b.id where b.id is null and a.due<=:deadline",
        "select count(*) from a left join b on b.id=a.id where a.due<=:deadline and b.id is null",
    ] {
        let mode = PrepareMode::Predicates(PredicateOptions {
            date: true,
            number: false,
        });
        let StatementPlan::Select(Plan::Join(q)) = statement(&s, sql, mode).unwrap() else {
            panic!()
        };
        assert_eq!(q.bind_types, [crate::ColumnType::Date]);
        for method in [
            NestedLoops(Left),
            NestedLoops(Right),
            Hash(Left),
            Hash(Right),
            JoinMethod::Merge,
            JoinMethod::Auto,
        ] {
            let options = JoinOptions {
                method,
                ..Default::default()
            };
            let e = Execution::default();
            for (date, n) in [(stamp(1), 1), (Null, 0), (stamp(2), 2)] {
                let (mut plan, rows) = q.read(&s, date_input(&date), options, &e).unwrap();
                let (ResultCursor::Materialized(c), _) =
                    plan.execute(rows, usize::MAX, &e).unwrap()
                else {
                    panic!()
                };
                assert!(c.rows.as_slice() == [vec![Number(n)]]);
            }
        }
    }
}

fn grouped_plan() -> (Session, JoinPlan) {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table a(k number, amount number(38,0))")
        .unwrap();
    s.execute_ddl("create table b(k number, label varchar2(64))")
        .unwrap();
    let Plan::Join(mut q) = crate::parser::select::prepare(
        &s,
        "select count(*),sum(a.amount) from a left join b on a.k=b.k",
    )
    .unwrap() else {
        panic!()
    };
    q.group = Some(Box::new(GroupPlan {
        key: (1, 1),
        having: None,
        order: Vec::new(),
    }));
    (s, q)
}

fn group_rows(q: &JoinPlan, s: &Session, method: JoinMethod) -> Result<Vec<Vec<Value>>, Error> {
    let e = Execution::default();
    let (mut plan, input) = q.read(
        s,
        [].as_slice().into(),
        JoinOptions {
            method,
            ..Default::default()
        },
        &e,
    )?;
    let (ResultCursor::Materialized(result), _) = plan.execute(input, usize::MAX, &e)? else {
        panic!()
    };
    let mut rows = result.rows.collect::<Vec<_>>();
    rows.sort_unstable();
    Ok(rows)
}

#[test]
fn group_by_full_key_with_duplicates_and_absent_rows() {
    let (mut s, q) = grouped_plan();
    let method = NestedLoops(Left);
    assert!(group_rows(&q, &s, method).unwrap().is_empty());
    s.execute_insert("insert into a values(1,cast(3 as number(38,0)))", &[])
        .unwrap();
    s.execute_insert("insert into a values(2,null)", &[])
        .unwrap();
    for label in ["a", "A", "a", "Я", "я", "aa", "a ", "aa", "a", "Я", "Ю"] {
        s.execute_insert(
            "insert into b values(1,:label)",
            &[Value::Text(label.into())],
        )
        .unwrap();
    }
    s.execute_insert("insert into b values(1,null)", &[])
        .unwrap();
    let ty = crate::DecimalType::new(38, 0).unwrap();
    let mut expected = Vec::new();
    for (label, n) in [
        ("a", 3),
        ("A", 1),
        ("Я", 2),
        ("я", 1),
        ("aa", 2),
        ("a ", 1),
        ("Ю", 1),
    ] {
        expected.push(vec![
            Value::Text(label.into()),
            Number(n),
            Value::Decimal(ty.coefficient(3 * i128::from(n)).unwrap()),
        ]);
    }
    expected.push(vec![
        Null,
        Number(2),
        Value::Decimal(ty.coefficient(3).unwrap()),
    ]);
    expected.sort_unstable();
    for method in [
        method,
        NestedLoops(Right),
        Hash(Left),
        Hash(Right),
        JoinMethod::Merge,
        JoinMethod::Auto,
    ] {
        assert!(group_rows(&q, &s, method).unwrap() == expected);
    }
}

#[test]
fn group_overflow_is_local_even_if_grand_total_fits() {
    let max = 10i128.pow(38) - 1;
    for sign in [1, -1] {
        let (mut s, mut q) = grouped_plan();
        s.execute_insert("insert into b values(1,'first')", &[])
            .unwrap();
        s.execute_insert("insert into b values(2,'second')", &[])
            .unwrap();
        let (insert, _) = s.prepare_v7("insert into a values(:k,:n)").unwrap();
        let push = |s: &mut Session, k, n| {
            use crate::{DecimalInput, Parameter};
            s.execute_parameters(
                insert,
                &[
                    Parameter::Value(Number(k)),
                    Parameter::Decimal(DecimalInput::new(n, 0).unwrap()),
                ],
            )
            .unwrap();
        };
        for n in [sign * max, sign * max, -sign * max] {
            push(&mut s, 1, n);
        }
        let rows = group_rows(&q, &s, NestedLoops(Left)).unwrap();
        let sum = Value::Decimal(
            crate::DecimalType::new(38, 0)
                .unwrap()
                .coefficient(sign * max)
                .unwrap(),
        );
        assert!(rows == [vec![Value::Text("first".into()), Number(3), sum.clone()]]);
        q.group.as_mut().unwrap().having = Some(Having {
            column: 1,
            minimum: 3,
        });
        assert_eq!(group_rows(&q, &s, NestedLoops(Left)).unwrap(), rows);
        q.group.as_mut().unwrap().having = None;
        push(&mut s, 1, sign);
        push(&mut s, 2, -sign);
        assert!(matches!(
            group_rows(&q, &s, NestedLoops(Left)),
            Err(crate::OVERFLOW)
        ));
        q.group.as_mut().unwrap().having = Some(Having {
            column: 1,
            minimum: 5,
        });
        assert!(matches!(
            group_rows(&q, &s, NestedLoops(Left)),
            Err(crate::OVERFLOW)
        ));
        q.group.as_mut().unwrap().having = None;
        q.group = None;
        assert!(group_rows(&q, &s, NestedLoops(Left)).unwrap() == [vec![Number(5), sum]]);
    }
}

#[test]
fn grouped_memory_counts_join_arrays_keys_and_one_set_of_states() {
    let (mut s, q) = grouped_plan();
    for _ in 0..16 {
        s.execute_insert("insert into a values(1,null)", &[])
            .unwrap();
        s.execute_insert("insert into b values(1,'Я')", &[])
            .unwrap();
    }
    let group = groups::group_bytes(4, 1, 2);
    let bytes = size_of::<Vec<Value>>() + 3 * size_of::<Value>() + 2;
    let word = size_of::<usize>();
    for (method, occupied) in [
        (NestedLoops(Left), 0),
        (NestedLoops(Right), 16),
        (Hash(Left), 32 * word + 16),
        (Hash(Right), 32 * word),
        (JoinMethod::Merge, 16 * word),
    ] {
        let e = Execution::default();
        let run = |memory_limit, budget| {
            let options = JoinOptions {
                method,
                memory_limit,
            };
            let (mut plan, rows) = q.read(&s, [].as_slice().into(), options, &e)?;
            let (_, used) = plan.execute(rows, budget, &e)?;
            Ok::<_, Error>((used, plan.report()))
        };
        let limit = occupied + group;
        assert!(matches!(run(limit - 1, bytes), Err(MEMORY_LIMIT)));
        assert!(matches!(run(limit, bytes - 1), Err(Error("RESULT_LIMIT"))));
        let (used, report) = run(limit, bytes).unwrap();
        let [.., join, last] = report.as_slice() else {
            panic!()
        };
        assert_eq!(used, bytes);
        let Operation::Join(d) = &join.operation else {
            panic!()
        };
        assert_eq!(d.result_bytes, Some(bytes));
        assert!(last.operation == Operation::Aggregate);
        assert_eq!(join.estimated_rows, last.estimated_rows);
        assert_eq!(
            last.actual,
            Some(Counters {
                starts: 1,
                reads: 256,
                rows: 1
            })
        );
    }
}

#[test]
fn groups_charge_resize_peak_and_check_interrupts_until_the_last_batch() {
    let (mut s, q) = grouped_plan();
    s.execute_insert("insert into a values(1,null)", &[])
        .unwrap();
    let n = BATCH + 1;
    for i in 0..n {
        s.execute_insert(
            "insert into b values(1,:k)",
            &[Value::Text(format!("{i:04}"))],
        )
        .unwrap();
    }
    // До добавления группы 257 заняты 512 старых и 1024 новых
    // позиции, но накопители и строки остаются в единственном экземпляре.
    let limit = groups::group_bytes(6 * BATCH, BATCH, 4 * BATCH);
    let run = |memory_limit, e: &Execution<'_>| {
        let options = JoinOptions {
            method: NestedLoops(Left),
            memory_limit,
        };
        let (mut plan, rows) = q.read(&s, [].as_slice().into(), options, e)?;
        let (ResultCursor::Materialized(c), _) = plan.execute(rows, usize::MAX, e)? else {
            panic!()
        };
        Ok::<_, Error>(c.rows.len())
    };
    assert!(matches!(
        run(limit - 1, &Execution::default()),
        Err(MEMORY_LIMIT)
    ));
    let count = std::cell::Cell::new(0);
    let scan = |p| {
        if p == Checkpoint::Scan {
            count.set(count.get() + 1);
        }
        false
    };
    assert_eq!(run(limit, &Execution::new(&scan, &|| false)).unwrap(), n);
    let end = count.get();
    assert!(end > 4);
    for stop_at in [2, end / 2, end] {
        for disconnected in [false, true] {
            count.set(0);
            let stop = |point| {
                scan(point);
                !disconnected && count.get() == stop_at
            };
            let result = run(
                limit,
                &Execution::new(&stop, &|| disconnected && count.get() == stop_at),
            );
            assert!(matches!(result, Err(Error("CANCELLED"))));
            assert_eq!(run(limit, &Execution::default()).unwrap(), n);
        }
    }
}

#[test]
fn grouped_plans_rebind_date_in_every_direction() {
    use crate::parser::{statement, PredicateOptions, PrepareMode, StatementPlan};
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table a(id number, due date)")
        .unwrap();
    s.execute_ddl("create table b(id number, label varchar2(12) not null)")
        .unwrap();
    let stamp = |second| Value::Date(crate::Date::new(2024, 3, 1, 0, 0, second).unwrap());
    for i in 0..3 {
        s.execute_insert("insert into a values(:id,:d)", &[Number(i), stamp(i as u8)])
            .unwrap();
    }
    for _ in 0..2 {
        s.execute_insert("insert into b values(0,'ok')", &[])
            .unwrap();
    }
    let mode = PrepareMode::Predicates(PredicateOptions {
        date: true,
        number: false,
    });
    let sql="select b.label,count(*) from a left join b on b.id=a.id where a.due<=:deadline group by b.label";
    let StatementPlan::Select(Plan::Join(q)) = statement(&s, sql, mode).unwrap() else {
        panic!()
    };
    for method in [
        NestedLoops(Left),
        NestedLoops(Right),
        Hash(Left),
        Hash(Right),
        JoinMethod::Merge,
        JoinMethod::Auto,
    ] {
        let options = JoinOptions {
            method,
            ..Default::default()
        };
        let e = Execution::default();
        for (date, n) in [(stamp(1), 1), (Null, 0), (stamp(2), 2), (stamp(1), 1)] {
            let (mut plan, rows) = q.read(&s, date_input(&date), options, &e).unwrap();
            let (ResultCursor::Materialized(c), _) = plan.execute(rows, usize::MAX, &e).unwrap()
            else {
                panic!()
            };
            let mut rows = c.rows.collect::<Vec<_>>();
            rows.sort_unstable();
            let (accepted, groups) = if n == 0 {
                assert!(rows.is_empty());
                (0, 0)
            } else {
                assert!(
                    rows == [
                        vec![Value::Text("ok".into()), Number(2)],
                        vec![Null, Number(n)]
                    ]
                );
                (2 + n as usize, 2)
            };
            let report = plan.report();
            let [.., join, filter, last] = report.as_slice() else {
                panic!()
            };
            assert!(matches!(join.operation, Operation::Join(_)));
            assert_eq!(join.actual.unwrap().rows, 4);
            assert_eq!(
                filter.actual,
                Some(Counters {
                    starts: 1,
                    reads: 4,
                    rows: accepted
                })
            );
            assert_eq!(
                last.actual,
                Some(Counters {
                    starts: 1,
                    reads: accepted,
                    rows: groups
                })
            );
            assert_eq!(last.estimated_rows, join.estimated_rows);
        }
    }
}

#[test]
fn having_charges_only_surviving_rows_and_counts_all_groups() {
    let (mut s, mut q) = grouped_plan();
    s.execute_insert("insert into a values(1,null)", &[])
        .unwrap();
    for label in ["a", "a", "b"] {
        s.execute_insert(
            "insert into b values(1,:label)",
            &[Value::Text(label.into())],
        )
        .unwrap();
    }
    let bytes = size_of::<Vec<Value>>() + 3 * size_of::<Value>() + 1;
    for (minimum, n) in [(0, 2), (1, 2), (2, 1), (3, 0), (i64::MAX, 0)] {
        q.group.as_mut().unwrap().having = Some(Having { column: 1, minimum });
        let e = Execution::default();
        let run = |budget| {
            let (mut plan, input) = q.read(&s, [].as_slice().into(), JoinOptions::default(), &e)?;
            let (cursor, used) = plan.execute(input, budget, &e)?;
            Ok::<_, Error>((cursor, used, plan.report()))
        };
        if n > 0 {
            assert!(matches!(run(n * bytes - 1), Err(Error("RESULT_LIMIT"))));
        }
        let (ResultCursor::Materialized(c), used, report) = run(n * bytes).unwrap() else {
            panic!()
        };
        assert_eq!(c.rows.len(), n);
        assert_eq!(used, n * bytes);
        let [.., join, aggregate, filter] = report.as_slice() else {
            panic!()
        };
        let Operation::Join(d) = &join.operation else {
            panic!()
        };
        assert_eq!(d.result_bytes, Some(used));
        assert!(aggregate.operation == Operation::Aggregate);
        assert!(filter.operation == Operation::Filter);
        assert_eq!(
            aggregate.actual,
            Some(Counters {
                starts: 1,
                reads: 3,
                rows: 2
            })
        );
        assert_eq!(
            filter.actual,
            Some(Counters {
                starts: 1,
                reads: 2,
                rows: n
            })
        );
    }
}

#[test]
fn grouped_order_uses_filtered_rows_and_checks_interrupts() {
    let (mut s, mut q) = grouped_plan();
    s.execute_insert("insert into a values(1,null)", &[])
        .unwrap();
    let n = BATCH + 1;
    for i in 0..n {
        s.execute_insert(
            "insert into b values(1,:k)",
            &[Value::Text(format!("{i:04}"))],
        )
        .unwrap();
    }
    let limit = groups::group_bytes(6 * BATCH, BATCH, 4 * BATCH);
    let bytes = n * (size_of::<Vec<Value>>() + 3 * size_of::<Value>() + 4);
    let run = |q: &JoinPlan, memory_limit, budget, e: &Execution<'_>| {
        let options = JoinOptions {
            method: NestedLoops(Left),
            memory_limit,
        };
        let (mut plan, input) = q.read(&s, [].as_slice().into(), options, e)?;
        let (ResultCursor::Materialized(c), used) = plan.execute(input, budget, e)? else {
            panic!()
        };
        Ok::<_, Error>((c.rows, used, plan.report()))
    };
    let group = q.group.as_mut().unwrap();
    group.order = vec![
        crate::Order {
            column: 1,
            descending: true,
        },
        crate::Order {
            column: 0,
            descending: false,
        },
    ];
    group.having = Some(Having {
        column: 1,
        minimum: 2,
    });
    let e = Execution::default();
    assert!(matches!(run(&q, limit - 1, 0, &e), Err(MEMORY_LIMIT)));
    let (empty, used, nodes) = run(&q, limit, 0, &e).unwrap();
    assert_eq!((empty.len(), used), (0, 0));
    let [.., join, _, filter, sort] = nodes.as_slice() else {
        panic!()
    };
    let Operation::Join(d) = &join.operation else {
        panic!()
    };
    assert_eq!(d.result_bytes, Some(0));
    assert_eq!(
        filter.actual,
        Some(Counters {
            starts: 1,
            reads: n,
            rows: 0
        })
    );
    assert!(sort.operation == Operation::Sort);
    assert_eq!(
        sort.actual,
        Some(Counters {
            starts: 1,
            reads: 0,
            rows: 0
        })
    );
    q.group.as_mut().unwrap().having = None;
    assert!(matches!(
        run(&q, limit, bytes - 1, &e),
        Err(Error("RESULT_LIMIT"))
    ));
    for disconnected in [false, true] {
        let polls = std::cell::Cell::new(0);
        let check = |p| {
            if p == Checkpoint::Sort {
                polls.set(polls.get() + 1);
            }
            !disconnected && polls.get() >= 3
        };
        let stop = || disconnected && polls.get() >= 3;
        assert!(matches!(
            run(&q, limit, bytes, &Execution::new(&check, &stop)),
            Err(Error("CANCELLED"))
        ));
        let (rows, used, nodes) = run(&q, limit, bytes, &e).unwrap();
        assert_eq!((rows.len(), used), (n, bytes));
        assert_eq!(
            nodes.last().unwrap().actual,
            Some(Counters {
                starts: 1,
                reads: n,
                rows: n
            })
        );
        for (i, row) in rows.enumerate() {
            assert_eq!(row[0], Value::Text(format!("{i:04}")));
        }
    }
}
