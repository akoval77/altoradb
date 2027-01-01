//! Снимки закрепляются вместе. Методы соединения используют общий отбор и вывод пар.
#[cfg(test)]
mod exists_tests;
mod groups;
mod merge;
mod order;
#[cfg(test)]
mod outer_tests;
use super::{
    aggregate::Accumulator, reserve_projection, Aggregate, ResultCursor, TypedCursor, BATCH,
};
use crate::{
    cost::join::MEMORY_LIMIT, rows::PinnedRow, table_catalog::ReadView, Checkpoint, Counters,
    Error, Execution, JoinDecision, JoinMethod, JoinOptions, JoinReason, JoinSide, Operation,
    PlanNode, RowSnapshot, Session, Table, Value,
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

type CellPosition = (usize, usize);
// Отсутствие правой версии отличается от совпадения со строкой,
// содержащей NULL в одном или нескольких столбцах.
struct Pair {
    left: PinnedRow,
    right: Option<PinnedRow>,
}

impl Pair {
    fn cell(&self, view: ReadView, (side, col): CellPosition) -> &Value {
        if side == 0 {
            &self.left.values_at(view)[col]
        } else {
            self.right
                .as_ref()
                .map_or(&Value::Null, |row| &row.values_at(view)[col])
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NullFilter {
    pub column: CellPosition,
    pub is_null: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Having {
    // Позиция COUNT(*) в готовой строке, включая ключ.
    pub column: usize,
    pub minimum: i64,
}

pub(crate) struct GroupPlan {
    pub key: CellPosition,
    pub having: Option<Having>,
    // В отличие от сортировки пар, колонки относятся к готовой строке.
    pub order: Vec<crate::Order>,
}

pub(crate) struct JoinPlan {
    pub group: Option<Box<GroupPlan>>,
    pub filter: Option<NullFilter>,
    // Сторона и условие хранятся в плане. Значение параметра живёт один запуск.
    pub deadline: Option<(usize, super::Condition)>,
    pub params: Vec<String>,
    pub bind_types: Vec<crate::ColumnType>,
    pub left_outer: bool,
    pub existence: Option<crate::Existence>,
    pub tables: [Arc<Table>; 2],
    pub keys: [usize; 2],
    pub result: crate::result::ResultColumns,
    pub projection: super::Projection<CellPosition>,
    // Сторона FROM и порядок по столбцу исходной таблицы.
    pub order: Vec<(usize, crate::Order)>,
}

impl JoinPlan {
    fn left_nullable(&self) -> bool {
        self.tables[0].columns[self.keys[0]].nullable
    }

    pub(crate) fn explain(
        &self,
        session: &Session,
        options: JoinOptions,
    ) -> Result<Vec<PlanNode>, Error> {
        session
            .tables()
            .read_pair(session, &self.tables, |rows, _| {
                let decision = JoinDecision::choose(
                    rows,
                    self.keys,
                    self.left_outer,
                    self.left_nullable(),
                    self.existence,
                    options,
                    &Execution::default(),
                )?;
                Ok(PhysicalJoin::new(self, decision).report())
            })
    }

    pub(crate) fn read(
        &self,
        session: &Session,
        inputs: super::Inputs<'_>,
        options: JoinOptions,
        execution: &Execution<'_>,
    ) -> Result<(PhysicalJoin<'_>, [RowSnapshot; 2]), Error> {
        session
            .tables()
            .read_pair(session, &self.tables, |rows, view| {
                if inputs.numbers.len() != self.params.len() {
                    return Err(Error("BIND_COUNT"));
                }
                // Проверяем параметр даже для пустого соединения, прежде чем
                // закреплять строки. read_pair уже проверил оба источника.
                let deadline = self
                    .deadline
                    .as_ref()
                    .map(|(side, test)| {
                        test.bind(&inputs)
                            .map(|predicate| ((*side, test.column), predicate))
                    })
                    .transpose()?;
                let decision = JoinDecision::choose(
                    rows,
                    self.keys,
                    self.left_outer,
                    self.left_nullable(),
                    self.existence,
                    options,
                    execution,
                )?;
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
                let mut plan = PhysicalJoin::new(self, decision);
                plan.deadline = deadline;
                Ok((plan, [a, b]))
            })
    }
}

pub(crate) struct JoinCursor {
    view: ReadView,
    pairs: Vec<Pair>,
    projection: Box<[CellPosition]>,
    offset: usize,
}

impl JoinCursor {
    fn new(view: ReadView, projection: &[CellPosition]) -> Self {
        Self {
            view,
            projection: projection.into(),
            pairs: Vec::new(),
            offset: 0,
        }
    }

    fn append(&mut self, pair: Pair, remaining: &mut usize) -> Result<(), Error> {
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
    deadline: Option<(CellPosition, super::Predicate)>,
    scans: [Counters; 2],
    groups: usize,
    emitted: usize,
    joined: usize,
    accepted: usize,
}

impl<'a> PhysicalJoin<'a> {
    fn new(query: &'a JoinPlan, decision: JoinDecision) -> Self {
        Self {
            query,
            decision,
            deadline: None,
            scans: Default::default(),
            groups: 0,
            emitted: 0,
            joined: 0,
            accepted: 0,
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
            rows: self.accepted,
            reads: self.accepted,
        };
        let join = Counters {
            rows: self.joined,
            reads: self.scans[0].reads.saturating_add(self.scans[1].reads),
            ..project
        };
        report.push(node(
            Operation::Join(Box::new(self.decision)),
            estimate,
            join,
        ));
        // Пока не оцениваем селективность WHERE на результате
        // соединения. Оценка и выбор метода остаются прежними.
        if self.query.existence.is_none()
            && (self.query.filter.is_some() || self.query.deadline.is_some())
        {
            report.push(node(
                Operation::Filter,
                estimate,
                Counters {
                    reads: self.joined,
                    ..project
                },
            ));
        }
        if matches!(self.query.projection, super::Projection::Aggregates(_)) {
            report.push(node(
                Operation::Aggregate,
                if self.query.group.is_some() {
                    estimate
                } else {
                    1
                },
                Counters {
                    rows: if self.query.group.is_some() {
                        self.groups
                    } else {
                        1
                    },
                    ..project
                },
            ));
            if let Some(group) = &self.query.group {
                if group.having.is_some() {
                    report.push(node(
                        Operation::Filter,
                        estimate,
                        Counters {
                            starts: 1,
                            reads: self.groups,
                            rows: self.emitted,
                        },
                    ));
                }
                if !group.order.is_empty() {
                    report.push(node(
                        Operation::Sort,
                        estimate,
                        Counters {
                            starts: 1,
                            reads: self.emitted,
                            rows: self.emitted,
                        },
                    ));
                }
            }
            return report;
        }
        // Сортировка выдачи читает уже собранные пары. Не смешивать
        // её со входными сортировками соединения слиянием.
        if !self.query.order.is_empty() {
            report.push(node(Operation::Sort, estimate, project));
        }
        report.push(node(Operation::Project, estimate, project));
        report
    }

    pub(crate) fn execute(
        &mut self,
        snapshots: [RowSnapshot; 2],
        budget: usize,
        execution: &Execution<'_>,
    ) -> Result<(ResultCursor, usize), Error> {
        debug_assert_eq!(self.deadline.is_some(), self.query.deadline.is_some());
        execution.check(Checkpoint::Scan)?;
        let (mut links, mut marks) = match workspace(
            self.decision.method,
            self.decision.left_outer,
            self.decision.input_rows,
        ) {
            Ok(v) => v,
            Err(err) if self.decision.reason == JoinReason::Forced => return Err(err),
            Err(_) => {
                if self.decision.left_outer || self.query.existence.is_some() {
                    self.decision.method = JoinMethod::NestedLoops(JoinSide::Left);
                } else {
                    self.decision.choose_nested();
                }
                self.decision.reason = JoinReason::AllocationFailed;
                (Vec::new(), Vec::new())
            }
        };
        let mut run = Run {
            filter: self.query.filter,
            deadline: self.deadline.as_ref(),
            accepted: 0,
            joined: 0,
            left_outer: self.decision.left_outer,
            keys: self.query.keys,
            snapshots: &snapshots,
            scans: &mut self.scans,
            comparisons: 0,
            remaining: budget,
            output: match &self.query.projection {
                super::Projection::Columns(cols) => {
                    Output::Rows(JoinCursor::new(snapshots[0].view, cols))
                }
                super::Projection::Aggregates(items) => match &self.query.group {
                    Some(group) => Output::Groups(groups::Groups::new(
                        group.key,
                        items,
                        groups::budget(&self.decision)?,
                        execution,
                    )),
                    None => Output::Totals(items.iter().map(Aggregate::start).collect()),
                },
            },
            execution,
            steps: 0,
        };
        if self.decision.method == JoinMethod::Merge {
            self.decision.sort_comparisons = Some(run.merge(self.decision.merge_ordered)?);
        }
        let reverse = needs_marks(self.decision.method, run.left_outer);
        if reverse {
            for _ in 0..snapshots[0].rows.len() {
                run.step()?;
                marks.push(0);
            }
        }
        if let JoinMethod::Hash(side) = self.decision.method {
            run.hash(side.index(), &mut links, &mut marks, self.query.existence)?;
        } else if let Some(mode) = self.query.existence {
            run.nested_exists(mode)?;
        } else if let JoinMethod::NestedLoops(side) = self.decision.method {
            run.nested(side.index(), &mut marks)?;
        }
        if reverse {
            run.finish_left(&marks)?;
        }
        let cursor = match run.output {
            Output::Rows(mut cursor) => {
                cursor.sort_pairs(&self.query.order, execution)?;
                ResultCursor::Join(cursor)
            }
            Output::Groups(groups) => {
                let group = self
                    .query
                    .group
                    .as_ref()
                    .ok_or(crate::result::INVALID_PLAN)?;
                let (total, mut result) = groups.finish(&mut run.remaining, group.having)?;
                if !group.order.is_empty() {
                    order::sort(result.rows.as_mut_slice(), execution, |a, b| {
                        group
                            .order
                            .iter()
                            .map(|o| o.compare(a, b))
                            .find(|c| !c.is_eq())
                            .is_some_and(|c| c.is_lt())
                    })?;
                }
                self.groups = total;
                self.emitted = result.rows.len();
                ResultCursor::Materialized(result)
            }
            Output::Totals(states) => {
                let row = states
                    .into_iter()
                    .map(Accumulator::finish)
                    .collect::<Result<Vec<_>, _>>()?;
                reserve_projection(&mut run.remaining, row.iter())?;
                ResultCursor::Materialized(TypedCursor {
                    rows: vec![row].into_iter(),
                })
            }
        };
        let bytes = budget - run.remaining;
        self.joined = run.joined;
        self.accepted = run.accepted;
        self.decision.comparisons = Some(run.comparisons);
        self.decision.result_bytes = Some(bytes);
        Ok((cursor, bytes))
    }
}

fn needs_marks(method: JoinMethod, left_outer: bool) -> bool {
    left_outer
        && matches!(
            method,
            JoinMethod::NestedLoops(JoinSide::Right) | JoinMethod::Hash(JoinSide::Left)
        )
}

// Сначала резервируем все рабочие массивы. При отказе ещё нет пар.
fn workspace(
    method: JoinMethod,
    left_outer: bool,
    counts: [usize; 2],
) -> Result<(Vec<usize>, Vec<u8>), Error> {
    let mut marks = Vec::new();
    let mut links = Vec::new();
    if needs_marks(method, left_outer) {
        marks
            .try_reserve_exact(counts[0])
            .map_err(|_| MEMORY_LIMIT)?;
    }
    if let JoinMethod::Hash(side) = method {
        let count = counts[side.index()].checked_mul(2).ok_or(MEMORY_LIMIT)?;
        links.try_reserve_exact(count).map_err(|_| MEMORY_LIMIT)?;
    }
    Ok((links, marks))
}

// Для сводки не создаём курсор пар даже на время вычисления.
enum Output<'a> {
    Groups(groups::Groups<'a>),
    Rows(JoinCursor),
    Totals(Vec<Accumulator<CellPosition>>),
}

struct Run<'a> {
    filter: Option<NullFilter>,
    deadline: Option<&'a (CellPosition, super::Predicate)>,
    joined: usize,
    accepted: usize,
    left_outer: bool,
    keys: [usize; 2],
    snapshots: &'a [RowSnapshot; 2],
    scans: &'a mut [Counters; 2],
    comparisons: usize,
    remaining: usize,
    output: Output<'a>,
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
        let (left, right) = if first == 0 { (a, b) } else { (b, a) };
        self.offer(left, Some(right))
    }

    fn unmatched(&mut self, left: &PinnedRow) -> Result<(), Error> {
        self.offer(left, None)
    }

    fn offer(&mut self, left: &PinnedRow, right: Option<&PinnedRow>) -> Result<(), Error> {
        self.step()?;
        self.joined = self.joined.saturating_add(1);
        let pair = Pair {
            left: left.clone(),
            right: right.cloned(),
        };
        // WHERE отбирает уже соединённые пары. Отказ здесь не отменяет
        // совпадение по ON и не создаёт ещё одну строку с пустой правой частью.
        if let Some(test) = self.filter {
            if (*pair.cell(self.snapshots[0].view, test.column) == Value::Null) != test.is_null {
                return Ok(());
            }
        }
        if let Some((column, predicate)) = self.deadline {
            if !predicate.matches(pair.cell(self.snapshots[0].view, *column)) {
                return Ok(());
            }
        }
        self.accepted = self.accepted.saturating_add(1);
        match &mut self.output {
            Output::Rows(cursor) => cursor.append(pair, &mut self.remaining),
            Output::Groups(groups) => groups.push(&pair, self.snapshots[0].view),
            Output::Totals(states) => states.iter_mut().try_for_each(|state| {
                state.push(|column| pair.cell(self.snapshots[0].view, column))
            }),
        }
    }

    fn finish_left(&mut self, marks: &[u8]) -> Result<(), Error> {
        self.scans[0].starts += 1;
        for (i, &matched) in marks.iter().enumerate() {
            self.read(0)?;
            if matched == 0 {
                self.unmatched(&self.snapshots[0].rows[i])?;
            }
        }
        Ok(())
    }

    fn nested_exists(&mut self, mode: crate::Existence) -> Result<(), Error> {
        // Граница относится к строкам подзапроса. Применять её к уже
        // отобранной внешней строке нельзя, у неё нет правой части.
        let deadline = self.deadline.take();
        self.scans[0].starts = 1;
        for row in &self.snapshots[0].rows {
            self.read(0)?;
            let key = &row.as_ref()[self.keys[0]];
            let mut found = false;
            if *key != Value::Null {
                self.scans[1].starts += 1;
                for candidate in &self.snapshots[1].rows {
                    self.read(1)?;
                    self.comparisons = self.comparisons.saturating_add(1);
                    let values = candidate.as_ref();
                    if key == &values[self.keys[1]]
                        && deadline
                            .is_none_or(|((_, col), predicate)| predicate.matches(&values[*col]))
                    {
                        found = true;
                        break;
                    }
                }
            }
            if found == (mode == crate::Existence::Exists) {
                self.offer(row, None)?;
            }
        }
        Ok(())
    }

    fn nested(&mut self, outer: usize, marks: &mut [u8]) -> Result<(), Error> {
        let inner = 1 - outer;
        self.scans[outer].starts = 1;
        for row in &self.snapshots[outer].rows {
            self.read(outer)?;
            let key = &row.as_ref()[self.keys[outer]];
            let mut matched = false;
            if *key != Value::Null {
                self.scans[inner].starts += 1;
                for (index, candidate) in self.snapshots[inner].rows.iter().enumerate() {
                    self.read(inner)?;
                    self.comparisons = self.comparisons.saturating_add(1);
                    if key == &candidate.as_ref()[self.keys[inner]] {
                        self.emit(outer, row, candidate)?;
                        matched = true;
                        if self.left_outer && inner == 0 {
                            marks[index] = 1;
                        }
                    }
                }
            }
            if self.left_outer && outer == 0 && !matched {
                self.unmatched(row)?;
            }
        }
        Ok(())
    }

    fn hash(
        &mut self,
        build: usize,
        links: &mut Vec<usize>,
        marks: &mut [u8],
        existence: Option<crate::Existence>,
    ) -> Result<(), Error> {
        let inner_deadline = if existence.is_some() {
            self.deadline.take()
        } else {
            None
        };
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
            if *key != Value::Null
                && inner_deadline
                    .is_none_or(|((_, col), predicate)| predicate.matches(&row.as_ref()[*col]))
            {
                next[index] = std::mem::replace(&mut heads[bucket(key)], index);
            }
        }
        self.scans[probe].starts = 1;
        for row in &self.snapshots[probe].rows {
            self.read(probe)?;
            let key = &row.as_ref()[self.keys[probe]];
            let mut matched = false;
            let mut index = if end == 0 || *key == Value::Null {
                end
            } else {
                heads[bucket(key)]
            };
            while index != end {
                self.step()?;
                self.comparisons = self.comparisons.saturating_add(1);
                if key == &rows[index].as_ref()[self.keys[build]] {
                    matched = true;
                    if existence.is_some() {
                        break;
                    }
                    self.emit(build, &rows[index], row)?;
                    if self.left_outer && build == 0 {
                        marks[index] = 1;
                    }
                }
                index = next[index];
            }
            if let Some(mode) = existence {
                if matched == (mode == crate::Existence::Exists) {
                    self.offer(row, None)?;
                }
            } else if self.left_outer && probe == 0 && !matched {
                self.unmatched(row)?;
            }
        }
        Ok(())
    }
}
