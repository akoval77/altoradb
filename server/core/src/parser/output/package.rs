//! Компиляция одной части пакета в сессии или при восстановлении.
//! Готовый код хранит только номера слотов и планы запросов.
use super::*;
use std::collections::{HashMap, HashSet};

mod ddl;
mod signature;
#[cfg(test)]
mod tests;
pub(super) use signature::{check_literal, LocalSignature};

// Имя объекта в журнале уже приведено к верхнему регистру.
// Для него действуют оба ограничения из BlockParser::member_name.
pub(crate) fn valid_package_name(name: &str) -> bool {
    crate::parser::ddl::identifier(name).is_ok() && !signature::reserved(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackagePart {
    Specification,
    Body,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageError {
    pub part: PackagePart,
    pub error: Error,
    pub line: usize,
    pub column: usize,
}

impl PackageError {
    fn new(part: PackagePart, e: BlockError) -> Self {
        Self {
            part,
            error: e.error,
            line: e.line,
            column: e.column,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct AlterPackage {
    pub schema: String,
    pub name: String,
    pub part: PackagePart,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PackageProcedure {
    pub name: String,
    pub params: Vec<OutputParam>,
}

/// У функции есть тип результата, не входящий в список параметров.
#[derive(Debug, PartialEq, Eq)]
pub struct PackageFunction {
    pub name: String,
    pub params: Vec<OutputParam>,
    pub returns: ColumnType,
}

/// Индекс в procedures() или functions(). Позиция в members() задаёт
/// общий порядок объявления и индекс кода независимо от порядка тел.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageMember {
    Procedure(usize),
    Function(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CreatePackage {
    pub replace: bool,
    pub has_functions: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDependency {
    pub schema: String,
    pub name: String,
    /// Версия определения таблицы, общая для всех её упоминаний в теле.
    pub version: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PackageSpecification {
    schema: String,
    name: String,
    replace: bool,
    procedures: Vec<PackageProcedure>,
    functions: Vec<PackageFunction>,
    members: Vec<PackageMember>,
}

impl PackageSpecification {
    pub fn schema(&self) -> &str {
        &self.schema
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn replace(&self) -> bool {
        self.replace
    }

    pub fn procedures(&self) -> &[PackageProcedure] {
        &self.procedures
    }

    pub fn functions(&self) -> &[PackageFunction] {
        &self.functions
    }

    pub fn members(&self) -> &[PackageMember] {
        &self.members
    }

    pub(crate) fn signature(
        &self,
        member: PackageMember,
    ) -> (&str, &[OutputParam], Option<ColumnType>) {
        match member {
            PackageMember::Procedure(i) => {
                let p = &self.procedures[i];
                (&p.name, &p.params, None)
            }
            PackageMember::Function(i) => {
                let f = &self.functions[i];
                (&f.name, &f.params, Some(f.returns))
            }
        }
    }

    fn add(&mut self, name: String, params: Vec<OutputParam>, returns: Option<ColumnType>) {
        if let Some(returns) = returns {
            self.members
                .push(PackageMember::Function(self.functions.len()));
            self.functions.push(PackageFunction {
                name,
                params,
                returns,
            });
        } else {
            self.members
                .push(PackageMember::Procedure(self.procedures.len()));
            self.procedures.push(PackageProcedure { name, params });
        }
    }
}

pub(super) struct LocalRoutine {
    pub signature: LocalSignature,
    pub code: BlockCode,
}

pub struct PackageBody {
    interface: PackageSpecification,
    // После зарезервированных слотов привязок идут закрытые переменные,
    // формальные параметры и локальные переменные конкретной процедуры.
    pub(super) initial: Vec<Value>,
    pub(super) code: Vec<BlockCode>,
    // Тот же индекс спецификации, затем порядок объявлений в реализации.
    pub(super) routines: Vec<Vec<LocalRoutine>>,
    dependencies: Vec<PackageDependency>,
}

impl std::fmt::Debug for PackageBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageBody")
            .field("schema", &self.schema())
            .field("name", &self.name())
            .field("private_count", &self.initial.len())
            .field("procedure_count", &self.procedures().len())
            .field("function_count", &self.functions().len())
            .field(
                "helper_count",
                &self.routines.iter().map(Vec::len).sum::<usize>(),
            )
            .field("dependencies", &self.dependencies)
            .finish_non_exhaustive()
    }
}

impl PackageBody {
    pub fn schema(&self) -> &str {
        self.interface.schema()
    }

    pub fn name(&self) -> &str {
        self.interface.name()
    }

    pub fn replace(&self) -> bool {
        self.interface.replace()
    }

    /// Порядок спецификации сохраняется независимо от порядка реализаций.
    pub fn procedures(&self) -> &[PackageProcedure] {
        self.interface.procedures()
    }

    pub fn functions(&self) -> &[PackageFunction] {
        self.interface.functions()
    }

    pub fn members(&self) -> &[PackageMember] {
        self.interface.members()
    }

    pub(super) fn signature(&self, index: usize) -> (&str, &[OutputParam], Option<ColumnType>) {
        self.interface.signature(self.members()[index])
    }

    pub fn dependencies(&self) -> &[PackageDependency] {
        &self.dependencies
    }
}

// Список зависимостей общий для всех процедур тела. Границу локальных
// переменных задаём у каждой процедуры заново.
#[derive(Default)]
pub(super) struct Scope {
    pub schema: String,
    pub first_local: usize,
    pub dependencies: Vec<PackageDependency>,
    pub routines: Vec<LocalRoutine>,
}

impl Scope {
    pub(super) fn depend_on(&mut self, table: &crate::Table) -> Result<(), Error> {
        if let Some(d) = self
            .dependencies
            .iter()
            .find(|d| d.schema == table.schema && d.name == table.name)
        {
            if d.version != table.version {
                return Err(Error("STALE_TABLE"));
            }
        } else {
            self.dependencies.push(PackageDependency {
                schema: table.schema.clone(),
                name: table.name.clone(),
                version: table.version,
            });
        }
        Ok(())
    }
}

impl Session {
    /// Проверить одну спецификацию без публикации в каталоге.
    pub fn compile_package_specification(
        &self,
        sql: &str,
    ) -> Result<PackageSpecification, PackageError> {
        Context::Session(self).compile_package_specification_in(sql, self.current_schema())
    }

    /// Связать одно тело с уже проверенным интерфейсом. Запросы не исполняются.
    pub fn compile_package_body(
        &self,
        sql: &str,
        spec: &PackageSpecification,
    ) -> Result<PackageBody, PackageError> {
        Context::Session(self).compile_package_body_in(sql, self.current_schema(), spec)
    }

    /// Разобрать команду повторной компиляции без поиска и изменения пакета.
    pub fn parse_alter_package(&self, sql: &str) -> Result<AlterPackage, PackageError> {
        Context::Session(self).package_unit(sql, PackagePart::Specification, |b, part| {
            b.p.expect(Word("ALTER"))?;
            b.p.expect(Word("PACKAGE"))?;
            let (schema, name) = b.package_name(self.current_schema())?;
            b.p.expect(Word("COMPILE"))?;
            if b.p.at(Word("BODY")) {
                *part = PackagePart::Body;
                b.p.advance()?;
            } else {
                b.p.expect(Word("SPECIFICATION"))?;
            }
            b.p.consume(Symbol(b';'))?;
            b.p.expect(Token::End)?;
            Ok(AlterPackage {
                schema,
                name,
                part: *part,
            })
        })
    }
}

impl Context<'_> {
    pub(crate) fn compile_package_specification_in(
        &self,
        sql: &str,
        schema: &str,
    ) -> Result<PackageSpecification, PackageError> {
        self.package_unit(sql, PackagePart::Specification, |b, _| {
            b.specification(schema)
        })
    }

    pub(crate) fn compile_package_body_in(
        &self,
        sql: &str,
        schema: &str,
        spec: &PackageSpecification,
    ) -> Result<PackageBody, PackageError> {
        self.package_unit(sql, PackagePart::Body, |b, _| b.body(schema, spec))
    }

    fn package_unit<'a, T>(
        &'a self,
        sql: &'a str,
        mut part: PackagePart,
        parse: impl FnOnce(&mut BlockParser<'a>, &mut PackagePart) -> Result<T, Error>,
    ) -> Result<T, PackageError> {
        let mut b = BlockParser::new(*self, sql).map_err(|mut e| {
            if e.error == Error("SQL_LENGTH") {
                // Первый символ, целиком не поместившийся в 65 536 байт.
                let mut offset = crate::parser::SQL_LIMIT;
                while !sql.is_char_boundary(offset) {
                    offset -= 1;
                }
                e = BlockError::at(sql, offset, e.error);
            }
            PackageError::new(part, e)
        })?;
        b.p.comparisons = true;
        b.p.allow_binds = false;
        parse(&mut b, &mut part).map_err(|error| PackageError::new(part, b.diagnostic(error)))
    }
}

impl BlockParser<'_> {
    pub(super) fn starts_subprogram(&self) -> bool {
        self.p.at(Word("FUNCTION")) || self.p.at(Word("PROCEDURE"))
    }

    fn specification(&mut self, schema: &str) -> Result<PackageSpecification, Error> {
        let mut spec = self.header(schema, None)?;
        let mut names = HashSet::new();
        loop {
            let function = self.public_kind()?;
            let offset = self.offset();
            let name = self.member_name()?;
            if !names.insert(name.clone()) {
                self.error_offset = Some(offset);
                return Err(Error("DUPLICATE_PROCEDURE"));
            }
            let (params, returns) = self.public_signature(function, None)?;
            self.locals.clear();
            self.p.expect(Symbol(b';'))?;
            spec.add(name, params, returns);
            if self.p.at(Word("END")) {
                break;
            }
        }
        self.end_named(&spec.name)?;
        self.p.expect(Token::End)?;
        Ok(spec)
    }

    fn body(&mut self, schema: &str, spec: &PackageSpecification) -> Result<PackageBody, Error> {
        let mut interface = self.header(schema, Some(spec))?;
        self.procedure = Some(Scope {
            schema: interface.schema.clone(),
            ..Scope::default()
        });
        let names: HashMap<_, _> = spec
            .members
            .iter()
            .enumerate()
            .map(|(i, &member)| (spec.signature(member).0, i))
            .collect();
        let mut initial = Vec::new();
        while !self.starts_subprogram() && !self.p.at(Word("END")) {
            initial.push(self.private_variable(&names)?);
        }
        let mut implementations: Vec<_> = (0..names.len()).map(|_| None).collect();
        while self.starts_subprogram() {
            let function = self.public_kind()?;
            let offset = self.offset();
            let name = self.member_name()?;
            self.error_offset = Some(offset);
            let &i = names.get(name.as_str()).ok_or(Error("UNKNOWN_NAME"))?;
            if implementations[i].is_some() {
                return Err(Error("DUPLICATE_PROCEDURE"));
            }
            let (_, expected, result) = spec.signature(spec.members[i]);
            if function != result.is_some() {
                return Err(TYPE_MISMATCH);
            }
            self.error_offset = None;
            let (params, returns) = self.public_signature(function, Some(expected))?;
            let (code, routines) = self.implementation(&name, returns)?;
            implementations[i] = Some((name, params, returns, code, routines));
            self.locals.truncate(initial.len());
            self.records.clear();
        }
        if !self.p.at(Word("END")) {
            return Err(SYNTAX);
        }
        let mut code = Vec::with_capacity(implementations.len());
        let mut routines = Vec::with_capacity(implementations.len());
        for entry in implementations {
            let (name, params, returns, implementation, helpers) =
                entry.ok_or(Error("MISSING_IMPLEMENTATION"))?;
            interface.add(name, params, returns);
            code.push(implementation);
            routines.push(helpers);
        }
        self.end_named(&interface.name)?;
        self.p.expect(Token::End)?;
        Ok(PackageBody {
            interface,
            initial,
            code,
            routines,
            dependencies: self.procedure.take().unwrap().dependencies,
        })
    }

    fn implementation(
        &mut self,
        name: &str,
        returns: Option<ColumnType>,
    ) -> Result<(BlockCode, Vec<LocalRoutine>), Error> {
        self.p.expect(Word("AS"))?;
        let scope = self.procedure.as_mut().unwrap();
        scope.first_local = self.locals.len();
        self.returns = returns;
        self.action_count = 0;
        self.reset_paths();
        let mut actions = Vec::new();
        if !self.p.at(Word("BEGIN")) && !self.starts_subprogram() {
            self.declarations(&mut actions, false)?;
        }
        self.subprograms = self.starts_subprogram();
        if returns.is_some() && self.subprograms {
            return Err(SYNTAX);
        }
        while self.starts_subprogram() {
            let signature = self.local_signature()?;
            if signature.name == name
                || self.binding(&signature.name).is_some()
                || self.local_routine(&signature.name).is_some()
            {
                self.error_offset = Some(signature.offset);
                return Err(Error("DUPLICATE_NAME"));
            }
            // Вызов становится доступен только после успешного END.
            let code = self.helper_body(&signature)?;
            self.procedure
                .as_mut()
                .unwrap()
                .routines
                .push(LocalRoutine { signature, code });
        }
        let code = self.routine_body(name, |b| b.executable(actions, 0, 0, false))?;
        self.subprograms = false;
        self.returns = None;
        Ok((
            code,
            std::mem::take(&mut self.procedure.as_mut().unwrap().routines),
        ))
    }

    fn reset_paths(&mut self) {
        self.assigned = Some([false; PARAM_LIMIT]);
        self.on_continue = None;
        self.on_error = ExceptionPaths::default();
    }

    pub(super) fn local_routine(&self, name: &str) -> Option<usize> {
        self.procedure
            .as_ref()?
            .routines
            .iter()
            .position(|r| r.signature.name.eq_ignore_ascii_case(name))
    }

    fn helper_body(&mut self, signature: &LocalSignature) -> Result<BlockCode, Error> {
        // В кадре помощника недоступны даже закрытые переменные пакета.
        // Список зависимостей и счётчик команд общие для всех тел.
        let outer = std::mem::take(&mut self.locals);
        let outer_records = std::mem::take(&mut self.records);
        self.reset_paths();
        let scope = self.procedure.as_mut().unwrap();
        let first = std::mem::replace(&mut scope.first_local, signature.params.len());
        self.returns = signature.returns;
        for (i, formal) in signature.params.iter().enumerate() {
            self.error_offset = Some(formal.offset);
            if i == PARAM_LIMIT {
                return Err(Error("PARAM_LIMIT"));
            }
            let param = &formal.param;
            if self.local(&param.name).is_ok() {
                return Err(Error("DUPLICATE_NAME"));
            }
            if param.direction == BindDirection::Out
                && (signature.returns.is_some() || formal.default.is_some())
            {
                return Err(Error("DIRECTION_MISMATCH"));
            }
            if let Some((offset, value)) = &formal.default {
                self.error_offset = Some(*offset);
                check_literal(value, param.column_type)?;
            }
            self.locals.push(Local {
                // Идентификаторы ASCII, у нормализованного имени та же длина.
                name: &self.sql[formal.offset..formal.offset + param.name.len()],
                ty: param.column_type,
                write_error: (param.direction == BindDirection::In).then_some(Error("WRITE_TO_IN")),
            });
            self.error_offset = None;
        }
        let mut actions = Vec::new();
        if !self.p.at(Word("BEGIN")) {
            self.declarations(&mut actions, false)?;
        }
        let code = self.routine_body(&signature.name, |b| b.executable(actions, 0, 0, false))?;
        self.locals = outer;
        self.records = outer_records;
        let scope = self.procedure.as_mut().unwrap();
        scope.first_local = first;
        self.returns = None;
        self.reset_paths();
        Ok(code)
    }

    // Каждый помощник, как и публичная процедура, начинает свой блок
    // вне циклов. Оба прохода требуют одинакового завершения тела.
    fn routine_body<T>(
        &mut self,
        name: &str,
        block: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.p.expect(Word("BEGIN"))?;
        let result = block(self)?;
        self.end_named(name)?;
        self.cursor_syntax = CursorSyntax::None;
        Ok(result)
    }
}
