#![doc = include_str!("../README.md")]
#![doc = include_str!("../tables.md")]
#![doc = include_str!("../select-tables.md")]
#![doc = include_str!("../dbms-output.md")]
#![forbid(unsafe_code)]

mod catalog;
mod dbms_output;
mod parser;
mod rows;
mod select;
mod session;
mod storage;
mod table_catalog;
#[cfg(test)]
mod transaction;
pub use dbms_output::DbmsOutput;
pub use parser::{dml::DmlPlan, prepare};
pub use rows::{RowId, RowSnapshot};
pub use session::{
    CursorId, Database, DatabaseId, Description, Instance, InstanceId, Session, SessionId,
    StatementId,
};
pub use table_catalog::{Table, TableColumn, TableId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(&'static str);

impl Error {
    pub fn code(&self) -> &'static str {
        self.0
    }
}

const OVERFLOW: Error = Error("NUMERIC_OVERFLOW");
const TYPE_MISMATCH: Error = Error("TYPE_MISMATCH");

/// Тип результата. Ширина VARCHAR2 задаётся в байтах UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    Number,
    Varchar2(usize),
}

impl ColumnType {
    fn merge(self, other: Self) -> Result<Self, Error> {
        match (self, other) {
            (Self::Number, Self::Number) => Ok(Self::Number),
            (Self::Varchar2(a), Self::Varchar2(b)) => Ok(Self::Varchar2(a.max(b))),
            _ => Err(TYPE_MISMATCH),
        }
    }
}

/// При сортировке по возрастанию NULL идёт после остальных значений.
/// План исключает сравнение чисел со строками в одной колонке.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Value {
    Number(i64),
    Text(String),
    Null,
}

/// Выражение в обратной польской записи. Длинные цепочки операций
/// исполняются и освобождаются без рекурсии.
type Expression = Vec<Op>;

#[derive(Debug)]
enum Op {
    Literal(i64),
    Param(usize),
    Negate,
    Binary(Binary),
}

#[derive(Debug)]
enum Binary {
    Add,
    Subtract,
    Multiply,
    Divide,
}

impl Binary {
    fn apply(&self, left: i64, right: i64) -> Result<i64, Error> {
        match self {
            Self::Add => left.checked_add(right),
            Self::Subtract => left.checked_sub(right),
            Self::Multiply => left.checked_mul(right),
            Self::Divide => {
                if right == 0 {
                    return Err(Error("DIVISION_BY_ZERO"));
                }
                if left.checked_rem(right).ok_or(OVERFLOW)? != 0 {
                    return Err(Error("FRACTIONAL_RESULT"));
                }
                left.checked_div(right)
            }
        }
        .ok_or(OVERFLOW)
    }
}

fn evaluate(expr: &Expression, values: &[i64], stack: &mut Vec<i64>) -> Result<i64, Error> {
    // Разбор добавляет операцию после всех её аргументов. В конце
    // выражения остаётся одно значение, и стек готов к повторному использованию.
    const INVALID_PLAN: Error = Error("INVALID_PLAN");
    for op in expr {
        let result = match op {
            Op::Literal(value) => *value,
            Op::Param(index) => values[*index],
            Op::Negate => stack
                .pop()
                .ok_or(INVALID_PLAN)?
                .checked_neg()
                .ok_or(OVERFLOW)?,
            Op::Binary(binary) => {
                let right = stack.pop().ok_or(INVALID_PLAN)?;
                let left = stack.pop().ok_or(INVALID_PLAN)?;
                binary.apply(left, right)?
            }
        };
        stack.push(result);
    }
    if stack.len() != 1 {
        return Err(INVALID_PLAN);
    }
    stack.pop().ok_or(INVALID_PLAN)
}

struct Order {
    column: usize,
    descending: bool,
}

impl Order {
    fn compare(&self, a: &[Value], b: &[Value]) -> std::cmp::Ordering {
        let cmp = a[self.column].cmp(&b[self.column]);
        if self.descending {
            cmp.reverse()
        } else {
            cmp
        }
    }
}

enum Projection {
    Number(Expression),
    Text(String),
    Column(catalog::Column),
}

impl Projection {
    fn column_type(&self) -> ColumnType {
        match self {
            Self::Number(_) => ColumnType::Number,
            Self::Text(text) => ColumnType::Varchar2(text.len().max(1)),
            Self::Column(column) => {
                ColumnType::Varchar2(column.values.iter().map(|s| s.len()).max().unwrap_or(1))
            }
        }
    }
}

enum Branch {
    Project(Vec<Projection>),
    CountStar,
}

impl Branch {
    fn column_types(&self) -> Vec<ColumnType> {
        match self {
            Self::Project(items) => items.iter().map(Projection::column_type).collect(),
            Self::CountStar => vec![ColumnType::Number],
        }
    }
}

/// План запроса. У каждой ветви свой источник данных.
pub struct Statement {
    columns: Vec<String>,
    column_types: Vec<ColumnType>,
    params: Vec<String>,
    branches: Vec<(catalog::Relation, Branch)>,
    order: Option<Order>,
}

impl Statement {
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// Позиции соответствуют columns(). Размеры учитывают все ветви UNION ALL.
    pub fn column_types(&self) -> &[ColumnType] {
        &self.column_types
    }

    /// Имена без двоеточия, в порядке первого появления в запросе.
    pub fn params(&self) -> &[String] {
        &self.params
    }

    /// Совместимый числовой интерфейс. Для строк используйте execute_typed().
    pub fn execute(&self, values: &[i64]) -> Result<Cursor, Error> {
        if self.column_types.iter().any(|ty| *ty != ColumnType::Number) {
            return Err(TYPE_MISMATCH);
        }
        self.execute_typed(values).map(Cursor)
    }

    /// Значения соответствуют params(). Каждый запуск возвращает новый курсор.
    pub fn execute_typed(&self, values: &[i64]) -> Result<TypedCursor, Error> {
        if values.len() != self.params.len() {
            return Err(Error("BIND_COUNT"));
        }
        let mut stack = Vec::new();
        let mut rows = Vec::with_capacity(self.branches.len());
        for (source, branch) in &self.branches {
            match branch {
                Branch::Project(items) => {
                    for index in 0..source.row_count {
                        let mut row = Vec::with_capacity(items.len());
                        for item in items {
                            row.push(match item {
                                Projection::Number(expr) => {
                                    Value::Number(evaluate(expr, values, &mut stack)?)
                                }
                                Projection::Text(text) if text.is_empty() => Value::Null,
                                Projection::Text(text) => Value::Text(text.clone()),
                                Projection::Column(column) => {
                                    Value::Text(column.values[index].into())
                                }
                            });
                        }
                        rows.push(row);
                    }
                }
                Branch::CountStar => rows.push(vec![Value::Number(source.row_count as i64)]),
            }
        }
        if let Some(order) = &self.order {
            rows.sort_by(|a, b| order.compare(a, b));
        }
        Ok(TypedCursor {
            rows: rows.into_iter(),
        })
    }
}

/// Владеет оставшимися строками. Для досрочного закрытия достаточно drop.
pub struct TypedCursor {
    rows: std::vec::IntoIter<Vec<Value>>,
}

impl TypedCursor {
    /// Пустая порция означает конец данных. Ошибка не сдвигает курсор.
    pub fn fetch(&mut self, limit: usize) -> Result<Vec<Vec<Value>>, Error> {
        if !(1..=1024).contains(&limit) {
            return Err(Error("FETCH_LIMIT"));
        }
        Ok(self.rows.by_ref().take(limit).collect())
    }
}

/// Числовой курсор, возвращаемый Statement::execute().
pub struct Cursor(TypedCursor);

impl Cursor {
    pub fn fetch(&mut self, limit: usize) -> Result<Vec<Vec<i64>>, Error> {
        self.0
            .fetch(limit)?
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::Number(n) => Ok(n),
                        _ => Err(TYPE_MISMATCH),
                    })
                    .collect()
            })
            .collect()
    }
}
