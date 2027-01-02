//! Общая грамматика UPDATE, DELETE и присваивания результата до фиксации DDL
//! и при компиляции процедуры. Обе команды принадлежат одной ветви.
use super::*;
use crate::parser::{ddl::TableName, select::resolve};

struct Equality {
    column_offset: usize,
    column: String,
    value_offset: usize,
    value: String,
}

pub(super) struct ChangeSource {
    target_offset: usize,
    target: TableName,
    assignment: Option<Equality>,
    predicates: Vec<Equality>,
    count_offset: usize,
    count: String,
}

impl BlockParser<'_> {
    fn equality_source(&mut self) -> Result<Equality, Error> {
        let column_offset = self.offset();
        let column = self.p.ddl_name()?;
        self.p.expect(Token::Comparison(Comparison::Eq))?;
        Ok(Equality {
            column_offset,
            column,
            value_offset: self.offset(),
            value: self.member_name()?,
        })
    }

    pub(super) fn starts_change(&self) -> Result<bool, Error> {
        Ok(self.starts_statement("UPDATE")? || self.starts_statement("DELETE")?)
    }

    pub(super) fn change_syntax(&mut self) -> Result<ChangeSource, Error> {
        let delete = self.p.consume(Word("DELETE"))?;
        self.p
            .expect(Word(if delete { "FROM" } else { "UPDATE" }))?;
        let (target_offset, target) = self.write_target()?;
        let assignment = if delete {
            None
        } else {
            self.p.expect(Word("SET"))?;
            Some(self.equality_source()?)
        };
        self.p.expect(Word("WHERE"))?;
        let mut predicates = vec![self.equality_source()?];
        self.p.expect(Word("AND"))?;
        loop {
            if predicates.len() == 32 {
                return Err(Error("COLUMN_LIMIT"));
            }
            predicates.push(self.equality_source()?);
            if !self.p.consume(Word("AND"))? {
                break;
            }
        }
        self.p.expect(Symbol(b';'))?;
        let count_offset = self.offset();
        let count = self.member_name()?;
        self.p.expect(Token::Assign)?;
        // Разрешаем % только при чтении следующего токена после SQL.
        self.p.percent_suffix = true;
        let sql = self.p.expect(Word("SQL"));
        self.p.percent_suffix = false;
        sql?;
        self.p.expect(Symbol(b'%'))?;
        self.p.expect(Word("ROWCOUNT"))?;
        if delete {
            self.delete_count += 1;
        } else {
            self.update_count += 1;
        }
        Ok(ChangeSource {
            target_offset,
            target,
            assignment,
            predicates,
            count_offset,
            count,
        })
    }

    fn change_input(&mut self, source: &Equality, ty: ColumnType) -> Result<usize, Error> {
        self.error_offset = Some(source.value_offset);
        let slot = self.local(&source.value)?;
        self.read(slot, ty)?;
        Ok(slot)
    }

    pub(super) fn bind_change(&mut self, source: ChangeSource) -> Result<Action, Error> {
        let table = self.bind_write_target(
            source.target_offset,
            source.target,
            if source.assignment.is_some() {
                crate::Privilege::Update
            } else {
                crate::Privilege::Delete
            },
        )?;
        let columns = &table.columns;
        let key = columns
            .iter()
            .position(|c| c.primary_key)
            .ok_or(Error("NO_PRIMARY_KEY"))?;
        let assignment = if let Some(set) = &source.assignment {
            self.error_offset = Some(set.column_offset);
            let changed = resolve(columns, &set.column)?;
            if changed == key {
                return Err(SYNTAX);
            }
            if columns[changed].column_type != Number {
                return Err(TYPE_MISMATCH);
            }
            Some((changed, self.change_input(set, Number)?))
        } else {
            None
        };
        let mut predicates = Vec::with_capacity(source.predicates.len());
        for test in &source.predicates {
            self.error_offset = Some(test.column_offset);
            let column = resolve(columns, &test.column)?;
            if predicates.is_empty() && column != key {
                return Err(SYNTAX);
            }
            let ty = columns[column].column_type;
            if column == key && ty != Number {
                return Err(TYPE_MISMATCH);
            }
            if predicates.iter().any(|&(c, _)| c == column) {
                return Err(Error("DUPLICATE_COLUMN"));
            }
            predicates.push((column, self.change_input(test, ty)?));
        }
        // При повторном чтении обязательно сравниваем прежнее значение SET.
        if let (Some(set), Some((changed, _))) = (&source.assignment, assignment) {
            if !predicates.iter().any(|&(c, _)| c == changed) {
                self.error_offset = Some(set.column_offset);
                return Err(SYNTAX);
            }
        }
        self.error_offset = Some(source.count_offset);
        self.count_action()?;
        let count_slot = self.local(&source.count)?;
        if let Some(error) = self.locals[count_slot - PARAM_LIMIT].write_error {
            return Err(error);
        }
        self.write(count_slot, Number)?;
        self.error_offset = None;
        Ok(Action::Change {
            table,
            assignment,
            predicates,
            count_slot,
            count_offset: source.count_offset,
        })
    }
}
