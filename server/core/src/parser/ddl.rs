//! Разбор одного определения таблицы. Изменения каталога выполняются отдельно.
use super::{parser, Parser, Token, SYNTAX};
use crate::{ColumnType, Error, TableColumn};
use Token::{Symbol, Word};

pub(crate) type Name = (String, String);

pub(crate) enum Ddl {
    Create(Name, Vec<TableColumn>, Option<String>),
    Drop(Name),
}

pub(crate) fn parse(sql: &str) -> Result<Ddl, Error> {
    let mut p = parser(sql)?;
    let create = p.consume(Word("CREATE"))?;
    if !create {
        p.expect(Word("DROP"))?;
    }
    p.expect(Word("TABLE"))?;
    let name = p.table_name()?;
    let ddl = if create {
        p.expect(Symbol(b'('))?;
        let mut columns = vec![p.column_definition()?];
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
            columns.push(p.column_definition()?);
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

pub(crate) fn name(input: &str) -> Result<Name, Error> {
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

    pub(super) fn table_name(&mut self) -> Result<Name, Error> {
        let first = self.ddl_name()?;
        if self.consume(Symbol(b'.'))? {
            Ok((first, self.ddl_name()?))
        } else {
            Ok(("ALTORA".into(), first))
        }
    }

    fn column_definition(&mut self) -> Result<TableColumn, Error> {
        let name = self.ddl_name()?;
        let column_type = if self.consume(Word("NUMBER"))? {
            ColumnType::Number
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
