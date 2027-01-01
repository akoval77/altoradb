//! INSERT INTO [схема.]таблица VALUES (...) для одной полной строки.
use super::{ddl::TableName, parser, Parser, Token, SYNTAX};
use crate::{
    exact::{ExactCell, ExactParam, ExactType},
    parameter::Binds,
    result::dual::Item,
    ColumnType, DecimalInput, Error, Table, Value, OVERFLOW, TYPE_MISMATCH,
};
use Token::{Symbol, Word};

const BIND_COUNT: Error = Error("BIND_COUNT");

pub(crate) struct Insert {
    pub params: Vec<String>,
    row: Vec<Scalar>,
}

impl Insert {
    pub fn width(&self) -> usize {
        self.row.len()
    }

    pub fn bind(&self, table: &Table, binds: Binds<'_>) -> Result<Vec<Value>, Error> {
        if self.params.len() != binds.len() {
            return Err(BIND_COUNT);
        }
        // У прямого INSERT ошибки привязок предшествуют проверке ширины
        // в Rows::validate_values. Не отбрасываем лишние значения через zip.
        self.row
            .iter()
            .enumerate()
            .map(|(i, item)| item.assign(table, i, binds))
            .collect()
    }
}

pub(crate) fn parse_values(
    sql: &str,
    session: &crate::Session,
) -> Result<(TableName, Insert), Error> {
    let typed = session.typed_columns();
    let mut p = parser(sql)?;
    p.expect(Word("INSERT"))?;
    p.expect(Word("INTO"))?;
    let name = p.table_name()?.writable(session)?;
    p.expect(Word("VALUES"))?;
    p.expect(Symbol(b'('))?;
    let mut row = vec![p.assignment(typed)?];
    while p.consume(Symbol(b','))? {
        if row.len() == 32 {
            return Err(Error("COLUMN_LIMIT"));
        }
        row.push(p.assignment(typed)?);
    }
    p.expect(Symbol(b')'))?;
    p.consume(Symbol(b';'))?;
    p.expect(Token::End)?;
    Ok((
        name,
        Insert {
            params: p.params,
            row,
        },
    ))
}

#[derive(Debug)]
pub(super) enum Scalar {
    Literal(Value),
    Exact(ExactType, ExactCell),
    Bind(usize),
}

impl Scalar {
    pub(super) fn assign(
        &self,
        table: &Table,
        index: usize,
        binds: Binds<'_>,
    ) -> Result<Value, Error> {
        let target = table
            .columns
            .get(index)
            .map(|column| column.column_type)
            .ok_or(Error("COLUMN_COUNT"));
        match self {
            Self::Exact(ty, cell) => ty.assign(cell, target?),
            Self::Bind(i) => {
                if let Some(n) = binds.decimal(*i) {
                    return n.assign(target?);
                }
                match binds.value(*i)? {
                    Value::Date(d) => ExactType::Date.assign(&ExactCell::Date(*d), target?),
                    Value::Number(n)
                        if matches!(binds, Binds::Typed(_))
                            && matches!(target?, ColumnType::Decimal(_)) =>
                    {
                        DecimalInput::new(i128::from(*n), 0)?.assign(target?)
                    }
                    _ => self.bind(binds),
                }
            }
            Self::Literal(_) => self.bind(binds),
        }
    }

    pub(super) fn bind(&self, binds: Binds<'_>) -> Result<Value, Error> {
        let value = match self {
            Self::Exact(..) => return Err(TYPE_MISMATCH),
            Self::Literal(value) => value,
            Self::Bind(index) => binds.value(*index)?,
        };
        match value {
            Value::Decimal(_) | Value::Date(_) => Err(TYPE_MISMATCH),
            Value::Text(s) if s.len() > 4000 => Err(Error("STRING_LENGTH")),
            Value::Text(s) if s.is_empty() => Ok(Value::Null),
            value => Ok(value.clone()),
        }
    }
}

impl Parser<'_> {
    pub(super) fn assignment(&mut self, typed: bool) -> Result<Scalar, Error> {
        if typed {
            if let Some(Item::Exact(ty, value)) = self.constant()? {
                return Ok(Scalar::Exact(ty, value));
            }
        }
        self.scalar()
    }

    pub(super) fn exact_parameter(
        &mut self,
        target: ColumnType,
    ) -> Result<Option<ExactParam>, Error> {
        let Token::Bind(name) = self.current else {
            return Ok(None);
        };
        let ty = match target {
            ColumnType::Date if self.predicates.date => ExactType::Date,
            ColumnType::Decimal(d) if self.predicates.number => ExactType::Decimal(d),
            _ => return Ok(None),
        };
        let slot = self.typed_param(name, target)?;
        self.advance()?;
        Ok(Some(ExactParam { slot, ty }))
    }

    pub(super) fn exact_bound(&mut self, target: ColumnType) -> Result<Value, Error> {
        if self.consume(Word("NULL"))? {
            return Ok(Value::Null);
        }
        let Some(Item::Exact(ty, value)) = self.constant()? else {
            return Err(TYPE_MISMATCH);
        };
        ty.bound(value, target)
    }

    pub(super) fn scalar(&mut self) -> Result<Scalar, Error> {
        let value = match self.current {
            Token::Bind(name) => {
                let index = self.param(name)?;
                self.advance()?;
                return Ok(Scalar::Bind(index));
            }
            Token::Text(raw) => Value::Text(raw.replace("''", "'")),
            Word(word) if word.eq_ignore_ascii_case("NULL") => Value::Null,
            _ => {
                let negative = self.consume(Symbol(b'-'))?;
                if !negative {
                    self.consume(Symbol(b'+'))?;
                }
                let Token::Number(raw) = self.current else {
                    return Err(SYNTAX);
                };
                let n = raw.parse::<i128>().map_err(|_| OVERFLOW)?;
                Value::Number(i64::try_from(if negative { -n } else { n }).map_err(|_| OVERFLOW)?)
            }
        };
        self.advance()?;
        Ok(Scalar::Literal(value))
    }
}
