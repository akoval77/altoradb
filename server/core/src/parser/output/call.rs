//! Единственный вызов пакета в BEGIN. Сопоставление с формальными
//! параметрами позиционное, внешние слоты нумеруются по первому вхождению.
use super::*;
use crate::table_catalog::PackageRef;

pub(super) struct Call {
    pub package: PackageRef,
    pub member: usize,
    pub result: Option<usize>,
    pub offset: usize,
    pub args: Vec<(usize, Argument)>,
    pub slot_offsets: Vec<usize>,
}

pub(super) enum Argument {
    In(Expr),
    Out(usize),
}

impl BlockParser<'_> {
    pub(super) fn starts_package_call(&self) -> bool {
        use crate::parser::scan;
        if !matches!(self.p.current, Word(_)) || self.p.at(Word("SYS")) || self.p.at(Word("SELECT"))
        {
            return false;
        }
        let mut input = self.p.rest;
        let Ok((Symbol(b'.'), mut rest)) = scan(&mut input, true) else {
            return false;
        };
        // IF и DBMS_OUTPUT могут быть именами схем. У встроенной
        // команды DBMS_OUTPUT после второго имени нет точки.
        if self.p.at(Word("IF")) || self.p.at(Word("DBMS_OUTPUT")) {
            let Ok((Word(_), mut tail)) = scan(&mut rest, true) else {
                return false;
            };
            return matches!(scan(&mut tail, true), Ok((Symbol(b'.'), _)));
        }
        true
    }

    // Привязка в начале сама по себе не отличает вызов от присваивания.
    // До первой точки оставляем обычный разбор выражений без изменений.
    pub(super) fn starts_function_call(&self) -> bool {
        use crate::parser::scan;
        if !matches!(self.p.current, Token::Bind(_)) {
            return false;
        }
        let mut input = self.p.rest;
        let Ok((Token::Assign, mut rest)) = scan(&mut input, true) else {
            return false;
        };
        let Ok((Word(_), mut tail)) = scan(&mut rest, true) else {
            return false;
        };
        matches!(scan(&mut tail, true), Ok((Symbol(b'.'), _)))
    }

    pub(super) fn package_call(&mut self, session: &Session) -> Result<Call, Error> {
        let mut slot_offsets = Vec::new();
        let result = if matches!(self.p.current, Token::Bind(_)) {
            if !session.package_functions {
                return Err(Error("PACKAGE_FUNCTION_DISABLED"));
            }
            slot_offsets.push(self.offset());
            let slot = self.call_out(Number)?;
            self.p.expect(Token::Assign)?;
            Some(slot)
        } else {
            None
        };
        let offset = self.offset();
        let first = self.p.ddl_name()?;
        self.p.expect(Symbol(b'.'))?;
        let second = self.member_name()?;
        let (schema, name, member) = if self.p.consume(Symbol(b'.'))? {
            (first.as_str(), second, self.member_name()?)
        } else {
            (session.current_schema(), first, second)
        };
        self.p.expect(Symbol(b'('))?;
        self.error_offset = Some(offset);
        let (package, body) = session.resolve_package(schema, name)?;
        let index = (0..body.members().len())
            .find(|&i| body.signature(i).0 == member)
            .ok_or(Error("UNKNOWN_NAME"))?;
        let (_, params, returns) = body.signature(index);
        if returns != result.map(|_| Number) {
            return Err(Error("UNKNOWN_NAME"));
        }
        self.error_offset = None;
        let mut args = Vec::new();
        if result.is_some() {
            // Результат имеет собственную позицию во внешних привязках.
            // Внутри функции формальный параметр по-прежнему первый.
            let start = self.offset();
            let slot = self.bind()?;
            self.read(slot, Number)?;
            args.push((start, Argument::In(Expr::Slot(slot))));
            slot_offsets.push(start);
        } else if !self.p.at(Symbol(b')')) {
            loop {
                let param = params.get(args.len()).ok_or(Error("PARAM_COUNT"))?;
                let start = self.offset();
                let arg = match param.direction {
                    BindDirection::In => Argument::In(self.input(param.column_type)?),
                    BindDirection::Out => {
                        self.error_offset = Some(start);
                        let slot = self.call_out(param.column_type)?;
                        self.error_offset = None;
                        Argument::Out(slot)
                    }
                    BindDirection::InOut => return Err(Error("BIND_DIRECTION")),
                };
                args.push((start, arg));
                slot_offsets.resize(self.slots.len(), start);
                if !self.p.consume(Symbol(b','))? {
                    break;
                }
            }
        }
        if self.p.at(Symbol(b')')) && args.len() != params.len() {
            return Err(Error("PARAM_COUNT"));
        }
        self.p.expect(Symbol(b')'))?;
        self.p.expect(Symbol(b';'))?;
        Ok(Call {
            package,
            member: index,
            result,
            offset,
            args,
            slot_offsets,
        })
    }
}
