//! SELECT из таблицы или соединения. К моменту исполнения все имена заменены индексами.
#[cfg(test)]
mod binds;
mod join;
use super::{ddl::TableName, parser, Parser, Token, POSITION, SYNTAX};
use crate::select::{Aggregate, Condition, Filter, Operand, Plan, Projection, TablePlan};
use crate::{ColumnType, Error, Session, TableColumn, Value, TYPE_MISMATCH};
use std::sync::Arc;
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

// При восстановлении план пакета ссылается только на явно указанную таблицу.
// Поиск выполняется от имени владельца в ещё не опубликованном каталоге.
#[derive(Clone, Copy)]
pub(crate) enum Context<'a> {
    Session(&'a Session),
    Recovery(&'a dyn Fn(TableName) -> Result<Arc<crate::Table>, Error>),
}

impl<'a> Context<'a> {
    // Вызывается только для пользовательских таблиц. При восстановлении
    // поиск уже привязан к владельцу пакета, а не к текущей сессии.
    pub(super) fn lookup_select_table(self, name: TableName) -> Result<Arc<crate::Table>, Error> {
        match self {
            Self::Session(session) => session.lookup_table(name, crate::Privilege::Select),
            Self::Recovery(lookup) => lookup(name),
        }
    }

    pub(super) fn lookup_write_table(
        self,
        name: TableName,
        schema: &str,
        privilege: crate::Privilege,
    ) -> Result<Arc<crate::Table>, Error> {
        if !name.in_schema(schema) {
            return Err(Error("NO_TABLE"));
        }
        match self {
            Self::Session(session) => session.lookup_table(name, privilege),
            Self::Recovery(lookup) => lookup(name),
        }
    }

    fn session(self) -> Result<&'a Session, Error> {
        match self {
            Self::Session(session) => Ok(session),
            Self::Recovery(_) => Err(SYNTAX),
        }
    }
}

pub(super) fn prepare_parser(session: &Session, p: &mut Parser<'_>) -> Result<Plan, Error> {
    prepare_select(Context::Session(session), p, true)
}

pub(super) fn prepare_context(context: Context<'_>, p: &mut Parser<'_>) -> Result<Plan, Error> {
    // Вложенный SELECT и восстановление пакета сохраняют прежнюю грамматику.
    prepare_select(context, p, false)
}

fn prepare_select(
    context: Context<'_>,
    p: &mut Parser<'_>,
    standalone: bool,
) -> Result<Plan, Error> {
    // После успешного просмотра вернёмся к SELECT. При ошибке оставим
    // позицию токена, на котором остановился сканер.
    let cursor = (p.current, p.start, p.rest);
    let table = p.at(Word("SELECT")) && user_table(p)?;
    (p.current, p.start, p.rest) = cursor;
    if table {
        p.table_select(context, standalone)
    } else {
        p.query(context.session()?.user()).map(Plan::Builtin)
    }
}

// Определяем источник по первому FROM вне комментариев и литералов.
// Зарезервированные имена во всех схемах разбирает автономный парсер.
fn user_table(p: &mut Parser<'_>) -> Result<bool, Error> {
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

pub(super) fn resolve(fields: &[TableColumn], name: &str) -> Result<usize, Error> {
    fields
        .iter()
        .position(|c| c.name == name)
        .ok_or(Error("UNKNOWN_NAME"))
}

enum Item {
    CountStar,
    Sum(Option<String>, String),
}

struct Totals {
    names: Vec<String>,
    items: Vec<Item>,
}

impl Totals {
    fn resolve<C: Copy>(
        self,
        locate: impl Fn(Option<String>, &str) -> Result<(C, ColumnType), Error>,
    ) -> Result<(Projection<C>, crate::result::ResultColumns), Error> {
        let mut aggregates = Vec::new();
        for item in self.items {
            aggregates.push(match item {
                Item::CountStar => Aggregate::CountStar,
                Item::Sum(qualifier, name) => {
                    let (column, ty) = locate(qualifier, &name)?;
                    let ColumnType::Decimal(ty) = ty else {
                        return Err(TYPE_MISMATCH);
                    };
                    Aggregate::Sum {
                        column,
                        result: crate::DecimalType::new(38, ty.scale().into())?,
                    }
                }
            });
        }
        let mut result = crate::result::ResultColumns::new(
            self.names,
            aggregates.iter().map(|a| a.describe().0).collect(),
        );
        for (desc, aggregate) in result.descriptors.iter_mut().zip(&aggregates) {
            desc.nullability = aggregate.describe().1;
        }
        Ok((Projection::Aggregates(aggregates), result))
    }
}

struct SelectedColumn {
    qualifier: Option<String>,
    name: String,
    alias: Option<String>,
}

impl<'a> Parser<'a> {
    fn at_join(&self) -> bool {
        self.at(Word("JOIN")) || self.at(Word("INNER")) || self.at(Word("LEFT"))
    }

    fn source_alias(&mut self) -> Result<Option<String>, Error> {
        if !matches!(self.current, Word(_))
            || [
                "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "OUTER", "ON", "WHERE", "ORDER",
                "GROUP", "HAVING",
            ]
            .iter()
            .any(|word| self.at(Word(word)))
        {
            return Ok(None);
        }
        self.ddl_name().map(Some)
    }

    fn left_alias(&mut self) -> Result<Option<String>, Error> {
        let alias = self.source_alias()?;
        if alias.is_some() && !self.at_join() {
            return Err(SYNTAX);
        }
        Ok(alias)
    }

    fn column_index(&mut self, fields: &[TableColumn]) -> Result<usize, Error> {
        self.record_reference();
        let start = self.start;
        let name = self.ddl_name()?;
        resolve(fields, &name).inspect_err(|_| self.start = start)
    }

    pub(super) fn comparison_target(
        &mut self,
        fields: &[TableColumn],
    ) -> Result<(usize, Comparison), Error> {
        // Разрешаем сравнение лишь в позиции после столбца WHERE или SET.
        // Для встроенных источников эти символы по-прежнему дают SYNTAX.
        self.comparisons = true;
        let column = self.column_index(fields)?;
        self.comparisons = false;
        let Token::Comparison(op) = self.current else {
            return Err(SYNTAX);
        };
        self.advance()?;
        Ok((column, op))
    }

    fn table_select(&mut self, context: Context<'_>, standalone: bool) -> Result<Plan, Error> {
        let typed_select = standalone && context.session()?.typed_columns();
        self.expect(Word("SELECT"))?;
        let mut columns: Vec<(&str, SelectedColumn)> = Vec::new();
        if !self.consume(Symbol(b'*'))? {
            loop {
                if columns.len() == 32 {
                    return Err(Error("COLUMN_LIMIT"));
                }
                self.record_reference();
                let start = self.start;
                let name = self.ddl_name()?;
                if typed_select
                    && columns.len() <= 1
                    && matches!(name.as_str(), "COUNT" | "SUM")
                    && self.consume(Symbol(b'('))?
                {
                    let group = match columns.pop() {
                        None => None,
                        Some((
                            _,
                            SelectedColumn {
                                qualifier: Some(table),
                                name,
                                alias: None,
                            },
                        )) => Some((table, name)),
                        Some(_) => return Err(SYNTAX),
                    };
                    return self.aggregate_select(context.session()?, name, group);
                }
                let (qualifier, name) = if self.consume(Symbol(b'.'))? {
                    (Some(name), self.ddl_name()?)
                } else {
                    (None, name)
                };
                let alias = if qualifier.is_some() && self.consume(Word("AS"))? {
                    Some(self.ddl_name()?)
                } else {
                    None
                };
                columns.push((
                    start,
                    SelectedColumn {
                        qualifier,
                        name,
                        alias,
                    },
                ));
                if !self.consume(Symbol(b','))? {
                    break;
                }
            }
        }
        self.expect(Word("FROM"))?;
        let source = self.start;
        let name = self.table_name()?;
        let alias = self.source_alias()?;
        if self.at_join() {
            let columns = columns.into_iter().map(|(_, column)| column).collect();
            return self.join_select(
                context.session()?,
                name,
                alias,
                join::Fields::Columns(columns),
                typed_select,
            );
        }
        if let Some(alias) = alias {
            if !standalone {
                return Err(SYNTAX);
            }
            let columns = columns.into_iter().map(|(_, column)| column).collect();
            return self.exists_select(context.session()?, name, alias, columns);
        }
        if let Some(&(start, _)) = columns
            .iter()
            .find(|(_, column)| column.qualifier.is_some())
        {
            self.start = start;
            return Err(SYNTAX);
        }
        let columns = columns
            .into_iter()
            .map(|(start, column)| (start, column.name))
            .collect();
        let typed = context.session().is_ok_and(Session::typed_columns);
        let packages = standalone && context.session().is_ok_and(|s| s.package_dictionary);
        if let Some(view) = name.dictionary(packages) {
            let view = view.for_profile(typed, packages);
            return self
                .select_columns(view, &view.columns(), columns, typed)
                .map(Plan::Dictionary);
        }
        let table = context
            .lookup_select_table(name)
            .inspect_err(|_| self.start = source)?;
        self.select_columns(table.clone(), &table.columns, columns, typed)
            .map(Plan::Table)
    }

    fn aggregate_select(
        &mut self,
        session: &Session,
        mut function: String,
        group: Option<(String, String)>,
    ) -> Result<Plan, Error> {
        let mut names = Vec::new();
        let mut items = Vec::new();
        loop {
            let item = match function.as_str() {
                "COUNT" => {
                    self.expect(Symbol(b'*'))?;
                    Item::CountStar
                }
                "SUM" => {
                    let first = self.ddl_name()?;
                    if self.consume(Symbol(b'.'))? {
                        Item::Sum(Some(first), self.ddl_name()?)
                    } else {
                        Item::Sum(None, first)
                    }
                }
                _ => return Err(SYNTAX),
            };
            self.expect(Symbol(b')'))?;
            names.push(if self.at(Word("AS")) {
                self.alias()?.ok_or(SYNTAX)?.to_ascii_uppercase()
            } else {
                function.clone()
            });
            items.push(item);
            if !self.consume(Symbol(b','))? {
                break;
            }
            let next = self.ddl_name()?;
            if items.len() == 2 || next == function {
                return Err(SYNTAX);
            }
            function = next;
            self.expect(Symbol(b'('))?;
        }
        self.expect(Word("FROM"))?;
        let name = self.table_name()?;
        if name.dictionary(session.package_dictionary).is_some() {
            return Err(SYNTAX);
        }
        let totals = Totals { names, items };
        let alias = self.left_alias()?;
        if self.at_join() {
            return self.join_select(
                session,
                name,
                alias,
                join::Fields::Totals(totals, group),
                true,
            );
        }
        if group.is_some() {
            return Err(SYNTAX);
        }
        let table = session.lookup_table(name, crate::Privilege::Select)?;
        let (projection, result) = totals.resolve(|qualifier, name| {
            if qualifier.is_some() {
                return Err(SYNTAX);
            }
            let i = resolve(&table.columns, name)?;
            Ok((i, table.columns[i].column_type))
        })?;
        let filter = self.table_filter(&table.columns, true)?;
        self.consume(Symbol(b';'))?;
        self.expect(Token::End)?;
        Ok(Plan::Table(TablePlan {
            table,
            result,
            projection,
            params: std::mem::take(&mut self.params),
            bind_types: self.bind_types.take().unwrap_or_default(),
            filter,
            order: None,
        }))
    }

    fn table_filter(
        &mut self,
        fields: &[TableColumn],
        typed: bool,
    ) -> Result<Option<Filter>, Error> {
        if !self.consume(Word("WHERE"))? {
            return Ok(None);
        }
        let first = self.table_comparison(fields)?;
        let second = if typed && self.consume(Word("AND"))? {
            let other = self.table_comparison(fields)?;
            use ColumnType::{Date, Decimal};
            match (
                fields[first.column].column_type,
                fields[other.column].column_type,
            ) {
                (Date, Decimal(_)) | (Decimal(_), Date) => Some(Box::new(other)),
                _ => return Err(SYNTAX),
            }
        } else {
            None
        };
        Ok(Some(Filter { first, second }))
    }

    fn table_comparison(&mut self, fields: &[TableColumn]) -> Result<Condition, Error> {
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
            (ty @ (ColumnType::Date | ColumnType::Decimal(_)), _) => {
                match self.exact_parameter(ty)? {
                    Some(param) => Operand::ExactParam(param),
                    None => Operand::Literal(self.exact_bound(ty)?),
                }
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
        Ok(Condition { column, op, rhs })
    }

    fn select_columns<T>(
        &mut self,
        table: T,
        fields: &[TableColumn],
        columns: Vec<(&'a str, String)>,
        typed: bool,
    ) -> Result<TablePlan<T>, Error> {
        let projection: Vec<usize> = if columns.is_empty() {
            (0..fields.len()).collect()
        } else {
            columns
                .into_iter()
                .map(|(start, name)| resolve(fields, &name).inspect_err(|_| self.start = start))
                .collect::<Result<_, Error>>()?
        };

        let filter = self.table_filter(fields, typed)?;
        let order = if self.consume(Word("ORDER"))? {
            self.expect(Word("BY"))?;
            let column = if let Token::Number(text) = self.current {
                let start = self.start;
                let position = text.parse::<usize>().map_err(|_| POSITION)?;
                self.advance()?;
                *position
                    .checked_sub(1)
                    .and_then(|i| projection.get(i))
                    .ok_or(POSITION)
                    .inspect_err(|_| self.start = start)?
            } else {
                self.column_index(fields)?
            };
            Some(self.direction(column)?)
        } else {
            None
        };
        self.consume(Symbol(b';'))?;
        self.expect(Token::End)?;
        Ok(TablePlan {
            table,
            result: crate::result::ResultColumns::projection(
                projection.iter().map(|&i| &fields[i]),
                typed,
            ),
            projection: Projection::Columns(projection),
            params: std::mem::take(&mut self.params),
            bind_types: self.bind_types.take().unwrap_or_default(),
            filter,
            order,
        })
    }
}
