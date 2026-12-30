//! План табличного SELECT хранит описание и позиции столбцов, но не строки.
//! Новый снимок нужен только до завершения материализации проекции.
use crate::parser::select::Comparison;
use crate::{
    evaluate, ColumnType, Description, Error, Expression, Order, Statement, Table, TypedCursor,
    Value,
};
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

impl TablePlan {
    pub(crate) fn execute<'a>(
        &self,
        rows: impl Iterator<Item = &'a [Value]>,
        values: &[i64],
        mut remaining: usize,
    ) -> Result<TypedCursor, Error> {
        if values.len() != self.params.len() {
            return Err(Error("BIND_COUNT"));
        }
        let predicate = self
            .filter
            .as_ref()
            .map(|f| f.bind(values).map(|v| (f, v)))
            .transpose()?;
        // Не копируем данные, пока не убедимся, что проекция поместится.
        // Длина проекции ограничена 32, каждый элемент занимает ровно size_of::<Value>().
        let fixed = size_of::<Vec<Value>>() + self.projection.len() * size_of::<Value>();
        let mut selected = Vec::new();
        for row in rows {
            if let Some((filter, rhs)) = &predicate {
                if !filter.matches(row, rhs) {
                    continue;
                }
            }
            remaining = remaining.checked_sub(fixed).ok_or(Error("RESULT_LIMIT"))?;
            for &column in &self.projection {
                if let Value::Text(text) = &row[column] {
                    remaining = remaining
                        .checked_sub(text.len())
                        .ok_or(Error("RESULT_LIMIT"))?;
                }
            }
            selected.push(row);
        }
        if let Some(order) = &self.order {
            selected.sort_by(|a, b| order.compare(a, b));
        }
        // Ёмкость массива результата равна числу отобранных строк.
        let mut result = Vec::with_capacity(selected.len());
        for row in selected {
            result.push(self.projection.iter().map(|&i| row[i].clone()).collect());
        }
        Ok(TypedCursor {
            rows: result.into_iter(),
        })
    }
}
