use super::*;
use crate::{
    select::Plan,
    Database, Instance,
    Value::{Null, Number},
};
#[path = "../../../tests/common/left_pairs.rs"]
mod left_pairs;
use left_pairs::{pairs, Key};

fn setup(left: &[Key], right: &[Key]) -> (Session, JoinPlan) {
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

fn fetch(mut cursor: JoinCursor) -> Vec<Vec<Value>> {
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
            .read(&s, &[], JoinOptions::default(), &Execution::default())
            .unwrap();
        let oracle = expected(a, b);
        let build = |mut budget: usize| -> Result<JoinCursor, Error> {
            let mut cursor = JoinCursor::new(data[0].view, &q.projection);
            for (i, j) in pairs(a, b) {
                cursor.append(&data[0].rows[i], j.map(|k| &data[1].rows[k]), &mut budget)?;
            }
            Ok(cursor)
        };
        let need = oracle.len() * (size_of::<Vec<Value>>() + 4 * size_of::<Value>());
        if need > 0 {
            assert!(matches!(build(need - 1), Err(Error("RESULT_LIMIT"))));
        }
        let cursor = build(need).unwrap();
        drop(data);
        assert!(fetch(cursor) == oracle);
    }
}

use JoinMethod::{Hash, NestedLoops};
use JoinSide::{Left, Right};

fn execute(
    q: &JoinPlan,
    s: &Session,
    method: JoinMethod,
    memory_limit: usize,
    budget: usize,
    execution: &Execution<'_>,
) -> Result<(Vec<Vec<Value>>, JoinDecision), Error> {
    let (mut physical, snapshots) = q.read(
        s,
        &[],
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
