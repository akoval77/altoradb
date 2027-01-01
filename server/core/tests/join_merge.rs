use altora_core::{
    Checkpoint, Database, Execution, Instance, JoinDecision, JoinMethod, JoinOptions, JoinReason,
    Operation, PlanNode, Session, Value::Number,
};
use std::cell::Cell;

const SQL: &str = "select a.id,b.id from a join b on a.k=b.k";
fn fixture(n: i64) -> Session {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    for name in ["a", "b"] {
        s.execute_ddl(&format!(
            "create table {name}(id number primary key, spare number, k number)"
        ))
        .unwrap();
        let insert = format!("insert into {name} values(:id,null,1)");
        for i in 0..n {
            s.execute_insert(&insert, &[Number(i)]).unwrap();
        }
    }
    s
}

fn decision(plan: &[PlanNode]) -> &JoinDecision {
    plan.iter()
        .find_map(|node| match &node.operation {
            Operation::Join(d) => Some(d.as_ref()),
            _ => None,
        })
        .unwrap()
}

fn merge(limit: usize) -> JoinOptions {
    JoinOptions {
        method: JoinMethod::Merge,
        memory_limit: limit,
    }
}

#[test]
fn sort_buffers_are_budgeted_before_output() {
    let mut s = fixture(25);
    let id = s.prepare(SQL).unwrap();
    let needed = 50 * size_of::<usize>();
    let low = merge(needed - 1);
    assert_eq!(
        s.explain_with_join(SQL, low).unwrap_err().code(),
        "JOIN_MEMORY_LIMIT"
    );
    assert_eq!(
        s.analyze_with_join(id, &[], low).unwrap_err().code(),
        "JOIN_MEMORY_LIMIT"
    );
    assert!(s.current_cursor(id).is_none());
    for limit in [needed, needed + 1] {
        let options = merge(limit);
        let estimate = s.explain_with_join(SQL, options).unwrap();
        assert!(estimate.iter().all(|n| n.actual.is_none()));
        assert_eq!(decision(&estimate).sort_comparisons, None);
        assert_eq!(decision(&estimate).merge_bytes, Some(needed));
        let (cursor, report) = s.analyze_with_join(id, &[], options).unwrap();
        let d = decision(&report);
        assert_eq!(d.reason, JoinReason::Forced);
        assert_eq!(d.method, JoinMethod::Merge);
        assert_eq!(d.merge_bytes, Some(needed));
        assert!(d.sort_comparisons.unwrap().into_iter().all(|n| n > 0));
        assert!(d.comparisons.unwrap() > 0);
        assert!(d.result_bytes.unwrap() > needed);
        assert_eq!(
            report
                .iter()
                .filter(|n| n.operation == Operation::Sort)
                .count(),
            2
        );
        let mut rows = Vec::new();
        loop {
            let page = s.fetch(cursor, 7).unwrap();
            if page.is_empty() {
                break;
            }
            rows.extend(page);
        }
        rows.sort();
        let expected: Vec<_> = (0..25)
            .flat_map(|i| (0..25).map(move |j| vec![Number(i), Number(j)]))
            .collect();
        assert!(rows == expected);
    }
}

#[test]
fn cancellation_during_ordering_and_inside_one_equal_run_publishes_nothing() {
    let mut s = fixture(60);
    let id = s.prepare(SQL).unwrap();
    let options = merge(usize::MAX);
    for (target, hit) in [
        (Checkpoint::Sort, 2),
        (Checkpoint::Merge, 1),
        (Checkpoint::Scan, 3),
        (Checkpoint::Publish, 1),
    ] {
        let calls = Cell::new(0);
        let stop = |point| {
            if point != target {
                return false;
            }
            calls.set(calls.get() + 1);
            calls.get() == hit
        };
        let err = s
            .analyze_join_with(id, &[], options, &Execution::new(&stop, &|| false))
            .unwrap_err();
        assert_eq!(err.code(), "CANCELLED");
        assert_eq!(calls.get(), hit);
        assert!(s.current_cursor(id).is_none());
    }
    let (cursor, _) = s.analyze_with_join(id, &[], options).unwrap();
    assert_eq!(s.fetch(cursor, 1).unwrap().len(), 1);
}

#[test]
fn ordered_inputs_share_one_snapshot_and_use_no_sort_space() {
    for ordered in [[false, false], [false, true], [true, false], [true, true]] {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut a = db.open_session().unwrap();
        for (i, name) in ["a", "b"].into_iter().enumerate() {
            let pad = if ordered[i] { "" } else { "spare number," };
            let blank = if ordered[i] { "" } else { "null," };
            a.execute_ddl(&format!(
                "create table {name} (id number primary key,{pad} k number)"
            ))
            .unwrap();
            let sql = format!("insert into {name} values(:id,{blank}:k)");
            for (n, value) in [Number(8), altora_core::Value::Null, Number(2), Number(8)]
                .into_iter()
                .enumerate()
            {
                a.execute_insert(&sql, &[Number(n as i64), value]).unwrap();
            }
        }
        let mut b = db.open_session().unwrap();
        a.enable_transactions();
        let id = b.prepare(SQL).unwrap();
        let sorts = ordered.iter().filter(|&&v| !v).count();
        let bytes = 4 * sorts * size_of::<usize>();
        if bytes > 0 {
            assert_eq!(
                b.explain_with_join(SQL, merge(bytes - 1))
                    .unwrap_err()
                    .code(),
                "JOIN_MEMORY_LIMIT"
            );
        }
        let options = merge(bytes);
        let explain = b.explain_with_join(SQL, options).unwrap();
        assert_eq!(decision(&explain).merge_ordered, ordered);
        assert_eq!(decision(&explain).merge_bytes, Some(bytes));
        assert_eq!(
            explain
                .iter()
                .filter(|n| n.operation == Operation::Sort)
                .count(),
            sorts
        );
        let (old, report) = b.analyze_with_join(id, &[], options).unwrap();
        let comparisons = decision(&report).sort_comparisons.unwrap();
        for i in 0..2 {
            assert_eq!(comparisons[i] == 0, ordered[i]);
        }
        let delete = a.prepare_dml("delete from a where k=8").unwrap();
        a.execute_dml(&delete, &[]).unwrap();
        a.commit().unwrap();
        let mut rows = b.fetch(old, 16).unwrap();
        rows.sort();
        let expected = [[0, 0], [0, 3], [2, 2], [3, 0], [3, 3]].map(|r| r.map(Number));
        assert!(rows == expected);
        let (current, _) = b.analyze_with_join(id, &[], options).unwrap();
        assert_eq!(b.fetch(current, 16).unwrap(), [[Number(2), Number(2)]]);
        let delete = a.prepare_dml("delete from b where k=2").unwrap();
        a.execute_dml(&delete, &[]).unwrap();
        let own = a.prepare(SQL).unwrap();
        let (before, _) = a.analyze_with_join(own, &[], options).unwrap();
        a.rollback().unwrap();
        assert!(a.fetch(before, 16).unwrap().is_empty());
        let (restored, _) = a.analyze_with_join(own, &[], options).unwrap();
        assert_eq!(a.fetch(restored, 16).unwrap(), [[Number(2), Number(2)]]);
    }
}

#[test]
fn automatic_merge_requires_order_statistics_and_pressure_on_both_hashes() {
    use altora_core::{JoinSide, MergePolicy};
    for n in [63, 64] {
        let mut s = Instance::new(Database::new().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        for (table, len) in [("a", n), ("b", 128)] {
            s.execute_ddl(&format!(
                "create table {table}(id number primary key,k number)"
            ))
            .unwrap();
            let insert = format!("insert into {table} values(:id,:k)");
            for i in 0..len {
                s.execute_insert(&insert, &[Number(i), Number(len - i)])
                    .unwrap();
            }
        }
        let id = s.prepare(SQL).unwrap();
        let auto = |memory_limit| JoinOptions {
            method: JoinMethod::Auto,
            memory_limit,
        };
        for table in ["a", "b"] {
            let plan = s.explain_with_join(SQL, auto(0)).unwrap();
            let d = decision(&plan);
            assert_eq!(d.merge_policy, MergePolicy::MissingStatistics);
            assert!(matches!(d.method, JoinMethod::NestedLoops(_)));
            s.collect_stats(&s.table(table).unwrap()).unwrap();
        }
        let hash = n as usize * 2 * size_of::<usize>();
        for limit in [0, hash - 1, hash] {
            let opts = auto(limit);
            let estimate = s.explain_with_join(SQL, opts).unwrap();
            let d = decision(&estimate);
            let (cursor, report) = s.analyze_with_join(id, &[], opts).unwrap();
            let actual = decision(&report);
            assert_eq!(actual.method, d.method);
            assert_eq!(actual.merge_policy, d.merge_policy);
            assert_eq!(actual.estimated_rows, n as usize);
            let mut got = s.fetch(cursor, 256).unwrap();
            got.sort();
            assert!(
                got == (0..n)
                    .map(|i| [Number(i), Number(i + 128 - n)])
                    .collect::<Vec<_>>()
            );
            assert!(s.close_cursor(cursor));
            assert_eq!(
                d.reason,
                if limit < hash {
                    JoinReason::MemoryLimit
                } else {
                    JoinReason::Cost
                }
            );
            if limit == hash {
                assert_eq!(d.method, JoinMethod::Hash(JoinSide::Left));
                if n == 64 {
                    assert_eq!(d.merge_policy, MergePolicy::HashFits);
                }
            } else if n == 63 {
                assert_eq!(d.merge_policy, MergePolicy::SmallInput);
                assert!(matches!(d.method, JoinMethod::NestedLoops(_)));
            } else {
                assert_eq!(d.merge_policy, MergePolicy::Eligible);
                assert_eq!(d.method, JoinMethod::Merge);
                assert!(d.nested_cost.into_iter().all(|c| c > d.merge_cost));
                assert_eq!(d.merge_bytes, Some(0));
                assert_eq!(actual.sort_comparisons, Some([0; 2]));
                assert_eq!(
                    report
                        .iter()
                        .filter(|n| matches!(n.operation, Operation::IndexRange { .. }))
                        .count(),
                    2
                );
            }
        }
    }
    let s = fixture(100);
    let plan = s
        .explain_with_join(
            SQL,
            JoinOptions {
                method: JoinMethod::Auto,
                memory_limit: 0,
            },
        )
        .unwrap();
    let d = decision(&plan);
    assert_eq!(d.merge_policy, MergePolicy::RequiresSort);
    assert_eq!(d.merge_cost, 300 + 600 + 2 * 200 * 7);
    assert!(matches!(d.method, JoinMethod::NestedLoops(_)));
}
