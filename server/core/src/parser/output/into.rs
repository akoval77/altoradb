//! Внешние имена регистрируем в порядке исходного текста. Номера
//! параметров вложенного запроса принадлежат только его плану.
use super::*;
use crate::select::Plan;

pub(super) struct CursorSource {
    pub start: usize,
    pub end: usize,
    pub source: usize,
    pub fields: Vec<usize>,
}

pub(super) struct BoundQuery {
    pub plan: Plan,
    pub inputs: Vec<usize>,
}

// Запись существует только при связывании. Порядок полей даёт определение
// таблицы (%ROWTYPE) или проекция курсора. Право записи хранится в Local.
pub(super) struct Record<'a> {
    pub name: &'a str,
    pub first: usize,
    pub fields: Vec<String>,
}

impl Record<'_> {
    pub(super) fn field(&self, name: &str) -> Result<usize, Error> {
        self.fields
            .iter()
            .position(|f| f.eq_ignore_ascii_case(name))
            .map(|i| self.first + i)
            .ok_or(Error("UNKNOWN_NAME"))
    }
}

pub(super) struct CursorFor {
    pub query: BoundQuery,
    pub first: usize,
    pub types: Vec<ColumnType>,
    pub body: Vec<Step>,
}

pub(super) struct SelectInto {
    pub plan: Plan,
    pub inputs: Vec<usize>,
    pub targets: Vec<(usize, usize)>,
}

impl<'a> BlockParser<'a> {
    fn query_token(&mut self) -> Result<(), Error> {
        match self.p.current {
            Token::Bind(name) => {
                let slot = self.slot(name)?;
                self.read(slot, Number)?;
            }
            Token::End | Symbol(b';') => return Err(SYNTAX),
            _ => {}
        }
        self.p.advance()
    }

    // Поле остаётся скалярной целью. Весь ряд слотов доступен только
    // для локальной записи, у индекса курсора прежние правила target().
    fn record_target(&self) -> Result<Option<std::ops::Range<usize>>, Error> {
        let Word(name) = self.p.current else {
            return Ok(None);
        };
        let Some(expression::Binding::Record(index)) = self.binding(name) else {
            return Ok(None);
        };
        let record = &self.records[index];
        let mut tail = self.p.rest;
        if self.locals[record.first - PARAM_LIMIT]
            .write_error
            .is_some()
            || crate::parser::scan(&mut tail, true)?.0 == Symbol(b'.')
        {
            return Ok(None);
        }
        Ok(Some(record.first..record.first + record.fields.len()))
    }

    pub(super) fn select_into(&mut self) -> Result<Action, Error> {
        let start = self.offset();
        self.p.advance()?;
        while !self.p.at(Word("INTO")) {
            if self.p.at(Word("FROM")) {
                return Err(SYNTAX);
            }
            self.query_token()?;
        }
        let into = self.offset();
        self.p.advance()?;
        let mut targets = Vec::new();
        loop {
            let offset = self.offset();
            if targets.len() == 32 {
                return Err(Error("COLUMN_LIMIT"));
            }
            if let Some(fields) = self.record_target()? {
                self.p.advance()?;
                if !targets.is_empty() || self.p.at(Symbol(b',')) {
                    self.error_offset = Some(offset);
                    return Err(TYPE_MISMATCH);
                }
                // Та же позиционная проверка числа и типов, что у списка
                // скаляров. Диагностика каждого поля указывает на запись.
                targets.extend(fields.map(|slot| (slot, offset)));
                break;
            }
            let target = self.target()?;
            if self.procedure.is_some() && targets.iter().any(|&(t, _)| target == t) {
                self.error_offset = Some(offset);
                return Err(Error("DUPLICATE_NAME"));
            }
            targets.push((target, offset));
            if !self.p.consume(Symbol(b','))? {
                break;
            }
        }
        let from = self.offset();
        self.p.expect(Word("FROM"))?;
        let source = self.offset();
        if self.procedure.is_some() {
            // Имена схемы и таблицы не относятся к области переменных.
            self.p.ddl_name()?;
            if !self.p.consume(Symbol(b'.'))? {
                self.error_offset = Some(source);
                return Err(Error("TABLE_SCHEMA_REQUIRED"));
            }
            self.p.ddl_name()?;
            if self.p.at(Word("JOIN")) || self.p.at(Word("INNER")) {
                return Err(SYNTAX);
            }
        }
        while !self.p.at(Symbol(b';')) {
            self.query_token()?;
        }

        // Пробелы вместо INTO сохраняют байтовые смещения всех токенов.
        // Значения никогда не попадают в текст запроса.
        let mut sql = self.sql[start..into].to_owned();
        sql.extend(std::iter::repeat_n(' ', from - into));
        sql.push_str(&self.sql[from..self.offset()]);
        let BoundQuery { plan, inputs } =
            self.prepare_query(&sql, start, source, Some((into, targets.len())))?;
        let desc = plan.describe()?;
        // Переход в обработчик возможен до записи любой цели этого SELECT.
        for exception in [Exception::NoDataFound, Exception::TooManyRows] {
            merge_paths(&mut self.on_error[exception as usize], self.assigned);
        }
        for (&(target, offset), &ty) in targets.iter().zip(desc.column_types) {
            self.error_offset = Some(offset);
            self.write(target, ty)?;
        }
        self.error_offset = None;
        Ok(Action::Select(Box::new(SelectInto {
            plan,
            inputs,
            targets,
        })))
    }

    fn prepare_query(
        &mut self,
        sql: &str,
        start: usize,
        source: usize,
        into: Option<(usize, usize)>,
    ) -> Result<BoundQuery, Error> {
        let mut query = parser(sql)?;
        // Поля записи безымянны. Запись скрывает и одноимённый внешний
        // скаляр, иначе имена в SQL и PL/SQL разрешались бы по-разному.
        query.locals = self
            .locals
            .iter()
            .map(|l| l.name)
            .filter(|name| {
                !name.is_empty() && (self.records.is_empty() || self.local(name).is_ok())
            })
            .collect();
        // Регистрируем только ссылки, распознанные грамматикой SELECT.
        // Например, DESC в ORDER BY id DESC не является именем.
        query.local_refs = self.procedure.as_ref().map(|_| Vec::new());
        let plan = super::super::select::prepare_context(self.context, &mut query)
            .inspect_err(|_| self.error_offset = Some(start + sql.len() - query.start.len()))?;
        if matches!(&plan, Plan::Table(t) if t.table.has_exact_columns()) {
            self.error_offset = Some(source);
            return Err(Error("UNSUPPORTED_COLUMN_TYPE"));
        }
        let refs = query.local_refs.unwrap_or_default();
        let offset_of = |remaining| start + sql.len() - remaining;
        if let Some(scope) = &mut self.procedure {
            self.error_offset = Some(source);
            let Plan::Table(table) = &plan else {
                return Err(SYNTAX);
            };
            for &(name, remaining) in &refs {
                if table
                    .table
                    .columns
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case(name))
                {
                    self.error_offset = Some(offset_of(remaining));
                    return Err(Error("AMBIGUOUS_NAME"));
                }
            }
            scope.depend_on(&table.table)?;
            self.error_offset = None;
        }
        if matches!(plan, Plan::Join(_)) {
            return Err(SYNTAX);
        }
        let desc = plan.describe()?;
        if let Some((offset, count)) = into {
            if desc.column_types.len() != count {
                self.error_offset = Some(offset);
                return Err(Error("COLUMN_COUNT"));
            }
        }
        let mut inputs = Vec::new();
        for name in desc.params {
            let index = if let Some(local) = name.strip_prefix('$') {
                self.error_offset = refs
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(local))
                    .map(|r| offset_of(r.1));
                self.local(local)?
            } else {
                self.slot(name)?
            };
            self.read(index, Number)?;
            self.error_offset = None;
            inputs.push(index);
        }
        Ok(BoundQuery { plan, inputs })
    }

    pub(super) fn cursor_for(
        &mut self,
        header: ForHeader<'a>,
        depth: usize,
    ) -> Result<Action, Error> {
        let source = self.cursor_source()?;
        self.for_loop_start()?;
        self.check_index_name(&header)?;
        let query = self.prepare_query(
            &self.sql[source.start..source.end],
            source.start,
            source.source,
            None,
        )?;
        let desc = query.plan.describe()?;
        let base = self.locals.len();
        let first = PARAM_LIMIT + base;
        for (i, name) in desc.columns.iter().enumerate() {
            self.error_offset = Some(source.fields[i]);
            if desc.columns[..i]
                .iter()
                .any(|n| n.eq_ignore_ascii_case(name))
            {
                return Err(Error("DUPLICATE_NAME"));
            }
            self.check_local_limit()?;
            self.locals.push(Local {
                name: "",
                ty: desc.column_types[i],
                write_error: Some(Error("WRITE_TO_INDEX")),
            });
        }
        self.error_offset = None;
        let types = desc.column_types.to_vec();
        self.records.push(Record {
            name: header.name,
            first,
            fields: desc.columns.to_vec(),
        });
        let body = self.cursor_body(|b| b.loop_body(depth, None))?;
        self.records.pop();
        self.locals.truncate(base);
        self.p.expect(Word("END"))?;
        self.p.expect(Word("LOOP"))?;
        Ok(Action::CursorFor(Box::new(CursorFor {
            query,
            first,
            types,
            body,
        })))
    }
}
