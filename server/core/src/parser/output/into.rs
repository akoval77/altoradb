//! Внешние имена регистрируем в порядке исходного текста. Номера
//! параметров вложенного запроса принадлежат только его плану.
use super::*;
use crate::select::Plan;

pub(super) struct SelectInto {
    pub plan: Plan,
    pub inputs: Vec<usize>,
    pub targets: Vec<(usize, usize)>,
}

impl BlockParser<'_> {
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
            targets.push((self.target()?, offset));
            if !self.p.consume(Symbol(b','))? {
                break;
            }
        }
        let from = self.offset();
        self.p.expect(Word("FROM"))?;
        while !self.p.at(Symbol(b';')) {
            self.query_token()?;
        }

        // Пробелы вместо INTO сохраняют байтовые смещения всех токенов.
        // Значения никогда не попадают в текст запроса.
        let mut sql = self.sql[start..into].to_owned();
        sql.extend(std::iter::repeat_n(' ', from - into));
        sql.push_str(&self.sql[from..self.offset()]);
        let mut query = parser(&sql)?;
        query.locals = self.locals.iter().map(|l| l.0).collect();
        let plan = super::super::select::prepare_parser(self.session, &mut query)
            .inspect_err(|_| self.error_offset = Some(start + sql.len() - query.start.len()))?;
        if matches!(plan, Plan::Join(_)) {
            return Err(SYNTAX);
        }
        let desc = plan.describe();
        if desc.column_types.len() != targets.len() {
            self.error_offset = Some(into);
            return Err(Error("COLUMN_COUNT"));
        }
        let mut inputs = Vec::new();
        for name in desc.params {
            let index = if let Some(local) = name.strip_prefix('$') {
                self.local(local)?
            } else {
                self.slot(name)?
            };
            self.read(index, Number)?;
            inputs.push(index);
        }
        // Переход в обработчик возможен до записи любой цели этого SELECT.
        let before = self.on_error.get_or_insert(self.assigned);
        for (known, assigned) in before.iter_mut().zip(self.assigned) {
            *known &= assigned;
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
}
