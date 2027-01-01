//! Описания физических операторов и счётчики одного запуска.
use crate::{
    execution::BATCH,
    parser::{self, StatementPlan},
    select::Plan,
    Checkpoint, Error, Execution, Session,
};

/// Способ чтения таблицы на один вызов EXPLAIN или анализа SELECT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessPath {
    Auto,
    TableScan,
    IndexRange,
}

impl AccessPath {
    pub(crate) fn check(self, plan: &StatementPlan) -> Result<(), Error> {
        if self != Self::Auto && !matches!(plan, StatementPlan::Select(Plan::Table(_))) {
            return Err(Error("NO_TABLE_ACCESS"));
        }
        Ok(())
    }
}

/// Операция физического плана. Имя таблицы включает схему.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    TableScan(String),
    Join(Box<crate::JoinDecision>),
    IndexRange { table: String, column: String },
    BuiltinScan(&'static str),
    MetadataCount(&'static str),
    Filter,
    Sort,
    Project,
    Aggregate,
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
    /// Цены и причина выбора у источника с применимым вторичным индексом.
    pub access: Option<crate::AccessDecision>,
}

impl Session {
    /// EXPLAIN одного SELECT или INSERT без привязки параметров и выполнения.
    pub fn explain(&self, sql: &str) -> Result<Vec<PlanNode>, Error> {
        self.explain_with_access(sql, AccessPath::Auto)
    }

    /// Оценивает соединение без закрепления снимков и построения хеш-таблицы.
    pub fn explain_with_join(
        &self,
        sql: &str,
        options: crate::JoinOptions,
    ) -> Result<Vec<PlanNode>, Error> {
        let StatementPlan::Select(Plan::Join(query)) =
            parser::statement(self, sql, parser::PrepareMode::Sql)?
        else {
            return Err(Error("NO_JOIN"));
        };
        query.explain(self, options)
    }

    /// Выбор способа чтения для сравнения планов одного табличного SELECT.
    pub fn explain_with_access(
        &self,
        sql: &str,
        access: AccessPath,
    ) -> Result<Vec<PlanNode>, Error> {
        let plan = parser::statement(self, sql, parser::PrepareMode::Sql)?;
        access.check(&plan)?;
        Ok(match plan {
            StatementPlan::Insert(table, _) => {
                let target = format!("{}.{}", table.schema, table.name);
                let node = |operation| PlanNode {
                    operation,
                    estimated_rows: 1,
                    actual: None,
                    access: None,
                };
                vec![node(Operation::Values), node(Operation::Insert(target))]
            }
            StatementPlan::Change(_) | StatementPlan::Output(_) => return Err(Error("SYNTAX")),
            StatementPlan::Select(Plan::Dual(_)) => return Err(crate::TYPE_MISMATCH),
            StatementPlan::Select(Plan::Builtin(statement)) => statement.physical().report(),
            StatementPlan::Select(Plan::Dictionary(query)) => {
                query.dictionary(self, &Execution::default())?.report()
            }
            StatementPlan::Select(Plan::Join(query)) => query.explain(self, Default::default())?,
            StatementPlan::Select(Plan::Table(query)) => self
                .tables()
                .read_rows(self, &query.table, |_, rows, _| query.explain(rows, access))?
                .report(),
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
            access: None,
        }
    }
}

impl Node<&crate::Order> {
    pub(crate) fn sort<T: AsRef<[crate::Value]>>(
        &mut self,
        rows: &mut Vec<T>,
        execution: &Execution<'_>,
    ) -> Result<(), Error> {
        let order = self.op;
        let counters = self.start();
        counters.reads += rows.len();
        sort_by(rows, execution, |a, b| {
            order.compare(a.as_ref(), b.as_ref())
        })?;
        counters.rows += rows.len();
        Ok(())
    }
}

// Ограничиваем интервалы между проверками отмены и при восстановлении
// порядка номеров строк после чтения диапазона, и при ORDER BY.
pub(crate) fn sort_by<T>(
    rows: &mut Vec<T>,
    execution: &Execution<'_>,
    compare: impl Fn(&T, &T) -> std::cmp::Ordering,
) -> Result<(), Error> {
    for chunk in rows.chunks_mut(BATCH) {
        execution.check(Checkpoint::Sort)?;
        chunk.sort_by(&compare);
    }

    // Слияние перемещает строки без копирования значений. При равенстве
    // выбираем левую часть, сохраняя порядок сканирования или UNION ALL.
    let mut width = BATCH;
    let mut merged = Vec::new();
    let mut left = Vec::new();
    while width < rows.len() {
        merged.reserve(rows.len());
        {
            let mut input = rows.drain(..);
            while !input.as_slice().is_empty() {
                left.extend(input.by_ref().take(width));
                let mut a = left.drain(..).peekable();
                let mut b = input.by_ref().take(width).peekable();
                loop {
                    let next = match (a.peek(), b.peek()) {
                        (Some(x), Some(y)) if compare(x, y).is_gt() => b.next(),
                        (Some(_), _) => a.next(),
                        _ => b.next(),
                    };
                    let Some(row) = next else { break };
                    merged.push(row);
                    if merged.len() % BATCH == 0 {
                        execution.check(Checkpoint::Merge)?;
                    }
                }
            }
        }
        std::mem::swap(rows, &mut merged);
        width *= 2;
    }
    Ok(())
}
