use super::{
    outer_tests::{execute, fetch, setup},
    *,
};
use crate::{
    select::Plan,
    Database,
    Existence::{Exists, NotExists},
    Instance,
    Value::Number,
};

fn query(s: &Session, sql: &str, mode: crate::Existence) -> JoinPlan {
    let Plan::Join(mut plan) = crate::parser::select::prepare(s, sql).unwrap() else {
        panic!()
    };
    plan.existence = Some(mode);
    plan
}

const METHOD: JoinMethod = JoinMethod::NestedLoops(JoinSide::Left);
const IDS: &str = "select a.id from a join b on a.k=b.k order by a.id desc";

#[test]
fn first_match_keeps_only_outer_positions_and_counts_visits() {
    let (s, _) = setup(
        &[Some(3), None, Some(3), Some(1)],
        &[Some(3), Some(3), None],
    );
    let e = Execution::default();
    for (mode, expected) in [(Exists, [2, 0]), (NotExists, [3, 1])] {
        let q = query(&s, IDS, mode);
        let options = JoinOptions {
            method: METHOD,
            memory_limit: 0,
        };
        let (mut plan, rows) = q.read(&s, [].as_slice().into(), options, &e).unwrap();
        let (cursor, bytes) = plan.execute(rows, usize::MAX, &e).unwrap();
        assert_eq!(fetch(cursor), expected.map(|n| [Number(n)]));
        assert_eq!(plan.scans[0].reads, 4);
        assert_eq!(plan.scans[1].starts, 3);
        assert_eq!(plan.scans[1].reads, 5);
        assert_eq!(plan.decision.comparisons, Some(5));
        assert_eq!(plan.joined, 2);
        assert_eq!(plan.accepted, 2);
        assert!(execute(&q, &s, METHOD, 0, bytes, &e).is_ok());
        assert!(matches!(
            execute(&q, &s, METHOD, 0, bytes - 1, &e),
            Err(Error("RESULT_LIMIT"))
        ));
    }
}

#[test]
fn deadline_is_checked_before_accepting_a_match() {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table a(id number primary key,k number)")
        .unwrap();
    s.execute_ddl("create table b(id number primary key,k number,d date)")
        .unwrap();
    for i in [1, 2, 3] {
        s.execute_insert("insert into a values(:n,:n)", &[Number(i)])
            .unwrap();
    }
    for (id, key, date) in [
        (1, 1, "2028-03-01"),
        (2, 1, "2028-02-29"),
        (3, 2, "2028-03-01"),
    ] {
        s.execute_insert(&format!("insert into b values({id},{key},to_date('{date} 00:00:00','YYYY-MM-DD HH24:MI:SS'))"),&[]).unwrap();
    }
    s.execute_insert("insert into b values(4,3,null)", &[])
        .unwrap();
    let e = Execution::default();
    for (mode, ids) in [(Exists, vec![1]), (NotExists, vec![2, 3])] {
        let q=query(&s,"select a.id from a join b on a.k=b.k where b.d<=to_date('2028-02-29 00:00:00','YYYY-MM-DD HH24:MI:SS')",mode);
        let (rows, d) = execute(&q, &s, METHOD, 0, usize::MAX, &e).unwrap();
        assert_eq!(
            rows,
            ids.into_iter().map(|n| vec![Number(n)]).collect::<Vec<_>>()
        );
        assert_eq!(d.comparisons, Some(10));
        let (hash_rows, _) = execute(&q, &s, HASH, usize::MAX, usize::MAX, &e).unwrap();
        let early = Some((2028, 2, 29, 0, 0, 0));
        let late = Some((2028, 3, 1, 0, 0, 0));
        let indices = positions(
            &[Some(1), Some(2), Some(3)],
            &[
                (Some(1), late),
                (Some(1), early),
                (Some(2), late),
                (Some(3), None),
            ],
            Deadline::Through(early),
            if mode == Exists {
                Mode::Exists
            } else {
                Mode::NotExists
            },
        );
        assert_eq!(
            hash_rows,
            indices
                .into_iter()
                .map(|i| vec![Number(i as i64 + 1)])
                .collect::<Vec<_>>()
        );
        assert_eq!(rows, hash_rows);
    }
}

#[test]
fn cancelled_miss_leaves_no_partial_result() {
    let (s, _) = setup(&[Some(1)], &vec![Some(2); BATCH * 3]);
    let q = query(&s, IDS, NotExists);
    let count = std::cell::Cell::new(0);
    let stop = |p| {
        if p == Checkpoint::Scan {
            count.set(count.get() + 1);
        }
        count.get() == 3
    };
    assert!(matches!(
        execute(
            &q,
            &s,
            METHOD,
            0,
            usize::MAX,
            &Execution::new(&stop, &|| false)
        ),
        Err(Error("CANCELLED"))
    ));
    let (rows, _) = execute(&q, &s, METHOD, 0, usize::MAX, &Execution::default()).unwrap();
    assert_eq!(rows, [[Number(0)]]);
}

#[path = "../../../tests/common/exists.rs"]
mod reference;
use reference::{positions, Deadline, Mode};
const HASH: JoinMethod = JoinMethod::Hash(JoinSide::Right);

#[test]
fn colliding_keys_and_duplicates_use_the_same_outer_positions() {
    let bucket = |k| {
        let mut h = DefaultHasher::new();
        Number(k).hash(&mut h);
        h.finish() % 4
    };
    let other = (2..).find(|&n| bucket(n) == bucket(1)).unwrap();
    let left = [Some(1), Some(other), None, Some(1), Some(0)];
    let right = [Some(1), Some(1), None, Some(other)];
    let (s, _) = setup(&left, &right);
    let e = Execution::default();
    for (mode, test) in [(Exists, Mode::Exists), (NotExists, Mode::NotExists)] {
        let q = query(&s, IDS, mode);
        let expected = positions(&left, &right.map(|k| (k, None)), Deadline::Any, test)
            .into_iter()
            .map(|id| vec![Number(id as i64)])
            .collect::<Vec<_>>();
        for method in [METHOD, HASH, JoinMethod::Auto] {
            let (rows, _) = execute(&q, &s, method, usize::MAX, usize::MAX, &e).unwrap();
            assert_eq!(rows, expected);
        }
    }
}

#[test]
fn stats_estimate_outer_multiplicity_and_hash_budget_is_exact() {
    let left = [Some(1), None, Some(1), Some(2), Some(3)].repeat(20);
    let right = vec![Some(1); 60];
    let (s, _) = setup(&left, &right);
    for name in ["a", "b"] {
        s.collect_stats(&s.table(name).unwrap()).unwrap();
    }
    let e = Execution::default();
    let need = 2 * right.len() * std::mem::size_of::<usize>();
    for mode in [Exists, NotExists] {
        let q = query(&s, IDS, mode);
        let estimate = if mode == Exists { 40 } else { 60 };
        let opts = JoinOptions {
            method: JoinMethod::Auto,
            memory_limit: need,
        };
        let plan = q.explain(&s, opts).unwrap();
        assert!(plan.iter().any(|step|matches!(&step.operation, Operation::Join(d) if d.existence==Some(mode) && d.estimated_rows==estimate && d.method==HASH)));
        let (rows, decision) = execute(&q, &s, JoinMethod::Auto, need, usize::MAX, &e).unwrap();
        assert_eq!(rows.len(), estimate);
        assert!(decision.method == HASH && decision.existence == Some(mode));
        let (nested, d) = execute(&q, &s, JoinMethod::Auto, need - 1, usize::MAX, &e).unwrap();
        assert!(d.method == METHOD && d.reason == JoinReason::MemoryLimit);
        assert_eq!(rows, nested);
        assert!(matches!(
            execute(&q, &s, HASH, need - 1, usize::MAX, &e),
            Err(MEMORY_LIMIT)
        ));
    }
}

#[test]
fn cancel_during_hash_build_and_retry() {
    let (s, _) = setup(&[Some(2)], &vec![Some(1); BATCH * 2]);
    let q = query(&s, IDS, NotExists);
    let count = std::cell::Cell::new(0);
    let stop = |p| {
        if p == Checkpoint::Scan {
            count.set(count.get() + 1);
        }
        count.get() == 6
    };
    assert!(matches!(
        execute(
            &q,
            &s,
            HASH,
            usize::MAX,
            usize::MAX,
            &Execution::new(&stop, &|| false)
        ),
        Err(Error("CANCELLED"))
    ));
    let (rows, _) = execute(&q, &s, HASH, usize::MAX, usize::MAX, &Execution::default()).unwrap();
    assert_eq!(rows, [[Number(0)]]);
}
