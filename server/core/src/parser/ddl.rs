//! Разбор одного определения таблицы. Изменения каталога выполняются отдельно.
use super::{parser, Parser, Token, SYNTAX};
use crate::{ColumnType, Error, TableColumn};
use Token::{Symbol, Word};

pub(crate) fn identifier(input: &str) -> Result<String, Error> {
    let name = parser(input)?.ddl_name()?;
    if input.len() != name.len() {
        return Err(SYNTAX);
    }
    Ok(name)
}

pub(crate) type Name = (String, String);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TableName {
    schema: Option<String>,
    table: String,
}

impl TableName {
    pub(super) fn has_schema(&self) -> bool {
        self.schema.is_some()
    }

    pub(super) fn in_schema(&self, schema: &str) -> bool {
        self.schema.as_deref() == Some(schema)
    }

    // Имена источников в хранимом объявлении не зависят от профиля
    // словаря в сессии, создавшей пакет.
    pub(super) fn is_builtin_source(&self) -> bool {
        matches!(self.table.as_str(), "DUAL" | "V$VERSION") || self.dictionary(true).is_some()
    }

    pub(super) fn dictionary(&self, packages: bool) -> Option<crate::select::View> {
        match self.schema.as_deref() {
            None | Some("SYS") => crate::select::View::lookup(&self.table, packages),
            _ => None,
        }
    }

    pub(crate) fn writable(self, session: &crate::Session) -> Result<Self, Error> {
        if self.dictionary(session.package_dictionary).is_some() {
            return Err(Error("BUILTIN_TABLE"));
        }
        Ok(self)
    }

    pub(crate) fn qualified(self) -> Result<Name, Error> {
        Ok((
            self.schema.ok_or(Error("TABLE_SCHEMA_REQUIRED"))?,
            self.table,
        ))
    }

    pub(crate) fn resolve(self, session: &crate::Session) -> Name {
        (
            self.schema
                .unwrap_or_else(|| session.current_schema().to_owned()),
            self.table,
        )
    }
}

pub(crate) enum Ddl {
    Create(TableName, Vec<TableColumn>, Option<String>),
    Drop(TableName),
}

pub(crate) fn parse(sql: &str, typed: bool) -> Result<Ddl, Error> {
    let mut p = parser(sql)?;
    let create = p.consume(Word("CREATE"))?;
    if !create {
        p.expect(Word("DROP"))?;
    }
    p.expect(Word("TABLE"))?;
    let name = p.table_name()?;
    let ddl = if create {
        p.expect(Symbol(b'('))?;
        let mut columns = vec![p.column_definition(typed)?];
        let mut key = None;
        while p.consume(Symbol(b','))? {
            if p.consume(Word("PRIMARY"))? {
                p.expect(Word("KEY"))?;
                p.expect(Symbol(b'('))?;
                key = Some(p.ddl_name()?);
                p.expect(Symbol(b')'))?;
                break;
            }
            if columns.len() == 32 {
                return Err(Error("COLUMN_LIMIT"));
            }
            columns.push(p.column_definition(typed)?);
        }
        p.expect(Symbol(b')'))?;
        Ddl::Create(name, columns, key)
    } else {
        Ddl::Drop(name)
    };
    p.consume(Symbol(b';'))?;
    p.expect(Token::End)?;
    Ok(ddl)
}

pub(crate) fn name(input: &str) -> Result<TableName, Error> {
    let mut p = parser(input)?;
    let name = p.table_name()?;
    p.expect(Token::End)?;
    Ok(name)
}

impl Parser<'_> {
    pub(super) fn ddl_name(&mut self) -> Result<String, Error> {
        let Word(word) = self.current else {
            return Err(SYNTAX);
        };
        let name = word.to_ascii_uppercase();
        if matches!(
            name.as_str(),
            "CREATE"
                | "DROP"
                | "TABLE"
                | "SELECT"
                | "FROM"
                | "WHERE"
                | "ORDER"
                | "BY"
                | "NULL"
                | "NOT"
                | "PRIMARY"
                | "KEY"
                | "NUMBER"
                | "VARCHAR2"
                | "ROWID"
                | "USER"
                | "AS"
                | "UNION"
                | "ALL"
        ) {
            return Err(SYNTAX);
        }
        self.advance()?;
        Ok(name)
    }

    pub(super) fn table_name(&mut self) -> Result<TableName, Error> {
        let first = self.ddl_name()?;
        if self.consume(Symbol(b'.'))? {
            Ok(TableName {
                schema: Some(first),
                table: self.ddl_name()?,
            })
        } else {
            Ok(TableName {
                schema: None,
                table: first,
            })
        }
    }

    fn column_definition(&mut self, typed: bool) -> Result<TableColumn, Error> {
        let name = self.ddl_name()?;
        let column_type = if self.consume(Word("NUMBER"))? {
            if typed && self.at(Symbol(b'(')) {
                let (p, s) = self.dimensions()?;
                ColumnType::Decimal(crate::DecimalType::new(p, s)?)
            } else {
                ColumnType::Number
            }
        } else if typed && self.consume(Word("DATE"))? {
            ColumnType::Date
        } else {
            self.expect(Word("VARCHAR2"))?;
            self.expect(Symbol(b'('))?;
            let Token::Number(n) = self.current else {
                return Err(SYNTAX);
            };
            let width = n
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=4000).contains(n))
                .ok_or(Error("STRING_LENGTH"))?;
            self.advance()?;
            self.expect(Symbol(b')'))?;
            ColumnType::Varchar2(width)
        };
        let not_null = self.consume(Word("NOT"))?;
        if not_null {
            self.expect(Word("NULL"))?;
        }
        let primary_key = self.consume(Word("PRIMARY"))?;
        if primary_key {
            self.expect(Word("KEY"))?;
        }
        Ok(TableColumn {
            name,
            column_type,
            nullable: !not_null && !primary_key,
            primary_key,
        })
    }
}
