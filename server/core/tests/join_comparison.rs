//! Независимый эталон и воспроизводимые замеры AC-021. Время не влияет на успех.
use altora_core::{
    ColumnType, Counters, CursorId, Database, Instance, JoinDecision, JoinMethod,
    JoinMethod::{Auto, Hash, NestedLoops},
    JoinOptions, JoinReason,
    JoinSide::{Left, Right},
    Operation, PlanNode, Session, Value,
    Value::{Null, Number, Text},
};
use std::time::Instant;

const METHODS: [JoinMethod; 6] = [
    NestedLoops(Left),
    NestedLoops(Right),
    Hash(Left),
    Hash(Right),
    JoinMethod::Merge,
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

fn unique_node(plan: &[PlanNode], matches: impl Fn(&Operation) -> bool) -> &PlanNode {
    let mut nodes = plan.iter().filter(|node| matches(&node.operation));
    let node = nodes.next().expect("нет ожидаемого оператора");
    assert!(nodes.next().is_none(), "оператор неоднозначен");
    node
}

fn join(plan: &[PlanNode]) -> (&PlanNode, &JoinDecision) {
    let node = unique_node(plan, |op| matches!(op, Operation::Join(_)));
    let Operation::Join(d) = &node.operation else {
        unreachable!()
    };
    (node, d)
}

// Только входные значения и позиции. Не используем план, индексы или результат метода.
fn present(value: &Value) -> bool {
    !matches!(value, Null) && !matches!(value, Text(t) if t.is_empty())
}

fn reference([a, b]: &[Vec<Value>; 2]) -> Vec<(i64, i64)> {
    let mut pairs = vec![];
    for (i, x) in a.iter().enumerate() {
        if !present(x) {
            continue;
        }
        for (j, y) in b.iter().enumerate() {
            let equal = match (x, y) {
                (Number(x), Number(y)) => x == y,
                (Text(x), Text(y)) => x == y,
                _ => false,
            };
            if equal {
                pairs.push((i as i64 + 1, j as i64 + 1));
            }
        }
    }
    pairs
}

fn check_rows(mut rows: Vec<Vec<Value>>, expected: &[Vec<Value>]) {
    rows.sort();
    assert!(
        rows == expected,
        "мультимножества различаются, получено {}, ожидалось {}",
        rows.len(),
        expected.len()
    );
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
    fn setup(&self) -> Session {
        let mut s = Instance::new(Database::new().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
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
        s
    }

    fn run(self, timed: bool) {
        let mut s = self.setup();
        let counts = self.keys.each_ref().map(Vec::len);
        let non_null = self
            .keys
            .each_ref()
            .map(|keys| keys.iter().filter(|k| present(k)).count());
        let mut pairs = reference(&self.keys);
        pairs.sort_unstable();
        let mut literal = self.expected;
        literal.sort_unstable();
        assert!(pairs == literal, "эталон расходится с ручным подсчётом");
        let ids: Vec<_> = pairs
            .iter()
            .map(|&(a, b)| vec![Number(a), Number(b)])
            .collect();
        // При нескольких совпадениях справа проекция создаёт одинаковые строки.
        let mut projected = vec![];
        if !timed {
            for &(a, b) in &pairs {
                projected.push(vec![
                    self.keys[1][b as usize - 1].clone(),
                    Number(a),
                    self.keys[0][a as usize - 1].clone(),
                ]);
            }
            projected.sort();
        }
        let mut statements = Vec::new();
        for (reverse, from) in ["a inner join b on b.k=a.k", "b join a on b.k=a.k"]
            .into_iter()
            .enumerate()
        {
            let sql = format!("select a.id,b.id from {from}");
            let id = s.prepare_additional(&sql).unwrap();
            statements.push((reverse, sql, id, &ids));
            if !timed {
                let sql = format!("select b.k,a.id,a.k from {from}");
                let id = s.prepare_additional(&sql).unwrap();
                let description = s.describe(id).unwrap();
                assert_eq!(description.columns, ["K", "ID", "K"]);
                let types = if self.text {
                    [
                        ColumnType::Varchar2(20),
                        ColumnType::Number,
                        ColumnType::Varchar2(8),
                    ]
                } else {
                    [ColumnType::Number; 3]
                };
                assert_eq!(description.column_types, types);
                statements.push((reverse, sql, id, &projected));
            }
        }
        for collected in 0..=2 {
            if collected > 0 {
                let table = ["a", "b"][collected - 1];
                s.collect_stats(&s.table(table).unwrap()).unwrap();
            }
            for &(reverse, ref sql, id, expected) in &statements {
                let order = [reverse, 1 - reverse];
                let stats = order.map(|i| i < collected);
                let sizes = order.map(|i| counts[i]);
                let valid = order.map(|i| non_null[i]);
                let ordinary = s.execute(id, &[]).unwrap();
                check_rows(fetch(&mut s, ordinary), expected);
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
                        let actual = fetch(&mut s, cursor);
                        let full = start.elapsed().as_nanos();
                        assert!(s.close_cursor(cursor));
                        check_rows(actual, expected);
                        let (join_node, d) = join(&report);
                        assert!(d.comparisons.is_some());
                        assert!(d.result_bytes.is_some());
                        let mut planned = d.clone();
                        planned.comparisons = None;
                        planned.sort_comparisons = None;
                        if d.method == JoinMethod::Merge {
                            assert_eq!(d.merge_bytes, Some(0));
                            assert_eq!(d.merge_ordered, [true; 2]);
                            assert_eq!(d.sort_comparisons, Some([0; 2]));
                        }
                        planned.result_bytes = None;
                        assert_eq!(join(&explain).1, &planned);
                        assert_eq!(d.input_rows, sizes);
                        assert_eq!(d.statistics, stats);
                        let j = if stats == [true; 2] {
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
                        let outer = [0, 1].map(|k| if stats[k] { valid[k] } else { sizes[k] });
                        assert_eq!(
                            d.nested_cost,
                            [0, 1].map(|k| base + sizes[k] + outer[k] * sizes[1 - k])
                        );
                        assert_eq!(
                            d.hash_cost,
                            [0, 1].map(|k| base + 3 * sizes[k] + 2 * sizes[1 - k])
                        );
                        // Обе стороны индексированы. При обычном лимите в этой
                        // матрице помещается хеш хотя бы одной стороны.
                        assert_eq!(d.merge_cost, base + 3 * (sizes[0] + sizes[1]));
                        assert!(d.hash_bytes.iter().flatten().any(|&b| b <= d.memory_limit));
                        assert_ne!(d.merge_policy, altora_core::MergePolicy::Eligible);
                        if method == Auto {
                            assert_eq!(d.reason, JoinReason::Cost);
                            let costs = [d.nested_cost, d.hash_cost].concat();
                            assert_eq!(
                                d.method,
                                METHODS[(0..4).min_by_key(|&k| costs[k]).unwrap()]
                            );
                            // Те же две таблицы используются в приёмке TCP и JDBC.
                            // На проводе нет указателя физического метода.
                            if !self.text && stats == [false; 2] && expected.len() == 7 {
                                match sizes {
                                    [5, 8] => assert_eq!(d.method, Hash(Left)),
                                    [8, 5] => assert_eq!(d.method, Hash(Right)),
                                    _ => {}
                                }
                            }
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
                        let reads = [0, 1].map(|k| {
                            if d.method == JoinMethod::Merge {
                                valid[k]
                            } else {
                                starts[k] * sizes[k]
                            }
                        });
                        for k in 0..2 {
                            let name = ["ALTORA.A", "ALTORA.B"][order[k]];
                            let scan = unique_node(&report, |op| {
                                if d.method == JoinMethod::Merge {
                                    matches!(op, Operation::IndexRange{table,column} if table==name && column=="K")
                                } else {
                                    matches!(op, Operation::TableScan(t) if t == name)
                                }
                            });
                            assert_eq!(scan.estimated_rows, sizes[k]);
                            assert_eq!(
                                scan.actual,
                                Some(Counters {
                                    starts: starts[k],
                                    rows: reads[k],
                                    reads: reads[k]
                                })
                            );
                        }
                        assert_eq!(
                            join_node.actual,
                            Some(Counters {
                                starts: 1,
                                rows: expected.len(),
                                reads: reads.iter().sum()
                            })
                        );
                        assert_eq!(join_node.estimated_rows, j);
                        let project = unique_node(&report, |op| matches!(op, Operation::Project));
                        assert_eq!(
                            project.actual,
                            Some(Counters {
                                starts: 1,
                                rows: expected.len(),
                                reads: expected.len()
                            })
                        );
                        assert_eq!(project.estimated_rows, j);
                        if timed && round == 0 {
                            println!(
                                "план {sizes:?} {stats:?} {method:?} {d:?} {starts:?} {reads:?}"
                            );
                        } else if timed {
                            samples[i].push((analyze, full));
                        }
                    }
                }
                if timed {
                    for (method, times) in METHODS.into_iter().zip(samples) {
                        let analyze = summary(times.iter().map(|t| t.0).collect());
                        let full = summary(times.iter().map(|t| t.1).collect());
                        println!("нс {sizes:?} {stats:?} {method:?} {analyze:?} {full:?}");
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
        [vec![], vec![]],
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

#[test]
fn extra_operations_do_not_hide_join() {
    let s = Case {
        keys: [vec![], vec![]],
        expected: vec![],
        text: false,
    }
    .setup();
    let mut plan = s
        .explain("select a.id,b.id from a join b on a.k=b.k")
        .unwrap();
    let expected = join(&plan).1.clone();
    plan.insert(
        0,
        PlanNode {
            operation: Operation::Sort,
            estimated_rows: 0,
            actual: None,
            access: None,
        },
    );
    assert_eq!(join(&plan).1, &expected);
}

#[test]
fn skewed_runs_cross_batch_boundaries() {
    // Более 256 одинаковых ключей и несколько порций FETCH по 17 строк.
    let mut a = vec![Number(7); 257];
    a.extend([Null, Number(-1), Number(9)]);
    let b = vec![Number(7), Number(9), Null, Number(7), Number(-2), Number(7)];
    let mut expected: Vec<_> = (1..=257).flat_map(|i| [(i, 1), (i, 4), (i, 6)]).collect();
    expected.push((260, 2));
    Case {
        keys: [a, b],
        expected,
        text: false,
    }
    .run(false);
}

#[path = "common/left_pairs.rs"]
mod left_pairs;

#[test]
fn left_reference_matches_explicit_positions_across_batches() {
    use left_pairs::pairs;
    let a = [Some(2), None, Some(1), Some(2), Some(3)];
    let b = [Some(2), None, Some(2), Some(3)];
    assert!(pairs(&[], &b).is_empty());
    assert!(pairs(&[], &[]).is_empty());
    assert!(pairs(&a, &[]) == [(0, None), (1, None), (2, None), (3, None), (4, None)]);
    let skew = vec![Some(2); 257];
    let expected: Vec<_> = (0..257)
        .flat_map(|i| [(i, Some(0)), (i, Some(2))])
        .collect();
    assert!(pairs(&skew, &b) == expected);
    let mut expected: Vec<_> = (0..257).map(|j| (0, Some(j))).collect();
    expected.extend([(1, None), (2, None)]);
    expected.extend((0..257).map(|j| (3, Some(j))));
    expected.push((4, None));
    assert!(pairs(&a, &skew) == expected);
}

#[path = "common/ordered_pairs.rs"]
mod ordered_pairs;

#[test]
fn ordered_reference_matches_manual_journal() {
    use ordered_pairs::{asc, desc, ordered, Kind, Pair};

    // Сроки в пределах одной минуты. ID не совпадают с порядком вставки.
    let due = [Some(32), Some(31), None, Some(31), Some(31), Some(30)];
    let id = [10, 40, 20, 30, 50, 60];
    let left = [Some(2), Some(1), Some(2), Some(9), None, Some(3)];
    let right = [Some(1), None, Some(2), Some(3)];
    let status = [Some("готов"), Some("черновик"), None, Some("принят")];
    let name = |j: Option<usize>| j.and_then(|n| status[n]);
    // Позиция справа отличает совпадение с пустым названием от отсутствия статуса.
    let project = |(i, j): Pair| (id[i], j, name(j));
    let by_due = |(i, _): Pair| (asc(due[i]), asc(Some(id[i])));
    let mut journal = [
        (60, Some(3), Some("принят")),
        (30, None, None),
        (40, Some(0), Some("готов")),
        (50, None, None),
        (10, Some(2), None),
        (20, Some(2), None),
    ];
    let expected = ordered(Kind::Left, &left, &right, by_due);
    assert!(expected.matches(&journal, project));
    let inner = [journal[0], journal[2], journal[4], journal[5]];
    assert!(ordered(Kind::Inner, &left, &right, by_due).matches(&inner, project));
    journal.swap(1, 2);
    assert!(!expected.matches(&journal, project));

    let by_name = ordered(Kind::Left, &left, &right, |(i, j)| {
        (desc(name(j)), asc(Some(id[i])))
    });
    assert!(by_name.matches(&[10, 20, 30, 50, 60, 40], |(i, _)| id[i]));
    let by_time = ordered(Kind::Left, &left, &right, |(i, _)| desc(due[i]));
    assert!(by_time.matches(&[20, 10, 50, 30, 40, 60], |(i, _)| id[i]));
}

#[test]
fn ordered_reference_handles_empty_inputs() {
    use ordered_pairs::{asc, ordered, Kind, Pair};

    let keys = [Some(2), None, Some(1)];
    let key = |(i, _): Pair| asc(keys[i]);
    let project = |pair: Pair| pair;
    for kind in [Kind::Inner, Kind::Left] {
        assert!(ordered(kind, &[], &keys, key).matches(&[], project));
    }
    assert!(ordered(Kind::Left, &[], &[], key).matches(&[], project));
    assert!(ordered(Kind::Inner, &[], &[], key).matches(&[], project));
    assert!(ordered(Kind::Inner, &keys, &[], key).matches(&[], project));
    let expected = ordered(Kind::Left, &keys, &[], key);
    assert!(expected.matches(&[(2, None), (0, None), (1, None)], project));
}

#[test]
fn ordered_reference_keeps_tied_multisets_across_batches() {
    use ordered_pairs::{asc, ordered, Kind, Pair};

    // Каждая группа пересекает границы порций по 17 и по 256 строк.
    let left = [Some(7), Some(7)];
    let right = [Some(7); 257];
    let due = [Some(5), Some(4)];
    let expected = ordered(Kind::Inner, &left, &right, |(i, _)| {
        (asc(due[i]), asc(left[i]))
    });
    let mut rows: Vec<_> = [1, 0]
        .into_iter()
        .flat_map(|i| (0..257).rev().map(move |j| (i, Some(j))))
        .collect();
    let project = |pair: Pair| pair;
    assert!(expected.matches(&rows, project));
    assert!(!expected.matches(&rows[1..], project));
    rows.swap(256, 257);
    assert!(!expected.matches(&rows, project));

    // При полном равенстве ключей допускаем произвольное чередование.
    // Проекция скрывает правую позицию, сохраняя кратность каждого ID.
    let tied = ordered(Kind::Left, &left, &right, |(i, j)| {
        (asc(left[i]), asc(j.and_then(|n| right[n])))
    });
    let mut ids = [1, 0].repeat(257);
    assert!(tied.matches(&ids, |(i, _)| i));
    ids[256] = 0;
    assert!(!tied.matches(&ids, |(i, _)| i));
}

#[test]
fn filtered_reference_distinguishes_missing_matches_and_null_names() {
    use ordered_pairs::{asc, filtered, Kind, Pair};

    let left = [Some(2), Some(1), None, Some(3), Some(9), Some(2)];
    let due = [Some(32), Some(31), Some(31), Some(30), Some(31), None];
    let id = [10, 40, 20, 60, 30, 50];
    let right = [Some(2), Some(1), None, Some(2), Some(3), Some(1)];
    let status = [
        None,
        Some("готов"),
        None,
        Some("принят"),
        None,
        Some("новый"),
    ];
    let by_due = |(i, _): Pair| (asc(due[i]), id[i]);
    let project = |(i, j): Pair| (id[i], j);
    let key = |(_, j): Pair| j.and_then(|n| right[n]);
    let name = |(_, j): Pair| j.and_then(|n| status[n]);

    // NULL в обоих ключах не даёт совпадения. У заявки 40 совпадения
    // есть, хотя проверку пустого названия не проходит ни одно из них.
    let missing = filtered(Kind::Left, &left, &right, |p| key(p).is_none(), by_due);
    assert!(missing.matches(&[(20, None), (30, None)], project));
    let unnamed = filtered(Kind::Left, &left, &right, |p| name(p).is_none(), by_due);
    let mut rows = [
        (60, Some(4)),
        (20, None),
        (30, None),
        (10, Some(0)),
        (50, Some(0)),
    ];
    assert!(unnamed.matches(&rows, project));
    rows.swap(1, 2);
    assert!(!unnamed.matches(&rows, project));

    let inner = filtered(Kind::Inner, &left, &right, |p| name(p).is_none(), by_due);
    assert!(inner.matches(&[(60, Some(4)), (10, Some(0)), (50, Some(0))], project));
    for kind in [Kind::Inner, Kind::Left] {
        let named = filtered(kind, &left, &right, |p| name(p).is_some(), by_due);
        assert!(named.matches(
            &[(40, Some(5)), (40, Some(1)), (10, Some(3)), (50, Some(3))],
            project
        ));
    }

    // Без сортировки и без проверяемого столбца в проекции.
    let matched = filtered(Kind::Left, &left, &right, |p| key(p).is_some(), |_| ());
    assert!(matched.matches(&[40, 10, 50, 60, 40, 50, 10], |(i, _)| id[i]));

    let undated = filtered(Kind::Left, &left, &right, |(i, _)| due[i].is_none(), by_due);
    assert!(undated.matches(&[(50, Some(0)), (50, Some(3))], project));
    let dated = filtered(Kind::Left, &left, &right, |(i, _)| due[i].is_some(), by_due);
    assert!(dated.matches(&[60, 20, 30, 40, 40, 10, 10], |(i, _)| id[i]));
}

#[test]
fn filtered_reference_handles_empty_inputs_and_rejected_groups() {
    use ordered_pairs::{filtered, Kind, Pair};

    let keys = [Some(1), Some(1)];
    let missing: fn(Pair) -> bool = |(_, j)| j.is_none();
    let present = |(_, j): Pair| j.is_some();
    let project = |pair: Pair| pair;
    let unordered = |_| ();
    for keep in [missing, present] {
        for right in [&keys[..], &[]] {
            for kind in [Kind::Left, Kind::Inner] {
                assert!(filtered(kind, &[], right, keep, unordered).matches(&[], project));
            }
        }
        assert!(filtered(Kind::Inner, &keys, &[], keep, unordered).matches(&[], project));
    }
    let padded = filtered(Kind::Left, &keys, &[], missing, unordered);
    assert!(padded.matches(&[(1, None), (0, None)], project));
    assert!(filtered(Kind::Left, &keys, &[], present, unordered).matches(&[], project));
    assert!(filtered(Kind::Left, &keys, &keys, missing, unordered).matches(&[], project));
}

#[test]
fn filtered_reference_preserves_duplicates_across_batches() {
    use ordered_pairs::{desc, filtered, Kind};

    // После отсева каждой второй строки у каждой заявки остаётся
    // 257 одинаковых проекций, включая повторы на границах 17 и 256.
    let left = [Some(7), Some(7)];
    let right = [Some(7); 514];
    let status = [Some("готов"), None].repeat(257);
    let expected = filtered(
        Kind::Left,
        &left,
        &right,
        |(_, j)| j.and_then(|n| status[n]).is_none(),
        |(i, _)| desc(Some(i)),
    );
    let positions: Vec<_> = [1, 0]
        .into_iter()
        .flat_map(|i| (1..514).step_by(2).map(move |j| (i, Some(j))))
        .collect();
    assert!(expected.matches(&positions, |pair| pair));

    let mut rows = vec![1; 257];
    rows.extend([0; 257]);
    assert!(expected.matches(&rows, |(i, _)| i));
    assert!(!expected.matches(&rows[1..], |(i, _)| i));
    rows.swap(256, 257);
    assert!(!expected.matches(&rows, |(i, _)| i));
}

#[path = "common/aggregate_pairs.rs"]
mod aggregate_pairs;

#[test]
fn aggregate_reference_handles_empty_inputs_and_rejected_matches() {
    use aggregate_pairs::{aggregate, Kind::*, Pair};

    let keys = [Some(1), Some(1)];
    let all = |_| true;
    let amount = |(i, _): Pair| [Some(125), None][i];
    for kind in [Inner, Left] {
        assert!(aggregate(kind, &[], &keys, all, amount) == (0, None));
    }
    assert!(aggregate(Left, &[], &[], all, amount) == (0, None));
    assert!(aggregate(Inner, &keys, &[], all, amount) == (0, None));
    assert!(aggregate(Left, &keys, &[], all, amount) == (2, Some(125)));

    // Все совпадения отсечены. Повторное дополнение дало бы две строки.
    let missing = |(_, j): Pair| j.is_none();
    for kind in [Inner, Left] {
        assert!(aggregate(kind, &keys, &keys, missing, amount) == (0, None));
    }
}

#[test]
fn aggregate_reference_repeats_both_sides_of_a_product() {
    use aggregate_pairs::{aggregate, Kind::*, Pair};

    // Две заявки с суммами в сотых и три статуса со сборами в тысячных.
    let a = [Some(7); 2];
    let b = [Some(7); 3];
    let amount = |(i, _): Pair| [Some(125), Some(-25)][i];
    let fee = |(_, j): Pair| j.and_then(|n| [Some(15), None, Some(23)][n]);
    for kind in [Inner, Left] {
        assert!(aggregate(kind, &a, &b, |_| true, amount) == (6, Some(300)));
        assert!(aggregate(kind, &a, &b, |_| true, fee) == (6, Some(76)));
    }
    assert!(aggregate(Left, &a, &b, |p| fee(p).is_some(), amount) == (4, Some(200)));
    assert!(aggregate(Left, &a, &b, |p| fee(p).is_none(), fee) == (2, None));
}

#[test]
fn aggregate_reference_distinguishes_missing_status_null_name_and_zero() {
    use aggregate_pairs::{aggregate, Kind::*, Pair};

    let a = [Some(1), Some(2), None, Some(3)];
    let b = [Some(2), None, Some(1)];
    let status = [None, Some("новый"), Some("готов")];
    let amount = |(i, _): Pair| [None, Some(-325), Some(125), Some(200)][i];
    let fee = |(_, j): Pair| j.and_then(|n| [Some(30), Some(50), None][n]);
    let missing = |(_, j): Pair| j.and_then(|n| b[n]).is_none();
    let unnamed = |(_, j): Pair| j.and_then(|n| status[n]).is_none();

    // У двух заявок нет совпадений, в том числе у заявки с пустым ключом.
    assert!(aggregate(Left, &a, &b, missing, amount) == (2, Some(325)));
    assert!(aggregate(Left, &a, &b, missing, fee) == (2, None));
    assert!(aggregate(Inner, &a, &b, unnamed, amount) == (1, Some(-325)));
    assert!(aggregate(Left, &a, &b, unnamed, amount) == (3, Some(0)));
    assert!(aggregate(Left, &a, &b, |p| amount(p).is_none(), amount) == (1, None));
    assert!(aggregate(Inner, &a, &b, |p| amount(p).is_some(), amount) == (1, Some(-325)));
}

#[path = "common/deadline_pairs.rs"]
mod deadline_pairs;

mod deadline_reference {
    use super::{
        deadline_pairs::{compare, expected, Calendar},
        ordered_pairs::{asc, Kind, Pair},
    };

    const BEFORE: Calendar = (2024, 2, 29, 23, 59, 59);
    const MIDNIGHT: Calendar = (2024, 3, 1, 0, 0, 0);
    const AFTER: Calendar = (2024, 3, 1, 0, 0, 1);

    #[test]
    fn midnight_includes_the_last_second_of_february_and_the_bound() {
        let ids = [Some(3), Some(1), Some(2)];
        let due = [Some(AFTER), Some(BEFORE), Some(MIDNIGHT)];
        let cents = [Some(500), Some(1025), Some(275)];
        let keep = |(i, j): Pair| j.is_none() && compare(due[i], "<=", Some(MIDNIGHT));
        let (list, summary) = expected(
            Kind::Left,
            &ids,
            &[],
            keep,
            |(i, _)| (asc(due[i]), ids[i]),
            |(i, _)| cents[i],
        );
        let rows = [
            (Some(1), Some(1025), Some(BEFORE)),
            (Some(2), Some(275), Some(MIDNIGHT)),
        ];
        assert!(list.matches(&rows, |(i, _)| (ids[i], cents[i], due[i])));
        assert!(summary == (2, Some(1300)));
    }

    #[test]
    fn tied_deadlines_distinguish_a_missing_status_from_a_null_name() {
        let ids = [Some(4), Some(2), Some(3), Some(1)];
        let due = [Some(MIDNIGHT), None, Some(BEFORE), Some(MIDNIGHT)];
        let cents = [Some(20), Some(30), Some(40), Some(50)];
        let keys = [Some(3), None];
        let names = [None, Some("ok")];
        let by_due = |(i, _): Pair| (asc(due[i]), ids[i]);
        let amount = |(i, _): Pair| cents[i];
        let in_time = |i: usize| compare(due[i], "<=", Some(MIDNIGHT));
        let missing = |(i, j): Pair| in_time(i) && j.and_then(|n| keys[n]).is_none();
        let unnamed = |(i, j): Pair| in_time(i) && j.and_then(|n| names[n]).is_none();
        let (list, summary) = expected(Kind::Left, &ids, &keys, missing, by_due, amount);
        assert!(list.matches(&[(3, None), (0, None)], |pair| pair));
        assert!(summary == (2, Some(70)));
        let (list, summary) = expected(Kind::Left, &ids, &keys, unnamed, by_due, amount);
        assert!(list.matches(&[(2, Some(0)), (3, None), (0, None)], |pair| pair));
        assert!(summary == (3, Some(110)));
    }

    #[test]
    fn repeated_matches_are_filtered_after_joining() {
        let left = [Some(7); 2];
        let right = [Some(7); 3];
        let due = [Some(BEFORE), Some(MIDNIGHT)];
        let amount = |(i, _): Pair| [Some(125), Some(-25)][i];
        let by_due = |(i, _): Pair| asc(due[i]);
        let in_time = |(i, _): Pair| compare(due[i], "<=", Some(MIDNIGHT));
        for kind in [Kind::Inner, Kind::Left] {
            let (list, summary) = expected(kind, &left, &right, in_time, by_due, amount);
            assert!(list.matches(&[0, 0, 0, 1, 1, 1], |(i, _)| i));
            assert!(summary == (6, Some(300)));
        }
        // При повторном дополнении после отсева обе заявки попали бы в список.
        let missing = |p: Pair| p.1.is_none() && in_time(p);
        let (list, summary) = expected(Kind::Left, &left, &right, missing, by_due, amount);
        assert!(list.matches(&[], |pair| pair));
        assert!(summary == (0, None));
    }

    #[test]
    fn right_date_excludes_absent_rows_and_null_operands_for_every_operator() {
        let left = [Some(7), Some(7), Some(8)];
        let right = [Some(7); 3];
        let dates = [Some(BEFORE), Some(MIDNIGHT), Some(AFTER)];
        let amount = |(i, _): Pair| [Some(125), Some(-25), Some(50)][i];
        for (op, positions) in [
            ("=", &[1][..]),
            ("<>", &[0, 2]),
            ("!=", &[0, 2]),
            ("<", &[0]),
            ("<=", &[0, 1]),
            (">", &[2]),
            (">=", &[1, 2]),
        ] {
            let keep = |(_, j): Pair| compare(j.and_then(|n| dates[n]), op, Some(MIDNIGHT));
            let (list, summary) = expected(Kind::Left, &left, &right, keep, |_| (), amount);
            let pairs: Vec<_> = (0..2)
                .flat_map(|i| positions.iter().map(move |&j| (i, Some(j))))
                .collect();
            assert!(list.matches(&pairs, |pair| pair));
            assert!(summary == (pairs.len() as i64, Some(100 * positions.len() as i128)));

            let null_bound = |(_, j): Pair| compare(j.and_then(|n| dates[n]), op, None);
            let (list, summary) = expected(Kind::Left, &left, &right, null_bound, |_| (), amount);
            assert!(list.matches(&[], |pair| pair));
            assert!(summary == (0, None));
        }
    }
}

#[path = "common/group_pairs.rs"]
mod group_pairs;

mod group_reference {
    use super::{
        deadline_pairs::{compare, expected, Calendar},
        group_pairs::{groups, Group},
        left_pairs::Key,
        ordered_pairs::{Kind, Pair},
    };

    const BEFORE: Calendar = (2024, 2, 29, 23, 59, 59);
    const DEADLINE: Calendar = (2024, 3, 1, 0, 0, 0);
    const AFTER: Calendar = (2024, 3, 1, 0, 0, 1);

    #[track_caller]
    fn check<'a>(
        kind: Kind,
        (left, right): (&[Key], &[Key]),
        keep: impl Fn(Pair) -> bool,
        key: impl Fn(Pair) -> Option<&'a str>,
        cents: impl Fn(Pair) -> Option<i128>,
        positions: &[Pair],
        manual: &[Group<'_>],
    ) {
        let mut actual = groups(&kind, left, right, &keep, key, &cents);
        let (list, summary) = expected(kind, left, right, keep, |_| (), cents);
        assert!(list.matches(positions, |pair| pair));

        let mut rows = manual.to_vec();
        rows.sort_unstable();
        actual.sort_unstable();
        assert!(actual == rows);

        let count = actual.iter().map(|row| row.1).sum::<i64>();
        let sum = actual.iter().filter_map(|row| row.2).reduce(|a, b| a + b);
        assert!((count, sum) == summary);
    }

    fn frequent(mut rows: Vec<Group<'_>>, minimum: i64) -> Vec<Group<'_>> {
        rows.retain(|&(_, hits, _)| hits >= minimum);
        rows.sort_unstable_by_key(|&(name, hits, _)| {
            (
                std::cmp::Reverse(hits),
                name.is_none(),
                name.map(str::as_bytes),
            )
        });
        rows
    }

    #[test]
    fn repeated_statuses_keep_every_pair_up_to_the_deadline() {
        let left = [Some(7); 2];
        let right = [Some(7); 3];
        let due = [Some(BEFORE), Some(DEADLINE)];
        let amount = [Some(1025), Some(275)];
        let names = ["принято", "принято", "отказ"];
        let in_time = |(i, _): Pair| compare(due[i], "<=", Some(DEADLINE));
        let status = |(_, j): Pair| j.map(|n| names[n]);
        let cents = |(i, _): Pair| amount[i];
        let ranked = [
            (Some("принято"), 4, Some(2600)),
            (Some("отказ"), 2, Some(1300)),
        ];
        for kind in [Kind::Inner, Kind::Left] {
            let rows = groups(&kind, &left, &right, in_time, status, cents);
            assert!(frequent(rows.clone(), 2) == ranked);
            for minimum in [3, 4] {
                assert!(frequent(rows.clone(), minimum) == ranked[..1]);
            }
            assert!(frequent(rows, 5).is_empty());

            check(
                kind,
                (&left, &right),
                in_time,
                status,
                cents,
                &[
                    (0, Some(0)),
                    (0, Some(1)),
                    (0, Some(2)),
                    (1, Some(0)),
                    (1, Some(1)),
                    (1, Some(2)),
                ],
                &ranked,
            );
        }

        // После отсева всех совпадений LEFT не дополняет заявки повторно.
        check(
            Kind::Left,
            (&left, &right),
            |p| in_time(p) && p.1.is_none(),
            status,
            cents,
            &[],
            &[],
        );
    }

    #[test]
    fn zero_threshold_keeps_only_pairs_due_by_the_chosen_second() {
        let due = [Some(DEADLINE), Some(AFTER)];
        let by = |deadline| {
            let rows = groups(
                &Kind::Left,
                &[Some(7); 2],
                &[Some(7)],
                |(i, _)| compare(due[i], "<=", Some(deadline)),
                |_| Some("новый"),
                |(i, _)| Some([125, 25][i]),
            );
            frequent(rows, 0)
        };
        assert!(by(BEFORE).is_empty());
        assert!(by(DEADLINE) == [(Some("новый"), 1, Some(125))]);
        assert!(by(AFTER) == [(Some("новый"), 2, Some(150))]);
    }

    #[test]
    fn equal_counts_use_utf8_order_then_the_shared_null_group() {
        let left = [Some(1), Some(2), Some(3), Some(4)];
        let right = [Some(2), Some(3), Some(3), Some(4), Some(4)];
        let names = [None, Some("ёж"), Some("ёж"), Some("яма"), Some("яма")];
        let amount = [Some(25), Some(-25), None, Some(150)];
        let rows = groups(
            &Kind::Left,
            &left,
            &right,
            |_| true,
            |(_, j)| j.and_then(|n| names[n]),
            |(i, _)| amount[i],
        );
        let ranked = [
            (Some("яма"), 2, Some(300)),
            (Some("ёж"), 2, None),
            (None, 2, Some(0)),
        ];
        assert!(frequent(rows, 2) == ranked);
    }

    #[test]
    fn missing_matches_and_unnamed_statuses_share_one_null_group() {
        let left = [Some(1), Some(2), Some(3), Some(4), Some(5), Some(6)];
        let right = [Some(2), Some(3), Some(4), Some(5), Some(6)];
        let names = [
            None,
            Some(""),
            Some("новый"),
            Some("позже"),
            Some("без даты"),
        ];
        let due = [
            Some(BEFORE),
            Some(DEADLINE),
            Some(DEADLINE),
            Some(BEFORE),
            Some(AFTER),
            None,
        ];
        let amount = [Some(100), Some(-125), Some(25), None, Some(500), Some(30)];
        let status = |(_, j): Pair| j.and_then(|n| names[n]);
        let cents = |(i, _): Pair| amount[i];
        let in_time = |(i, _): Pair| compare(due[i], "<=", Some(DEADLINE));
        let missing = |(_, j): Pair| j.and_then(|n| right[n]).is_none();
        let unnamed = |p| status(p).is_none_or(str::is_empty);
        let verify =
            |kind, predicate: &dyn Fn(Pair) -> bool, positions: &[Pair], rows: &[Group<'_>]| {
                check(
                    kind,
                    (&left, &right),
                    |p| in_time(p) && predicate(p),
                    status,
                    cents,
                    positions,
                    rows,
                );
            };
        verify(Kind::Left, &missing, &[(0, None)], &[(None, 1, Some(100))]);
        verify(
            Kind::Inner,
            &unnamed,
            &[(1, Some(0)), (2, Some(1))],
            &[(None, 2, Some(-100))],
        );
        verify(
            Kind::Left,
            &unnamed,
            &[(0, None), (1, Some(0)), (2, Some(1))],
            &[(None, 3, Some(0))],
        );
        verify(
            Kind::Left,
            &|_| true,
            &[(0, None), (1, Some(0)), (2, Some(1)), (3, Some(2))],
            &[(Some("новый"), 1, None), (None, 3, Some(0))],
        );
    }

    #[test]
    fn left_keys_preserve_case_and_right_sums_ignore_nulls() {
        let left = [Some(1), Some(2), Some(3)];
        let right = [Some(1), Some(1), Some(2)];
        let names = ["А", "а", "А "];
        let fees = [None, Some(25), Some(-25)];
        check(
            Kind::Left,
            (&left, &right),
            |_| true,
            |(i, _)| Some(names[i]),
            |(_, j)| j.and_then(|n| fees[n]),
            &[(0, Some(0)), (0, Some(1)), (1, Some(2)), (2, None)],
            &[
                (Some("А"), 2, Some(25)),
                (Some("А "), 1, None),
                (Some("а"), 1, Some(-25)),
            ],
        );
    }
}
