//! Владение базой, экземпляром и ресурсами сессий. Сетевой протокол не знает об этих ID.
use crate::{prepare, storage, ColumnType, Error, Statement, TypedCursor, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

// Счётчик выдаёт уникальные номера, но не публикует состояние объектов.
static LAST_ID: AtomicU64 = AtomicU64::new(0);

pub(super) fn next_id(counter: &AtomicU64) -> Result<u64, Error> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map(|previous| previous + 1)
        .map_err(|_| Error("ID_EXHAUSTED"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DatabaseId([u8; 16]);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstanceId([u8; 16]);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatementId(u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CursorId(u64);

/// База передаётся одному экземпляру по значению.
pub struct Database {
    storage: storage::Storage,
    tables: crate::table_catalog::TableCatalog,
    #[cfg(test)]
    catalog: fixture::Catalog,
}

impl Database {
    /// Создаёт изолированную временную базу в памяти.
    pub fn new() -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::temporary()?))
    }

    /// Создаёт новый каталог базы. Существующий путь не меняет.
    pub fn create(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::create(path.as_ref())?))
    }

    /// Открывает существующую базу с исключительной блокировкой.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self::from_storage(storage::Storage::open(path.as_ref())?))
    }

    fn from_storage(storage: storage::Storage) -> Self {
        Self {
            storage,
            tables: Default::default(),
            #[cfg(test)]
            catalog: fixture::Catalog::default(),
        }
    }

    pub fn id(&self) -> DatabaseId {
        DatabaseId(self.storage.id)
    }
}

/// Сессии разделяют ссылку на экземпляр. Сам экземпляр не удерживает сессии.
pub struct Instance {
    id: InstanceId,
    database: Database,
}

impl Instance {
    pub fn new(database: Database) -> Result<Arc<Self>, Error> {
        Ok(Arc::new(Self {
            id: InstanceId(storage::random_id()?),
            database,
        }))
    }

    pub fn id(&self) -> InstanceId {
        self.id
    }

    pub fn database_id(&self) -> DatabaseId {
        self.database.id()
    }

    pub fn open_session(self: &Arc<Self>) -> Result<Session, Error> {
        Ok(Session {
            id: SessionId(next_id(&LAST_ID)?),
            instance: Arc::clone(self),
            prepared: None,
        })
    }
}

/// Метаданные действуют до изменения состояния сессии.
#[derive(Debug)]
pub struct Description<'a> {
    pub columns: &'a [String],
    pub column_types: &'a [ColumnType],
    pub params: &'a [String],
}

struct Prepared {
    id: StatementId,
    plan: Statement,
    cursor: Option<(CursorId, TypedCursor)>,
}

/// Один подготовленный оператор и не более одного запуска. Drop освобождает оба.
pub struct Session {
    id: SessionId,
    instance: Arc<Instance>,
    prepared: Option<Prepared>,
}

const NO_STATEMENT: Error = Error("NO_STATEMENT");
const NO_CURSOR: Error = Error("NO_CURSOR");

impl Session {
    pub(super) fn tables(&self) -> &crate::table_catalog::TableCatalog {
        &self.instance.database.tables
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn instance_id(&self) -> InstanceId {
        self.instance.id()
    }

    pub fn database_id(&self) -> DatabaseId {
        self.instance.database_id()
    }

    /// Новая попытка подготовки всегда отменяет предыдущую, даже при ошибке SQL.
    pub fn prepare(&mut self, sql: &str) -> Result<StatementId, Error> {
        self.prepared = None;
        let plan = prepare(sql)?;
        let id = StatementId(next_id(&LAST_ID)?);
        self.prepared = Some(Prepared {
            id,
            plan,
            cursor: None,
        });
        Ok(id)
    }

    pub fn describe(&self, id: StatementId) -> Result<Description<'_>, Error> {
        let prepared = self
            .prepared
            .as_ref()
            .filter(|p| p.id == id)
            .ok_or(NO_STATEMENT)?;
        Ok(Description {
            columns: prepared.plan.columns(),
            column_types: prepared.plan.column_types(),
            params: prepared.plan.params(),
        })
    }

    /// Ошибка привязки или вычисления оставляет план для повтора, но закрывает курсор.
    pub fn execute(&mut self, id: StatementId, values: &[i64]) -> Result<CursorId, Error> {
        let prepared = self
            .prepared
            .as_mut()
            .filter(|p| p.id == id)
            .ok_or(NO_STATEMENT)?;
        prepared.cursor = None;
        let cursor = prepared.plan.execute_typed(values)?;
        let id = CursorId(next_id(&LAST_ID)?);
        prepared.cursor = Some((id, cursor));
        Ok(id)
    }

    pub fn fetch(&mut self, id: CursorId, limit: usize) -> Result<Vec<Vec<Value>>, Error> {
        let (_, cursor) = self
            .prepared
            .as_mut()
            .and_then(|p| p.cursor.as_mut())
            .filter(|(current, _)| *current == id)
            .ok_or(NO_CURSOR)?;
        cursor.fetch(limit)
    }

    /// Возвращает true только для текущего курсора. План остаётся доступным.
    pub fn close_cursor(&mut self, id: CursorId) -> bool {
        self.prepared
            .as_mut()
            .and_then(|p| p.cursor.take_if(|(current, _)| *current == id))
            .is_some()
    }

    /// Освобождает оператор вместе с курсором. Чужой или устаревший ID игнорируется.
    pub fn release_stmt(&mut self, id: StatementId) -> bool {
        self.prepared.take_if(|p| p.id == id).is_some()
    }
}

// До появления таблиц проверяем контракт чтения на неизменяемых данных.
// Снимок заимствует строки конкретного источника. Каждый scan получает свою позицию.
#[cfg(test)]
mod fixture {
    use super::{Database, Value};
    use std::collections::HashMap;

    pub(super) type Catalog = HashMap<&'static str, Vec<Vec<Value>>>;

    pub(super) struct Snapshot<'a>(&'a [Vec<Value>]);

    impl<'a> Snapshot<'a> {
        pub(super) fn scan(&self) -> impl Iterator<Item = &'a [Value]> {
            self.0.iter().map(Vec::as_slice)
        }
    }

    impl Database {
        pub(super) fn with_rows(numbers: &[i64]) -> Self {
            let mut db = Self::new().unwrap();
            let rows = numbers.iter().map(|&n| vec![Value::Number(n)]).collect();
            db.catalog.insert("CHECK_ROWS", rows);
            db.catalog.insert("EMPTY", vec![]);
            db
        }

        pub(super) fn snapshot(&self, name: &str) -> Option<Snapshot<'_>> {
            self.catalog.get(name).map(|rows| Snapshot(rows))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Value::Number;

    #[test]
    fn catalog_and_instance_lifetime() {
        let db = Database::with_rows(&[11, 12]);
        let db_id = db.id();
        let x = Instance::new(db).unwrap();
        let weak = Arc::downgrade(&x);
        let y = Instance::new(Database::with_rows(&[91])).unwrap();
        let a = x.open_session().unwrap();
        let mut b = x.open_session().unwrap();
        let c = y.open_session().unwrap();
        assert_eq!(a.database_id(), db_id);
        assert_eq!(a.database_id(), b.database_id());
        assert_eq!(a.instance_id(), x.id());
        assert_eq!(a.instance_id(), b.instance_id());
        assert_ne!(a.id(), b.id());
        assert_ne!(a.instance_id(), c.instance_id());
        assert_ne!(a.database_id(), c.database_id());
        assert!(std::ptr::eq(
            &a.instance.database.catalog,
            &b.instance.database.catalog
        ));
        {
            let snapshot = a.instance.database.snapshot("CHECK_ROWS").unwrap();
            let mut first = snapshot.scan();
            let mut second = snapshot.scan();
            assert_eq!(first.next().unwrap(), &[Number(11)]);
            assert_eq!(first.next().unwrap(), &[Number(12)]);
            assert_eq!(second.next().unwrap(), &[Number(11)]);
            assert_eq!(first.next(), None);
            assert_eq!(second.next().unwrap(), &[Number(12)]);
            assert_eq!(second.next(), None);
            assert_eq!(
                a.instance.database.snapshot("EMPTY").unwrap().scan().next(),
                None
            );
            assert!(a.instance.database.snapshot("MISSING").is_none());
        }
        let stmt = b.prepare("select 1 from dual").unwrap();
        let cursor = b.execute(stmt, &[]).unwrap();
        drop(x);
        drop(a);
        assert!(weak.upgrade().is_some());
        assert_eq!(
            b.instance
                .database
                .snapshot("CHECK_ROWS")
                .unwrap()
                .scan()
                .count(),
            2
        );
        assert_eq!(b.fetch(cursor, 1).unwrap(), [[Number(1)]]);
        assert!(b.close_cursor(cursor));
        assert!(b.prepared.as_ref().unwrap().cursor.is_none());
        b.execute(stmt, &[]).unwrap();
        assert!(b.release_stmt(stmt));
        assert!(b.prepared.is_none());
        drop(b);
        assert!(weak.upgrade().is_none());
        let snapshot = c.instance.database.snapshot("CHECK_ROWS").unwrap();
        let mut rows = snapshot.scan();
        assert_eq!(rows.next().unwrap(), &[Number(91)]);
        assert_eq!(rows.next(), None);
    }

    #[test]
    fn ids_do_not_wrap() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_id(&counter), Ok(u64::MAX));
        for _ in 0..2 {
            assert_eq!(next_id(&counter).unwrap_err().code(), "ID_EXHAUSTED");
        }
    }
}
