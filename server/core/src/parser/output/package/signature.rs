//! Имена и типы объявлений проверяются на исходных токенах. Так место
//! расхождения в реализации не зависит от длины текста спецификации.
use super::*;

const PRIVATE_LIMIT: usize = 64;

// До фиксации собираем только исходную сигнатуру. При связывании те же
// смещения нужны для диагностики повторов, направлений и значений DEFAULT.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::parser::output) struct LocalSignature {
    pub offset: usize,
    pub name: String,
    pub params: Vec<LocalParam>,
    pub returns: Option<ColumnType>,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::parser::output) struct LocalParam {
    pub offset: usize,
    pub param: OutputParam,
    pub default: Option<(usize, Value)>,
}

pub(super) fn reserved(name: &str) -> bool {
    matches!(
        name,
        "PACKAGE"
            | "BODY"
            | "PROCEDURE"
            | "FUNCTION"
            | "DECLARE"
            | "BEGIN"
            | "END"
            | "IF"
            | "THEN"
            | "ELSE"
            | "EXCEPTION"
            | "WHEN"
            | "INTO"
            | "IN"
            | "OUT"
            | "SYS"
            | "DBMS_OUTPUT"
    )
}

impl<'a> BlockParser<'a> {
    pub(in crate::parser::output) fn member_name(&mut self) -> Result<String, Error> {
        let offset = self.offset();
        let name = self.p.ddl_name()?;
        self.check_member_name(&name, offset)?;
        Ok(name)
    }

    fn check_member_name(&mut self, name: &str, offset: usize) -> Result<(), Error> {
        if reserved(name) {
            self.error_offset = Some(offset);
            return Err(SYNTAX);
        }
        Ok(())
    }

    pub(super) fn package_name(&mut self, default_schema: &str) -> Result<(String, String), Error> {
        let offset = self.offset();
        let first = self.p.ddl_name()?;
        if self.p.consume(Symbol(b'.'))? {
            return Ok((first, self.member_name()?));
        }
        self.check_member_name(&first, offset)?;
        Ok((default_schema.to_owned(), first))
    }

    pub(super) fn create_prefix(&mut self) -> Result<bool, Error> {
        self.p.expect(Word("CREATE"))?;
        let replace = self.p.consume(Word("OR"))?;
        if replace {
            self.p.expect(Word("REPLACE"))?;
        }
        self.p.expect(Word("PACKAGE"))?;
        Ok(replace)
    }

    pub(super) fn header(
        &mut self,
        default_schema: &str,
        spec: Option<&PackageSpecification>,
    ) -> Result<PackageSpecification, Error> {
        let replace = self.create_prefix()?;
        if spec.is_some() {
            self.p.expect(Word("BODY"))?;
        }
        let offset = self.offset();
        let (schema, name) = self.package_name(default_schema)?;
        if spec.is_some_and(|s| s.schema != schema || s.name != name) {
            self.error_offset = Some(offset);
            return Err(Error("PACKAGE_MISMATCH"));
        }
        self.p.expect(Word("AS"))?;
        Ok(PackageSpecification {
            schema,
            name,
            replace,
            procedures: Vec::new(),
            functions: Vec::new(),
            members: Vec::new(),
        })
    }

    pub(super) fn end_named(&mut self, name: &str) -> Result<(), Error> {
        self.p.expect(Word("END"))?;
        if let Word(_) = self.p.current {
            if !self.p.at(Word(name)) {
                return Err(Error("END_NAME_MISMATCH"));
            }
            self.p.advance()?;
        }
        self.p.expect(Symbol(b';'))
    }

    fn variable_name(&mut self) -> Result<&'a str, Error> {
        let Word(name) = self.p.current else {
            return Err(SYNTAX);
        };
        if self.local(name).is_ok() {
            return Err(Error("DUPLICATE_NAME"));
        }
        self.member_name()?;
        Ok(name)
    }

    pub(super) fn private_variable(
        &mut self,
        names: &HashMap<&str, usize>,
    ) -> Result<Value, Error> {
        if self.locals.len() == PRIVATE_LIMIT {
            return Err(Error("PRIVATE_LIMIT"));
        }
        let offset = self.offset();
        let name = self.variable_name()?;
        if names.contains_key(name.to_ascii_uppercase().as_str()) {
            self.error_offset = Some(offset);
            return Err(Error("DUPLICATE_NAME"));
        }
        let ty = self.scalar_type()?;
        let value = if self.p.consume(Token::Assign)? {
            let start = self.offset();
            let Scalar::Literal(value) = self.p.scalar()? else {
                return Err(SYNTAX);
            };
            self.error_offset = Some(start);
            check_literal(&value, ty)?;
            self.error_offset = None;
            value
        } else {
            Value::Null
        };
        self.p.expect(Symbol(b';'))?;
        self.locals.push(Local {
            name,
            ty,
            write_error: None,
        });
        Ok(value)
    }

    pub(super) fn local_signature(&mut self) -> Result<LocalSignature, Error> {
        let function = self.p.consume(Word("FUNCTION"))?;
        if !function {
            self.p.expect(Word("PROCEDURE"))?;
        }
        let offset = self.offset();
        let name = self.member_name()?;
        let mut params = Vec::new();
        if self.p.consume(Symbol(b'('))? && !self.p.consume(Symbol(b')'))? {
            loop {
                let offset = self.offset();
                let name = self.member_name()?;
                let direction = if self.p.consume(Word("IN"))? {
                    BindDirection::In
                } else {
                    self.p.expect(Word("OUT"))?;
                    BindDirection::Out
                };
                let column_type = self.scalar_type()?;
                let default = if self.p.consume(Word("DEFAULT"))? {
                    let start = self.offset();
                    let Scalar::Literal(value) = self.p.scalar()? else {
                        return Err(SYNTAX);
                    };
                    Some((start, value))
                } else {
                    None
                };
                params.push(LocalParam {
                    offset,
                    param: OutputParam {
                        name,
                        direction,
                        column_type,
                    },
                    default,
                });
                if !self.p.consume(Symbol(b','))? {
                    break;
                }
            }
            self.p.expect(Symbol(b')'))?;
        }
        let returns = if function {
            self.p.expect(Word("RETURN"))?;
            Some(self.scalar_type()?)
        } else {
            None
        };
        if !self.p.consume(Word("AS"))? {
            self.p.expect(Word("IS"))?;
        }
        Ok(LocalSignature {
            offset,
            name,
            params,
            returns,
        })
    }

    // У обоих проходов общие разделители и порядок аргументов. Само
    // выражение разбирает вызывающий код, пока не известны типы и слоты.
    pub(in crate::parser::output) fn call_arguments(
        &mut self,
        mut argument: impl FnMut(&mut Self, usize, Option<String>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.p.expect(Symbol(b'('))?;
        if self.p.consume(Symbol(b')'))? {
            return Ok(());
        }
        let mut named = false;
        loop {
            let offset = self.offset();
            let mut tail = self.p.rest;
            let name = if matches!(self.p.current, Word(_))
                && crate::parser::scan(&mut tail, true)?.0 == Token::Named
            {
                let name = self.member_name()?;
                self.p.expect(Token::Named)?;
                named = true;
                Some(name)
            } else if named {
                return Err(SYNTAX);
            } else {
                None
            };
            argument(self, offset, name)?;
            if !self.p.consume(Symbol(b','))? {
                return self.p.expect(Symbol(b')'));
            }
        }
    }

    pub(super) fn public_kind(&mut self) -> Result<bool, Error> {
        if self.p.consume(Word("FUNCTION"))? {
            return Ok(true);
        }
        self.p.expect(Word("PROCEDURE"))?;
        Ok(false)
    }

    pub(super) fn public_signature(
        &mut self,
        function: bool,
        expected: Option<&[OutputParam]>,
    ) -> Result<(Vec<OutputParam>, Option<ColumnType>), Error> {
        let start = self.offset();
        let params = self.parameters(expected)?;
        if !function {
            return Ok((params, None));
        }
        self.error_offset = Some(start);
        let [input] = params.as_slice() else {
            return Err(Error("PARAM_COUNT"));
        };
        if input.direction != BindDirection::In {
            return Err(Error("DIRECTION_MISMATCH"));
        }
        if input.column_type != ColumnType::Number {
            return Err(TYPE_MISMATCH);
        }
        self.error_offset = None;
        self.p.expect(Word("RETURN"))?;
        let offset = self.offset();
        let returns = self.scalar_type()?;
        if returns != ColumnType::Number {
            self.error_offset = Some(offset);
            return Err(TYPE_MISMATCH);
        }
        Ok((params, Some(returns)))
    }

    fn parameters(&mut self, expected: Option<&[OutputParam]>) -> Result<Vec<OutputParam>, Error> {
        let mut params = Vec::new();
        let parens = self.p.consume(Symbol(b'('))?;
        if parens && !self.p.at(Symbol(b')')) {
            loop {
                if params.len() == PARAM_LIMIT {
                    return Err(Error("PARAM_LIMIT"));
                }
                let want = match expected {
                    Some(list) => Some(list.get(params.len()).ok_or(Error("PARAM_COUNT"))?),
                    None => None,
                };
                let offset = self.offset();
                let name = self.variable_name()?;
                if want.is_some_and(|p| !p.name.eq_ignore_ascii_case(name)) {
                    self.error_offset = Some(offset);
                    return Err(Error("PARAM_NAME_MISMATCH"));
                }
                let direction = if self.p.at(Word("IN")) {
                    BindDirection::In
                } else if self.p.at(Word("OUT")) {
                    BindDirection::Out
                } else {
                    return Err(SYNTAX);
                };
                if want.is_some_and(|p| p.direction != direction) {
                    return Err(Error("DIRECTION_MISMATCH"));
                }
                self.p.advance()?;
                let offset = self.offset();
                let column_type = self.scalar_type()?;
                if want.is_some_and(|p| p.column_type != column_type) {
                    self.error_offset = Some(offset);
                    return Err(TYPE_MISMATCH);
                }
                self.locals.push(Local {
                    name,
                    ty: column_type,
                    write_error: (direction == BindDirection::In).then_some(Error("WRITE_TO_IN")),
                });
                params.push(OutputParam {
                    name: name.to_ascii_uppercase(),
                    direction,
                    column_type,
                });
                if !self.p.consume(Symbol(b','))? {
                    break;
                }
            }
        }
        if expected.is_some_and(|list| list.len() != params.len()) {
            return Err(Error("PARAM_COUNT"));
        }
        if parens {
            self.p.expect(Symbol(b')'))?;
        }
        Ok(params)
    }
}

pub(in crate::parser::output) fn check_literal(value: &Value, ty: ColumnType) -> Result<(), Error> {
    check_type(value, ty).map_err(|e| {
        if e == Error("ORU-10028") {
            Error("STRING_LENGTH")
        } else {
            e
        }
    })
}
