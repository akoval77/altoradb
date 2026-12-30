//! Пользователи и схемы создаются доверенным инициализатором.
//! Удаления и переименования пока нет, поэтому номера записей не переиспользуются.
use super::{
    coordinator::{Boundary, WriteGuard},
    publication::Metadata,
    tx::next,
    Catalog, TableCatalog, UNAVAILABLE,
};
use crate::{catalog::LOCAL_USER, journal::codec::Change, storage::Writer, DatabaseId, Error};
use std::{collections::HashMap, sync::MutexGuard};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PrincipalId(DatabaseId, u64);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SchemaId(DatabaseId, u64);

impl SchemaId {
    pub(super) fn number(self) -> u64 {
        self.1
    }
}

impl PrincipalId {
    pub(super) fn number(self) -> u64 {
        self.1
    }
}

#[derive(Default)]
pub(super) struct Identities {
    principals: HashMap<String, PrincipalId>,
    schemas: HashMap<String, (SchemaId, PrincipalId)>,
}

pub(super) struct NewSchema {
    name: String,
    id: SchemaId,
    owner: PrincipalId,
    principal: Option<String>,
}

impl NewSchema {
    pub(super) fn changes(&self) -> Vec<Change> {
        let mut changes = Vec::with_capacity(2);
        if let Some(name) = &self.principal {
            changes.push(Change::Principal {
                id: self.owner.1,
                name: name.clone(),
            });
        }
        changes.push(Change::Schema {
            id: self.id.1,
            name: self.name.clone(),
            owner_id: self.owner.1,
        });
        changes
    }
}

const NO_PRINCIPAL: Error = Error("NO_PRINCIPAL");
const NO_SCHEMA: Error = Error("NO_SCHEMA");

impl Identities {
    pub(super) fn next_principal(&self) -> Result<u64, Error> {
        next(self.principals.len() as u64)
    }

    pub(super) fn next_schema(&self) -> Result<u64, Error> {
        next(self.schemas.len() as u64)
    }

    // Идентификаторы выдаются подряд, удаления пользователей нет.
    pub(super) fn by_number(&self, id: u64) -> Result<PrincipalId, Error> {
        if !(1..=self.principals.len() as u64).contains(&id) {
            return Err(NO_PRINCIPAL);
        }
        Ok(PrincipalId(self.principal(LOCAL_USER)?.0, id))
    }

    // Владелец всегда существует и не получает явных прав.
    pub(super) fn has_grantee(&self) -> bool {
        self.principals.len() > 1
    }

    pub(super) fn possible_principal(&self, bytes: &[u8], except: Option<PrincipalId>) -> bool {
        self.principals
            .values()
            .any(|&id| Some(id) != except && id.1.to_le_bytes().starts_with(bytes))
    }

    pub(super) fn available(&self, name: &str) -> bool {
        name != "SYS" && !self.schemas.contains_key(name)
    }

    pub(super) fn restore_schema(
        &mut self,
        name: String,
        id: u64,
        owner: u64,
        principal: bool,
    ) -> Result<(), Error> {
        let database = self.principal(LOCAL_USER)?.0;
        self.install(NewSchema {
            principal: principal.then(|| name.clone()),
            name,
            id: SchemaId(database, id),
            owner: PrincipalId(database, owner),
        });
        Ok(())
    }

    pub(super) fn database(&self) -> Result<DatabaseId, Error> {
        Ok(self.principal(LOCAL_USER)?.0)
    }

    pub(super) fn snapshot(&self, rights: &mut super::snapshot::Rights) {
        rights.principals = self
            .principals
            .iter()
            .map(|(name, id)| (id.1, name.clone()))
            .collect();
        rights.principals.sort_unstable_by_key(|(id, _)| *id);
        rights.schemas = self
            .schemas
            .iter()
            .map(|(name, (id, owner))| (id.1, name.clone(), owner.1))
            .collect();
        rights.schemas.sort_unstable_by_key(|(id, _, _)| *id);
    }

    // Только после сравнения всех четырёх списков с проверенным префиксом.
    pub(super) fn restore_identities(
        &mut self,
        rights: &super::snapshot::Rights,
    ) -> Result<(), Error> {
        let database = self.database()?;
        self.principals = rights
            .principals
            .iter()
            .map(|(id, name)| (name.clone(), PrincipalId(database, *id)))
            .collect();
        self.schemas = rights
            .schemas
            .iter()
            .map(|(id, name, owner)| {
                (
                    name.clone(),
                    (SchemaId(database, *id), PrincipalId(database, *owner)),
                )
            })
            .collect();
        Ok(())
    }

    // Удаление и переименование отсутствуют. Исходные ID и владельцы неизменяемы.
    pub(super) fn initial(&self) -> bool {
        self.principals.len() == 1 && self.schemas.len() == 2
    }

    pub(super) fn schema(&self, name: &str) -> Result<SchemaId, Error> {
        self.schemas.get(name).map(|&(id, _)| id).ok_or(NO_SCHEMA)
    }

    pub(super) fn owner(&self, schema: &str) -> Result<PrincipalId, Error> {
        self.schemas
            .get(schema)
            .map(|&(_, owner)| owner)
            .ok_or(NO_SCHEMA)
    }

    pub(super) fn principal(&self, name: &str) -> Result<PrincipalId, Error> {
        self.principals.get(name).copied().ok_or(NO_PRINCIPAL)
    }

    fn prepare_schema(&mut self, name: String, owner: PrincipalId) -> Result<NewSchema, Error> {
        if !self.available(&name) {
            return Err(Error("SCHEMA_EXISTS"));
        }
        let id = SchemaId(owner.0, self.next_schema()?);
        self.schemas.reserve(1);
        Ok(NewSchema {
            name,
            id,
            owner,
            principal: None,
        })
    }

    pub(super) fn install(&mut self, schema: NewSchema) {
        if let Some(name) = schema.principal {
            self.principals.insert(name, schema.owner);
        }
        self.schemas.insert(schema.name, (schema.id, schema.owner));
    }
}

impl TableCatalog {
    pub(crate) fn new(database: DatabaseId) -> Self {
        let local = PrincipalId(database, 1);
        let identities = Identities {
            principals: HashMap::from([(LOCAL_USER.into(), local)]),
            schemas: HashMap::from([
                (LOCAL_USER.into(), (SchemaId(database, 1), local)),
                ("APP".into(), (SchemaId(database, 2), local)),
            ]),
        };
        Self(
            Catalog {
                identities,
                ..Catalog::default()
            }
            .into(),
        )
    }

    pub(crate) fn create_principal(
        &self,
        writer: MutexGuard<'_, Writer>,
        database: DatabaseId,
        name: String,
    ) -> Result<PrincipalId, Error> {
        let mut writer = WriteGuard::metadata(self, writer, None);
        let mut catalog = writer.catalog()?;
        let ids = &mut catalog.identities;
        if ids.principals.contains_key(&name) {
            return Err(Error("PRINCIPAL_EXISTS"));
        }
        let id = PrincipalId(database, ids.next_principal()?);
        let mut schema = ids.prepare_schema(name.clone(), id)?;
        ids.principals.reserve(1);
        schema.principal = Some(name);
        let publication = catalog.prepare_metadata(Metadata::Schema(schema))?;
        writer.install(catalog, publication, Boundary::Final)?;
        Ok(id)
    }

    pub(crate) fn create_schema(
        &self,
        writer: MutexGuard<'_, Writer>,
        name: String,
        owner: &str,
    ) -> Result<SchemaId, Error> {
        let mut writer = WriteGuard::metadata(self, writer, None);
        let mut catalog = writer.catalog()?;
        let ids = &mut catalog.identities;
        let owner = ids.principal(owner)?;
        let schema = ids.prepare_schema(name, owner)?;
        let id = schema.id;
        let publication = catalog.prepare_metadata(Metadata::Schema(schema))?;
        writer.install(catalog, publication, Boundary::Final)?;
        Ok(id)
    }

    pub(crate) fn principal(&self, name: &str) -> Result<(PrincipalId, SchemaId), Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        let ids = &catalog.identities;
        Ok((ids.principal(name)?, ids.schema(name)?))
    }

    pub(crate) fn schema(&self, name: &str) -> Result<SchemaId, Error> {
        self.0
            .read()
            .map_err(|_| UNAVAILABLE)?
            .identities
            .schema(name)
    }
}
