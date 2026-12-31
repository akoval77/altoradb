//! Единственный вызов пакета в BEGIN. Сопоставление с формальными
//! параметрами позиционное, внешние слоты нумеруются по первому вхождению.
use super::*;
use crate::table_catalog::PackageRef;

pub(super) struct Call {
    pub package: PackageRef,
    pub procedure: usize,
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

    pub(super) fn package_call(&mut self, session: &Session) -> Result<Call, Error> {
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
        let (procedure, signature) = body
            .procedures()
            .iter()
            .enumerate()
            .find(|(_, p)| p.name == member)
            .ok_or(Error("UNKNOWN_NAME"))?;
        self.error_offset = None;

        let mut args = Vec::new();
        let mut slot_offsets = Vec::new();
        if !self.p.at(Symbol(b')')) {
            loop {
                let param = signature
                    .params
                    .get(args.len())
                    .ok_or(Error("PARAM_COUNT"))?;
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
        if self.p.at(Symbol(b')')) && args.len() != signature.params.len() {
            return Err(Error("PARAM_COUNT"));
        }
        self.p.expect(Symbol(b')'))?;
        self.p.expect(Symbol(b';'))?;
        Ok(Call {
            package,
            procedure,
            offset,
            args,
            slot_offsets,
        })
    }
}
