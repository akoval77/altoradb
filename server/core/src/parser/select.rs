//! SELECT из таблицы или соединения. К моменту исполнения все имена заменены индексами.
mod join;
use super::{parser, Parser, Token, POSITION, SYNTAX};
use crate::select::{Filter, Operand, Plan, TablePlan};
use crate::{ColumnType, Error, Session, TableColumn, Value, TYPE_MISMATCH};
use Token::{Symbol, Word};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

pub(super) fn comparison(input: &str) -> Result<(Token<'_>, &str), Error> {
    use Comparison::*;
    let (op, len) = match input.as_bytes() {
        [b'<', b'=', ..] => (Le, 2),
        [b'>', b'=', ..] => (Ge, 2),
        [b'<', b'>', ..] => (Ne, 2),
        [b'!', b'=', ..] => (Ne, 2),
        [b'=', ..] => (Eq, 1),
        [b'<', ..] => (Lt, 1),
        [b'>', ..] => (Gt, 1),
        _ => return Err(SYNTAX),
    };
    Ok((Token::Comparison(op), &input[len..]))
}

pub(crate) fn prepare(session: &Session, sql: &str) -> Result<Plan, Error> {
    prepare_parser(session, &mut parser(sql)?)
}

pub(super) fn prepare_parser(session: &Session, p: &mut Parser<'_>) -> Result<Plan, Error> {
    if p.at(Word("SELECT")) && user_table(p.rest)? {
        p.table_select(session)
    } else {
        p.query(session.user()).map(Plan::Builtin)
    }
}

// Определяем источник по первому FROM вне комментариев и литералов.
// Зарезервированные имена во всех схемах разбирает автономный парсер.
fn user_table(sql: &str) -> Result<bool, Error> {
    let mut p = parser(sql)?;
    while !p.at(Token::End) && !p.at(Symbol(b';')) {
        if p.consume(Word("FROM"))? {
            if let Word(mut name) = p.current {
                p.advance()?;
                if p.consume(Symbol(b'.'))? {
                    let Word(table) = p.current else {
                        return Ok(false);
                    };
                    name = table;
                }
                return Ok(
                    !name.eq_ignore_ascii_case("DUAL") && !name.eq_ignore_ascii_case("V$VERSION")
                );
            }
            break;
        }
        p.advance()?;
    }
    Ok(false)
}

fn resolve(fields: &[TableColumn], name: &str) -> Result<usize, Error> {
    fields
        .iter()
        .position(|c| c.name == name)
        .ok_or(Error("UNKNOWN_NAME"))
}

impl Parser<'_> {
    pub(super) fn comparison_target(
        &mut self,
        fields: &[TableColumn],
    ) -> Result<(usize, Comparison), Error> {
        // Разрешаем сравнение лишь в позиции после столбца WHERE или SET.
        // Для встроенных источников эти символы по-прежнему дают SYNTAX.
        self.comparisons = true;
        let column = resolve(fields, &self.ddl_name()?)?;
        self.comparisons = false;
        let Token::Comparison(op) = self.current else {
            return Err(SYNTAX);
        };
        self.advance()?;
        Ok((column, op))
    }

    fn table_select(&mut self, session: &Session) -> Result<Plan, Error> {
        self.expect(Word("SELECT"))?;
        let mut columns = Vec::new();
        if !self.consume(Symbol(b'*'))? {
            loop {
                if columns.len() == 32 {
                    return Err(Error("COLUMN_LIMIT"));
                }
                let name = self.ddl_name()?;
                columns.push(if self.consume(Symbol(b'.'))? {
                    (Some(name), self.ddl_name()?)
                } else {
                    (None, name)
                });
                if !self.consume(Symbol(b','))? {
                    break;
                }
            }
        }
        self.expect(Word("FROM"))?;
        let name = self.table_name()?;
        if self.at(Word("JOIN")) || self.at(Word("INNER")) {
            return self.join_select(session, name, columns);
        }
        if columns.iter().any(|(qualifier, _)| qualifier.is_some()) {
            return Err(SYNTAX);
        }
        let columns = columns.into_iter().map(|(_, name)| name).collect();
        if let Some(view) = name.dictionary() {
            return self
                .select_columns(view, &view.columns(), columns)
                .map(Plan::Dictionary);
        }
        let table = session.lookup_table(name, crate::Privilege::Select)?;
        self.select_columns(table.clone(), &table.columns, columns)
            .map(Plan::Table)
    }

    fn select_columns<T>(
        &mut self,
        table: T,
        fields: &[TableColumn],
        mut columns: Vec<String>,
    ) -> Result<TablePlan<T>, Error> {
        if columns.is_empty() {
            columns.extend(fields.iter().map(|c| c.name.clone()));
        }
        let projection = columns
            .iter()
            .map(|name| resolve(fields, name))
            .collect::<Result<Vec<_>, _>>()?;
        let column_types = projection.iter().map(|&i| fields[i].column_type).collect();

        let filter = if self.consume(Word("WHERE"))? {
            let (column, op) = self.comparison_target(fields)?;
            let rhs = match (fields[column].column_type, self.current) {
                (ColumnType::Varchar2(_), Token::Text(raw)) => {
                    let text = raw.replace("''", "'");
                    if text.len() > 4000 {
                        return Err(Error("STRING_LENGTH"));
                    }
                    self.advance()?;
                    Operand::Literal(if text.is_empty() {
                        Value::Null
                    } else {
                        Value::Text(text)
                    })
                }
                (ColumnType::Number, Token::Text(_)) | (ColumnType::Varchar2(_), _) => {
                    return Err(TYPE_MISMATCH)
                }
                (ColumnType::Number, _) => {
                    let mut expr = Vec::new();
                    self.expression(&mut expr, 0, 0)?;
                    Operand::Number(expr)
                }
            };
            Some(Filter { column, op, rhs })
        } else {
            None
        };
        let order = if self.consume(Word("ORDER"))? {
            self.expect(Word("BY"))?;
            let column = if let Token::Number(text) = self.current {
                let position = text.parse::<usize>().map_err(|_| POSITION)?;
                self.advance()?;
                *projection
                    .get(position.checked_sub(1).ok_or(POSITION)?)
                    .ok_or(POSITION)?
            } else {
                resolve(fields, &self.ddl_name()?)?
            };
            Some(self.direction(column)?)
        } else {
            None
        };
        self.consume(Symbol(b';'))?;
        self.expect(Token::End)?;
        Ok(TablePlan {
            table,
            columns,
            column_types,
            projection,
            params: std::mem::take(&mut self.params),
            filter,
            order,
        })
    }
}
