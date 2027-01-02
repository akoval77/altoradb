//! Связывание вызовов и выражений в реализации с локальными подпрограммами.
use super::*;

impl BlockParser<'_> {
    pub(in crate::parser::output) fn starts_local_call(&self) -> Result<bool, Error> {
        let mut tail = self.p.rest;
        Ok(matches!(self.p.current, Word(_))
            && crate::parser::scan(&mut tail, true)?.0 == Symbol(b'('))
    }

    pub(in crate::parser::output) fn local_procedure_call(&mut self) -> Result<Action, Error> {
        let mut inputs = Vec::new();
        let (call, _) = self.bind_local_call(&mut inputs, 0, false)?;
        Ok(Action::Call { inputs, call })
    }

    fn bind_local_call(
        &mut self,
        code: &mut Vec<Instruction>,
        depth: usize,
        function: bool,
    ) -> Result<(LocalCall, Option<ColumnType>), Error> {
        if depth >= 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        let offset = self.offset();
        let name = self.member_name()?;
        self.error_offset = Some(offset);
        let index = self
            .local_routine(&name)
            .filter(|_| self.binding(&name).is_none())
            .ok_or(Error("UNKNOWN_NAME"))?;
        let scope = self.procedure.as_ref().unwrap();
        let routine = &scope.routines[index];
        let returns = routine.signature.returns;
        if function != returns.is_some() {
            return Err(TYPE_MISMATCH);
        }
        // Все доступные помощники уже связаны, включая их собственные вызовы.
        if self.returns.is_some()
            && (routine.code.has_insert || routine.code.has_update || routine.code.has_delete)
        {
            return Err(SYNTAX);
        }
        self.insert_count += usize::from(routine.code.has_insert);
        self.update_count += usize::from(routine.code.has_update);
        self.delete_count += usize::from(routine.code.has_delete);
        if function {
            // Вызов процедуры уже учтён отдельной командой.
            self.count_action()?;
        }
        self.error_offset = None;
        let mut call = LocalCall {
            index,
            offset,
            inputs: Vec::new(),
            outputs: Vec::new(),
        };
        let mut supplied = [false; PARAM_LIMIT];
        self.call_arguments(|b, start, name| {
            b.error_offset = Some(start);
            let routine = &b.procedure.as_ref().unwrap().routines[index];
            let params = &routine.signature.params;
            let i = match name {
                Some(name) => params
                    .iter()
                    .position(|p| p.param.name == name)
                    .ok_or(Error("UNKNOWN_NAME"))?,
                None => call.inputs.len() + call.outputs.len(),
            };
            let param = &params.get(i).ok_or(Error("PARAM_COUNT"))?.param;
            if std::mem::replace(&mut supplied[i], true) {
                return Err(Error("DUPLICATE_NAME"));
            }
            let ty = routine.code.local_types[i];
            let direction = param.direction;
            let offset = b.offset();
            b.error_offset = None;
            if direction == BindDirection::In {
                let first = code.len();
                let actual = b.local_expression(code, 0, depth + 1)?;
                b.error_offset = Some(offset);
                check_local_literal(&code[first..], ty)?;
                if let Some(actual) = actual {
                    actual.merge(ty)?;
                }
                call.inputs.push(i);
            } else {
                if !matches!(b.p.current, Word(_)) || b.p.at(Word("NULL")) {
                    return Err(Error("DIRECTION_MISMATCH"));
                }
                let target = b.target()?;
                b.error_offset = Some(offset);
                if !matches!(b.p.current, Symbol(b',' | b')')) {
                    return Err(Error("DIRECTION_MISMATCH"));
                }
                if call.outputs.iter().any(|&(_, t, _)| t == target) {
                    return Err(Error("DUPLICATE_NAME"));
                }
                let target_type = b.ty(target).ok_or(TYPE_MISMATCH)?;
                target_type.merge(ty)?;
                call.outputs.push((i, target, target_type));
            }
            b.error_offset = None;
            Ok(())
        })?;
        let params = &self.procedure.as_ref().unwrap().routines[index]
            .signature
            .params;
        if params
            .iter()
            .zip(supplied)
            .any(|(p, supplied)| !supplied && p.default.is_none())
        {
            self.error_offset = Some(offset);
            return Err(Error("PARAM_COUNT"));
        }
        Ok((call, returns))
    }

    pub(super) fn local_expression(
        &mut self,
        code: &mut Vec<Instruction>,
        min: u8,
        depth: usize,
    ) -> Result<Option<ColumnType>, Error> {
        let start = self.offset();
        let mut ty = self.local_operand(code, depth)?;
        loop {
            let (priority, op) = match self.p.current {
                Symbol(b'+') => (1, Binary::Add),
                Symbol(b'-') => (1, Binary::Subtract),
                Symbol(b'*') => (2, Binary::Multiply),
                Symbol(b'/') => (2, Binary::Divide),
                _ => break,
            };
            if priority < min {
                break;
            }
            self.require_number(ty, start)?;
            self.p.advance()?;
            let offset = self.offset();
            let rhs = self.local_expression(code, priority + 1, depth)?;
            self.require_number(rhs, offset)?;
            code.push(Instruction::Binary(op));
            ty = Some(Number);
        }
        Ok(ty)
    }

    fn require_number(&mut self, ty: Option<ColumnType>, offset: usize) -> Result<(), Error> {
        if ty.is_some_and(|ty| ty != Number) {
            self.error_offset = Some(offset);
            return Err(TYPE_MISMATCH);
        }
        Ok(())
    }

    fn local_operand(
        &mut self,
        code: &mut Vec<Instruction>,
        depth: usize,
    ) -> Result<Option<ColumnType>, Error> {
        if depth > 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        let token = self.p.current;
        if self.p.consume(Symbol(b'('))? {
            let ty = self.local_expression(code, 0, depth + 1)?;
            self.p.expect(Symbol(b')'))?;
            return Ok(ty);
        }
        if matches!(token, Symbol(b'+' | b'-')) {
            let mut rest = self.p.rest;
            if !matches!(crate::parser::scan(&mut rest, true)?.0, Token::Number(_)) {
                self.p.advance()?;
                let offset = self.offset();
                let ty = self.local_operand(code, depth + 1)?;
                self.require_number(ty, offset)?;
                if token == Symbol(b'-') {
                    code.push(Instruction::Negate);
                }
                return Ok(Some(Number));
            }
        }
        if let Word(name) = token {
            if !name.eq_ignore_ascii_case("NULL") {
                if self.starts_local_call()? {
                    if !self.subprograms {
                        return Err(SYNTAX);
                    }
                    let (call, ty) = self.bind_local_call(code, depth, true)?;
                    code.push(Instruction::Call(call));
                    return Ok(ty);
                }
                let slot = self.reference(name)?;
                self.p.advance()?;
                code.push(Instruction::Load(slot));
                return Ok(self.ty(slot));
            }
        }
        // scalar разбирает знак вместе с числом, в том числе i64::MIN.
        let Scalar::Literal(value) = self.p.scalar()? else {
            return Err(SYNTAX);
        };
        let ty = match value {
            Value::Number(_) => Some(Number),
            Value::Text(_) => Some(LINE),
            Value::Null => None,
            _ => return Err(TYPE_MISMATCH),
        };
        code.push(Instruction::Literal(value));
        Ok(ty)
    }
}
