//! Снимки закрепляются вместе. Все методы передают совпавшие версии общему курсору.
mod merge;
#[cfg(test)]
mod outer_tests;
use super::{reserve_projection, BATCH};
use crate::{
    cost::join::MEMORY_LIMIT, rows::PinnedRow, table_catalog::ReadView, Checkpoint, Counters,
    Error, Execution, JoinDecision, JoinMethod, JoinOptions, JoinReason, Operation, PlanNode,
    RowSnapshot, Session, Table, Value,
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

type Projection = (usize, usize);
// Отсутствие правой версии отличается от совпадения со строкой,
// содержащей NULL в одном или нескольких столбцах.
struct Pair {
    left: PinnedRow,
    right: Option<PinnedRow>,
}

impl Pair {
    fn cell(&self, view: ReadView, (side, col): Projection) -> &Value {
        if side == 0 {
            &self.left.values_at(view)[col]
        } else {
            self.right
                .as_ref()
                .map_or(&Value::Null, |row| &row.values_at(view)[col])
        }
    }
}

pub(crate) struct JoinPlan {
    pub tables: [Arc<Table>; 2],
    pub keys: [usize; 2],
    pub result: crate::result::ResultColumns,
    pub projection: Vec<Projection>,
}

impl JoinPlan {
    pub(crate) fn explain(
        &self,
        session: &Session,
        options: JoinOptions,
    ) -> Result<Vec<PlanNode>, Error> {
        session
            .tables()
            .read_pair(session, &self.tables, |rows, _| {
                let decision =
                    JoinDecision::choose(rows, self.keys, options, &Execution::default())?;
                Ok(PhysicalJoin::new(self, decision).report())
            })
    }

    pub(crate) fn read(
        &self,
        session: &Session,
        values: &[i64],
        options: JoinOptions,
        execution: &Execution<'_>,
    ) -> Result<(PhysicalJoin<'_>, [RowSnapshot; 2]), Error> {
        session
            .tables()
            .read_pair(session, &self.tables, |rows, view| {
                if !values.is_empty() {
                    return Err(Error("BIND_COUNT"));
                }
                let decision = JoinDecision::choose(rows, self.keys, options, execution)?;
                // Оба источника закрепляются под одной блокировкой. Индекс
                // пропускает NULL, которые не участвуют в соединении по равенству.
                let pin = |i: usize| {
                    let table = &self.tables[i];
                    if decision.method == JoinMethod::Merge && decision.merge_ordered[i] {
                        use std::ops::Bound::Unbounded;
                        rows[i].pin_range(
                            table,
                            view,
                            self.keys[i],
                            (Unbounded, Unbounded),
                            execution,
                        )
                    } else {
                        rows[i].pin_all(table.id, view, execution)
                    }
                };
                let a = pin(0)?;
                execution.check_flag(Checkpoint::Pin)?;
                let b = pin(1)?;
                Ok((PhysicalJoin::new(self, decision), [a, b]))
            })
    }
}

pub(crate) struct JoinCursor {
    view: ReadView,
    pairs: Vec<Pair>,
    projection: Box<[Projection]>,
    offset: usize,
}

impl JoinCursor {
    fn new(view: ReadView, projection: &[Projection]) -> Self {
        Self {
            view,
            projection: projection.into(),
            pairs: Vec::new(),
            offset: 0,
        }
    }

    fn append(
        &mut self,
        left: &PinnedRow,
        right: Option<&PinnedRow>,
        remaining: &mut usize,
    ) -> Result<(), Error> {
        let pair = Pair {
            left: left.clone(),
            right: right.cloned(),
        };
        reserve_projection(
            remaining,
            self.projection.iter().map(|&p| pair.cell(self.view, p)),
        )?;
        self.pairs.push(pair);
        Ok(())
    }

    pub(crate) fn width(&self) -> usize {
        self.projection.len()
    }

    pub(crate) fn fetch(&mut self, limit: usize) -> Result<Vec<Vec<Value>>, Error> {
        crate::check_fetch_limit(limit)?;
        let end = (self.offset + limit).min(self.pairs.len());
        let rows = self.pairs[self.offset..end]
            .iter()
            .map(|pair| {
                self.projection
                    .iter()
                    .map(|&p| pair.cell(self.view, p).clone())
                    .collect()
            })
            .collect();
        self.offset = end;
        Ok(rows)
    }
}

pub(crate) struct PhysicalJoin<'a> {
    query: &'a JoinPlan,
    decision: JoinDecision,
    scans: [Counters; 2],
    matches: usize,
}

impl<'a> PhysicalJoin<'a> {
    fn new(query: &'a JoinPlan, decision: JoinDecision) -> Self {
        Self {
            query,
            decision,
            scans: Default::default(),
            matches: 0,
        }
    }

    pub(crate) fn report(self) -> Vec<PlanNode> {
        let analyzed = self.decision.result_bytes.is_some();
        let node = |operation, estimated_rows, counters| PlanNode {
            operation,
            estimated_rows,
            actual: analyzed.then_some(counters),
            access: None,
        };
        let scans = [0, 1].map(|i| {
            let table = &self.query.tables[i];
            node(
                if self.decision.method == JoinMethod::Merge && self.decision.merge_ordered[i] {
                    Operation::IndexRange {
                        table: format!("{}.{}", table.schema, table.name),
                        column: table.columns[self.query.keys[i]].name.clone(),
                    }
                } else {
                    Operation::TableScan(format!("{}.{}", table.schema, table.name))
                },
                self.decision.input_rows[i],
                self.scans[i],
            )
        });
        let mut report = Vec::new();
        for (i, scan) in scans.into_iter().enumerate() {
            report.push(scan);
            if self.decision.method == JoinMethod::Merge && !self.decision.merge_ordered[i] {
                report.push(node(
                    Operation::Sort,
                    self.decision.input_rows[i],
                    self.scans[i],
                ));
            }
        }
        let estimate = self.decision.estimated_rows;
        let project = Counters {
            starts: 1,
            rows: self.matches,
            reads: self.matches,
        };
        let join = Counters {
            reads: self.scans[0].reads.saturating_add(self.scans[1].reads),
            ..project
        };
        report.push(node(
            Operation::Join(Box::new(self.decision)),
            estimate,
            join,
        ));
        report.push(node(Operation::Project, estimate, project));
        report
    }

    pub(crate) fn execute(
        &mut self,
        snapshots: [RowSnapshot; 2],
        budget: usize,
        execution: &Execution<'_>,
    ) -> Result<(JoinCursor, usize), Error> {
        execution.check(Checkpoint::Scan)?;
        let mut run = Run {
            keys: self.query.keys,
            snapshots: &snapshots,
            scans: &mut self.scans,
            comparisons: 0,
            remaining: budget,
            cursor: JoinCursor::new(snapshots[0].view, &self.query.projection),
            execution,
            steps: 0,
        };
        if self.decision.method == JoinMethod::Merge {
            self.decision.sort_comparisons = Some(run.merge(self.decision.merge_ordered)?);
        }
        if let JoinMethod::Hash(side) = self.decision.method {
            let count = snapshots[side.index()].rows.len();
            // Оба массива в одном блоке. Размер уже проверен в choose.
            let mut links = Vec::new();
            if links.try_reserve_exact(2 * count).is_ok() {
                run.hash(side.index(), &mut links)?;
            } else if self.decision.reason == JoinReason::Forced {
                return Err(MEMORY_LIMIT);
            } else {
                self.decision.choose_nested();
                self.decision.reason = JoinReason::AllocationFailed;
            }
        }
        if let JoinMethod::NestedLoops(side) = self.decision.method {
            run.nested(side.index())?;
        }
        let bytes = budget - run.remaining;
        self.matches = run.cursor.pairs.len();
        self.decision.comparisons = Some(run.comparisons);
        self.decision.result_bytes = Some(bytes);
        Ok((run.cursor, bytes))
    }
}

struct Run<'a> {
    keys: [usize; 2],
    snapshots: &'a [RowSnapshot; 2],
    scans: &'a mut [Counters; 2],
    comparisons: usize,
    remaining: usize,
    cursor: JoinCursor,
    execution: &'a Execution<'a>,
    steps: usize,
}

impl Run<'_> {
    fn step(&mut self) -> Result<(), Error> {
        self.steps += 1;
        if self.steps == BATCH {
            self.steps = 0;
            self.execution.check(Checkpoint::Scan)?;
        }
        Ok(())
    }

    fn read(&mut self, side: usize) -> Result<(), Error> {
        self.step()?;
        let scan = &mut self.scans[side];
        scan.reads = scan.reads.saturating_add(1);
        scan.rows = scan.reads;
        Ok(())
    }

    fn emit(&mut self, first: usize, a: &PinnedRow, b: &PinnedRow) -> Result<(), Error> {
        self.step()?;
        let (left, right) = if first == 0 { (a, b) } else { (b, a) };
        self.cursor.append(left, Some(right), &mut self.remaining)
    }

    fn nested(&mut self, outer: usize) -> Result<(), Error> {
        let inner = 1 - outer;
        self.scans[outer].starts = 1;
        for row in &self.snapshots[outer].rows {
            self.read(outer)?;
            let key = &row.as_ref()[self.keys[outer]];
            if *key == Value::Null {
                continue;
            }
            self.scans[inner].starts += 1;
            for candidate in &self.snapshots[inner].rows {
                self.read(inner)?;
                self.comparisons = self.comparisons.saturating_add(1);
                if key == &candidate.as_ref()[self.keys[inner]] {
                    self.emit(outer, row, candidate)?;
                }
            }
        }
        Ok(())
    }

    fn hash(&mut self, build: usize, links: &mut Vec<usize>) -> Result<(), Error> {
        let probe = 1 - build;
        let rows = &self.snapshots[build].rows;
        let end = rows.len();
        for _ in 0..2 * end {
            self.step()?;
            links.push(end);
        }
        let (heads, next) = links.split_at_mut(end);
        let bucket = |key: &Value| {
            let mut hash = DefaultHasher::new();
            key.hash(&mut hash);
            hash.finish() as usize % end
        };
        self.scans[build].starts = 1;
        for (index, row) in rows.iter().enumerate() {
            self.read(build)?;
            let key = &row.as_ref()[self.keys[build]];
            if *key != Value::Null {
                next[index] = std::mem::replace(&mut heads[bucket(key)], index);
            }
        }
        self.scans[probe].starts = 1;
        for row in &self.snapshots[probe].rows {
            self.read(probe)?;
            let key = &row.as_ref()[self.keys[probe]];
            if end == 0 || *key == Value::Null {
                continue;
            }
            let mut index = heads[bucket(key)];
            while index != end {
                self.step()?;
                self.comparisons = self.comparisons.saturating_add(1);
                if key == &rows[index].as_ref()[self.keys[build]] {
                    self.emit(build, &rows[index], row)?;
                }
                index = next[index];
            }
        }
        Ok(())
    }
}
