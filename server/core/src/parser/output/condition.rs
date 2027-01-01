//! В первом проходе DDL операнд имеет тип (), при связывании — Expr.
//! Оба прохода разбирают одинаковые связки и проверяют границу вложения.
use super::*;

pub(super) enum Condition<T = Expr> {
    Compare { lhs: T, op: Comparison, rhs: T },
    NullTest { operand: T, negated: bool },
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
}

impl Condition {
    pub(super) fn eval(&self, values: &[Value], execution: &Execution<'_>) -> Result<bool, Error> {
        Ok(self.truth(values, execution)? == Some(true))
    }

    // None обозначает неизвестность. Отбрасываем её только при выборе ветви.
    fn truth(&self, values: &[Value], execution: &Execution<'_>) -> Result<Option<bool>, Error> {
        match self {
            Self::Compare { lhs, op, rhs } => {
                let left = lhs.eval(values)?;
                let right = rhs.eval(values)?;
                if matches!(left, Value::Null) || matches!(right, Value::Null) {
                    return Ok(None);
                }
                Ok(Some(op.matches(&left, &right)))
            }
            Self::NullTest { operand, negated } => Ok(Some(operand.is_null(values)? != *negated)),
            Self::Not(inner) => Ok(inner.truth(values, execution)?.map(|v| !v)),
            Self::And(terms) | Self::Or(terms) => {
                // Для OR достаточно одной истины, для AND — одной лжи.
                let decisive = matches!(self, Self::Or(_));
                let mut result = Some(!decisive);
                for (index, term) in terms.iter().enumerate() {
                    // Первый предикат уже проверен при входе в команду.
                    if index != 0 {
                        execution.check(Checkpoint::Output)?;
                    }
                    match term.truth(values, execution)? {
                        Some(value) if value == decisive => return Ok(Some(value)),
                        None => result = None,
                        _ => {}
                    }
                }
                Ok(result)
            }
        }
    }
}

impl BlockParser<'_> {
    pub(super) fn condition(&mut self) -> Result<Condition, Error> {
        if self.procedure.is_none() {
            let lhs = self.condition_operand()?;
            let op = self.comparison_op()?;
            let rhs = self.input(Number)?;
            return Ok(Condition::Compare { lhs, op, rhs });
        }
        self.logical(0, Self::condition_operand, |b| b.input(Number))
    }

    fn comparison_op(&mut self) -> Result<Comparison, Error> {
        let Token::Comparison(op) = self.p.current else {
            return Err(SYNTAX);
        };
        self.p.advance()?;
        Ok(op)
    }

    pub(super) fn logical<T>(
        &mut self,
        depth: usize,
        left: fn(&mut Self) -> Result<T, Error>,
        right: fn(&mut Self) -> Result<T, Error>,
    ) -> Result<Condition<T>, Error> {
        let first = self.conjunction(depth, left, right)?;
        if !self.p.at(Word("OR")) {
            return Ok(first);
        }
        let mut terms = vec![first];
        while self.p.consume(Word("OR"))? {
            terms.push(self.conjunction(depth, left, right)?);
        }
        Ok(Condition::Or(terms))
    }

    fn conjunction<T>(
        &mut self,
        depth: usize,
        left: fn(&mut Self) -> Result<T, Error>,
        right: fn(&mut Self) -> Result<T, Error>,
    ) -> Result<Condition<T>, Error> {
        let first = self.factor(depth, left, right)?;
        if !self.p.at(Word("AND")) {
            return Ok(first);
        }
        let mut terms = vec![first];
        while self.p.consume(Word("AND"))? {
            terms.push(self.factor(depth, left, right)?);
        }
        Ok(Condition::And(terms))
    }

    fn factor<T>(
        &mut self,
        depth: usize,
        left: fn(&mut Self) -> Result<T, Error>,
        right: fn(&mut Self) -> Result<T, Error>,
    ) -> Result<Condition<T>, Error> {
        if depth > 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        if self.p.consume(Word("NOT"))? {
            return Ok(Condition::Not(Box::new(self.factor(
                depth + 1,
                left,
                right,
            )?)));
        }
        if self.p.at(Symbol(b'(')) && self.logical_group()? {
            self.p.advance()?;
            let inner = self.logical(depth + 1, left, right)?;
            self.p.expect(Symbol(b')'))?;
            return Ok(inner);
        }
        // Прямой вызов compile_package_body может миновать проверку DDL.
        // При оборванной связке THEN или LOOP начинает следующую часть
        // команды. Само LOOP может быть именем, как и IS в присваивании.
        // Лексические ошибки оставляем advance с исходной позицией сбоя.
        if self.p.at(Word("THEN")) {
            return Err(SYNTAX);
        }
        if self.p.at(Word("LOOP")) {
            let mut tail = self.p.rest;
            if let Ok((Word(next), mut rest)) = crate::parser::scan(&mut tail, true) {
                if !next.eq_ignore_ascii_case("IS")
                    || matches!(crate::parser::scan(&mut rest, true), Ok((Token::Assign, _)))
                {
                    return Err(SYNTAX);
                }
            }
        }
        let lhs = left(self)?;
        if self.p.consume(Word("IS"))? {
            let negated = self.p.consume(Word("NOT"))?;
            self.p.expect(Word("NULL"))?;
            return Ok(Condition::NullTest {
                operand: lhs,
                negated,
            });
        }
        let op = self.comparison_op()?;
        Ok(Condition::Compare {
            lhs,
            op,
            rhs: right(self)?,
        })
    }

    // Внутри скалярного выражения нет ни сравнений, ни IS [NOT] NULL.
    // Смотрим только токены, не связываем имена и не меняем позицию парсера.
    // AND, OR и даже IS сами по себе могут быть именами.
    fn logical_group(&mut self) -> Result<bool, Error> {
        let mut tail = self.p.rest;
        let mut nested = 0;
        let mut after_is = false;
        loop {
            let token;
            (token, tail) = crate::parser::scan(&mut tail, true).inspect_err(|_| {
                self.p.start = tail;
            })?;
            match token {
                Token::Comparison(_) => return Ok(true),
                Word(w)
                    if after_is
                        && (w.eq_ignore_ascii_case("NOT") || w.eq_ignore_ascii_case("NULL")) =>
                {
                    return Ok(true)
                }
                Symbol(b'(') => nested += 1,
                Symbol(b')') if nested == 0 => return Ok(false),
                Symbol(b')') => nested -= 1,
                Token::End | Symbol(b';') => return Err(SYNTAX),
                _ => {}
            }
            after_is = matches!(token, Word(w) if w.eq_ignore_ascii_case("IS"));
        }
    }
}
