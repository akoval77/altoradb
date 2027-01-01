//! ALT-176. ALTORA_JOIN_MEASURE=1 cargo test --release --locked --test join_measure -- --nocapture --test-threads=1
//! Без переменной — только проверка на малых входах. Время в нс от начала
//! ANALYZE до курсора и до пустой порции FETCH включительно (min,median,max).
//! Стороны и парные счётчики в порядке FROM. work_bytes — бюджетируемые
//! массивы метода, отдельно от снимков и логического резерва result_bytes.
use altora_core::{
    Database, Instance, JoinMethod,
    JoinMethod::{Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Operation, PlanNode, Session, StatementId, Value,
    Value::{Null, Number, Text},
};
use std::time::Instant;

const METHODS: [JoinMethod; 6] = [
    NestedLoops(Left),
    NestedLoops(Right),
    Hash(Left),
    Hash(Right),
    Merge,
    Auto,
];

#[derive(Clone, Copy)]
enum Shape {
    Unique,
    Duplicates,
    Skew,
}

struct Case {
    name: &'static str,
    sizes: [usize; 2],
    text: bool,
    shape: Shape,
}

impl Case {
    // Перестановки для степеней двойки. Порядок вставки отличен от порядка ключа.
    fn keys(&self, side: usize) -> Vec<Option<i64>> {
        let n = self.sizes[side];
        assert!(n.is_power_of_two());
        (0..n)
            .map(|i| {
                let k = (i * [773, 479][side] + 13 * side) % n;
                match self.shape {
                    Shape::Unique => Some(k as i64),
                    _ if k % 19 == 18 => None,
                    Shape::Duplicates => Some((k % (n / 8)) as i64),
                    Shape::Skew if k < n / [4, 64][side] => Some(-1),
                    Shape::Skew => Some(k as i64),
                }
            })
            .collect()
    }

    fn setup(&self, ordered: [bool; 2], keys: &[Vec<Option<i64>>; 2]) -> Session {
        let mut s = Instance::new(Database::new().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        let ty = if self.text { "varchar2(32)" } else { "number" };
        for (i, name) in ["a", "b"].into_iter().enumerate() {
            // Первый столбец после PK получает индекс. Ширина таблицы неизменна.
            let (columns, params) = if ordered[i] {
                (format!("k {ty}, pad number"), ":k,null")
            } else {
                (format!("pad number, k {ty}"), "null,:k")
            };
            s.execute_ddl(&format!(
                "create table {name}(id number primary key, {columns})"
            ))
            .unwrap();
            let insert = format!("insert into {name} values(:id,{params})");
            for (pos, key) in keys[i].iter().enumerate() {
                let value = match key {
                    None => Null,
                    Some(x) if self.text => Text(format!("ключ-{x:08}")),
                    Some(x) => Number(*x),
                };
                s.execute_insert(&insert, &[Number(pos as i64), value])
                    .unwrap();
            }
        }
        s
    }

    fn run(&self, measure: bool) {
        let keys = [0, 1].map(|i| self.keys(i));
        // Эталон работает с исходными числами до кодирования в типы ядра.
        // Текстовое представление взаимно однозначно. Пары уже в порядке id.
        let mut expected = Vec::new();
        for (i, x) in keys[0].iter().enumerate() {
            if x.is_some() {
                for (j, y) in keys[1].iter().enumerate() {
                    if x == y {
                        expected.push([Number(i as i64), Number(j as i64)]);
                    }
                }
            }
        }
        for ordered in [[true, true], [true, false], [false, true], [false, false]] {
            let mut s = self.setup(ordered, &keys);
            let id = s
                .prepare("select a.id,b.id from a join b on a.k=b.k")
                .unwrap();
            let mut stats = [false; 2];
            let run = |s: &mut Session, stats, limit| {
                let series = Series {
                    case: self,
                    ordered,
                    stats,
                    limit,
                    expected: &expected,
                };
                series.compare(s, id, measure);
            };
            // На одних и тех же данных изолируем влияние статистики от порядка.
            let regular = JoinOptions::default().memory_limit;
            if ordered == [true; 2] {
                run(&mut s, stats, regular);
            }
            for (i, name) in ["a", "b"].into_iter().enumerate() {
                if ordered[i] {
                    s.collect_stats(&s.table(name).unwrap()).unwrap();
                    stats[i] = true;
                    if stats == [true, false] && ordered[1] {
                        run(&mut s, stats, regular);
                    }
                }
            }
            run(&mut s, stats, regular);
            // Ровно место для сортировки при запрете обоих хешей.
            let sort_bytes = [0, 1]
                .into_iter()
                .filter(|&i| !ordered[i])
                .map(|i| self.sizes[i] * size_of::<usize>())
                .sum::<usize>();
            if sort_bytes < 2 * self.sizes[0].min(self.sizes[1]) * size_of::<usize>() {
                run(&mut s, stats, sort_bytes);
            }
        }
    }
}

struct Series<'a> {
    case: &'a Case,
    ordered: [bool; 2],
    stats: [bool; 2],
    limit: usize,
    expected: &'a [[Value; 2]],
}

impl Series<'_> {
    fn compare(&self, s: &mut Session, id: StatementId, measure: bool) {
        let mut samples = METHODS.map(|_| Vec::new());
        let mut plans = METHODS.map(|_| None);
        // Нулевой проход проверяет и прогревает все пути. В измерениях
        // каждый метод ровно один раз оказывается на каждой позиции.
        for round in 0..=if measure { METHODS.len() } else { 0 } {
            for offset in 0..METHODS.len() {
                let i = (round + offset) % METHODS.len();
                let method = METHODS[i];
                let opts = JoinOptions {
                    method,
                    memory_limit: self.limit,
                };
                let denied = matches!(method, Hash(side)
                    if 2 * self.case.sizes[usize::from(side == Right)] * size_of::<usize>() > self.limit);
                if denied {
                    if round == 0 {
                        let error = s.analyze_with_join(id, &[], opts).unwrap_err();
                        assert_eq!(error.code(), "JOIN_MEMORY_LIMIT");
                        assert!(s.current_cursor(id).is_none());
                        if measure {
                            println!("{} actual=none status={}", self.label(method), error.code());
                        }
                    }
                    continue;
                }

                let mut rows = Vec::with_capacity(self.expected.len());
                let start = (round > 0).then(Instant::now);
                let (cursor, plan) = s.analyze_with_join(id, &[], opts).unwrap();
                let cursor_ns = start.map(|t| t.elapsed().as_nanos());
                loop {
                    let batch = s.fetch(cursor, 256).unwrap();
                    if batch.is_empty() {
                        break;
                    }
                    rows.extend(batch);
                }
                let full_ns = start.map(|t| t.elapsed().as_nanos());
                assert!(s.close_cursor(cursor));
                rows.sort_unstable();
                assert!(
                    rows == self.expected,
                    "{} multiset mismatch",
                    self.label(method)
                );
                if round == 0 {
                    plans[i] = Some(plan);
                } else {
                    assert_eq!(plans[i].as_ref(), Some(&plan));
                    samples[i].push([cursor_ns.unwrap(), full_ns.unwrap()]);
                }
            }
        }
        for (i, method) in METHODS.into_iter().enumerate() {
            if let Some(plan) = &plans[i] {
                let metrics = self.metrics(plan, method);
                if measure {
                    println!(
                        "{} status=ok {} samples={} cursor_ns={} full_ns={}",
                        self.label(method),
                        metrics,
                        samples[i].len(),
                        summary(&samples[i], 0),
                        summary(&samples[i], 1)
                    );
                }
            }
        }
    }

    fn label(&self, method: JoinMethod) -> String {
        let [a, b] = self.case.sizes;
        let [l, r] = self.ordered.map(u8::from);
        let [x, y] = self.stats.map(u8::from);
        format!(
            "JOIN_MEASURE scenario={} sizes={a},{b} ordered={l},{r} stats={x},{y} limit_bytes={} method={method:?}",
            self.case.name, self.limit
        )
    }

    fn metrics(&self, plan: &[PlanNode], requested: JoinMethod) -> String {
        let mut joins = plan.iter().filter_map(|n| match &n.operation {
            Operation::Join(d) => Some((d, n.actual.unwrap())),
            _ => None,
        });
        let (d, counts) = joins.next().unwrap();
        assert!(joins.next().is_none());
        assert_eq!(d.input_rows, self.case.sizes);
        assert_eq!(d.merge_ordered, self.ordered);
        assert_eq!(d.statistics, self.stats);
        assert_eq!(counts.rows, self.expected.len());
        if requested != Auto {
            assert_eq!(d.method, requested);
        }
        let work = match d.method {
            NestedLoops(_) => 0,
            Hash(side) => d.hash_bytes[usize::from(side == Right)].unwrap(),
            Merge => d.merge_bytes.unwrap(),
            Auto => panic!("missing physical method"),
        };
        assert!(work <= self.limit);
        let sorts = plan
            .iter()
            .filter(|n| n.operation == Operation::Sort)
            .count();
        let expected_sorts = self
            .ordered
            .iter()
            .filter(|&&x| !x && d.method == Merge)
            .count();
        assert_eq!(sorts, expected_sorts);
        assert_eq!(d.sort_comparisons.is_some(), d.method == Merge);
        let [a, b] = d.sort_comparisons.unwrap_or_default();
        let [left, right] = ["ALTORA.A", "ALTORA.B"].map(|name| {
            plan.iter()
                .find_map(|node| match &node.operation {
                    Operation::TableScan(table) | Operation::IndexRange { table, .. }
                        if table == name =>
                    {
                        node.actual
                    }
                    _ => None,
                })
                .unwrap()
        });
        assert_eq!(counts.reads, left.reads + right.reads);
        format!(
            "actual={:?} reason={:?} sorts={sorts} sort_cmp={a},{b} join_cmp={} reads={} scan_reads={},{} starts={},{} work_bytes={work} result_bytes={} estimate={} output={}",
            d.method, d.reason, d.comparisons.unwrap(), counts.reads, left.reads, right.reads, left.starts, right.starts, d.result_bytes.unwrap(), d.estimated_rows, counts.rows
        )
    }
}

fn summary(samples: &[[u128; 2]], field: usize) -> String {
    let mut times: Vec<_> = samples.iter().map(|t| t[field]).collect();
    times.sort_unstable();
    let mid = times.len() / 2;
    let median = (times[mid - 1] + times[mid]) / 2;
    format!("{},{median},{}", times[0], times.last().unwrap())
}

#[test]
fn join_measure() {
    use Shape::*;
    let measure = std::env::var("ALTORA_JOIN_MEASURE").as_deref() == Ok("1");
    if measure {
        println!(); // Отделяем первую запись от префикса libtest.
    }
    let run = |name, sizes, text, shape| {
        Case {
            name,
            sizes,
            text,
            shape,
        }
        .run(measure)
    };
    run("small", [16, 16], false, Unique);
    if measure {
        run("number", [1024, 1024], false, Unique);
        run("text", [1024, 1024], true, Unique);
        run("duplicates", [1024, 1024], false, Duplicates);
        run("skew_text", [2048, 1024], true, Skew);
        run("small_left", [64, 8192], false, Unique);
        run("small_right", [8192, 64], false, Unique);
        run("singleton", [1, 8192], false, Unique);
    } else {
        run("skew_text", [64, 64], true, Skew);
        run("duplicates", [32, 32], false, Duplicates);
    }
}
