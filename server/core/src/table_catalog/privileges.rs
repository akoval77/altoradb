//! Выдачи в каталоге конкретной базы. Владелец определяется схемой,
//! его полномочия не зависят от выданных разрешений.
use super::{
    coordinator::{Boundary, WriteGuard},
    ddl,
    publication::Metadata,
    Catalog, PrincipalId, Table, UNAVAILABLE,
};
use crate::{Error, Session};
use std::collections::HashMap;

/// Независимые биты итогового набора прав на одно определение таблицы.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Privilege {
    Select = 1,
    Insert = 2,
    Update = 4,
    Delete = 8,
    Metadata = 16,
}

// Внутри одной базы версия на момент CREATE — постоянный номер объекта.
// При появлении ALTER хранить его отдельно от изменяемой версии структуры.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct ObjectId(u64);

impl Table {
    fn object_id(&self) -> ObjectId {
        ObjectId(self.version)
    }
}

#[derive(Default)]
pub(super) struct Privileges(HashMap<(ObjectId, PrincipalId), u8>);

impl Privileges {
    pub(super) fn restore(&mut self, table: &Table, principal: PrincipalId, mask: u8) {
        self.install(SetPrivileges {
            object: table.object_id(),
            principal,
            mask,
        });
    }

    pub(super) fn snapshot(&self) -> Vec<(u64, u64, u8)> {
        let mut grants: Vec<_> = self
            .0
            .iter()
            .map(|(&(object, principal), &mask)| (object.0, principal.number(), mask))
            .collect();
        grants.sort_unstable();
        grants
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn install(&mut self, change: SetPrivileges) {
        let key = (change.object, change.principal);
        if change.mask == 0 {
            self.0.remove(&key);
        } else {
            self.0.insert(key, change.mask);
        }
    }

    pub(super) fn remove_table(&mut self, table: &Table) {
        self.0.retain(|&(object, _), _| object != table.object_id());
    }

    pub(super) fn mask(&self, table: &Table, principal: PrincipalId) -> u8 {
        self.0
            .get(&(table.object_id(), principal))
            .copied()
            .unwrap_or(0)
    }
}

// Для журнала нужен итоговый набор, включая ноль при полном отзыве.
pub(super) struct SetPrivileges {
    object: ObjectId,
    principal: PrincipalId,
    mask: u8,
}

impl SetPrivileges {
    pub(super) fn change(&self) -> crate::journal::codec::Change {
        crate::journal::codec::Change::SetPrivileges {
            object_id: self.object.0,
            principal_id: self.principal.number(),
            mask: self.mask,
        }
    }
}

impl Catalog {
    pub(super) fn require_owner(&self, schema: &str, actor: PrincipalId) -> Result<(), Error> {
        if self.identities.owner(schema)? != actor {
            return Err(Error("ACCESS_DENIED"));
        }
        Ok(())
    }

    // Вызывается для определения из текущего каталога под тем же замком.
    pub(super) fn permits(
        &self,
        table: &Table,
        actor: PrincipalId,
        action: Privilege,
    ) -> Result<bool, Error> {
        Ok(self.identities.owner(&table.schema)? == actor
            || self.privileges.mask(table, actor) & action as u8 != 0)
    }
}

enum Change {
    Grant,
    Revoke,
}

impl Session {
    /// Состояние каталога на момент вызова. Каждый оператор заново проверяет своё право.
    pub fn has_privilege(&self, table: &Table, action: Privilege) -> Result<bool, Error> {
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        catalog.permits(catalog.current(table)?, self.principal_id(), action)
    }

    /// Выдаёт права на таблицу от имени владельца схемы вне активной транзакции.
    pub fn grant(
        &mut self,
        table: &Table,
        recipient: &str,
        actions: &[Privilege],
    ) -> Result<(), Error> {
        self.change_privileges(table, recipient, actions, Change::Grant)
    }

    /// Отзывает перечисленные права. Не затрагивает неявные права владельца.
    pub fn revoke(
        &mut self,
        table: &Table,
        recipient: &str,
        actions: &[Privilege],
    ) -> Result<(), Error> {
        self.change_privileges(table, recipient, actions, Change::Revoke)
    }

    fn change_privileges(
        &self,
        table: &Table,
        recipient: &str,
        actions: &[Privilege],
        change: Change,
    ) -> Result<(), Error> {
        let lock = crate::storage::Writer::metadata(self.writer_lock())?;
        let mut writer = WriteGuard::metadata(self.tables(), lock, Some(self));
        let recipient = ddl::identifier(recipient)?;
        let bits = actions.iter().fold(0, |mask, &action| mask | action as u8);
        if bits == 0 {
            return Err(Error("EMPTY_PRIVILEGES"));
        }
        let mut catalog = writer.catalog()?;
        if catalog.active.contains_key(&self.id()) {
            return Err(Error("TX_ACTIVE"));
        }
        let table = catalog.current(table)?;
        catalog.require_owner(&table.schema, self.principal_id())?;
        let principal = catalog.identities.principal(&recipient)?;
        let before = catalog.privileges.mask(table, principal);
        let mask = match change {
            Change::Grant => before | bits,
            Change::Revoke => before & !bits,
        };
        if principal == self.principal_id() || mask == before {
            return Ok(());
        }
        let invalidations = catalog.privilege_invalidations(table, principal, mask)?;
        let event = SetPrivileges {
            object: table.object_id(),
            principal,
            mask,
        };
        if mask != 0 {
            catalog.privileges.0.reserve(1);
        }
        let publication = catalog.prepare_metadata(Metadata::Privileges(event, invalidations))?;
        writer.install(catalog, publication, Boundary::Final)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Instance};
    use Privilege::{Metadata, Select, Update};

    #[test]
    fn only_effective_changes_publish_and_drop_removes_all_grantees() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut owner = db.open_session().unwrap();
        let c = db.open_session().unwrap();
        let state = || {
            let catalog = c.tables().0.read().unwrap();
            (
                catalog.last_tx,
                catalog.position.seq,
                catalog.position.schema_version,
                catalog.privileges.0.len(),
            )
        };
        db.create_principal("a").unwrap();
        db.create_principal("b").unwrap();
        db.create_schema("extra", "altora").unwrap();
        assert!(db.create_principal("extra").is_err());
        assert_eq!(state(), (3, 3, 0, 0));
        owner
            .execute_ddl("create table extra.t (n number)")
            .unwrap();
        let t = owner.table("extra.t").unwrap();
        assert_eq!(t.object_id().0, 1);
        owner.grant(&t, "a", &[Metadata, Select]).unwrap();
        owner.grant(&t, "a", &[Select, Select]).unwrap();
        owner.revoke(&t, "a", &[Update]).unwrap();
        owner.revoke(&t, "b", &[Select]).unwrap();
        owner.grant(&t, "altora", &[Select]).unwrap();
        owner.revoke(&t, "altora", &[Select]).unwrap();
        assert_eq!(state(), (5, 5, 1, 1));
        owner.revoke(&t, "a", &[Metadata, Select]).unwrap();
        assert_eq!(state(), (6, 6, 1, 0));
        owner.grant(&t, "a", &[Select]).unwrap();
        owner.grant(&t, "b", &[Metadata]).unwrap();
        assert_eq!(state(), (8, 8, 1, 2));
        owner.execute_ddl("drop table extra.t").unwrap();
        assert_eq!(state(), (9, 9, 2, 0));
    }

    #[test]
    fn failed_publication_preserves_table_and_all_privileges() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        db.create_principal("a").unwrap();
        let mut owner = db.open_session().unwrap();
        let reader = db.open_session_as("a").unwrap();
        owner.execute_ddl("create table t (n number)").unwrap();
        let t = owner.table("t").unwrap();
        owner.grant(&t, "a", &[Select]).unwrap();
        owner.tables().0.write().unwrap().position.seq = u64::MAX;
        let failure = Err(Error("ID_EXHAUSTED"));
        assert_eq!(owner.grant(&t, "a", &[Update, Metadata]), failure);
        assert_eq!(owner.revoke(&t, "a", &[Select]), failure);
        assert_eq!(owner.execute_ddl("drop table t"), failure);
        assert_eq!(owner.grant(&t, "a", &[Select]), Ok(()));
        assert_eq!(reader.has_privilege(&t, Select), Ok(true));
        assert_eq!(reader.has_privilege(&t, Update), Ok(false));
        assert_eq!(reader.has_privilege(&t, Metadata), Ok(false));
    }
}
