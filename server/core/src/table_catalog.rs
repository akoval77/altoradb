//! У каждой базы свой каталог. Читатели получают неизменяемое описание
//! и не держат блокировку во время работы с результатом.
use crate::parser::ddl::{self, Ddl, Name};
use crate::rows::Rows;
use crate::{ColumnType, Error, Session, SessionId};
use std::collections::HashMap;
use std::sync::{atomic::AtomicU64, Arc, RwLock};

mod identity;
mod locks;
mod privileges;
mod tx;
pub use identity::{PrincipalId, SchemaId};
pub(super) use locks::Resource;
pub use privileges::Privilege;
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
    identities: identity::Identities,
    privileges: privileges::Privileges,
    version: u64,
    tables: HashMap<Name, Arc<Table>>,
    rows: HashMap<TableId, Stored>,
    active: HashMap<SessionId, tx::Transaction>,
    locks: locks::Locks,
    last_tx: u64,
    published: u64,
}

#[derive(Default)]
struct Stored {
    // Выданные RowId нельзя повторять даже после отката транзакции.
    next: usize,
    committed: Rows,
}

pub(super) struct TableCatalog(RwLock<Catalog>);

const UNAVAILABLE: Error = Error("CATALOG_UNAVAILABLE");
const NO_TABLE: Error = Error("NO_TABLE");

impl TableCatalog {
    #[cfg(test)]
    pub(super) fn has_transaction(&self, session: SessionId) -> bool {
        self.0.read().unwrap().active.contains_key(&session)
    }

    pub(super) fn read_rows<T>(
        &self,
        session: SessionId,
        table: &Table,
        read: impl FnOnce(&Table, &Rows, ReadView) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        let current = catalog.current(table)?;
        let (rows, view) = catalog.visible(session, current.id)?;
        read(current, &rows, view)
    }
}

impl Catalog {
    fn current(&self, table: &Table) -> Result<&Arc<Table>, Error> {
        let name = (table.schema.clone(), table.name.clone());
        self.tables
            .get(&name)
            .filter(|t| t.id == table.id && t.version == table.version)
            .ok_or(Error("STALE_TABLE"))
    }
}

impl Session {
    /// Разбирает один CREATE TABLE или DROP TABLE без изменения открытого курсора.
    pub fn execute_ddl(&mut self, sql: &str) -> Result<(), Error> {
        let operation = ddl::parse(sql)?;
        self.require_writable()?;
        let mut catalog = self.tables().0.write().map_err(|_| UNAVAILABLE)?;
        catalog.commit(self.id())?;
        // Незавершённая вставка без PK не захватывает ключ, но DROP
        // лишил бы её цели публикации. Пустые точки не мешают DDL.
        if catalog.active.values().any(|tx| tx.has_writes()) {
            return Err(Error("WRITE_BUSY"));
        }
        let publication = catalog.prepare_publication(None)?;
        let version = catalog
            .version
            .checked_add(1)
            .ok_or(Error("VERSION_EXHAUSTED"))?;
        match operation {
            Ddl::Create(name, mut columns, key) => {
                let name = name.resolve(self);
                if matches!(name.1.as_str(), "DUAL" | "V$VERSION") {
                    return Err(Error("BUILTIN_TABLE"));
                }
                catalog.require_owner(&name.0, self.principal_id())?;
                if catalog.tables.contains_key(&name) {
                    return Err(Error("TABLE_EXISTS"));
                }
                check_columns(&mut columns, key)?;
                let table = Table {
                    id: TableId(crate::session::next_id(&LAST_TABLE_ID)?),
                    version,
                    schema: name.0.clone(),
                    name: name.1.clone(),
                    columns,
                };
                catalog.rows.insert(table.id, Stored::default());
                catalog.tables.insert(name, Arc::new(table));
            }
            Ddl::Drop(name) => {
                let name = name.resolve(self);
                catalog.require_owner(&name.0, self.principal_id())?;
                let table = catalog.tables.remove(&name).ok_or(NO_TABLE)?;
                catalog.privileges.remove_table(&table);
                catalog.rows.remove(&table.id);
            }
        }
        catalog.version = version;
        catalog.publish(publication);
        Ok(())
    }

    /// Возвращает описание на момент чтения. После DROP оно может устареть.
    pub fn table(&self, name: &str) -> Result<Arc<Table>, Error> {
        self.lookup_table(ddl::name(name)?)
    }

    pub(crate) fn lookup_table(&self, name: ddl::TableName) -> Result<Arc<Table>, Error> {
        let name = name.resolve(self);
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        catalog.tables.get(&name).cloned().ok_or(NO_TABLE)
    }

    /// Проверяет привязку к таблице в текущей базе, включая версию описания.
    pub fn check_table(&self, id: TableId, version: u64) -> Result<(), Error> {
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        if catalog
            .tables
            .values()
            .any(|t| t.id == id && t.version == version)
        {
            Ok(())
        } else {
            Err(Error("STALE_TABLE"))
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
    Ok(())
}
