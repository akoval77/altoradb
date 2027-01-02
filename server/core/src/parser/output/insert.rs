//! Общая грамматика INSERT до фиксации DDL и при связывании тела.
use super::*;
use crate::parser::ddl::TableName;

pub(super) struct InsertSource {
    target: TableName,
    target_offset: usize,
    values_offset: usize,
    values: Vec<(usize, Operand)>,
}

enum Operand {
    Name(String),
    Literal(Value),
}

impl BlockParser<'_> {
    // INSERT остаётся допустимым именем переменной и помощника.
    pub(super) fn starts_insert(&self) -> Result<bool, Error> {
        let mut tail = self.p.rest;
        Ok(self.p.at(Word("INSERT"))
            && matches!(crate::parser::scan(&mut tail, true)?.0,
                Word(name) if name.eq_ignore_ascii_case("INTO")))
    }

    pub(super) fn insert_syntax(&mut self) -> Result<InsertSource, Error> {
        self.p.expect(Word("INSERT"))?;
        self.p.expect(Word("INTO"))?;
        let (target_offset, target) = self.write_target()?;
        let values_offset = self.offset();
        self.p.expect(Word("VALUES"))?;
        self.p.expect(Symbol(b'('))?;
        let mut values = Vec::new();
        loop {
            if values.len() == 32 {
                return Err(Error("COLUMN_LIMIT"));
            }
            let offset = self.offset();
            let operand = if matches!(self.p.current, Word(_)) && !self.p.at(Word("NULL")) {
                Operand::Name(self.member_name()?)
            } else {
                let Scalar::Literal(value) = self.p.scalar()? else {
                    return Err(SYNTAX);
                };
                Operand::Literal(value)
            };
            values.push((offset, operand));
            if !self.p.consume(Symbol(b','))? {
                break;
            }
        }
        self.p.expect(Symbol(b')'))?;
        Ok(InsertSource {
            target,
            target_offset,
            values_offset,
            values,
        })
    }

    pub(super) fn bind_insert(&mut self, source: InsertSource) -> Result<Action, Error> {
        let table = self.bind_write_target(
            source.target_offset,
            source.target,
            crate::Privilege::Insert,
        )?;
        self.insert_count += 1;
        if table.columns.len() != source.values.len() {
            self.error_offset = Some(source.values_offset);
            return Err(Error("COLUMN_COUNT"));
        }
        let mut values = Vec::with_capacity(table.columns.len());
        for (column, (offset, operand)) in table.columns.iter().zip(source.values) {
            self.error_offset = Some(offset);
            values.push(match operand {
                Operand::Name(name) => {
                    let slot = self.local(&name)?;
                    self.read(slot, column.column_type)?;
                    Expr::Slot(slot)
                }
                Operand::Literal(value) => {
                    package::check_literal(&value, column.column_type)?;
                    Expr::Literal(value)
                }
            });
        }
        self.error_offset = None;
        if table.columns.iter().any(|column| column.primary_key) {
            merge_paths(
                &mut self.on_error[Exception::DupValOnIndex as usize],
                self.assigned,
            );
        }
        Ok(Action::Insert { table, values })
    }
}
