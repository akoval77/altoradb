//! Проверка всего оператора до предварительной фиксации DDL. Здесь нет
//! чтения каталога, поиска переменных и сравнения сигнатур. Иначе ранняя
//! ошибка связывания скрыла бы, например, второй оператор после END.
use super::*;

#[cfg(test)]
mod tests;

// Операнд может ссылаться на ещё не связанную переменную, но не на
// ключевое слово. NULL — отдельная константа.
fn operand_name(name: &str) -> Result<(), Error> {
    if !name.eq_ignore_ascii_case("NULL")
        && super::signature::reserved(&crate::parser::ddl::identifier(name)?)
    {
        return Err(SYNTAX);
    }
    Ok(())
}

fn field_suffix(p: &mut Parser<'_>) -> Result<(), Error> {
    // Не захватывать разделитель нижней и верхней границ числового FOR.
    if p.at(Symbol(b'.')) && !p.rest.starts_with('.') {
        p.advance()?;
        p.ddl_name()?;
    }
    Ok(())
}

impl Session {
    pub(crate) fn parse_package_name(&self, name: &str) -> Result<(String, String), Error> {
        let mut b = BlockParser::new(Context::Session(self), name).map_err(|e| e.error)?;
        let key = b.package_name(self.current_schema())?;
        b.p.expect(Token::End)?;
        Ok(key)
    }

    /// None означает ALTER. Для CREATE известна форма всей части до связывания.
    pub(crate) fn parse_package_ddl(
        &self,
        sql: &str,
    ) -> Result<(AlterPackage, Option<CreatePackage>), Error> {
        let mut b = BlockParser::new(Context::Session(self), sql).map_err(|e| e.error)?;
        if b.p.at(Word("ALTER")) {
            return self
                .parse_alter_package(sql)
                .map(|key| (key, None))
                .map_err(|e| e.error);
        }
        b.create_syntax(self.current_schema())
            .map(|(key, create)| (key, Some(create)))
    }
}

impl Context<'_> {
    pub(crate) fn parse_package_create(
        self,
        sql: &str,
        schema: &str,
    ) -> Result<(AlterPackage, CreatePackage), Error> {
        BlockParser::new(self, sql)
            .map_err(|e| e.error)?
            .create_syntax(schema)
    }
}

impl BlockParser<'_> {
    fn create_syntax(
        &mut self,
        default_schema: &str,
    ) -> Result<(AlterPackage, CreatePackage), Error> {
        self.p.comparisons = true;
        self.p.allow_binds = false;
        let replace = self.create_prefix()?;
        // BODY.p — имя в схеме BODY. Смотрим следующий токен,
        // чтобы пропустить пробелы и комментарии перед точкой.
        let mut tail = self.p.rest;
        let body = self.p.at(Word("BODY"))
            && !matches!(crate::parser::scan(&mut tail, true)?.0, Symbol(b'.'));
        if body {
            self.p.advance()?;
        }
        let (schema, name) = self.package_name(default_schema)?;
        self.p.expect(Word("AS"))?;
        let part = if body {
            while !self.starts_subprogram() && !self.p.at(Word("END")) {
                self.declaration_syntax(true)?;
            }
            PackagePart::Body
        } else {
            if !self.starts_subprogram() {
                return Err(SYNTAX);
            }
            PackagePart::Specification
        };
        let mut has_functions = false;
        while self.starts_subprogram() {
            let function = self.public_kind()?;
            has_functions |= function;
            self.member_syntax(body, function)?;
        }
        self.end_named(&name)?;
        self.p.expect(Token::End)?;
        Ok((
            AlterPackage { schema, name, part },
            CreatePackage {
                replace,
                has_functions,
            },
        ))
    }

    fn declaration_syntax(&mut self, private: bool) -> Result<(), Error> {
        self.member_name()?;
        if private {
            self.scalar_type()?;
        } else {
            self.declaration_type()?;
        }
        if self.p.consume(Token::Assign)? {
            if private {
                self.p.scalar()?;
            } else {
                self.value_syntax()?;
            }
        }
        self.p.expect(Symbol(b';'))
    }

    fn member_syntax(&mut self, body: bool, function: bool) -> Result<(), Error> {
        let name = self.member_name()?;
        if self.p.consume(Symbol(b'('))? && !self.p.consume(Symbol(b')'))? {
            loop {
                self.member_name()?;
                if !self.p.consume(Word("IN"))? {
                    self.p.expect(Word("OUT"))?;
                }
                self.scalar_type()?;
                if !self.p.consume(Symbol(b','))? {
                    break;
                }
            }
            self.p.expect(Symbol(b')'))?;
        }
        // Число аргументов и тип результата проверяем при связывании.
        let returns = if function {
            self.p.expect(Word("RETURN"))?;
            Some(self.scalar_type()?)
        } else {
            None
        };
        if !body {
            return self.p.expect(Symbol(b';'));
        }
        self.p.expect(Word("AS"))?;
        while !self.p.at(Word("BEGIN")) && !self.starts_subprogram() {
            self.declaration_syntax(false)?;
        }
        if self.starts_subprogram() {
            if function {
                return Err(SYNTAX);
            }
            self.subprograms = true;
            while self.starts_subprogram() {
                let signature = self.local_signature()?;
                while !self.p.at(Word("BEGIN")) {
                    self.declaration_syntax(false)?;
                }
                self.returns = signature.returns;
                self.routine_syntax(&signature.name)?;
                self.returns = None;
            }
        }
        self.returns = returns;
        self.routine_syntax(&name)?;
        self.returns = None;
        self.subprograms = false;
        Ok(())
    }

    fn routine_syntax(&mut self, name: &str) -> Result<(), Error> {
        self.routine_body(name, |b| b.block_syntax(0, false))
    }

    fn value_syntax(&mut self) -> Result<(), Error> {
        if self.local_expressions() {
            self.local_expression_syntax(0)
        } else {
            self.scalar_syntax(self.cursor_syntax == CursorSyntax::AfterLoop)
        }
    }

    // Вложенные вызовы и скобки делят одну границу. Для проверки формы
    // достаточно чередовать операнды и операции, приоритет нужен при связывании.
    fn local_expression_syntax(&mut self, depth: usize) -> Result<(), Error> {
        loop {
            let mut level = depth;
            while matches!(self.p.current, Symbol(b'+' | b'-')) {
                self.p.advance()?;
                // Как в local_operand, последний знак перед числом входит
                // в литерал. Это важно и для минимального значения i64.
                if !matches!(self.p.current, Token::Number(_)) {
                    level += 1;
                }
            }
            if level > 32 {
                return Err(Error("NESTING_LIMIT"));
            }
            match self.p.current {
                Token::Number(_) | Token::Text(_) => self.p.advance()?,
                Word(name) => {
                    operand_name(name)?;
                    self.p.advance()?;
                    if !name.eq_ignore_ascii_case("NULL") {
                        if self.subprograms && self.p.at(Symbol(b'(')) {
                            self.call_syntax(level)?;
                        } else {
                            self.field_syntax()?;
                        }
                    }
                }
                Symbol(b'(') => {
                    self.p.advance()?;
                    self.local_expression_syntax(level + 1)?;
                    self.p.expect(Symbol(b')'))?;
                }
                _ => return Err(SYNTAX),
            }
            if !matches!(self.p.current, Symbol(b'+' | b'-' | b'*' | b'/')) {
                return Ok(());
            }
            self.p.advance()?;
        }
    }

    fn field_syntax(&mut self) -> Result<(), Error> {
        if self.allows_fields() {
            field_suffix(&mut self.p)?;
        }
        Ok(())
    }

    fn call_syntax(&mut self, depth: usize) -> Result<(), Error> {
        if depth >= 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        self.call_arguments(|parser, _, _| parser.local_expression_syntax(depth + 1))
    }

    fn scalar_syntax(&mut self, fields: bool) -> Result<(), Error> {
        if matches!(self.p.current, Token::Text(_)) {
            return self.p.advance();
        }
        // Вне цикла не расширяем грамматику строк, знаков и чисел.
        // Проверка составного имени относится только к операнду PL/SQL.
        self.p.unbound_name = Some(if fields {
            |p, name| {
                operand_name(name)?;
                if !name.eq_ignore_ascii_case("NULL") {
                    field_suffix(p)?;
                }
                Ok(())
            }
        } else {
            |_, name| operand_name(name)
        });
        let result = self.p.expression(&mut Vec::new(), 0, 0);
        self.p.unbound_name = None;
        result
    }

    fn condition_syntax(&mut self) -> Result<(), Error> {
        self.logical(0, Self::value_syntax, Self::value_syntax)?;
        Ok(())
    }

    fn comparison_syntax(&mut self) -> Result<(), Error> {
        if !matches!(self.p.current, Token::Comparison(_)) {
            return Err(SYNTAX);
        }
        self.p.advance()?;
        // WHERE остаётся в прежней грамматике SQL.
        self.scalar_syntax(false)
    }

    fn block_syntax(&mut self, depth: usize, in_loop: bool) -> Result<(), Error> {
        self.actions_syntax(depth, in_loop)?;
        self.handlers(true, |parser, _| parser.actions_syntax(depth, in_loop))?;
        Ok(())
    }

    fn actions_syntax(&mut self, depth: usize, in_loop: bool) -> Result<(), Error> {
        if depth > 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        loop {
            if self.starts_block() {
                if self.p.consume(Word("DECLARE"))? {
                    self.declaration_syntax(false)?;
                    while !self.p.at(Word("BEGIN")) {
                        self.declaration_syntax(false)?;
                    }
                }
                self.p.expect(Word("BEGIN"))?;
                self.block_syntax(depth + 1, in_loop)?;
                self.p.expect(Word("END"))?;
            } else if self.p.consume(Word("IF"))? {
                loop {
                    self.condition_syntax()?;
                    self.p.expect(Word("THEN"))?;
                    self.actions_syntax(depth + 1, in_loop)?;
                    if !self.starts_statement("ELSIF")? {
                        break;
                    }
                    self.p.advance()?;
                }
                if self.p.consume(Word("ELSE"))? {
                    self.actions_syntax(depth + 1, in_loop)?;
                }
                self.p.expect(Word("END"))?;
                self.p.expect(Word("IF"))?;
            } else if self.starts_statement("CONTINUE")? {
                self.continue_statement(in_loop)?;
            } else if self.starts_statement("RAISE")? {
                self.raise_statement()?;
            } else if self.starts_statement("EXIT")? {
                if !in_loop {
                    return Err(SYNTAX);
                }
                self.p.advance()?;
                self.p.expect(Word("WHEN"))?;
                self.condition_syntax()?;
            } else if self.starts_statement("WHILE")? {
                self.p.advance()?;
                self.condition_syntax()?;
                self.p.expect(Word("LOOP"))?;
                self.actions_syntax(depth + 1, true)?;
                self.p.expect(Word("END"))?;
                self.p.expect(Word("LOOP"))?;
            } else if self.starts_statement("FOR")? {
                if self.for_header()?.cursor {
                    self.cursor_source()?;
                    self.for_loop_start()?;
                    self.cursor_body(|b| b.actions_syntax(depth + 1, true))?;
                } else {
                    self.for_range(Self::value_syntax)?;
                    self.for_loop_start()?;
                    self.actions_syntax(depth + 1, true)?;
                }
                self.p.expect(Word("END"))?;
                self.p.expect(Word("LOOP"))?;
            } else if self.p.at(Word("SYS")) || self.p.at(Word("DBMS_OUTPUT")) {
                self.package()?;
                self.p.expect(Word("PUT_LINE"))?;
                self.p.expect(Symbol(b'('))?;
                self.named("ITEM")?;
                self.value_syntax()?;
                self.p.expect(Symbol(b')'))?;
            } else if self.p.consume(Word("SELECT"))? {
                self.select_syntax()?;
            } else if self.starts_insert()? {
                self.insert_syntax()?;
                self.insert_count += 1;
            } else if self.starts_change()? {
                self.change_syntax()?;
            } else if (self.subprograms || self.returns.is_some())
                && self.starts_statement("RETURN")?
            {
                self.p.advance()?;
                if !self.p.at(Symbol(b';')) {
                    self.value_syntax()?;
                }
            } else {
                self.member_name()?;
                if self.subprograms && self.p.at(Symbol(b'(')) {
                    self.call_syntax(0)?;
                } else {
                    self.field_syntax()?;
                    self.p.expect(Token::Assign)?;
                    self.value_syntax()?;
                }
            }
            self.p.expect(Symbol(b';'))?;
            if self.at_action_end() || self.starts_statement("ELSIF")? {
                return Ok(());
            }
        }
    }

    // Прямой compile_package_body может миновать проход DDL. Разбираем
    // тот же ограниченный SELECT и сохраняем координаты до связывания.
    pub(in crate::parser::output) fn cursor_source(&mut self) -> Result<CursorSource, Error> {
        self.p.expect(Symbol(b'('))?;
        let start = self.offset();
        self.p.expect(Word("SELECT"))?;
        let mut fields = Vec::new();
        self.projection_syntax(|offset| fields.push(offset))?;
        let source = self.select_tail_syntax()?;
        let end = self.offset();
        self.p.expect(Symbol(b')'))?;
        self.cursor_count += 1;
        Ok(CursorSource {
            start,
            end,
            source,
            fields,
        })
    }

    fn projection_syntax(&mut self, mut field: impl FnMut(usize)) -> Result<(), Error> {
        loop {
            // В select_into первый INTO завершает список проекции,
            // даже если в самой таблице есть одноимённый столбец.
            if self.p.at(Word("INTO")) {
                return Err(SYNTAX);
            }
            field(self.offset());
            self.p.ddl_name()?;
            if !self.p.consume(Symbol(b','))? {
                return Ok(());
            }
        }
    }

    fn select_syntax(&mut self) -> Result<(), Error> {
        if !self.p.consume(Symbol(b'*'))? {
            self.projection_syntax(|_| {})?;
        }
        self.p.expect(Word("INTO"))?;
        loop {
            self.member_name()?;
            self.field_syntax()?;
            if !self.p.consume(Symbol(b','))? {
                break;
            }
        }
        self.select_tail_syntax().map(|_| ())
    }

    fn select_tail_syntax(&mut self) -> Result<usize, Error> {
        self.p.expect(Word("FROM"))?;
        let source = self.offset();
        let schema = self.p.ddl_name()?;
        if !self.p.consume(Symbol(b'.'))? {
            return Err(Error("TABLE_SCHEMA_REQUIRED"));
        }
        let table = self.p.ddl_name()?;
        // Допустим только план одной пользовательской таблицы.
        if matches!(table.as_str(), "DUAL" | "V$VERSION")
            || (schema == "SYS" && crate::select::View::lookup(&table, false).is_some())
        {
            return Err(SYNTAX);
        }
        if self.p.consume(Word("WHERE"))? {
            self.p.ddl_name()?;
            self.comparison_syntax()?;
        }
        if self.p.consume(Word("ORDER"))? {
            self.p.expect(Word("BY"))?;
            if matches!(self.p.current, Token::Number(_)) {
                self.p.advance()?;
            } else {
                self.p.ddl_name()?;
            }
            self.p.direction(0)?;
        }
        Ok(source)
    }
}
