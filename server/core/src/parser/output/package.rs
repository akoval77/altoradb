//! Компиляция одной части пакета в сессии или при восстановлении.
//! Готовый код хранит только номера слотов и планы запросов.
use super::*;
use std::collections::{HashMap, HashSet};

mod ddl;
mod signature;
#[cfg(test)]
mod tests;
pub(super) use signature::check_literal;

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
}

pub struct PackageBody {
    interface: PackageSpecification,
    // После зарезервированных слотов привязок идут закрытые переменные,
    // формальные параметры и локальные переменные конкретной процедуры.
    pub(super) initial: Vec<Value>,
    pub(super) code: Vec<BlockCode>,
    dependencies: Vec<PackageDependency>,
}

impl std::fmt::Debug for PackageBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageBody")
            .field("schema", &self.schema())
            .field("name", &self.name())
            .field("private_count", &self.initial.len())
            .field("procedure_count", &self.code.len())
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

    pub fn dependencies(&self) -> &[PackageDependency] {
        &self.dependencies
    }
}

// Список зависимостей общий для всех процедур тела. Граница локальных
// переменных и защищённые от записи слоты задаются у каждой процедуры заново.
#[derive(Default)]
pub(super) struct Scope {
    pub first_local: usize,
    pub first_index: usize,
    pub max_locals: usize,
    pub read_only: Vec<usize>,
    pub dependencies: Vec<PackageDependency>,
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
    fn specification(&mut self, schema: &str) -> Result<PackageSpecification, Error> {
        let mut spec = self.header(schema, None)?;
        let mut names = HashSet::new();
        loop {
            self.p.expect(Word("PROCEDURE"))?;
            let offset = self.offset();
            let name = self.member_name()?;
            if !names.insert(name.clone()) {
                self.error_offset = Some(offset);
                return Err(Error("DUPLICATE_PROCEDURE"));
            }
            let params = self.parameters(None)?;
            self.locals.clear();
            self.p.expect(Symbol(b';'))?;
            spec.procedures.push(PackageProcedure { name, params });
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
        let names: HashMap<_, _> = spec
            .procedures
            .iter()
            .enumerate()
            .map(|(i, p)| (p.name.as_str(), i))
            .collect();
        let mut initial = Vec::new();
        while !self.p.at(Word("PROCEDURE")) && !self.p.at(Word("END")) {
            initial.push(self.private_variable(&names)?);
        }
        let mut implementations: Vec<_> = (0..names.len()).map(|_| None).collect();
        while self.p.consume(Word("PROCEDURE"))? {
            let offset = self.offset();
            let name = self.member_name()?;
            self.error_offset = Some(offset);
            let &i = names.get(name.as_str()).ok_or(Error("UNKNOWN_NAME"))?;
            if implementations[i].is_some() {
                return Err(Error("DUPLICATE_PROCEDURE"));
            }
            self.error_offset = None;
            let params = self.parameters(Some(&spec.procedures[i].params))?;
            let procedure = PackageProcedure { name, params };
            let code = self.implementation(&procedure, initial.len())?;
            implementations[i] = Some((procedure, code));
            self.locals.truncate(initial.len());
        }
        if !self.p.at(Word("END")) {
            return Err(SYNTAX);
        }
        let mut code = Vec::with_capacity(implementations.len());
        for entry in implementations {
            let (procedure, implementation) = entry.ok_or(Error("MISSING_IMPLEMENTATION"))?;
            interface.procedures.push(procedure);
            code.push(implementation);
        }
        self.end_named(&interface.name)?;
        self.p.expect(Token::End)?;
        Ok(PackageBody {
            interface,
            initial,
            code,
            dependencies: self.procedure.take().unwrap_or_default().dependencies,
        })
    }

    fn implementation(
        &mut self,
        procedure: &PackageProcedure,
        private_count: usize,
    ) -> Result<BlockCode, Error> {
        self.p.expect(Word("AS"))?;
        let scope = self.procedure.get_or_insert_default();
        scope.first_local = self.locals.len();
        scope.read_only = procedure
            .params
            .iter()
            .enumerate()
            .filter(|(_, param)| param.direction == BindDirection::In)
            .map(|(i, _)| PARAM_LIMIT + private_count + i)
            .collect();
        self.action_count = 0;
        let mut actions = Vec::new();
        if !self.p.at(Word("BEGIN")) {
            self.declarations(&mut actions)?;
        }
        self.p.expect(Word("BEGIN"))?;
        let scope = self.procedure.get_or_insert_default();
        scope.first_index = PARAM_LIMIT + self.locals.len();
        scope.max_locals = self.locals.len();
        let body_start = actions.len();
        actions.extend(self.actions(0)?);
        self.end_named(&procedure.name)?;
        let mut code = self.code(actions, body_start, Vec::new());
        // В locals уже нет индексов, но кадру нужны слоты до пика вложенности.
        if let Some(scope) = &self.procedure {
            code.local_types.resize(scope.max_locals, Number);
        }
        Ok(code)
    }
}
