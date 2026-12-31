//! Логический план табличного SELECT хранит описание и позиции столбцов, но не строки.
//! EXECUTE закрепляет версии результата, FETCH копирует только запрошенную порцию.
use crate::{builtin::Inputs, parameter::Binds, parser::select::Comparison};
use crate::{
    evaluate, execution::BATCH, rows::PinnedRow, table_catalog::ReadView, Checkpoint, Description,
    Error, Execution, Expression, Order, RowSnapshot, Statement, Table, Value,
};
use crate::{explain::Node, rows::Rows, AccessPath, Operation, PlanNode, Session};
use std::ops::Bound::{self, Excluded, Included, Unbounded};
use std::sync::Arc;

mod dictionary;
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
    pub(crate) fn date_parameter(&self) -> Option<usize> {
        let Self::Table(plan) = self else {
            return None;
        };
        match plan.filter.as_ref()?.rhs {
            Operand::DateParam(i) => Some(i),
            _ => None,
        }
    }

    pub(crate) fn describe(&self) -> Result<Description<'_>, Error> {
        match self {
            Self::Dual(_) => Err(crate::TYPE_MISMATCH),
            Self::Builtin(p) => p.result.describe(p.params()),
            Self::Table(p) => p.describe(),
            Self::Join(p) => {
                let desc = p.result.describe(&[])?;
                desc.check_width(p.projection.len())?;
                Ok(desc)
            }
            Self::Dictionary(p) => p.describe(),
        }
    }
}

pub(crate) struct TablePlan<T = Arc<Table>> {
    pub table: T,
    pub result: crate::result::ResultColumns,
    pub params: Vec<String>,
    pub projection: Vec<usize>,
    pub filter: Option<Filter>,
    pub order: Option<Order>,
}

pub(crate) struct Filter {
    pub column: usize,
    pub op: Comparison,
    pub rhs: Operand,
}

pub(crate) enum Operand {
    Literal(Value),
    DateParam(usize),
    Number(Expression),
}

impl Filter {
    fn bind(&self, inputs: Inputs<'_>) -> Result<Value, Error> {
        match &self.rhs {
            Operand::Literal(value) => Ok(value.clone()),
            Operand::DateParam(_) if inputs.typed.is_empty() => Err(crate::TYPE_MISMATCH),
            Operand::DateParam(i) => Binds::Legacy(inputs.typed).date(*i),
            Operand::Number(expr) => {
                evaluate(expr, inputs.numbers, &mut Vec::new()).map(Value::Number)
            }
        }
    }

    fn matches(&self, row: &[Value], rhs: &Value) -> bool {
        self.op.matches(&row[self.column], rhs)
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
    range: Option<&'a Filter>,
    decision: Option<crate::AccessDecision>,
    filter: Option<Node<&'a Filter>>,
    sort: Option<Node<&'a Order>>,
    project: Node<&'a [usize]>,
}

impl<T> TablePlan<T> {
    fn describe(&self) -> Result<Description<'_>, Error> {
        let desc = self.result.describe(&self.params)?;
        desc.check_width(self.projection.len())?;
        Ok(desc)
    }

    fn bind(&self, inputs: Inputs<'_>) -> Result<Option<Value>, Error> {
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
        let literal = match self.filter.as_ref().map(|filter| &filter.rhs) {
            Some(Operand::Literal(value)) => Some(value.clone()),
            Some(Operand::Number(expr)) => match expr.as_slice() {
                [crate::Op::Literal(n)] => Some(Value::Number(*n)),
                _ => None,
            },
            Some(Operand::DateParam(_)) | None => None,
        };
        let eligible = self.eligible(rows, access)?;
        Ok(self.physical(rows, access, eligible, literal.as_ref()))
    }

    // После проверки прав, но до вычисления параметров, как и в EXPLAIN.
    fn eligible(&self, rows: &Rows, access: AccessPath) -> Result<Option<&Filter>, Error> {
        let eligible = self.filter.as_ref().filter(|filter| {
            filter.op != Comparison::Ne && rows.secondary_column() == Some(filter.column)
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
        eligible: Option<&'a Filter>,
        rhs: Option<&Value>,
    ) -> PhysicalTable<'a> {
        let count = rows.len();
        let (range, decision) = match eligible {
            Some(filter) => {
                let (chosen, decision) =
                    crate::cost::choose(count, rows.stats(), filter.op, rhs, access);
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
                if filter.op == Comparison::Eq && self.table.columns[filter.column].primary_key =>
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
            project: Node::new(&self.projection, estimate),
        }
    }

    // Проверка таблицы и прав, оценка и закрепление версий относятся к одному ReadView.
    pub(crate) fn read(
        &self,
        session: &Session,
        inputs: Inputs<'_>,
        access: AccessPath,
        execution: &Execution<'_>,
    ) -> Result<(PhysicalTable<'_>, RowSnapshot, Option<Value>), Error> {
        session
            .tables()
            .read_rows(session, &self.table, |current, rows, view| {
                let eligible = self.eligible(rows, access)?;
                let rhs = self.bind(inputs)?;
                let plan = self.physical(rows, access, eligible, rhs.as_ref());
                let snapshot = match plan.range {
                    Some(filter) => {
                        let bounds = filter.op.bounds(rhs.as_ref().ok_or(Error("BIND_COUNT"))?)?;
                        rows.pin_range(current, view, filter.column, bounds, execution)?
                    }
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
        nodes.push(self.project.into_report(Operation::Project));
        nodes
    }

    pub(crate) fn execute(
        &mut self,
        mut snapshot: RowSnapshot,
        rhs: Option<Value>,
        budget: usize,
        execution: &Execution<'_>,
    ) -> Result<(TableCursor, usize), Error> {
        // Внутри одного ключа индекс уже упорядочен по номеру строки.
        // Между ключами восстанавливаем порядок обхода до стабильного ORDER BY.
        if self.range.is_some_and(|filter| filter.op != Comparison::Eq) {
            snapshot.restore_order(execution)?;
        }
        let mut remaining = budget;
        let mut predicate = match (&mut self.filter, rhs) {
            (Some(node), Some(rhs)) => Some((node.op, rhs, node.start())),
            (None, None) => None,
            _ => return Err(Error("BIND_COUNT")),
        };
        let table = self.scan.op.id;
        let scan = self.scan.start();
        let projection = self.project.op;
        let mut selected = Vec::new();
        for row in snapshot.rows {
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
            reserve_projection(&mut remaining, projection.iter().map(|&i| &values[i]))?;
            selected.push(row);
        }
        if let Some(sort) = &mut self.sort {
            sort.sort(&mut selected, execution)?;
        }
        let project = self.project.start();
        project.reads += selected.len();
        project.rows += selected.len();
        let cursor = TableCursor {
            view: snapshot.view,
            rows: selected.into_boxed_slice(),
            projection: projection.into(),
            offset: 0,
        };
        Ok((cursor, budget - remaining))
    }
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
