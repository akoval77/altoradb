//! Строки и индексы живут в каталоге до DROP.
//! Снимок удерживает версии строк без блокировки и ссылки на каталог.
use crate::{
    execution::BATCH,
    journal::codec::Change,
    parser::insert,
    table_catalog::{ReadView, Resource, UNAVAILABLE},
    Checkpoint, ColumnType, Error, Execution, Session, Table, TableColumn, TableId, Value,
    TYPE_MISMATCH,
};
use std::collections::BTreeMap;
use std::sync::Arc;

mod secondary;
use secondary::Secondary;

/// Идентификатор строки включает ID конкретного определения таблицы.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RowId(TableId, usize);

#[derive(Debug)]
pub struct RowSnapshot {
    pub(crate) view: ReadView,
    pub(crate) rows: Vec<PinnedRow>,
}

#[derive(Clone, Debug)]
pub(crate) struct PinnedRow {
    id: RowId,
    stamp: Stamp,
    values: Arc<[Value]>,
}

impl PinnedRow {
    #[cfg(test)]
    pub(crate) fn value_references(&self) -> usize {
        Arc::strong_count(&self.values)
    }

    pub(crate) fn table_id(&self) -> TableId {
        self.id.0
    }

    pub(crate) fn values_at(&self, view: ReadView) -> &[Value] {
        debug_assert!(view.check(self.stamp).is_ok());
        &self.values
    }
}

impl AsRef<[Value]> for PinnedRow {
    fn as_ref(&self) -> &[Value] {
        &self.values
    }
}

impl RowSnapshot {
    // В Rows живут только актуальные версии. Метки удаления остаются в Delta.
    fn pin<'a>(
        table: TableId,
        view: ReadView,
        versions: impl Iterator<Item = Result<(&'a usize, &'a Version), Error>>,
        execution: &Execution<'_>,
    ) -> Result<Self, Error> {
        let mut rows = Vec::with_capacity(versions.size_hint().0);
        for (offset, entry) in versions.enumerate() {
            let (&id, version) = entry?;
            if offset > 0 && offset % BATCH == 0 {
                execution.check_flag(Checkpoint::Pin)?;
            }
            view.check(version.stamp)?;
            rows.push(PinnedRow {
                id: RowId(table, id),
                stamp: version.stamp,
                values: Arc::clone(version.value.as_ref().ok_or(UNAVAILABLE)?),
            });
        }
        Ok(Self { view, rows })
    }

    pub(crate) fn restore_order(&mut self, execution: &Execution<'_>) -> Result<(), Error> {
        crate::explain::sort_by(&mut self.rows, execution, |a, b| a.id.1.cmp(&b.id.1))
    }

    /// Каждое сканирование начинает обход снимка заново.
    pub fn scan(&self) -> impl ExactSizeIterator<Item = &[Value]> + '_ {
        self.rows.iter().map(AsRef::as_ref)
    }
}

impl Session {
    /// Вставляет одну строку, не меняя подготовленные планы и курсоры.
    pub fn execute_insert(&mut self, sql: &str, binds: &[Value]) -> Result<RowId, Error> {
        let (name, insert) = insert::parse_values(sql, self.typed_columns())?;
        let name = name.resolve(self);
        self.write_rows(
            crate::table_catalog::Target::Name(&name),
            crate::Privilege::Insert,
            &Execution::default(),
            |table, rows, _, next| {
                rows.insert(
                    table,
                    &insert.bind(table, crate::parameter::Binds::Legacy(binds))?,
                    next,
                )
            },
        )
    }

    /// Возвращает копию строки по первичному ключу в порядке столбцов каталога.
    pub fn row_by_key(
        &self,
        table: &Table,
        key: &Value,
    ) -> Result<Option<(RowId, Vec<Value>)>, Error> {
        self.tables().read_rows(self, table, |current, rows, view| {
            let column = current
                .columns
                .iter()
                .find(|c| c.primary_key)
                .ok_or(Error("NO_PRIMARY_KEY"))?;
            if matches!(key, Value::Text(s) if s.is_empty()) {
                return Err(Error("NOT_NULL"));
            }
            validate(column, key)?;
            let Some(&id) = rows.keys.get(key) else {
                return Ok(None);
            };
            let version = &rows.by_id[&id.1];
            view.check(version.stamp)?;
            Ok(version.value.as_ref().map(|v| (id, v.to_vec())))
        })
    }

    /// Получает все строки на момент чтения, включая свои незафиксированные изменения.
    pub fn row_snapshot(&self, table: &Table) -> Result<RowSnapshot, Error> {
        self.tables().read_rows(self, table, |current, rows, view| {
            rows.pin_all(current.id, view, &Execution::default())
        })
    }
}

impl Rows {
    pub(crate) fn pin_all(
        &self,
        table: TableId,
        view: ReadView,
        execution: &Execution<'_>,
    ) -> Result<RowSnapshot, Error> {
        RowSnapshot::pin(table, view, self.by_id.iter().map(Ok), execution)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Stamp {
    pub author: u64,
    pub change: u64,
    pub commit: Option<u64>,
}

#[derive(Clone)]
struct Version {
    stamp: Stamp,
    // Удаление хранится до фиксации или отмены.
    value: Option<Arc<[Value]>>,
}

#[derive(Clone, Default)]
pub(super) struct Rows {
    by_id: BTreeMap<usize, Version>,
    keys: BTreeMap<Value, RowId>,
    secondary: Option<Secondary>,
    stats: Option<Arc<crate::cost::Distribution>>,
}

pub(super) struct PreparedInsert {
    id: RowId,
    key: Option<Value>,
    version: Version,
}

type Edit = (RowId, Option<Arc<[Value]>>);

pub(super) struct Changes {
    pub edits: Vec<Edit>,
    pub next: Option<usize>,
    pub resources: Vec<Resource>,
    // Итог проверки имеет силу только после разрешения конфликтов.
    pub duplicate: bool,
}

// Только последние собственные изменения. Отсутствие записи означает,
// что строку нужно брать из текущего опубликованного состояния.
pub(super) struct Delta {
    pub object_id: u64,
    pub exact: bool,
    key: Option<usize>,
    by_id: BTreeMap<usize, Version>,
}

pub(super) struct Undo(Vec<(usize, Option<Version>)>);

impl Delta {
    pub(super) fn new(table: &Table) -> Self {
        Self {
            object_id: table.version,
            exact: table.has_exact_columns(),
            key: table.columns.iter().position(|c| c.primary_key),
            by_id: BTreeMap::new(),
        }
    }

    pub(super) fn apply(&mut self, changes: Changes, stamp: Stamp) -> Undo {
        let mut before = Vec::with_capacity(changes.edits.len());
        for (id, value) in changes.edits {
            let prior = self.by_id.insert(id.1, Version { stamp, value });
            before.push((id.1, prior));
        }
        Undo(before)
    }

    pub(super) fn undo(&mut self, undo: Undo) {
        for (id, prior) in undo.0 {
            if let Some(version) = prior {
                self.by_id.insert(id, version);
            } else {
                self.by_id.remove(&id);
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

impl Rows {
    pub(super) fn new(table: &Table) -> Self {
        Self {
            secondary: Secondary::new(table),
            ..Self::default()
        }
    }

    pub(super) fn snapshot_rows(
        &self,
    ) -> Result<Vec<crate::table_catalog::snapshot::Row<Arc<[Value]>>>, Error> {
        self.by_id
            .iter()
            .map(|(&number, version)| {
                Ok(crate::table_catalog::snapshot::Row {
                    number,
                    stamp: version.stamp,
                    values: Arc::clone(version.value.as_ref().ok_or(UNAVAILABLE)?),
                })
            })
            .collect()
    }

    pub(super) fn len(&self) -> usize {
        self.by_id.len()
    }

    pub(super) fn validate_values(table: &Table, values: &[Value]) -> Result<Option<usize>, Error> {
        if table.columns.len() != values.len() {
            return Err(Error("COLUMN_COUNT"));
        }
        let mut key = None;
        for (i, (column, value)) in table.columns.iter().zip(values).enumerate() {
            validate(column, value)?;
            if column.primary_key {
                key = Some(i);
            }
        }
        Ok(key)
    }

    pub(super) fn insert(
        &self,
        table: &Table,
        values: &[Value],
        next: usize,
    ) -> Result<(RowId, Changes), Error> {
        let key = Self::validate_values(table, values)?.map(|i| &values[i]);
        let id = RowId(table.id, next);
        Ok((
            id,
            Changes {
                edits: vec![(id, Some(values.into()))],
                next: next.checked_add(1),
                resources: key
                    .into_iter()
                    .map(|k| Resource::Key(table.id, k.clone()))
                    .collect(),
                duplicate: key.is_some_and(|k| self.keys.contains_key(k)),
            },
        ))
    }

    pub(super) fn change(
        &self,
        table: &Table,
        view: ReadView,
        next: usize,
        assignment: Option<&(usize, Value)>,
        execution: &Execution<'_>,
        matches: impl Fn(&[Value]) -> bool,
    ) -> Result<(u64, Changes), Error> {
        if let Some((column, value)) = assignment {
            validate(&table.columns[*column], value)?;
        }
        let key = table.columns.iter().position(|c| c.primary_key);
        let mut edits = Vec::new();
        let mut resources = Vec::new();
        let mut duplicate = false;
        for (offset, (&id, version)) in self.by_id.iter().enumerate() {
            if offset > 0 && offset % BATCH == 0 {
                execution.check_flag(Checkpoint::Change)?;
            }
            view.check(version.stamp)?;
            let Some(row) = &version.value else { continue };
            if !matches(row) {
                continue;
            }
            let id = RowId(table.id, id);
            resources.push(Resource::Row(id));
            if let Some(k) = key {
                resources.push(Resource::Key(table.id, row[k].clone()));
            }
            let value = if let Some((column, value)) = assignment {
                // SET задаёт одно значение для всех строк. Два совпадения
                // при замене ключа всегда дают дубликат.
                if key == Some(*column) {
                    if edits.is_empty() && row[*column] != *value {
                        resources.push(Resource::Key(table.id, value.clone()));
                    }
                    duplicate |=
                        !edits.is_empty() || self.keys.get(value).is_some_and(|&other| other != id);
                }
                let mut row = row.to_vec();
                row[*column] = value.clone();
                Some(row.into())
            } else {
                None
            };
            edits.push((id, value));
        }
        Ok((
            edits.len() as u64,
            Changes {
                edits,
                next: Some(next),
                resources,
                duplicate,
            },
        ))
    }

    // В Auto между проверкой INSERT и публикацией нет других писателей.
    // Для новой строки достаточно сохранить её значение и готовый ключ.
    pub(super) fn prepare_insert(
        &self,
        table: &Table,
        changes: Changes,
        row_no: usize,
        stamp: Stamp,
    ) -> Result<(PreparedInsert, Change), Error> {
        let [(id, Some(row))] = changes.edits.as_slice() else {
            return Err(UNAVAILABLE);
        };
        if *id != RowId(table.id, row_no) || self.by_id.contains_key(&row_no) {
            return Err(UNAVAILABLE);
        }
        let key = table
            .columns
            .iter()
            .position(|c| c.primary_key)
            .map(|i| row[i].clone());
        if key.as_ref().is_some_and(|k| self.keys.contains_key(k)) {
            return Err(Error("DUPLICATE_KEY"));
        }
        let insert = PreparedInsert {
            id: *id,
            key,
            version: Version {
                stamp,
                value: Some(Arc::clone(row)),
            },
        };
        let change = Change::Put {
            object_id: table.version,
            row_no,
            change: stamp.change,
            values: row.to_vec(),
        };
        Ok((insert, change))
    }

    pub(super) fn install_insert(&mut self, insert: PreparedInsert) {
        self.stats = None;
        if let Some(key) = insert.key {
            self.keys.insert(key, insert.id);
        }
        if let (Some(index), Some(row)) = (&mut self.secondary, &insert.version.value) {
            index.insert(row, insert.id.1);
        }
        self.by_id.insert(insert.id.1, insert.version);
    }

    // Порядок BTreeMap совпадает с порядком row_no в журнале. Удаление
    // собственной вставки оставляет только увеличенный next_row.
    pub(super) fn prepare(
        &self,
        table: TableId,
        delta: &Delta,
        next_row: usize,
        commit: u64,
        changes: &mut Vec<Change>,
    ) -> Result<Self, Error> {
        let rows = self.merge(table, delta, Some(commit))?;
        let object_id = delta.object_id;
        changes.push(Change::TableState {
            object_id,
            next_row,
        });
        for (&row_no, version) in &delta.by_id {
            let change = version.stamp.change;
            match &version.value {
                Some(row) => changes.push(Change::Put {
                    object_id,
                    row_no,
                    change,
                    values: row.to_vec(),
                }),
                None if self.by_id.contains_key(&row_no) => changes.push(Change::Delete {
                    object_id,
                    row_no,
                    change,
                }),
                None => {}
            }
        }
        Ok(rows)
    }

    // Чтение и подготовка COMMIT используют одну и ту же основу. Снимаем
    // все старые ключи до установки новых, в том числе при обмене ключами.
    pub(super) fn merge(
        &self,
        table: TableId,
        delta: &Delta,
        commit: Option<u64>,
    ) -> Result<Self, Error> {
        let mut rows = self.clone();
        // Собственное чтение и публикация, в том числе чистое удаление.
        rows.stats = None;
        for &id in delta.by_id.keys() {
            rows.remove(delta.key, id);
        }
        for (&id, version) in &delta.by_id {
            let mut version = version.clone();
            version.stamp.commit = commit;
            rows.put(delta.key, RowId(table, id), version)?;
        }
        Ok(rows)
    }

    fn remove(&mut self, key: Option<usize>, id: usize) {
        if let Some(row) = self.by_id.remove(&id).and_then(|v| v.value) {
            if let Some(k) = key {
                self.keys.remove(&row[k]);
            }
            if let Some(index) = &mut self.secondary {
                index.remove(&row, id);
            }
        }
    }

    fn put(&mut self, key: Option<usize>, id: RowId, version: Version) -> Result<(), Error> {
        if let Some(row) = &version.value {
            let key = key.map(|k| &row[k]);
            if key.is_some_and(|k| self.keys.contains_key(k)) {
                return Err(Error("DUPLICATE_KEY"));
            }
            self.install_insert(PreparedInsert {
                id,
                key: key.cloned(),
                version,
            });
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn indexed_version(&self, key: &Value) -> (TableId, usize, Stamp, &[Value]) {
        let id = self.keys[key];
        let version = &self.by_id[&id.1];
        (id.0, id.1, version.stamp, version.value.as_deref().unwrap())
    }

    pub(super) fn contains(&self, row_no: usize) -> bool {
        self.by_id.contains_key(&row_no)
    }

    pub(super) fn replay_remove(&mut self, table: &Table, row_no: usize) {
        self.remove(table.columns.iter().position(|c| c.primary_key), row_no);
    }

    pub(super) fn replay_put(
        &mut self,
        table: &Table,
        row_no: usize,
        values: Vec<Value>,
        stamp: Stamp,
    ) -> Result<(), Error> {
        // При повторном чтении проверка CRC всей группы ещё впереди.
        let key = Self::validate_values(table, &values)?;
        self.put(
            key,
            RowId(table.id, row_no),
            Version {
                stamp,
                value: Some(values.into()),
            },
        )
    }
}

fn validate(column: &TableColumn, value: &Value) -> Result<(), Error> {
    match (column.column_type, value) {
        (_, Value::Null) if column.nullable => Ok(()),
        (_, Value::Null) => Err(Error("NOT_NULL")),
        (ColumnType::Number, Value::Number(_)) | (ColumnType::Date, Value::Date(_)) => Ok(()),
        (ColumnType::Decimal(ty), Value::Decimal(n)) => ty.check(n.into()),
        (ColumnType::Varchar2(width), Value::Text(text)) if text.len() > width => {
            Err(Error("STRING_LENGTH"))
        }
        (ColumnType::Varchar2(_), Value::Text(_)) => Ok(()),
        _ => Err(TYPE_MISMATCH),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Instance, Value::Number};
    use std::sync::Weak;

    fn version(s: &Session, t: &Table, id: RowId) -> Weak<[Value]> {
        s.tables()
            .read_rows(s, t, |_, rows, _| {
                Ok(Arc::downgrade(rows.by_id[&id.1].value.as_ref().unwrap()))
            })
            .unwrap()
    }

    fn change(s: &mut Session, sql: &str) {
        let plan = s.prepare_dml(sql).unwrap();
        assert_eq!(s.execute_dml(&plan, &[]), Ok(1));
    }

    fn sessions() -> (Session, Session, Arc<Table>, RowId) {
        sessions_at(Database::new().unwrap())
    }

    fn sessions_at(database: Database) -> (Session, Session, Arc<Table>, RowId) {
        let db = Instance::new(database).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.enable_transactions();
        b.enable_transactions();
        a.execute_ddl("create table t (id number primary key, v number)")
            .unwrap();
        let t = a.table("t").unwrap();
        let one = a
            .execute_insert("insert into t values (1,10)", &[])
            .unwrap();
        (a, b, t, one)
    }

    #[test]
    fn read_committed_cursor_releases_old_version() {
        check_cursor_lifetime(Database::new().unwrap());
        crate::storage::with_test_disk(check_cursor_lifetime);
    }

    fn check_cursor_lifetime(database: Database) {
        let (mut a, mut b, t, _) = sessions_at(database);
        let two = a
            .execute_insert("insert into t values (2,20)", &[])
            .unwrap();
        let three = a
            .execute_insert("insert into t values (3,30)", &[])
            .unwrap();
        a.commit().unwrap();
        let old = version(&a, &t, two);
        let excluded = version(&a, &t, three);
        let scan = b
            .prepare_additional("select id,v from t where id <= 2 order by id")
            .unwrap();
        let lookup = b
            .prepare_additional("select v from t where id = 2")
            .unwrap();
        let cursor = b.execute(scan, &[]).unwrap();
        assert_eq!(b.fetch(cursor, 1).unwrap(), [[Number(1), Number(10)]]);
        change(&mut a, "update t set v = 200 where id = 2");
        let before = b.execute(lookup, &[]).unwrap();
        assert_eq!(b.fetch(before, 1).unwrap(), [[Number(20)]]);
        assert!(b.close_cursor(before));
        assert!(a.tables().has_transaction(a.id()));
        a.commit().unwrap();
        assert!(!a.tables().has_transaction(a.id()));
        assert!(old.upgrade().is_some());
        assert_eq!(
            b.row_by_key(&t, &Number(2)).unwrap(),
            Some((two, vec![Number(2), Number(200)]))
        );
        change(&mut a, "update t set v = 300 where id = 3");
        a.commit().unwrap();
        assert!(excluded.upgrade().is_none());
        assert_eq!(b.fetch(cursor, 1).unwrap(), [[Number(2), Number(20)]]);
        assert!(b.fetch(cursor, 1).unwrap().is_empty());
        let after = b.execute(lookup, &[]).unwrap();
        assert_eq!(b.fetch(after, 1).unwrap(), [[Number(200)]]);
        assert!(old.upgrade().is_some());
        assert!(b.close_cursor(cursor));
        assert!(old.upgrade().is_none());
        assert!(!b.tables().has_transaction(b.id()));
    }

    #[test]
    fn only_last_owner_releases_each_version() {
        for external in [false, true] {
            let (mut a, mut b, t, id) = sessions();
            a.commit().unwrap();
            let v0 = version(&a, &t, id);
            let query = "select v from t";
            let p = b.prepare(query).unwrap();
            let q = b.prepare_additional(query).unwrap();
            let r = b.prepare_additional(query).unwrap();
            let first = b.execute(p, &[]).unwrap();
            let second = b.execute(q, &[]).unwrap();
            let snapshot = external.then(|| b.row_snapshot(&t).unwrap());
            change(&mut a, "update t set v=11 where id=1");
            a.commit().unwrap();
            let v1 = version(&a, &t, id);
            let (third, _) = b.analyze(r, &[]).unwrap();
            change(&mut a, "update t set v=12 where id=1");
            a.commit().unwrap();
            let v2 = version(&a, &t, id);
            change(&mut a, "update t set v=13 where id=1");
            a.commit().unwrap();
            assert!(v2.upgrade().is_none());
            assert!(v1.upgrade().is_some());
            assert_eq!(b.fetch(third, 1).unwrap(), [[Number(11)]]);
            assert!(b.release_stmt(r));
            assert!(v1.upgrade().is_none());
            assert_eq!(b.fetch(first, 1).unwrap(), [[Number(10)]]);
            assert!(b.close_cursor(first));
            assert!(v0.upgrade().is_some());
            assert_eq!(b.fetch(second, 1).unwrap(), [[Number(10)]]);
            assert!(b.close_cursor(second));
            assert_eq!(v0.upgrade().is_some(), external);
            drop(snapshot);
            assert!(v0.upgrade().is_none());
        }
    }

    #[test]
    fn own_cursor_keeps_undone_change_across_rollback_and_commit() {
        for full in [false, true] {
            let (mut a, b, t, id) = sessions();
            a.commit().unwrap();
            change(&mut a, "update t set v=11 where id=1");
            let before = version(&a, &t, id);
            a.savepoint("keep").unwrap();
            change(&mut a, "update t set v=12 where id=1");
            let undone = version(&a, &t, id);
            let p = a.prepare("select v from t").unwrap();
            let old = a.execute(p, &[]).unwrap();
            if full {
                a.rollback().unwrap();
            } else {
                a.rollback_to("keep").unwrap();
            }
            let fresh = a.prepare_additional("select v from t").unwrap();
            let c = a.execute(fresh, &[]).unwrap();
            assert_eq!(
                a.fetch(c, 1).unwrap(),
                [[Number(if full { 10 } else { 11 })]]
            );
            assert!(a.close_cursor(c));
            change(&mut a, "update t set v=13 where id=1");
            a.commit().unwrap();
            assert!(before.upgrade().is_none());
            assert!(undone.upgrade().is_some());
            assert_eq!(
                b.row_by_key(&t, &Number(1)).unwrap(),
                Some((id, vec![Number(1), Number(13)]))
            );
            assert_eq!(a.fetch(old, 1).unwrap(), [[Number(12)]]);
            assert!(a.close_cursor(old));
            assert!(undone.upgrade().is_none());
        }
    }

    #[test]
    fn deleted_key_reuse_and_drop_do_not_retarget_readers() {
        let (mut a, mut b, t, id) = sessions();
        a.commit().unwrap();
        let original = version(&a, &t, id);
        let p = b.prepare("select * from t").unwrap();
        let old = b.execute(p, &[]).unwrap();
        change(&mut a, "update t set id=2 where id=1");
        let moved = version(&a, &t, id);
        change(&mut a, "delete from t where id=2");
        assert!(moved.upgrade().is_some()); // ещё требуется для отката
        a.commit().unwrap();
        assert!(moved.upgrade().is_none());
        let q = b.prepare_additional("select * from t").unwrap();
        let empty = b.execute(q, &[]).unwrap();
        let replacement = a
            .execute_insert("insert into t values (1,20)", &[])
            .unwrap();
        assert_ne!(replacement, id);
        a.commit().unwrap();
        let new = version(&a, &t, replacement);
        a.execute_ddl("drop table t").unwrap();
        a.execute_ddl("create table t (id number primary key, v number)")
            .unwrap();
        assert!(new.upgrade().is_none());
        assert!(b.fetch(empty, 1).unwrap().is_empty());
        assert_eq!(b.fetch(old, 1).unwrap(), [[Number(1), Number(10)]]);
        assert!(original.upgrade().is_some());
        assert_eq!(b.execute(p, &[]), Err(Error("STALE_TABLE")));
        assert!(original.upgrade().is_none());
        assert_eq!(b.fetch(old, 1), Err(Error("NO_CURSOR")));
    }

    #[test]
    fn swapped_keys_delete_and_reinsert_share_one_index() {
        let (mut a, b, t, one) = sessions();
        let two = a
            .execute_insert("insert into t values (2,20)", &[])
            .unwrap();
        a.commit().unwrap();
        change(&mut a, "update t set id=3 where id=1");
        change(&mut a, "update t set id=1 where id=2");
        change(&mut a, "update t set id=2 where id=3");
        let check = |s: &Session, id, v| {
            assert_eq!(
                s.row_by_key(&t, &Number(1)).unwrap(),
                Some((id, vec![Number(1), Number(v)]))
            );
            assert_eq!(
                s.row_by_key(&t, &Number(2)).unwrap(),
                Some((one, vec![Number(2), Number(10)]))
            );
            assert_eq!(s.row_by_key(&t, &Number(3)).unwrap(), None);
        };
        check(&a, two, 20);
        a.commit().unwrap();
        check(&b, two, 20);
        change(&mut a, "delete from t where id=1");
        a.savepoint("deleted").unwrap();
        let discarded = a
            .execute_insert("insert into t values (1,30)", &[])
            .unwrap();
        check(&a, discarded, 30);
        a.rollback_to("deleted").unwrap();
        assert_eq!(a.row_by_key(&t, &Number(1)).unwrap(), None);
        let new = a
            .execute_insert("insert into t values (1,40)", &[])
            .unwrap();
        assert_ne!(discarded, new);
        assert_ne!(two, new);
        a.commit().unwrap();
        check(&b, new, 40);
    }

    #[test]
    fn failed_reexecution_plan_replacement_and_disconnect_release_versions() {
        let (mut a, mut b, t, id) = sessions();
        a.commit().unwrap();
        let sql = "select v from t where id=:id";
        let p = b.prepare(sql).unwrap();
        b.execute(p, &[1]).unwrap();
        let v0 = version(&a, &t, id);
        change(&mut a, "update t set v=11 where id=1");
        a.commit().unwrap();
        assert_eq!(b.execute_prepared(p, &[]), Err(Error("BIND_COUNT")));
        assert!(v0.upgrade().is_none());
        b.execute(p, &[1]).unwrap();
        let v1 = version(&a, &t, id);
        change(&mut a, "update t set v=12 where id=1");
        a.commit().unwrap();
        assert!(b.prepare("select from").is_err());
        assert!(v1.upgrade().is_none());
        let q = b.prepare(sql).unwrap();
        b.execute(q, &[1]).unwrap();
        let v2 = version(&a, &t, id);
        change(&mut a, "update t set v=13 where id=1");
        a.commit().unwrap();
        assert!(v2.upgrade().is_some());
        drop(b);
        assert!(v2.upgrade().is_none());
    }

    #[test]
    fn commit_between_snapshot_and_filter_cannot_split_the_result() {
        use crate::{parser, select::Plan};
        use std::sync::Barrier;

        let (mut a, mut b, _, _) = sessions();
        a.execute_insert("insert into t values (2,20)", &[])
            .unwrap();
        a.commit().unwrap();
        let update = a.prepare_dml("update t set v=99 where id<=2").unwrap();
        assert_eq!(a.execute_dml(&update, &[]), Ok(2));
        let sql = "select v from t where v >= :min order by id desc";
        let Plan::Table(query) = parser::select::prepare(&b, sql).unwrap() else {
            panic!()
        };
        let prepared = b.prepare(sql).unwrap();
        let gate = Barrier::new(2);
        let snapshots = std::thread::scope(|scope| {
            scope.spawn(|| {
                gate.wait();
                a.commit().unwrap();
            });
            let snapshots =
                [crate::AccessPath::TableScan, crate::AccessPath::IndexRange].map(|access| {
                    query.read(&b, [10].as_slice().into(), access, &Execution::default())
                });
            gate.wait();
            snapshots
        });
        // Фиксация завершена до отбора и сортировки прежних снимков.
        for read in snapshots {
            let (mut plan, snapshot, rhs) = read.unwrap();
            let (crate::session::ResultCursor::Table(mut old), _) = plan
                .execute(snapshot, rhs, 1024, &Execution::default())
                .unwrap()
            else {
                panic!()
            };
            assert_eq!(old.fetch(2).unwrap(), [[Number(20)], [Number(10)]]);
        }
        let fresh = b.execute(prepared, &[10]).unwrap();
        assert_eq!(b.fetch(fresh, 2).unwrap(), [[Number(99)], [Number(99)]]);
    }

    #[test]
    fn wide_versions_and_mixed_projection_budget() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.execute_ddl("create table t (id number, v varchar2(4000))")
            .unwrap();
        let t = a.table("t").unwrap();
        let mut versions = vec![];
        for i in 0..600 {
            let id = a
                .execute_insert(
                    "insert into t values (:n,:s)",
                    &[Number(i), Value::Text("я".repeat(2000))],
                )
                .unwrap();
            versions.push(version(&a, &t, id));
        }

        let branch = format!("select {}1 from dual", "1,".repeat(15));
        let builtin = b.prepare(&vec![branch; 1000].join(" union all ")).unwrap();
        let other = b.execute(builtin, &[]).unwrap();
        let repeated = b
            .prepare_additional("select v,v from t where id < 245")
            .unwrap();
        assert_eq!(b.execute(repeated, &[]), Err(Error("RESULT_LIMIT")));
        assert_eq!(b.current_cursor(repeated), None);
        assert!(versions.iter().all(|v| v.strong_count() == 1));
        assert!(b.close_cursor(other));
        let ok = b.execute(repeated, &[]).unwrap();
        assert_eq!(
            b.fetch(ok, 1).unwrap()[0],
            [Value::Text("я".repeat(2000)), Value::Text("я".repeat(2000))]
        );
        assert!(b.close_cursor(ok));

        let narrow = b
            .prepare_additional("select id from t where id >= 20")
            .unwrap();
        let c = b.execute(narrow, &[]).unwrap();
        a.execute_ddl("drop table t").unwrap();
        assert!(versions[..20].iter().all(|v| v.upgrade().is_none()));
        assert!(versions[20..].iter().all(|v| v.upgrade().is_some()));
        assert_eq!(b.fetch(c, 1024).unwrap().len(), 580);
        assert!(b.close_cursor(c));
        assert!(versions.iter().all(|v| v.upgrade().is_none()));
    }

    #[test]
    fn drop_releases_rows_after_last_snapshot_even_with_live_metadata() {
        let instance = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = instance.open_session().unwrap();
        s.execute_ddl("create table t (id number primary key)")
            .unwrap();
        let t = s.table("t").unwrap();
        s.execute_insert("insert into t values (1)", &[]).unwrap();
        let snapshot = s.row_snapshot(&t).unwrap();
        let row = Arc::downgrade(&snapshot.rows[0].values);
        s.execute_ddl("drop table t").unwrap();
        assert!(row.upgrade().is_some());
        drop(snapshot);
        assert!(row.upgrade().is_none());
        assert_eq!(t.name, "T");
    }

    #[test]
    fn one_commit_stamps_only_surviving_changes_across_tables() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.execute_ddl("create table t (id number)").unwrap();
        a.execute_ddl("create table u (id number)").unwrap();
        let t = a.table("t").unwrap();
        let u = a.table("u").unwrap();
        let first = a.execute_insert("insert into t values (1)", &[]).unwrap();
        let stamp = |s: &Session, table: &Table, row: RowId| {
            s.tables()
                .read_rows(s, table, |_, rows, _| Ok(rows.by_id[&row.1].stamp))
                .unwrap()
        };
        a.enable_transactions();
        b.enable_transactions();
        let second = a.execute_insert("insert into t values (2)", &[]).unwrap();
        a.savepoint("keep").unwrap();
        let update = a.prepare_dml("update t set id=8 where id=2").unwrap();
        a.execute_dml(&update, &[]).unwrap();
        a.rollback_to("keep").unwrap();
        let third = a.execute_insert("insert into u values (3)", &[]).unwrap();
        assert_eq!(stamp(&a, &t, second).commit, None);
        assert_eq!(stamp(&a, &u, third).change, 3);
        b.savepoint("empty").unwrap();
        a.commit().unwrap();
        let x = stamp(&b, &t, second);
        let y = stamp(&b, &u, third);
        assert_eq!(x.author, y.author);
        assert_eq!(x.change, 1);
        assert_eq!(x.commit, Some(4));
        assert_eq!(y.commit, x.commit);
        assert_eq!(stamp(&b, &t, first).commit, Some(3));
        let fourth = a.execute_insert("insert into t values (4)", &[]).unwrap();
        assert!(stamp(&a, &t, fourth).author > x.author + 1);
    }
}
