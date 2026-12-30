//! INSERT INTO [схема.]таблица VALUES (...) для одной полной строки.
use super::{ddl::Name, parser, Parser, Token, SYNTAX};
use crate::{Error, Value, OVERFLOW};
use Token::{Symbol, Word};

const BIND_COUNT: Error = Error("BIND_COUNT");

pub(crate) fn parse(sql: &str, binds: &[Value]) -> Result<(Name, Vec<Value>), Error> {
    let mut p = parser(sql)?;
    p.expect(Word("INSERT"))?;
    p.expect(Word("INTO"))?;
    let name = p.table_name()?;
    p.expect(Word("VALUES"))?;
    p.expect(Symbol(b'('))?;
    let mut row = vec![p.scalar()?.bind(binds)?];
    while p.consume(Symbol(b','))? {
        if row.len() == 32 {
            return Err(Error("COLUMN_LIMIT"));
        }
        row.push(p.scalar()?.bind(binds)?);
    }
    p.expect(Symbol(b')'))?;
    p.consume(Symbol(b';'))?;
    p.expect(Token::End)?;
    if p.params.len() != binds.len() {
        return Err(BIND_COUNT);
    }
    Ok((name, row))
}

#[derive(Debug)]
pub(super) enum Scalar {
    Literal(Value),
    Bind(usize),
}

impl Scalar {
    pub(super) fn bind(&self, binds: &[Value]) -> Result<Value, Error> {
        let value = match self {
            Self::Literal(value) => value,
            Self::Bind(index) => binds.get(*index).ok_or(BIND_COUNT)?,
        };
        match value {
            Value::Text(s) if s.len() > 4000 => Err(Error("STRING_LENGTH")),
            Value::Text(s) if s.is_empty() => Ok(Value::Null),
            value => Ok(value.clone()),
        }
    }
}

impl Parser<'_> {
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
