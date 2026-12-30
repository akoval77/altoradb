//! Логический план табличного SELECT хранит описание и позиции столбцов, но не строки.
//! Новый снимок нужен только до завершения материализации проекции.
use crate::parser::select::Comparison;
use crate::{
    evaluate, ColumnType, Description, Error, Expression, Order, Statement, Table, TypedCursor,
    Value,
};
use crate::{explain::Node, Operation, PlanNode};
use std::sync::Arc;

pub(crate) enum Plan {
    Builtin(Statement),
    Table(TablePlan),
}

impl Plan {
    pub(crate) fn describe(&self) -> Description<'_> {
        match self {
            Self::Builtin(p) => Description {
                columns: p.columns(),
                column_types: p.column_types(),
                params: p.params(),
            },
            Self::Table(p) => Description {
                columns: &p.columns,
                column_types: &p.column_types,
                params: &p.params,
            },
        }
    }
}

pub(crate) struct TablePlan {
    pub table: Arc<Table>,
    pub columns: Vec<String>,
    pub column_types: Vec<ColumnType>,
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
    Number(Expression),
}

impl Filter {
    fn bind(&self, values: &[i64]) -> Result<Value, Error> {
        match &self.rhs {
            Operand::Literal(value) => Ok(value.clone()),
            Operand::Number(expr) => evaluate(expr, values, &mut Vec::new()).map(Value::Number),
        }
    }

    fn matches(&self, row: &[Value], rhs: &Value) -> bool {
        self.op.matches(&row[self.column], rhs)
    }
}

impl Comparison {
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

/// Сначала полное сканирование и отбор, затем сортировка ссылок
/// и только после неё копирование нужных столбцов.
pub(crate) struct PhysicalTable<'a> {
    params: usize,
    scan: Node<&'a Table>,
    filter: Option<Node<&'a Filter>>,
    sort: Option<Node<&'a Order>>,
    project: Node<&'a [usize]>,
}

impl TablePlan {
    pub(crate) fn physical(&self, count: usize) -> PhysicalTable<'_> {
        let mut estimate = count;
        let filter = self.filter.as_ref().map(|filter| {
            estimate = match filter.op {
                Comparison::Eq if self.table.columns[filter.column].primary_key => count.min(1),
                _ => count.div_ceil(2),
            };
            Node::new(filter, estimate)
        });
        PhysicalTable {
            params: self.params.len(),
            scan: Node::new(&self.table, count),
            filter,
            sort: self.order.as_ref().map(|order| Node::new(order, estimate)),
            project: Node::new(&self.projection, estimate),
        }
    }
}

impl PhysicalTable<'_> {
    pub(crate) fn report(self) -> Vec<PlanNode> {
        let table = self.scan.op;
        let access = Operation::TableScan(format!("{}.{}", table.schema, table.name));
        let mut nodes = vec![self.scan.into_report(access)];
        if let Some(filter) = self.filter {
            nodes.push(filter.into_report(Operation::Filter));
        }
        if let Some(sort) = self.sort {
            nodes.push(sort.into_report(Operation::Sort));
        }
        nodes.push(self.project.into_report(Operation::Project));
        nodes
    }

    pub(crate) fn execute<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [Value]>,
        values: &[i64],
        mut remaining: usize,
    ) -> Result<TypedCursor, Error> {
        if values.len() != self.params {
            return Err(Error("BIND_COUNT"));
        }
        let mut predicate = self
            .filter
            .as_mut()
            .map(|node| {
                let filter = node.op;
                filter.bind(values).map(|rhs| (filter, rhs, node.start()))
            })
            .transpose()?;
        let scan = self.scan.start();
        let projection = self.project.op;
        // Не копируем данные, пока не убедимся, что проекция поместится.
        // Длина проекции ограничена 32, каждый элемент занимает ровно size_of::<Value>().
        let fixed = size_of::<Vec<Value>>() + projection.len() * size_of::<Value>();
        let mut selected = Vec::new();
        for row in rows {
            scan.reads += 1;
            scan.rows += 1;
            if let Some((filter, rhs, stats)) = &mut predicate {
                stats.reads += 1;
                if !filter.matches(row, rhs) {
                    continue;
                }
                stats.rows += 1;
            }
            remaining = remaining.checked_sub(fixed).ok_or(Error("RESULT_LIMIT"))?;
            for &column in projection {
                if let Value::Text(text) = &row[column] {
                    remaining = remaining
                        .checked_sub(text.len())
                        .ok_or(Error("RESULT_LIMIT"))?;
                }
            }
            selected.push(row);
        }
        if let Some(sort) = &mut self.sort {
            sort.sort(&mut selected);
        }
        // Ёмкость массива результата равна числу отобранных строк.
        let mut result = Vec::with_capacity(selected.len());
        let project = self.project.start();
        for row in selected {
            project.reads += 1;
            result.push(projection.iter().map(|&i| row[i].clone()).collect());
            project.rows += 1;
        }
        Ok(TypedCursor {
            rows: result.into_iter(),
        })
    }
}
