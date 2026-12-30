//! Независимый эталон и воспроизводимые замеры AC-021. Время не влияет на успех.
use altora_core::{
    Counters, CursorId, Database, Instance, JoinDecision, JoinMethod,
    JoinMethod::{Auto, Hash, NestedLoops},
    JoinOptions, JoinReason,
    JoinSide::{Left, Right},
    Operation, PlanNode, Session, Value,
    Value::{Null, Number, Text},
};
use std::time::Instant;

const METHODS: [JoinMethod; 5] = [
    NestedLoops(Left),
    NestedLoops(Right),
    Hash(Left),
    Hash(Right),
    Auto,
];

fn fetch(session: &mut Session, cursor: CursorId) -> Vec<Vec<Value>> {
    let mut rows = vec![];
    loop {
        let batch = session.fetch(cursor, 17).unwrap();
        if batch.is_empty() {
            return rows;
        }
        rows.extend(batch);
    }
}

fn decision(plan: &[PlanNode]) -> &JoinDecision {
    let Operation::Join(d) = &plan[2].operation else {
        panic!("{plan:?}")
    };
    d
}

fn summary(mut ns: Vec<u128>) -> [u128; 3] {
    ns.sort_unstable();
    [ns[0], (ns[2] + ns[3]) / 2, ns[5]]
}

struct Case {
    keys: [Vec<Value>; 2],
    expected: Vec<(i64, i64)>,
    text: bool,
}

impl Case {
    fn run(self, timed: bool) {
        let mut s = Instance::new(Database::new().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        let counts = self.keys.each_ref().map(Vec::len);
        let non_null = self.keys.each_ref().map(|keys| {
            keys.iter()
                .filter(|k| !matches!(k, Null) && !matches!(k,Text(t) if t.is_empty()))
                .count()
        });
        for (i, name) in ["a", "b"].into_iter().enumerate() {
            let ty = if self.text {
                ["varchar2(8)", "varchar2(20)"][i]
            } else {
                "number"
            };
            s.execute_ddl(&format!(
                "create table {name}(id number primary key, k {ty})"
            ))
            .unwrap();
            let insert = format!("insert into {name} values (:id, :k)");
            for (pos, key) in self.keys[i].iter().enumerate() {
                s.execute_insert(&insert, &[Number(pos as i64 + 1), key.clone()])
                    .unwrap();
            }
        }
        let mut expected: Vec<_> = self
            .expected
            .into_iter()
            .map(|(a, b)| vec![Number(a), Number(b)])
            .collect();
        expected.sort();
        let statements = [
            "select a.id,b.id from a inner join b on b.k=a.k",
            "select a.id,b.id from b join a on b.k=a.k",
        ]
        .map(|sql| (sql, s.prepare_additional(sql).unwrap()));
        for stats in [false, true] {
            if stats {
                for table in ["a", "b"] {
                    s.collect_stats(&s.table(table).unwrap()).unwrap();
                }
            }
            for (reverse, (sql, id)) in statements.into_iter().enumerate() {
                let order = [reverse, 1 - reverse];
                let sizes = order.map(|i| counts[i]);
                let valid = order.map(|i| non_null[i]);
                let ordinary = s.execute(id, &[]).unwrap();
                let mut actual = fetch(&mut s, ordinary);
                actual.sort();
                assert_eq!(actual, expected);
                assert!(s.close_cursor(ordinary));
                let mut samples = METHODS.map(|_| vec![]);
                for round in 0..=if timed { 6 } else { 0 } {
                    for offset in 0..METHODS.len() {
                        let i = (round + offset) % METHODS.len();
                        let method = METHODS[i];
                        let options = JoinOptions {
                            method,
                            ..Default::default()
                        };
                        let explain = s.explain_with_join(sql, options).unwrap();
                        assert!(explain.iter().all(|n| n.actual.is_none()));
                        let start = Instant::now();
                        let (cursor, report) = s.analyze_with_join(id, &[], options).unwrap();
                        let analyze = start.elapsed().as_nanos();
                        let mut actual = fetch(&mut s, cursor);
                        let full = start.elapsed().as_nanos();
                        assert!(s.close_cursor(cursor));
                        actual.sort();
                        assert_eq!(actual, expected);
                        let d = decision(&report);
                        let mut planned = d.clone();
                        planned.comparisons = None;
                        planned.result_bytes = None;
                        assert_eq!(decision(&explain), &planned);
                        assert_eq!(d.input_rows, sizes);
                        assert_eq!(d.statistics, [stats; 2]);
                        let j = if stats {
                            expected.len()
                        } else {
                            sizes[0].min(sizes[1])
                        };
                        assert_eq!(d.estimated_rows, j);
                        assert_eq!(
                            d.hash_bytes,
                            sizes.map(|n| Some(2 * n * size_of::<usize>()))
                        );
                        let base = sizes[0] + sizes[1] + j;
                        let outer = if stats { valid } else { sizes };
                        assert_eq!(
                            d.nested_cost,
                            [0, 1].map(|k| base + sizes[k] + outer[k] * sizes[1 - k])
                        );
                        assert_eq!(
                            d.hash_cost,
                            [0, 1].map(|k| base + 3 * sizes[k] + 2 * sizes[1 - k])
                        );
                        if method == Auto {
                            assert_eq!(d.reason, JoinReason::Cost);
                            let costs = [d.nested_cost, d.hash_cost].concat();
                            assert_eq!(
                                d.method,
                                METHODS[(0..4).min_by_key(|&k| costs[k]).unwrap()]
                            );
                            assert_eq!(explain, s.explain(sql).unwrap());
                        } else {
                            assert_eq!(d.reason, JoinReason::Forced);
                            assert_eq!(d.method, method);
                        }
                        let mut starts = [1, 1];
                        if let NestedLoops(side) = d.method {
                            let outer = usize::from(side == Right);
                            starts[1 - outer] = valid[outer];
                            assert_eq!(d.comparisons, Some(starts[1 - outer] * sizes[1 - outer]));
                        }
                        let reads = [0, 1].map(|k| starts[k] * sizes[k]);
                        for k in 0..2 {
                            assert_eq!(
                                report[k].operation,
                                Operation::TableScan(["ALTORA.A", "ALTORA.B"][order[k]].into())
                            );
                            assert_eq!(report[k].estimated_rows, sizes[k]);
                            assert_eq!(
                                report[k].actual,
                                Some(Counters {
                                    starts: starts[k],
                                    rows: reads[k],
                                    reads: reads[k]
                                })
                            );
                        }
                        assert_eq!(
                            report[2].actual,
                            Some(Counters {
                                starts: 1,
                                rows: expected.len(),
                                reads: reads.iter().sum()
                            })
                        );
                        assert_eq!(report[3].operation, Operation::Project);
                        assert_eq!(
                            report[3].actual,
                            Some(Counters {
                                starts: 1,
                                rows: expected.len(),
                                reads: expected.len()
                            })
                        );
                        assert_eq!(report[3].estimated_rows, j);
                        if timed && round == 0 {
                            println!("план {sizes:?} {stats} {method:?} {report:?}");
                        } else if timed {
                            samples[i].push((analyze, full));
                        }
                    }
                }
                if timed {
                    for (method, times) in METHODS.into_iter().zip(samples) {
                        let analyze = summary(times.iter().map(|t| t.0).collect());
                        let full = summary(times.iter().map(|t| t.1).collect());
                        println!("нс {sizes:?} {stats} {method:?} {analyze:?} {full:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn unequal_inputs() {
    for n in [64, 1] {
        Case {
            keys: [
                (1..=n).map(Number).collect(),
                (1..=8192).map(Number).collect(),
            ],
            expected: (1..=n).map(|i| (i, i)).collect(),
            text: false,
        }
        .run(true);
    }
}

#[test]
fn duplicates_nulls_and_collisions() {
    let keys = [
        vec![Number(0), Number(1), Number(1), Null, Number(9)],
        vec![
            Number(1),
            Number(0),
            Number(1),
            Number(1),
            Null,
            Null,
            Number(7),
            Number(8),
        ],
    ];
    let expected = vec![(1, 2), (2, 1), (2, 3), (2, 4), (3, 1), (3, 3), (3, 4)];
    Case {
        keys: keys.clone(),
        expected: expected.clone(),
        text: false,
    }
    .run(false);
    let text = keys.map(|values| {
        values
            .into_iter()
            .map(|value| match value {
                Number(i) => Text(format!("ёж{i}")),
                _ => Text(String::new()),
            })
            .collect()
    });
    Case {
        keys: text,
        expected,
        text: true,
    }
    .run(false);
    let (min, max) = (Number(i64::MIN), Number(i64::MAX));
    // При H=1 все ключи попадают в одну корзину.
    Case {
        keys: [vec![min.clone()], vec![max, min, Number(0)]],
        expected: vec![(1, 2)],
        text: false,
    }
    .run(false);
    for keys in [
        [vec![], vec![Number(0)]],
        [vec![Null; 3], vec![Null; 2]],
        [vec![Number(1)], vec![Number(2)]],
    ] {
        Case {
            keys,
            expected: vec![],
            text: false,
        }
        .run(false);
    }
}
