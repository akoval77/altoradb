//! Один подготовленный SELECT на неизменном наборе строк до и после сбора.
//! Время служит для сравнения запусков и не входит в критерии прохождения.
use altora_core::{
    AccessDecision, AccessPath,
    AccessPath::*,
    AccessReason, Counters, CursorId, Database, Instance, Operation, PlanNode, Session,
    StatementId, TableStats, Value,
    Value::{Null, Number},
};
use std::time::Instant;

const INSERT: &str = "insert into t values (:id, :v)";
const QUERY: &str = "select id from t where v = :n";
const PATHS: [AccessPath; 3] = [TableScan, IndexRange, Auto];

fn fetch(s: &mut Session, cursor: CursorId) -> Vec<Vec<Value>> {
    let mut result = vec![];
    loop {
        let batch = s.fetch(cursor, 256).unwrap();
        if batch.is_empty() {
            return result;
        }
        result.extend(batch);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Before,
    After,
    Delta,
}

fn verify(plan: &[PlanNode], phase: Phase, path: AccessPath, matches: usize) {
    let rows: usize = if phase == Phase::Delta {
        10_001
    } else {
        10_000
    };
    let estimate = if phase == Phase::After {
        matches
    } else {
        rows.div_ceil(2)
    };
    let reason = match (path, phase) {
        (Auto, Phase::After) => AccessReason::Cost,
        (Auto, _) => AccessReason::NoStatistics,
        _ => AccessReason::Forced,
    };
    assert_eq!(
        plan[0].access,
        Some(AccessDecision {
            table_cost: rows,
            index_cost: 14 + 2 * estimate,
            candidates: estimate,
            reason,
        })
    );
    assert!(plan[1..].iter().all(|node| node.access.is_none()));
    let scan = path == TableScan || (path == Auto && phase == Phase::After && matches == 9000);
    let source = if scan {
        Operation::TableScan("ALTORA.T".into())
    } else {
        Operation::IndexRange {
            table: "ALTORA.T".into(),
            column: "V".into(),
        }
    };
    let reads = if scan { rows } else { matches };
    assert_eq!(plan.len(), 3);
    for (i, op) in [source, Operation::Filter, Operation::Project]
        .into_iter()
        .enumerate()
    {
        assert_eq!(plan[i].operation, op);
        assert_eq!(
            plan[i].estimated_rows,
            if i == 0 && scan { rows } else { estimate }
        );
        assert_eq!(
            plan[i].actual,
            Some(Counters {
                starts: 1,
                rows: if i == 0 { reads } else { matches },
                reads: if i < 2 { reads } else { matches },
            })
        );
    }
}

fn series(s: &mut Session, stmt: StatementId, phase: Phase, n: i64) {
    let ids = match (n, phase) {
        (1, _) => 1..=9000,
        (2, Phase::Delta) => 9001..=9002,
        (2, _) => 9001..=9001,
        _ => unreachable!(),
    };
    let expected: Vec<_> = ids.map(|id| vec![Number(id)]).collect();
    let ordinary = s.execute(stmt, &[n]).unwrap();
    assert_eq!(fetch(s, ordinary), expected);
    assert!(s.close_cursor(ordinary));

    let mut samples = PATHS.map(|_| Vec::new());
    // Прогрев всех путей и шесть повторов со сменой стартового пути.
    for round in 0..=6 {
        for offset in 0..3 {
            let i = (round + offset) % 3;
            let path = PATHS[i];
            let start = Instant::now();
            let (cursor, report) = s.analyze_with_access(stmt, &[n], path).unwrap();
            let analyze = start.elapsed().as_nanos();
            let rows = fetch(s, cursor);
            let full = start.elapsed().as_nanos();
            assert_eq!(rows, expected);
            verify(&report, phase, path, expected.len());
            assert!(s.close_cursor(cursor));
            if round == 0 {
                println!("plan {phase:?} {n} {path:?} {report:?}");
            } else {
                samples[i].push((analyze, full));
            }
        }
    }
    for (path, times) in PATHS.into_iter().zip(samples) {
        println!("{phase:?} {n} {path:?} {times:?}");
    }
}

#[test]
fn skewed_distribution() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (id number primary key, v number)")
        .unwrap();
    let table = s.table("t").unwrap();
    for id in 1..=10_000 {
        let value = match id {
            1..=9000 => Number(1),
            9001 => Number(2),
            _ => Null,
        };
        s.execute_insert(INSERT, &[Number(id), value]).unwrap();
    }
    let start = Instant::now();
    let stmt = s.prepare(QUERY).unwrap();
    println!("prepare_ns {}", start.elapsed().as_nanos());
    for n in [1, 2] {
        series(&mut s, stmt, Phase::Before, n);
    }
    let start = Instant::now();
    let stats = s.collect_stats(&table).unwrap();
    println!("collect_ns {}", start.elapsed().as_nanos());
    assert_eq!(
        stats,
        TableStats {
            rows: 10_000,
            distinct: 2,
            nulls: 999
        }
    );
    for n in [1, 2] {
        series(&mut s, stmt, Phase::After, n);
    }

    s.enable_transactions();
    let update = s.prepare_dml("update t set v=2 where id=9002").unwrap();
    assert_eq!(s.execute_dml(&update, &[]), Ok(1));
    s.execute_insert(INSERT, &[Number(10001), Null]).unwrap();
    assert_eq!(
        s.collect_stats(&table).unwrap_err().code(),
        "PENDING_CHANGES"
    );
    for n in [1, 2] {
        series(&mut s, stmt, Phase::Delta, n);
    }
    s.rollback().unwrap();
}
