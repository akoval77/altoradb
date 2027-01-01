//! Один UPDATE или DELETE. Позиции параметров общие для SET и WHERE.
use super::{insert::Scalar, parser, select::Comparison, Token, SYNTAX};
use crate::{
    evaluate, exact::ExactParam, parameter::Binds, select::Predicate, ColumnType, Error, Execution,
    Expression, Op, Privilege, Session, Table, Value, TYPE_MISMATCH,
};
use std::sync::Arc;
use Token::{Symbol, Word};

/// Повторно исполняемый оператор изменения строк конкретной таблицы.
pub struct DmlPlan {
    table: Arc<Table>,
    params: Vec<String>,
    assignment: Option<(usize, Scalar)>,
    column: usize,
    op: Comparison,
    rhs: Operand,
}

// План может пережить отзыв прав. Даже отладочный вывод не должен
// раскрывать определение таблицы или значения выражений.
impl std::fmt::Debug for DmlPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmlPlan")
            .field("kind", &self.kind())
            .field("parameter_count", &self.params.len())
            .finish_non_exhaustive()
    }
}

impl DmlPlan {
    pub(crate) fn kind(&self) -> crate::StatementKind {
        if self.assignment.is_some() {
            crate::StatementKind::Update
        } else {
            crate::StatementKind::Delete
        }
    }

    pub(crate) fn target(&self) -> (&Table, Privilege) {
        (&self.table, privilege(self.assignment.is_some()))
    }

    /// Имена без двоеточия, в порядке первого появления в операторе.
    pub fn params(&self) -> &[String] {
        &self.params
    }
}

fn privilege(update: bool) -> Privilege {
    if update {
        Privilege::Update
    } else {
        Privilege::Delete
    }
}

#[derive(Debug)]
enum Operand {
    Scalar(Scalar),
    Bound(Value),
    ExactParam(ExactParam),
    Number(Expression),
}

impl Operand {
    fn bind(
        &self,
        values: Binds<'_>,
        op: Comparison,
        target: ColumnType,
    ) -> Result<Predicate, Error> {
        let rhs = match self {
            Self::Bound(value) => Ok(value.clone()),
            Self::ExactParam(param) => return param.bind(values, op),
            Self::Scalar(value) => value.bind(values),
            Self::Number(expr) => {
                // В SET может быть строковая привязка. Проверяем только параметры
                // выражения, сохраняя их позиции в общем массиве.
                let mut numbers = vec![0; values.len()];
                let mut null = false;
                for op in expr {
                    if let Op::Param(i) = op {
                        match values.operand(*i)?.as_ref() {
                            Value::Number(n) => numbers[*i] = *n,
                            Value::Null => null = true,
                            Value::Text(s) if s.is_empty() => null = true,
                            _ => return Err(TYPE_MISMATCH),
                        }
                    }
                }
                if null {
                    Ok(Value::Null)
                } else {
                    evaluate(expr, &numbers, &mut Vec::new()).map(Value::Number)
                }
            }
        }?;
        match (target, &rhs) {
            (_, Value::Null)
            | (ColumnType::Decimal(_), Value::Decimal(_))
            | (ColumnType::Date, Value::Date(_))
            | (ColumnType::Number, Value::Number(_))
            | (ColumnType::Varchar2(_), Value::Text(_)) => Ok(Predicate::Compare(op, rhs)),
            _ => Err(TYPE_MISMATCH),
        }
    }
}

impl Session {
    /// Разбирает UPDATE с одним присваиванием или DELETE. WHERE обязателен.
    pub fn prepare_dml(&self, sql: &str) -> Result<DmlPlan, Error> {
        self.parse_dml(parser(sql)?)
    }

    pub(super) fn parse_dml(&self, mut p: super::Parser<'_>) -> Result<DmlPlan, Error> {
        let update = p.consume(Word("UPDATE"))?;
        if !update {
            p.expect(Word("DELETE"))?;
            p.expect(Word("FROM"))?;
        }
        let table = self.lookup_table(p.table_name()?.writable(self)?, privilege(update))?;
        let assignment = if update {
            p.expect(Word("SET"))?;
            let (column, op) = p.comparison_target(&table.columns)?;
            if op != Comparison::Eq {
                return Err(SYNTAX);
            }
            Some((column, p.assignment(self.typed_columns())?))
        } else {
            None
        };
        p.expect(Word("WHERE"))?;
        let (column, op) = p.comparison_target(&table.columns)?;
        let target = table.columns[column].column_type;
        let rhs = if let Some(param) = p.exact_parameter(target)? {
            Operand::ExactParam(param)
        } else if target.is_exact() {
            Operand::Bound(p.exact_bound(target)?)
        } else if target == ColumnType::Number
            && !p.at(Word("NULL"))
            && !matches!(p.current, Token::Text(_))
        {
            let mut expr = Vec::new();
            p.expression(&mut expr, 0, 0)?;
            Operand::Number(expr)
        } else {
            Operand::Scalar(p.scalar()?)
        };
        p.consume(Symbol(b';'))?;
        p.expect(Token::End)?;
        Ok(DmlPlan {
            table,
            params: p.params,
            assignment,
            column,
            op,
            rhs,
        })
    }

    /// Возвращает число подходящих строк, включая присваивания прежнего значения.
    pub fn execute_dml(&mut self, plan: &DmlPlan, values: &[Value]) -> Result<u64, Error> {
        self.apply_dml(plan, Binds::Legacy(values), &Execution::default())
    }

    pub(crate) fn apply_dml(
        &self,
        plan: &DmlPlan,
        values: Binds<'_>,
        execution: &Execution<'_>,
    ) -> Result<u64, Error> {
        let (target, action) = plan.target();
        self.write_rows(
            crate::table_catalog::Target::Plan(target),
            action,
            execution,
            |table, rows, view, next| {
                if values.len() != plan.params.len() {
                    return Err(Error("BIND_COUNT"));
                }
                let assignment = plan
                    .assignment
                    .as_ref()
                    .map(|(column, value)| {
                        value.assign(table, *column, values).map(|v| (*column, v))
                    })
                    .transpose()?;
                let predicate =
                    plan.rhs
                        .bind(values, plan.op, table.columns[plan.column].column_type)?;
                rows.change(table, view, next, assignment.as_ref(), execution, |row| {
                    predicate.matches(&row[plan.column])
                })
            },
        )
    }
}
