//! У каждой базы свой каталог. Читатели получают неизменяемое описание
//! и не держат блокировку во время работы с результатом.
use crate::parser::ddl::{self, Ddl, Name};
use crate::rows::Rows;
use crate::{ColumnType, Error, Session, SessionId};
use std::collections::HashMap;
use std::sync::{atomic::AtomicU64, Arc, RwLock};

mod coordinator;
mod identity;
mod locks;
mod packages;
mod privileges;
mod publication;
mod recovery;
pub(crate) mod snapshot;
mod tx;
pub use identity::{PrincipalId, SchemaId};
pub(super) use locks::Resource;
pub use packages::{PackageInfo, PackageInvalidation, PackagePartInfo, PackageStatus};
pub(crate) use packages::{PackageRef, PackageStates};
pub use privileges::Privilege;
pub(crate) use recovery::{Pass, Replay};
pub(super) use tx::{ReadView, Target};

static LAST_TABLE_ID: AtomicU64 = AtomicU64::new(0);

/// Уникален в процессе, включая разные базы и повторное создание таблицы.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TableId(u64);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableColumn {
    pub name: String,
    pub column_type: ColumnType,
    pub nullable: bool,
    pub primary_key: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Table {
    pub id: TableId,
    /// Версия схемы на момент определения этой таблицы.
    pub version: u64,
    pub schema: String,
    pub name: String,
    pub columns: Vec<TableColumn>,
}

#[derive(Default)]
struct Catalog {
    wal: Option<crate::journal::codec::WalVersion>,
    identities: identity::Identities,
    privileges: privileges::Privileges,
    position: crate::journal::codec::Position,
    packages: HashMap<packages::Key, Arc<packages::Definition>>,
    tables: HashMap<Name, Arc<Table>>,
    rows: HashMap<TableId, Stored>,
    active: HashMap<SessionId, tx::Transaction>,
    locks: locks::Locks,
    last_tx: u64,
}

struct Stored {
    // Выданные RowId нельзя повторять даже после отката транзакции.
    next: usize,
    // Граница последней опубликованной TABLE_STATE, без активных вставок.
    committed_next: usize,
    committed: Rows,
}

pub(super) struct TableCatalog(RwLock<Catalog>);

pub(super) const UNAVAILABLE: Error = Error("CATALOG_UNAVAILABLE");
const NO_TABLE: Error = Error("NO_TABLE");

impl TableCatalog {
    pub(crate) fn set_wal(&mut self, version: crate::journal::codec::WalVersion) {
        self.0.get_mut().unwrap().wal = Some(version);
    }

    #[cfg(test)]
    pub(super) fn has_transaction(&self, session: SessionId) -> bool {
        self.0.read().unwrap().active.contains_key(&session)
    }

    // Фиксируем видимость и версии определений одним чтением каталога.
    pub(super) fn dictionary_tables(
        &self,
        actor: PrincipalId,
        owned_only: bool,
        execution: &crate::Execution<'_>,
    ) -> Result<Vec<Arc<Table>>, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        let mut tables = Vec::new();
        for (offset, table) in catalog.tables.values().enumerate() {
            if offset > 0 && offset % crate::execution::BATCH == 0 {
                execution.check_flag(crate::Checkpoint::Pin)?;
            }
            let visible = if owned_only {
                catalog.identities.owner(&table.schema)? == actor
            } else {
                catalog.permits(table, actor, Privilege::Metadata)?
            };
            if visible {
                tables.push(Arc::clone(table));
            }
        }
        Ok(tables)
    }

    pub(super) fn check_pair(
        &self,
        session: &Session,
        tables: &[Arc<Table>; 2],
    ) -> Result<(), Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        for table in tables {
            catalog.authorized(table, session.principal_id(), Privilege::Select)?;
        }
        Ok(())
    }

    // COMMIT не может вклиниться между получением двух видимых наборов.
    pub(super) fn read_pair<T>(
        &self,
        session: &Session,
        tables: &[Arc<Table>; 2],
        read: impl FnOnce([&Rows; 2], ReadView) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        for table in tables {
            catalog.authorized(table, session.principal_id(), Privilege::Select)?;
        }
        let (a, view) = catalog.visible(session.id(), tables[0].id)?;
        let (b, _) = catalog.visible(session.id(), tables[1].id)?;
        read([&a, &b], view)
    }

    pub(super) fn read_rows<T>(
        &self,
        session: &Session,
        table: &Table,
        read: impl FnOnce(&Table, &Rows, ReadView) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        let current = catalog.authorized(table, session.principal_id(), Privilege::Select)?;
        let (rows, view) = catalog.visible(session.id(), current.id)?;
        read(current, &rows, view)
    }
}

impl TableColumn {
    /// Тип и допустимость NULL определяются даже для пустой таблицы.
    pub fn descriptor(&self) -> crate::Descriptor {
        crate::Descriptor {
            data_type: crate::Descriptor::from(self.column_type).data_type,
            nullability: if self.nullable {
                crate::Nullability::Nullable
            } else {
                crate::Nullability::NotNull
            },
        }
    }
}

impl Table {
    fn has_exact_columns(&self) -> bool {
        self.columns.iter().any(|c| c.column_type.is_exact())
    }

    // Пока Value не поддерживает точные типы, даже вставка одних NULL
    // или запрос только ключа не должны попадать в старый исполнитель.
    fn require_support(&self, action: Privilege) -> Result<(), Error> {
        if action != Privilege::Metadata && self.has_exact_columns() {
            return Err(Error("UNSUPPORTED_COLUMN_TYPE"));
        }
        Ok(())
    }

    fn allocate(name: &Name, version: u64, columns: Vec<TableColumn>) -> Result<Arc<Self>, Error> {
        Ok(Arc::new(Self {
            id: TableId(crate::session::next_id(&LAST_TABLE_ID)?),
            version,
            schema: name.0.clone(),
            name: name.1.clone(),
            columns,
        }))
    }
}

impl Catalog {
    fn install_table(&mut self, name: Name, table: Arc<Table>) {
        let stored = Stored {
            next: 0,
            committed_next: 0,
            committed: Rows::new(&table),
        };
        self.rows.insert(table.id, stored);
        self.tables.insert(name, table);
    }

    fn remove_table(&mut self, name: &Name, table: &Table) {
        self.tables.remove(name);
        self.privileges.remove_table(table);
        self.rows.remove(&table.id);
    }

    fn current(&self, table: &Table) -> Result<&Arc<Table>, Error> {
        let name = (table.schema.clone(), table.name.clone());
        self.tables
            .get(&name)
            .filter(|t| t.id == table.id && t.version == table.version)
            .ok_or(Error("STALE_TABLE"))
    }

    // Поиск по имени не различает скрытую и отсутствующую таблицу.
    fn lookup(
        &self,
        name: &Name,
        actor: PrincipalId,
        action: Privilege,
    ) -> Result<&Arc<Table>, Error> {
        let table = self.lookup_definition(name, actor, action)?;
        table.require_support(action)?;
        Ok(table)
    }

    fn lookup_definition(
        &self,
        name: &Name,
        actor: PrincipalId,
        action: Privilege,
    ) -> Result<&Arc<Table>, Error> {
        let table = self.tables.get(name).ok_or(NO_TABLE)?;
        if self.permits(table, actor, action)? {
            Ok(table)
        } else {
            Err(NO_TABLE)
        }
    }

    // У готового плана сначала проверяем привязку, затем полномочия исполнителя.
    fn authorized(
        &self,
        table: &Table,
        actor: PrincipalId,
        action: Privilege,
    ) -> Result<&Arc<Table>, Error> {
        let current = self.current(table)?;
        if self.permits(current, actor, action)? {
            current.require_support(action)?;
            Ok(current)
        } else {
            Err(Error("ACCESS_DENIED"))
        }
    }
}

impl Session {
    /// Разбирает один CREATE TABLE или DROP TABLE без изменения открытого курсора.
    pub fn execute_ddl(&mut self, sql: &str) -> Result<(), Error> {
        let operation = ddl::parse(sql, self.typed_columns())?;
        let mut writer = self.writer(coordinator::Access::Write)?;
        writer.commit(coordinator::Boundary::BeforeDdl)?;
        let mut catalog = writer.catalog()?;
        let publication = catalog.prepare_ddl(self, operation)?;
        writer.install(catalog, publication, coordinator::Boundary::Final)
    }

    /// Возвращает описание на момент чтения. После DROP оно может устареть.
    pub fn table(&self, name: &str) -> Result<Arc<Table>, Error> {
        self.lookup_table(ddl::name(name)?, Privilege::Metadata)
    }

    // Для описания SELECT достаточно определения. При исполнении read_rows
    // заново проверяет версию, право Select и поддержку чтения строк.
    pub(crate) fn lookup_projection(&self, name: ddl::TableName) -> Result<Arc<Table>, Error> {
        let name = name.resolve(self);
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        catalog
            .lookup_definition(&name, self.principal_id(), Privilege::Select)
            .cloned()
    }

    pub(crate) fn lookup_table(
        &self,
        name: ddl::TableName,
        action: Privilege,
    ) -> Result<Arc<Table>, Error> {
        let name = name.resolve(self);
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        catalog.lookup(&name, self.principal_id(), action).cloned()
    }

    /// Проверяет привязку к таблице в текущей базе, включая версию описания.
    pub fn check_table(&self, id: TableId, version: u64) -> Result<(), Error> {
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        let table = catalog
            .tables
            .values()
            .find(|t| t.id == id && t.version == version)
            .ok_or(Error("STALE_TABLE"))?;
        if catalog.permits(table, self.principal_id(), Privilege::Metadata)? {
            Ok(())
        } else {
            Err(Error("ACCESS_DENIED"))
        }
    }
}

fn check_columns(columns: &mut [TableColumn], key: Option<String>) -> Result<(), Error> {
    for (index, column) in columns.iter().enumerate() {
        if columns[..index].iter().any(|c| c.name == column.name) {
            return Err(Error("DUPLICATE_COLUMN"));
        }
    }
    let keys = columns.iter().filter(|c| c.primary_key).count() + usize::from(key.is_some());
    if keys > 1 {
        return Err(Error("MULTIPLE_PRIMARY_KEYS"));
    }
    if let Some(name) = key {
        let column = columns
            .iter_mut()
            .find(|c| c.name == name)
            .ok_or(Error("UNKNOWN_NAME"))?;
        column.primary_key = true;
        column.nullable = false;
    }
    if columns
        .iter()
        .any(|c| c.primary_key && c.column_type.is_exact())
    {
        return Err(Error("UNSUPPORTED_KEY_TYPE"));
    }
    Ok(())
}
