//! Пользователи и схемы создаются доверенным инициализатором.
//! Удаления и переименования пока нет, поэтому номера записей не переиспользуются.
use super::{Catalog, TableCatalog, UNAVAILABLE};
use crate::{catalog::LOCAL_USER, DatabaseId, Error};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PrincipalId(DatabaseId, u64);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SchemaId(DatabaseId, u64);

#[derive(Default)]
pub(super) struct Identities {
    principals: HashMap<String, PrincipalId>,
    schemas: HashMap<String, (SchemaId, PrincipalId)>,
}

const NO_PRINCIPAL: Error = Error("NO_PRINCIPAL");
const NO_SCHEMA: Error = Error("NO_SCHEMA");

impl Identities {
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

    fn add_schema(&mut self, name: String, owner: PrincipalId) -> Result<SchemaId, Error> {
        if name == "SYS" || self.schemas.contains_key(&name) {
            return Err(Error("SCHEMA_EXISTS"));
        }
        let id = SchemaId(owner.0, self.schemas.len() as u64 + 1);
        self.schemas.insert(name, (id, owner));
        Ok(id)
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
        database: DatabaseId,
        name: String,
    ) -> Result<PrincipalId, Error> {
        let mut catalog = self.0.write().map_err(|_| UNAVAILABLE)?;
        let publication = catalog.prepare_publication(None)?;
        let ids = &mut catalog.identities;
        if ids.principals.contains_key(&name) {
            return Err(Error("PRINCIPAL_EXISTS"));
        }
        let id = PrincipalId(database, ids.principals.len() as u64 + 1);
        ids.add_schema(name.clone(), id)?;
        ids.principals.insert(name, id);
        catalog.publish(publication);
        Ok(id)
    }

    pub(crate) fn create_schema(&self, name: String, owner: &str) -> Result<SchemaId, Error> {
        let mut catalog = self.0.write().map_err(|_| UNAVAILABLE)?;
        let publication = catalog.prepare_publication(None)?;
        let ids = &mut catalog.identities;
        let owner = ids.principal(owner)?;
        let id = ids.add_schema(name, owner)?;
        catalog.publish(publication);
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
