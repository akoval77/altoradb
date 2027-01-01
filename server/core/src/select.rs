//! Логический план табличного SELECT хранит описание и позиции столбцов, но не строки.
//! EXECUTE закрепляет версии результата, FETCH копирует только запрошенную порцию.
use crate::{builtin::Inputs, exact::ExactParam, parser::select::Comparison};
use crate::{
    evaluate, execution::BATCH, rows::PinnedRow, table_catalog::ReadView, Checkpoint, Description,
    Error, Execution, Expression, Order, RowSnapshot, Statement, Table, Value,
};
use crate::{
    explain::Node, rows::Rows, session::ResultCursor, AccessPath, Operation, PlanNode, Session,
    TypedCursor,
};
use std::ops::Bound::{self, Excluded, Included, Unbounded};
use std::sync::Arc;

mod aggregate;
mod dictionary;
mod sum;
pub(crate) use aggregate::Aggregate;
pub(crate) mod join;
pub(crate) use dictionary::View;

pub(crate) enum Plan {
    Builtin(Statement),
    Dual(crate::result::dual::Dual),
    Table(TablePlan),
    Join(join::JoinPlan),
    Dictionary(TablePlan<View>),
}

impl Plan {
    pub(crate) fn describe(&self) -> Result<Description<'_>, Error> {
        match self {
            Self::Dual(_) => Err(crate::TYPE_MISMATCH),
            Self::Builtin(p) => p.result.describe(p.params()),
            Self::Table(p) => p.describe(),
            Self::Join(p) => {
                let desc = p.result.describe(&p.params)?;
                desc.check_width(p.projection.len() + usize::from(p.group.is_some()))?;
                Ok(desc)
            }
            Self::Dictionary(p) => p.describe(),
        }
    }
}

pub(crate) enum Projection<C = usize> {
    Columns(Vec<C>),
    Aggregates(Vec<Aggregate<C>>),
}

impl<C> Projection<C> {
    fn len(&self) -> usize {
        match self {
            Self::Columns(columns) => columns.len(),
            Self::Aggregates(items) => items.len(),
        }
    }
}

impl Projection {
    fn restore_order(&self, filter: &Condition) -> bool {
        matches!(self, Self::Columns(_)) && filter.op != Comparison::Eq
    }
}

pub(crate) struct TablePlan<T = Arc<Table>> {
    pub table: T,
    pub result: crate::result::ResultColumns,
    pub params: Vec<String>,
    // В профилях без типизации параметров все слоты целочисленные.
    pub bind_types: Vec<crate::ColumnType>,
    pub projection: Projection,
    pub filter: Option<Filter>,
    pub order: Option<Order>,
}

pub(crate) struct Filter {
    pub first: Condition,
    pub second: Option<Box<Condition>>,
}

pub(crate) struct BoundFilter {
    first: Predicate,
    second: Option<Predicate>,
}

impl Filter {
    fn bind(&self, inputs: Inputs<'_>) -> Result<BoundFilter, Error> {
        // Проверяем обе границы до закрепления строк, даже если первая исключает всё.
        let first = self.first.bind(&inputs)?;
        let second = self
            .second
            .as_ref()
            .map(|test| test.bind(&inputs))
            .transpose()?;
        Ok(BoundFilter { first, second })
    }

    fn matches(&self, row: &[Value], bounds: &BoundFilter) -> bool {
        self.first.matches(row, &bounds.first)
            && match (&self.second, &bounds.second) {
                (Some(test), Some(bound)) => test.matches(row, bound),
                (None, None) => true,
                _ => unreachable!("условия и границы строятся вместе"),
            }
    }
}

pub(crate) struct Condition {
    pub column: usize,
    pub op: Comparison,
    pub rhs: Operand,
}

pub(crate) enum Operand {
    Literal(Value),
    ExactParam(ExactParam),
    Number(Expression),
}

// Сохраняем позицию вместе с условием. Выбор индекса не переставляет параметры.
struct Candidate<'a> {
    condition: &'a Condition,
    second: bool,
}

impl Candidate<'_> {
    fn key<'b>(&self, bounds: &'b BoundFilter) -> Option<&'b Predicate> {
        if self.second {
            bounds.second.as_ref()
        } else {
            Some(&bounds.first)
        }
    }
}

impl Condition {
    fn bind(&self, inputs: &Inputs<'_>) -> Result<Predicate, Error> {
        let rhs = match &self.rhs {
            Operand::Literal(value) => value.clone(),
            Operand::ExactParam(_) if inputs.typed.len() == 0 => return Err(crate::TYPE_MISMATCH),
            Operand::ExactParam(param) => return param.bind(inputs.typed, self.op),
            Operand::Number(expr) => {
                Value::Number(evaluate(expr, inputs.numbers, &mut Vec::new())?)
            }
        };
        Ok(Predicate::Compare(self.op, rhs))
    }

    fn matches(&self, row: &[Value], predicate: &Predicate) -> bool {
        predicate.matches(&row[self.column])
    }
}

/// Условие после привязки. Для точных чисел оператор может отличаться
/// от исходного, например после перехода к следующему целому ключу.
pub(crate) enum Predicate {
    Compare(Comparison, Value),
    Empty,
    NonNull,
}

impl Predicate {
    pub(crate) fn matches(&self, lhs: &Value) -> bool {
        match self {
            Self::Compare(op, rhs) => op.matches(lhs, rhs),
            Self::Empty => false,
            Self::NonNull => lhs != &Value::Null,
        }
    }
}

impl Comparison {
    fn bounds(self, rhs: &Value) -> Result<(Bound<&Value>, Bound<&Value>), Error> {
        Ok(match self {
            Self::Eq => (Included(rhs), Included(rhs)),
            Self::Lt => (Unbounded, Excluded(rhs)),
            Self::Le => (Unbounded, Included(rhs)),
            Self::Gt => (Excluded(rhs), Unbounded),
            Self::Ge => (Included(rhs), Unbounded),
            Self::Ne => return Err(Error("NO_INDEX_RANGE")),
        })
    }

    pub(super) fn matches(self, lhs: &Value, rhs: &Value) -> bool {
        if lhs == &Value::Null || rhs == &Value::Null {
            return false;
        }
        match self {
            Comparison::Eq => lhs == rhs,
            Comparison::Ne => lhs != rhs,
            Comparison::Lt => lhs < rhs,
            Comparison::Le => lhs <= rhs,
            Comparison::Gt => lhs > rhs,
            Comparison::Ge => lhs >= rhs,
        }
    }
}

/// Курсор не обращается к каталогу, даже после DROP или отката автора.
pub(crate) struct TableCursor {
    view: ReadView,
    rows: Box<[PinnedRow]>,
    projection: Box<[usize]>,
    offset: usize,
}

impl TableCursor {
    pub(crate) fn width(&self) -> usize {
        self.projection.len()
    }

    pub(crate) fn fetch(&mut self, limit: usize) -> Result<Vec<Vec<Value>>, Error> {
        crate::check_fetch_limit(limit)?;
        let end = (self.offset + limit).min(self.rows.len());
        let result = self.rows[self.offset..end]
            .iter()
            .map(|row| {
                let values = row.values_at(self.view);
                self.projection.iter().map(|&i| values[i].clone()).collect()
            })
            .collect();
        self.offset = end;
        Ok(result)
    }
}

pub(crate) struct PhysicalTable<'a> {
    scan: Node<&'a Table>,
    range: Option<&'a Condition>,
    decision: Option<crate::AccessDecision>,
    filter: Option<Node<&'a Filter>>,
    sort: Option<Node<&'a Order>>,
    output: Node<&'a Projection>,
}

impl<T> TablePlan<T> {
    fn describe(&self) -> Result<Description<'_>, Error> {
        let desc = self.result.describe(&self.params)?;
        desc.check_width(self.projection.len())?;
        Ok(desc)
    }

    fn bind(&self, inputs: Inputs<'_>) -> Result<Option<BoundFilter>, Error> {
        if inputs.numbers.len() != self.params.len() {
            return Err(Error("BIND_COUNT"));
        }
        self.filter
            .as_ref()
            .map(|filter| filter.bind(inputs))
            .transpose()
    }
}

impl TablePlan {
    pub(crate) fn explain(
        &self,
        rows: &Rows,
        access: AccessPath,
    ) -> Result<PhysicalTable<'_>, Error> {
        // Для EXPLAIN известны только сами литералы. Даже константные
        // арифметические выражения могут дать ошибку при выполнении.
        let eligible = self.eligible(rows, access)?;
        let literal = eligible.as_ref().and_then(|candidate| {
            let filter = candidate.condition;
            let value = match &filter.rhs {
                Operand::Literal(value) => value.clone(),
                Operand::Number(expr) => match expr.as_slice() {
                    [crate::Op::Literal(n)] => Value::Number(*n),
                    _ => return None,
                },
                Operand::ExactParam(_) => return None,
            };
            Some(Predicate::Compare(filter.op, value))
        });
        Ok(self.physical(rows, access, eligible, literal.as_ref()))
    }

    // После проверки прав, но до вычисления параметров, как и в EXPLAIN.
    fn eligible(&self, rows: &Rows, access: AccessPath) -> Result<Option<Candidate<'_>>, Error> {
        let eligible = self.filter.as_ref().and_then(|filter| {
            let matches = |test: &Condition| {
                test.op != Comparison::Ne && rows.secondary_column() == Some(test.column)
            };
            if matches(&filter.first) {
                return Some(Candidate {
                    condition: &filter.first,
                    second: false,
                });
            }
            filter
                .second
                .as_deref()
                .filter(|test| matches(test))
                .map(|condition| Candidate {
                    condition,
                    second: true,
                })
        });
        if access == AccessPath::IndexRange && eligible.is_none() {
            return Err(Error("NO_INDEX_RANGE"));
        }
        Ok(eligible)
    }

    fn physical<'a>(
        &'a self,
        rows: &Rows,
        access: AccessPath,
        eligible: Option<Candidate<'a>>,
        rhs: Option<&Predicate>,
    ) -> PhysicalTable<'a> {
        let count = rows.len();
        let (range, decision) = match eligible.map(|candidate| candidate.condition) {
            Some(filter) => {
                let (chosen, decision) = crate::cost::choose(
                    count,
                    rows.stats(),
                    self.projection.restore_order(filter),
                    rhs,
                    access,
                );
                (
                    (chosen == AccessPath::IndexRange).then_some(filter),
                    Some(decision),
                )
            }
            None => (None, None),
        };
        let estimate = match (decision, &self.filter) {
            (Some(cost), _) => cost.candidates,
            (_, Some(filter))
                if filter.first.op == Comparison::Eq
                    && self.table.columns[filter.first.column].primary_key =>
            {
                count.min(1)
            }
            (_, Some(_)) => count.div_ceil(2),
            (_, None) => count,
        };
        PhysicalTable {
            scan: Node::new(&self.table, if range.is_some() { estimate } else { count }),
            range,
            decision,
            filter: self
                .filter
                .as_ref()
                .map(|filter| Node::new(filter, estimate)),
            sort: self.order.as_ref().map(|order| Node::new(order, estimate)),
            output: Node::new(
                &self.projection,
                match self.projection {
                    Projection::Columns(_) => estimate,
                    Projection::Aggregates(_) => 1,
                },
            ),
        }
    }

    // Проверка таблицы и прав, оценка и закрепление версий относятся к одному ReadView.
    pub(crate) fn read(
        &self,
        session: &Session,
        inputs: Inputs<'_>,
        access: AccessPath,
        execution: &Execution<'_>,
    ) -> Result<(PhysicalTable<'_>, RowSnapshot, Option<BoundFilter>), Error> {
        session
            .tables()
            .read_rows(session, &self.table, |current, rows, view| {
                let eligible = self.eligible(rows, access)?;
                let rhs = self.bind(inputs)?;
                let key = eligible
                    .as_ref()
                    .and_then(|candidate| rhs.as_ref().and_then(|bounds| candidate.key(bounds)));
                let plan = self.physical(rows, access, eligible, key);
                let snapshot = match plan.range {
                    Some(filter) => match key.ok_or(Error("BIND_COUNT"))? {
                        Predicate::Empty => RowSnapshot {
                            view,
                            rows: Vec::new(),
                        },
                        Predicate::NonNull => rows.pin_range(
                            current,
                            view,
                            filter.column,
                            (Unbounded, Unbounded),
                            execution,
                        )?,
                        Predicate::Compare(op, key) => rows.pin_range(
                            current,
                            view,
                            filter.column,
                            op.bounds(key)?,
                            execution,
                        )?,
                    },
                    None => rows.pin_all(current.id, view, execution)?,
                };
                Ok((plan, snapshot, rhs))
            })
    }
}

impl PhysicalTable<'_> {
    pub(crate) fn report(self) -> Vec<PlanNode> {
        let table = self.scan.op;
        let name = format!("{}.{}", table.schema, table.name);
        let access = match self.range {
            Some(filter) => Operation::IndexRange {
                table: name,
                column: table.columns[filter.column].name.clone(),
            },
            None => Operation::TableScan(name),
        };
        let mut source = self.scan.into_report(access);
        source.access = self.decision;
        let mut nodes = vec![source];
        if let Some(filter) = self.filter {
            nodes.push(filter.into_report(Operation::Filter));
        }
        if let Some(sort) = self.sort {
            nodes.push(sort.into_report(Operation::Sort));
        }
        let operation = match self.output.op {
            Projection::Columns(_) => Operation::Project,
            Projection::Aggregates(_) => Operation::Aggregate,
        };
        nodes.push(self.output.into_report(operation));
        nodes
    }

    pub(crate) fn execute(
        &mut self,
        mut snapshot: RowSnapshot,
        rhs: Option<BoundFilter>,
        budget: usize,
        execution: &Execution<'_>,
    ) -> Result<(ResultCursor, usize), Error> {
        // Внутри одного ключа индекс уже упорядочен по номеру строки.
        // Порядок между ключами нужен лишь для построчной выдачи.
        if self
            .range
            .is_some_and(|filter| self.output.op.restore_order(filter))
        {
            snapshot.restore_order(execution)?;
        }
        let mut remaining = budget;
        let cursor = match self.output.op {
            Projection::Columns(projection) => {
                let mut selected = Vec::new();
                self.scan_rows(snapshot.rows, rhs, execution, |row| {
                    let values = row.as_ref();
                    reserve_projection(&mut remaining, projection.iter().map(|&i| &values[i]))?;
                    selected.push(row);
                    Ok(())
                })?;
                if let Some(sort) = &mut self.sort {
                    sort.sort(&mut selected, execution)?;
                }
                let project = self.output.start();
                project.reads += selected.len();
                project.rows += selected.len();
                ResultCursor::Table(TableCursor {
                    view: snapshot.view,
                    rows: selected.into_boxed_slice(),
                    projection: projection.as_slice().into(),
                    offset: 0,
                })
            }
            Projection::Aggregates(items) => {
                let mut states: Vec<_> = items.iter().map(Aggregate::start).collect();
                let reads = self.scan_rows(snapshot.rows, rhs, execution, |row| {
                    states
                        .iter_mut()
                        .try_for_each(|state| state.push(|i| &row.as_ref()[i]))
                })?;
                // При переполнении не выдаём и уже готовый COUNT.
                let mut row = Vec::with_capacity(states.len());
                for state in states {
                    row.push(state.finish()?);
                }
                reserve_projection(&mut remaining, row.iter())?;
                let aggregate = self.output.start();
                aggregate.reads += reads;
                aggregate.rows += 1;
                ResultCursor::Materialized(TypedCursor {
                    rows: vec![row].into_iter(),
                })
            }
        };
        Ok((cursor, budget - remaining))
    }

    // Оба выхода получают по одной прошедшей строке после проверки предиката.
    fn scan_rows(
        &mut self,
        rows: Vec<PinnedRow>,
        rhs: Option<BoundFilter>,
        execution: &Execution<'_>,
        mut visit: impl FnMut(PinnedRow) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        let mut predicate = match (&mut self.filter, rhs) {
            (Some(node), Some(rhs)) => Some((node.op, rhs, node.start())),
            (None, None) => None,
            _ => return Err(Error("BIND_COUNT")),
        };
        let table = self.scan.op.id;
        let scan = self.scan.start();
        for row in rows {
            if scan.reads > 0 && scan.reads % BATCH == 0 {
                execution.check(Checkpoint::Scan)?;
            }
            debug_assert_eq!(row.table_id(), table);
            let values = row.as_ref();
            scan.reads += 1;
            scan.rows += 1;
            if let Some((filter, rhs, stats)) = &mut predicate {
                stats.reads += 1;
                if !filter.matches(values, rhs) {
                    continue;
                }
                stats.rows += 1;
            }
            visit(row)?;
        }
        Ok(predicate.map_or(scan.rows, |(_, _, stats)| stats.rows))
    }
}

fn increment(count: &mut i64) -> Result<(), Error> {
    *count = count.checked_add(1).ok_or(crate::OVERFLOW)?;
    Ok(())
}

// Резервируем логический объём проекции, включая повторы столбцов.
// Длина проекции ограничена 32, каждый элемент занимает ровно size_of::<Value>().
fn reserve_projection<'a>(
    remaining: &mut usize,
    projection: impl ExactSizeIterator<Item = &'a Value>,
) -> Result<(), Error> {
    let fixed = size_of::<Vec<Value>>() + projection.len() * size_of::<Value>();
    *remaining = remaining.checked_sub(fixed).ok_or(Error("RESULT_LIMIT"))?;
    for value in projection {
        let extra = match value {
            Value::Text(text) => text.len(),
            #[cfg(target_pointer_width = "32")]
            Value::Decimal(_) => size_of::<i128>(),
            _ => continue,
        };
        *remaining = remaining.checked_sub(extra).ok_or(Error("RESULT_LIMIT"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Instance};

    #[test]
    fn count_checks_i64_before_changing_state() {
        let mut count = i64::MAX - 1;
        increment(&mut count).unwrap();
        assert_eq!(increment(&mut count), Err(crate::OVERFLOW));
        assert_eq!(count, i64::MAX);
    }

    #[test]
    fn count_reserves_exactly_one_row_even_on_empty_input() {
        let instance = Instance::new(Database::new_typed().unwrap()).unwrap();
        let mut s = instance.open_session().unwrap();
        s.execute_ddl("create table t (n number)").unwrap();
        let Plan::Table(plan) =
            crate::parser::select::prepare(&s, "select count(*) from t where n >= :n").unwrap()
        else {
            panic!()
        };
        for n in 0..20 {
            s.execute_insert("insert into t values (:n)", &[Value::Number(n)])
                .unwrap();
        }
        let size = size_of::<Vec<Value>>() + size_of::<Value>();
        for bound in [0, 20] {
            let execute = |budget| {
                let execution = Execution::default();
                let (mut physical, snapshot, rhs) =
                    plan.read(&s, [bound].as_slice().into(), AccessPath::Auto, &execution)?;
                physical.execute(snapshot, rhs, budget, &execution)
            };
            assert_eq!(execute(size).unwrap().1, size);
            assert_eq!(execute(size - 1).err(), Some(Error("RESULT_LIMIT")));
        }
    }
}
