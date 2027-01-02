//! Одной публикации соответствует целое определение. Снимок владельца не
//! удерживает планы запросов и не позволяет передать их обратно для установки.
use super::{
    coordinator::{Access, Boundary},
    publication::Metadata,
    tx::next,
    Catalog, PrincipalId, Privilege, SchemaId, Table, UNAVAILABLE,
};
use crate::journal::codec::PackageImage;
use crate::parser::output::package::CreatePackage;
use crate::parser::select::Context;
use crate::{
    AlterPackage, Error, PackageBody, PackageDependency, PackageError, PackagePart,
    PackageSpecification, Session,
};
use std::{fmt, sync::Arc};

mod calls;
pub(crate) use calls::{PackageRef, PackageStates};

const NO_PACKAGE: Error = Error("NO_PACKAGE");
const STALE_PACKAGE: Error = Error("STALE_PACKAGE");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageStatus {
    Valid,
    Invalid,
}

/// Результат компиляции именно той части, которую установила команда DDL.
/// Не содержит текста пакета или информации о других частях.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageDdlStatus {
    pub part: PackagePart,
    pub status: PackageStatus,
    /// Для установленной части со статусом Invalid всегда указана причина.
    pub diagnostic: Option<PackageError>,
}

/// Почему прежде проверенное тело больше нельзя исполнять.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageInvalidation {
    SpecificationChanged,
    TableDropped,
    SelectRevoked,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PackagePartInfo {
    /// Точный текст последнего принятого CREATE, в том числе после ALTER.
    pub source: Arc<str>,
    pub generation: u64,
    pub status: PackageStatus,
    pub diagnostic: Option<PackageError>,
    pub invalidation: Option<PackageInvalidation>,
    /// Только для успешно связанного тела. Сохраняется при инвалидировании.
    pub specification_generation: Option<u64>,
    pub dependencies: Arc<[PackageDependency]>,
}

impl fmt::Debug for PackagePartInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PackagePartInfo")
            .field("generation", &self.generation)
            .field("status", &self.status)
            .field("diagnostic", &self.diagnostic)
            .field("invalidation", &self.invalidation)
            .field("specification_generation", &self.specification_generation)
            .field("dependencies", &self.dependencies)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfo {
    pub schema: String,
    pub name: String,
    pub specification: PackagePartInfo,
    pub body: Option<PackagePartInfo>,
}

pub(super) type Key = (SchemaId, String);
pub(super) type Invalidations = Vec<(Key, Arc<Definition>)>;

// Признак относится к исходнику. У INVALID может не остаться ни
// скомпилированного интерфейса, ни кода. ALTER сохраняет оба признака.
#[derive(Clone, Copy, Default)]
struct FunctionParts {
    specification: bool,
    body: bool,
}

pub(super) struct Definition {
    functions: FunctionParts,
    info: Arc<PackageInfo>,
    interface: Option<Arc<PackageSpecification>>,
    code: Option<Arc<PackageBody>>,
}

/// Обе ссылки взяты из одной публикации. Номер поколения тела может
/// сохраниться при отзыве права, поэтому по нему нельзя обновлять снимок.
pub(crate) type DictionaryPackage = (Arc<PackageInfo>, Option<Arc<PackageSpecification>>);

impl Definition {
    pub(super) fn image(&self, schema: SchemaId) -> Result<PackageImage, Error> {
        if self.functions.specification || self.functions.body {
            return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
        }
        PackageImage::encode(schema.number(), &self.info, self.interface.as_deref())
    }
}

impl PackagePartInfo {
    fn compiled<T>(
        source: Arc<str>,
        generation: u64,
        result: Result<T, PackageError>,
    ) -> Result<(Self, Option<Arc<T>>), Error> {
        let (status, diagnostic, code) = match result {
            Ok(code) => (PackageStatus::Valid, None, Some(Arc::new(code))),
            Err(e) => {
                // Отказы самого каталога не являются ошибками исходника.
                if matches!(
                    e.error,
                    UNAVAILABLE | Error("STALE_TABLE") | Error("ID_EXHAUSTED")
                ) {
                    return Err(e.error);
                }
                (PackageStatus::Invalid, Some(e), None)
            }
        };
        Ok((
            Self {
                source,
                generation,
                status,
                diagnostic,
                invalidation: None,
                specification_generation: None,
                dependencies: Arc::default(),
            },
            code,
        ))
    }

    fn invalidate(&mut self, cause: PackageInvalidation) {
        if self.status == PackageStatus::Valid {
            self.status = PackageStatus::Invalid;
            self.invalidation = Some(cause);
        }
    }
}

// Исходные данные для компиляции без блокировки каталога. Писатель базы
// остаётся захваченным от предварительной фиксации до установки.
struct Compilation {
    functions: FunctionParts,
    key: Key,
    target: AlterPackage,
    previous: Option<Arc<Definition>>,
    source: Arc<str>,
    generation: u64,
}

impl Compilation {
    fn compile(&self, context: Context<'_>) -> Result<Definition, Error> {
        let source = self.source.clone();
        let schema = &self.target.schema;
        let (specification, body, interface, code) = match self.target.part {
            PackagePart::Specification => {
                let result = context.compile_package_specification_in(&source, schema);
                let (specification, interface) =
                    PackagePartInfo::compiled(source, self.generation, result)?;
                let mut body = self.previous.as_ref().and_then(|d| d.info.body.clone());
                if let Some(body) = &mut body {
                    body.invalidate(PackageInvalidation::SpecificationChanged);
                }
                (specification, body, interface, None)
            }
            PackagePart::Body => {
                let previous = self.previous.as_ref().ok_or(NO_PACKAGE)?;
                let spec = previous
                    .interface
                    .as_ref()
                    .ok_or(Error("INVALID_SPECIFICATION"))?;
                let result = context.compile_package_body_in(&source, schema, spec);
                let (mut body, code) = PackagePartInfo::compiled(source, self.generation, result)?;
                let specification = previous.info.specification.clone();
                if let Some(compiled) = &code {
                    body.specification_generation = Some(specification.generation);
                    body.dependencies = compiled.dependencies().into();
                }
                (specification, Some(body), Some(spec.clone()), code)
            }
        };
        Ok(Definition {
            functions: self.functions,
            info: Arc::new(PackageInfo {
                schema: schema.clone(),
                name: self.target.name.clone(),
                specification,
                body,
            }),
            interface,
            code,
        })
    }
}

impl Catalog {
    pub(super) fn pin_packages(
        &self,
        actor: PrincipalId,
        packages: &mut Vec<DictionaryPackage>,
    ) -> Result<(), Error> {
        for definition in self.packages.values() {
            if self.identities.owner(&definition.info.schema)? == actor {
                packages.push((definition.info.clone(), definition.interface.clone()));
            }
        }
        Ok(())
    }

    // Вычисляем единственный допустимый результат этой публикации на том
    // каталоге, который был виден при записи. Старую INVALID не компилируем.
    pub(super) fn recover_package(
        &self,
        image: &PackageImage,
        torn_header: Option<&[u8]>,
    ) -> Result<(Key, Arc<Definition>), Error> {
        let invalid = Error("INVALID_JOURNAL");
        let schema = self
            .identities
            .schema_name(image.schema_id)
            .map_err(|_| invalid)?;
        let key = (self.identities.schema(schema)?, image.name.clone());
        let previous = self.packages.get(&key);
        let generation = next(self.position.seq)?;
        let (part, sql) = image.source(
            generation,
            previous.map(|d| (d.info.as_ref(), d.interface.as_deref())),
        )?;
        let owner = self.identities.owner(schema)?;
        let lookup = |name: crate::parser::ddl::TableName| {
            self.lookup(&name.qualified()?, owner, Privilege::Select)
                .cloned()
        };
        let context = Context::Recovery(&lookup);
        let (target, create) = context
            .parse_package_create(&sql, schema)
            .map_err(|_| invalid)?;
        if create.has_functions
            || target.schema != schema
            || target.name != image.name
            || target.part != part
        {
            return Err(invalid);
        }
        // ALTER повторяет ранее принятый CREATE без изменения его текста.
        let old = previous.and_then(|d| match part {
            PackagePart::Specification => Some(&d.info.specification),
            PackagePart::Body => d.info.body.as_ref(),
        });
        if !create.replace && old.is_some_and(|p| p.source.as_ref() != sql) {
            return Err(invalid);
        }
        let input = Compilation {
            functions: FunctionParts::default(),
            key,
            target,
            previous: previous.cloned(),
            source: sql.into(),
            generation,
        };
        let definition = input.compile(context).map_err(|_| invalid)?;
        if !image.matches(&definition.image(input.key.0)?, torn_header) {
            return Err(invalid);
        }
        Ok((input.key, Arc::new(definition)))
    }

    fn compilation(
        &self,
        actor: PrincipalId,
        target: AlterPackage,
        create: Option<CreatePackage>,
        sql: &str,
    ) -> Result<Compilation, Error> {
        if self.active.values().any(|tx| tx.has_writes()) {
            return Err(Error("WRITE_BUSY"));
        }
        self.require_owner(&target.schema, actor)?;
        let key = (self.identities.schema(&target.schema)?, target.name.clone());
        let previous = self.packages.get(&key);
        let part = previous.and_then(|d| match target.part {
            PackagePart::Specification => Some(&d.info.specification),
            PackagePart::Body => d.info.body.as_ref(),
        });
        let mut functions = previous.map_or_else(FunctionParts::default, |d| d.functions);
        if let Some(create) = create {
            match target.part {
                PackagePart::Specification => functions.specification = create.has_functions,
                PackagePart::Body => functions.body = create.has_functions,
            }
        }
        let source = match create.map(|c| c.replace) {
            Some(false) if part.is_some() => return Err(Error("PACKAGE_EXISTS")),
            Some(_) => Arc::from(sql),
            None => part.ok_or(NO_PACKAGE)?.source.clone(),
        };
        Ok(Compilation {
            functions,
            key,
            target,
            previous: previous.cloned(),
            source,
            generation: next(self.position.seq)?,
        })
    }

    fn validate_package(
        &self,
        actor: PrincipalId,
        input: &Compilation,
        definition: &Definition,
    ) -> Result<(), Error> {
        let info = &definition.info;
        self.require_owner(&info.schema, actor)?;
        // Сравнение Arc охватывает оба поколения и инвалидирование без смены номера.
        let current = self.packages.get(&input.key);
        if self.identities.schema(&info.schema)? != input.key.0
            || info.name != input.key.1
            || current.map(Arc::as_ptr) != input.previous.as_ref().map(Arc::as_ptr)
            || next(self.position.seq)? != input.generation
        {
            return Err(STALE_PACKAGE);
        }
        if let Some(interface) = &definition.interface {
            if interface.schema() != info.schema || interface.name() != info.name {
                return Err(STALE_PACKAGE);
            }
        }
        if let Some(code) = &definition.code {
            if code.schema() != info.schema || code.name() != info.name {
                return Err(STALE_PACKAGE);
            }
            for dependency in code.dependencies() {
                let key = (dependency.schema.clone(), dependency.name.clone());
                if self.lookup(&key, actor, Privilege::Select)?.version != dependency.version {
                    return Err(Error("STALE_TABLE"));
                }
            }
        }
        Ok(())
    }

    pub(super) fn privilege_invalidations(
        &self,
        table: &Table,
        principal: PrincipalId,
        mask: u8,
    ) -> Result<Invalidations, Error> {
        let before = self.privileges.mask(table, principal);
        if before & !mask & Privilege::Select as u8 == 0 {
            return Ok(Vec::new());
        }
        self.invalidations(table.version, Some(principal))
    }

    // Одно правило для подготовки DROP/REVOKE и воспроизведения COMMIT.
    // При DROP теряют доступ все владельцы, при REVOKE — только получатель.
    pub(super) fn invalidations(
        &self,
        version: u64,
        revoked: Option<PrincipalId>,
    ) -> Result<Invalidations, Error> {
        let mut replacements = Vec::new();
        for (key, definition) in &self.packages {
            let Some(body) = &definition.info.body else {
                continue;
            };
            if body.status != PackageStatus::Valid
                || !body.dependencies.iter().any(|d| d.version == version)
            {
                continue;
            }
            let cause = if let Some(actor) = revoked {
                if self.identities.owner(&definition.info.schema)? != actor {
                    continue;
                }
                PackageInvalidation::SelectRevoked
            } else {
                PackageInvalidation::TableDropped
            };
            let mut info = (*definition.info).clone();
            info.body.as_mut().unwrap().invalidate(cause);
            replacements.push((
                key.clone(),
                Arc::new(Definition {
                    functions: definition.functions,
                    info: Arc::new(info),
                    interface: definition.interface.clone(),
                    code: None,
                }),
            ));
        }
        Ok(replacements)
    }

    pub(super) fn install_invalidations(&mut self, replacements: Invalidations) {
        for (key, definition) in replacements {
            *self.packages.get_mut(&key).unwrap() = definition;
        }
    }
}

impl Session {
    /// Снимок обеих частей на момент чтения. Доступен только владельцу схемы.
    pub fn package_info(&self, name: &str) -> Result<Arc<PackageInfo>, Error> {
        let (schema, name) = self.parse_package_name(name)?;
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        catalog
            .require_owner(&schema, self.principal_id())
            .map_err(|_| NO_PACKAGE)?;
        let key = (catalog.identities.schema(&schema)?, name);
        Ok(catalog.packages.get(&key).ok_or(NO_PACKAGE)?.info.clone())
    }

    /// Устанавливает CREATE [OR REPLACE] или ALTER PACKAGE COMPILE.
    /// Семантическая ошибка даёт снимок с INVALID, отказ не меняет пакет.
    pub fn execute_package_ddl(&mut self, sql: &str) -> Result<Arc<PackageInfo>, Error> {
        self.publish_package(sql, || {}).map(|(info, _)| info)
    }

    /// Устанавливает часть пакета и возвращает результат из того же снимка.
    /// Отказ команды возвращает Err. Ошибка компиляции публикует Invalid.
    pub fn execute_package_ddl_status(&mut self, sql: &str) -> Result<PackageDdlStatus, Error> {
        self.publish_package(sql, || {}).map(|(_, status)| status)
    }

    fn publish_package(
        &self,
        sql: &str,
        after_binding: impl FnOnce(),
    ) -> Result<(Arc<PackageInfo>, PackageDdlStatus), Error> {
        let (target, create) = self.parse_package_ddl(sql)?;
        let mut writer = self.writer(Access::Write)?;
        let functions = create.is_some_and(|c| c.has_functions);
        writer.require_package_support(functions)?;
        let actor = self.principal_id();
        if !self.package_functions {
            // ALTER не содержит исходника. Замена одной части также может
            // затронуть ранее опубликованные функции из другой части.
            // Не раскрываем чужие определения и не меняем порядок отказов
            // обычного DDL. Писатель исключает замену вплоть до публикации.
            let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
            if functions
                || (catalog.require_owner(&target.schema, actor).is_ok()
                    && catalog
                        .identities
                        .schema(&target.schema)
                        .ok()
                        .and_then(|schema| catalog.packages.get(&(schema, target.name.clone())))
                        .is_some_and(|d| d.functions.specification || d.functions.body))
            {
                return Err(Error("PACKAGE_FUNCTION_DISABLED"));
            }
        }
        writer.commit(Boundary::BeforeDdl)?;
        let input = writer.catalog()?.compilation(actor, target, create, sql)?;
        // SELECT и %TYPE внутри тела сами берут каталог на чтение.
        let definition = Arc::new(input.compile(Context::Session(self))?);
        after_binding();
        let mut catalog = writer.catalog()?;
        catalog.validate_package(actor, &input, &definition)?;
        if input.previous.is_none() {
            catalog.packages.reserve(1);
        }
        let info = definition.info.clone();
        let part = input.target.part;
        let installed = match part {
            PackagePart::Specification => &info.specification,
            PackagePart::Body => info.body.as_ref().ok_or(UNAVAILABLE)?,
        };
        let result = PackageDdlStatus {
            part,
            status: installed.status,
            diagnostic: installed.diagnostic,
        };
        let publication = catalog.prepare_metadata(Metadata::Package(input.key, definition))?;
        writer.install(catalog, publication, Boundary::Final)?;
        Ok((info, result))
    }
}

#[cfg(test)]
mod tests;
