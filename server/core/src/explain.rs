//! Описания физических операторов и счётчики одного запуска.
use crate::{parser, select::Plan, Error, Session};

/// Операция физического плана. Имя таблицы включает схему.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    TableScan(String),
    BuiltinScan(&'static str),
    MetadataCount(&'static str),
    Filter,
    Sort,
    Project,
    UnionAll(usize),
    Values,
    Insert(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub starts: usize,
    /// Строки на выходе оператора.
    pub rows: usize,
    /// Строки на входе оператора, у сканирования — из источника.
    pub reads: usize,
}

/// Дочерние узлы предшествуют родителю. EXPLAIN оставляет actual пустым.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanNode {
    pub operation: Operation,
    pub estimated_rows: usize,
    pub actual: Option<Counters>,
}

impl Session {
    /// EXPLAIN одного SELECT или INSERT без привязки параметров и выполнения.
    pub fn explain(&self, sql: &str) -> Result<Vec<PlanNode>, Error> {
        if parser::is_insert(sql)? {
            let insert = parser::insert::parse_values(sql)?;
            let (schema, name) = &insert.name;
            let target = format!("{schema}.{name}");
            if self.table(&target)?.columns.len() != insert.width() {
                return Err(Error("COLUMN_COUNT"));
            }
            let node = |operation| PlanNode {
                operation,
                estimated_rows: 1,
                actual: None,
            };
            return Ok(vec![
                node(Operation::Values),
                node(Operation::Insert(target)),
            ]);
        }
        Ok(match parser::select::prepare(self, sql)? {
            Plan::Builtin(statement) => statement.physical().report(),
            Plan::Table(query) => {
                let count = self
                    .tables()
                    .read_rows(&query.table, |_, rows| Ok(rows.len()))?;
                query.physical(count).report()
            }
        })
    }
}

/// Исполняемый оператор с типизированными аргументами. Счётчики живут
/// только в физическом плане одного запуска и не попадают в подготовку.
pub(crate) struct Node<T> {
    pub op: T,
    estimated_rows: usize,
    actual: Option<Counters>,
}

impl<T> Node<T> {
    pub fn new(op: T, estimated_rows: usize) -> Self {
        Self {
            op,
            estimated_rows,
            actual: None,
        }
    }

    pub fn start(&mut self) -> &mut Counters {
        let counters = self.actual.get_or_insert_default();
        counters.starts += 1;
        counters
    }

    pub fn into_report(self, operation: Operation) -> PlanNode {
        PlanNode {
            operation,
            estimated_rows: self.estimated_rows,
            actual: self.actual,
        }
    }
}

impl Node<&crate::Order> {
    pub(crate) fn sort<T: AsRef<[crate::Value]>>(&mut self, rows: &mut [T]) {
        let order = self.op;
        let counters = self.start();
        counters.reads += rows.len();
        rows.sort_by(|a, b| order.compare(a.as_ref(), b.as_ref()));
        counters.rows += rows.len();
    }
}
