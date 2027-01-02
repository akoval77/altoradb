#![doc = include_str!("../README.md")]
#![doc = include_str!("../tables.md")]
#![doc = include_str!("../select-tables.md")]
#![doc = include_str!("../dictionary.md")]
#![doc = include_str!("../dbms-output.md")]
#![doc = include_str!("../packages.md")]
#![forbid(unsafe_code)]

mod builtin;
mod catalog;
mod checkpoint;
mod cost;
mod date;
mod dbms_output;
mod exact;
mod execution;
mod explain;
mod journal;
mod parameter;
mod parser;
mod result;
mod rows;
mod select;
mod session;
mod storage;
mod table_catalog;
#[cfg(test)]
mod transaction;
pub use cost::join::{
    Existence, JoinDecision, JoinMethod, JoinOptions, JoinReason, JoinSide, MergePolicy,
};
pub use cost::{AccessDecision, AccessReason, TableStats};
pub use date::Date;
pub use dbms_output::DbmsOutput;
pub use exact::{Coeff, DecimalInput, DecimalType};
pub use execution::{Checkpoint, Execution};
pub use explain::{AccessPath, Counters, Operation, PlanNode};
#[cfg(any(test, feature = "typed-codec"))]
pub use journal::codec::typed as typed_codec;
#[cfg(any(test, feature = "journal-test"))]
pub use journal::probe as journal_test;
pub use parameter::Parameter;
pub use parser::output::package::{
    AlterPackage, PackageBody, PackageDependency, PackageError, PackageFunction, PackageMember,
    PackagePart, PackageProcedure, PackageSpecification,
};
pub use parser::{
    dml::DmlPlan,
    output::{BindDirection, BlockError, OutputBind, OutputParam, OutputPlan},
    prepare, PredicateOptions,
};
pub use result::{Descriptor, Nullability, ResultDescription, ResultType, ResultValue};
pub use rows::{RowId, RowSnapshot};
pub use session::{
    CursorId, Database, DatabaseId, Description, Instance, InstanceId, OpenError, Outcome, Session,
    SessionId, StatementId, StatementKind,
};
pub use table_catalog::{
    PackageDdlStatus, PackageInfo, PackageInvalidation, PackagePartInfo, PackageStatus,
    PrincipalId, Privilege, SchemaId, Table, TableColumn, TableId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(&'static str);

impl Error {
    pub fn code(&self) -> &'static str {
        self.0
    }
}

const OVERFLOW: Error = Error("NUMERIC_OVERFLOW");
const TYPE_MISMATCH: Error = Error("TYPE_MISMATCH");

/// Тип таблицы, параметра или совместимого результата. Ширина VARCHAR2 задаётся в байтах UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    Number,
    Varchar2(usize),
    /// Точные типы таблиц доступны в типизированных базах в памяти и на диске.
    Decimal(DecimalType),
    Date,
}

impl ColumnType {
    pub(crate) fn is_exact(self) -> bool {
        matches!(self, Self::Decimal(_) | Self::Date)
    }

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
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Value {
    Number(i64),
    Text(String),
    /// Масштаб всегда задаётся описанием колонки.
    Decimal(Coeff),
    Date(Date),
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
    TextParam(usize, usize),
}

impl Projection {
    fn column_type(&self) -> ColumnType {
        match self {
            Self::Number(_) => ColumnType::Number,
            Self::Text(text) => ColumnType::Varchar2(text.len().max(1)),
            Self::TextParam(_, width) => ColumnType::Varchar2(*width),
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
    result: result::ResultColumns,
    params: Vec<String>,
    bind_types: Vec<ColumnType>,
    branches: Vec<(catalog::Relation, Branch)>,
    order: Option<Order>,
}

impl Statement {
    pub fn columns(&self) -> &[String] {
        &self.result.names
    }

    /// Позиции соответствуют columns(). Размеры учитывают все ветви UNION ALL.
    pub fn column_types(&self) -> &[ColumnType] {
        &self.result.types
    }

    pub fn descriptors(&self) -> &[Descriptor] {
        &self.result.descriptors
    }

    /// Имена без двоеточия, в порядке первого появления в запросе.
    pub fn params(&self) -> &[String] {
        &self.params
    }

    /// Совместимый числовой интерфейс. Для строк используйте execute_typed().
    pub fn execute(&self, values: &[i64]) -> Result<Cursor, Error> {
        let desc = self.result.describe(self.params())?;
        if desc.column_types.iter().any(|ty| *ty != ColumnType::Number) {
            return Err(TYPE_MISMATCH);
        }
        self.execute_typed(values).map(Cursor)
    }

    /// Значения соответствуют params(). Каждый запуск возвращает новый курсор.
    pub fn execute_typed(&self, values: &[i64]) -> Result<TypedCursor, Error> {
        self.physical()
            .execute(values.into(), usize::MAX, &Execution::default())
    }
}

/// Владеет оставшимися строками. Для досрочного закрытия достаточно drop.
pub struct TypedCursor {
    rows: std::vec::IntoIter<Vec<Value>>,
}

fn check_fetch_limit(limit: usize) -> Result<(), Error> {
    if !(1..=1024).contains(&limit) {
        return Err(Error("FETCH_LIMIT"));
    }
    Ok(())
}

impl TypedCursor {
    /// Пустая порция означает конец данных. Ошибка не сдвигает курсор.
    pub fn fetch(&mut self, limit: usize) -> Result<Vec<Vec<Value>>, Error> {
        check_fetch_limit(limit)?;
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
