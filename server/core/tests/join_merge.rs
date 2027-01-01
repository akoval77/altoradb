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
