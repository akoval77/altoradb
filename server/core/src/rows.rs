//! Строки и индекс первичного ключа живут в каталоге до DROP.
//! Снимок удерживает только значения строк, без блокировки и ссылки на каталог.
use crate::{
    parser::insert, ColumnType, Error, Session, Table, TableColumn, TableId, Value, TYPE_MISMATCH,
};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Идентификатор строки включает ID конкретного определения таблицы.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RowId(TableId, usize);

#[derive(Debug)]
pub struct RowSnapshot(Vec<Arc<[Value]>>);

impl RowSnapshot {
    /// Каждое сканирование начинает обход снимка заново.
    pub fn scan(&self) -> impl ExactSizeIterator<Item = &[Value]> + '_ {
        self.0.iter().map(AsRef::as_ref)
    }
}

impl Session {
    /// Вставляет одну строку, не меняя подготовленные планы и курсоры.
    pub fn execute_insert(&mut self, sql: &str, binds: &[Value]) -> Result<RowId, Error> {
        let (name, values) = insert::parse(sql, binds)?;
        self.write_rows(
            crate::table_catalog::Target::Name(&name),
            |table, rows, next| rows.insert(table, values, next),
        )
    }

    /// Возвращает копию строки по первичному ключу в порядке столбцов каталога.
    pub fn row_by_key(
        &self,
        table: &Table,
        key: &Value,
    ) -> Result<Option<(RowId, Vec<Value>)>, Error> {
        self.tables().read_rows(self.id(), table, |current, rows| {
            let column = current
                .columns
                .iter()
                .find(|c| c.primary_key)
                .ok_or(Error("NO_PRIMARY_KEY"))?;
            if matches!(key, Value::Text(s) if s.is_empty()) {
                return Err(Error("NOT_NULL"));
            }
            validate(column, key)?;
            Ok(rows
                .keys
                .get(key)
                .and_then(|&id| rows.by_id[&id.1].value.as_ref().map(|v| (id, v.to_vec()))))
        })
    }

    /// Получает все строки на момент чтения, включая свои незафиксированные изменения.
    pub fn row_snapshot(&self, table: &Table) -> Result<RowSnapshot, Error> {
        self.tables().read_rows(self.id(), table, |_, rows| {
            Ok(RowSnapshot(
                rows.by_id
                    .values()
                    .filter_map(|v| v.value.clone())
                    .collect(),
            ))
        })
    }
}

#[derive(Clone, Copy)]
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
    live: usize,
    keys: BTreeMap<Value, RowId>,
}

type Edit = (RowId, Option<Arc<[Value]>>);

pub(super) struct Changes {
    pub edits: Vec<Edit>,
    pub next: usize,
}

pub(super) struct Undo {
    key: Option<usize>,
    before: Vec<(RowId, Option<Version>)>,
}

impl Rows {
    pub(super) fn len(&self) -> usize {
        self.live
    }

    pub(super) fn insert(
        &self,
        table: &Table,
        values: Vec<Value>,
        next: usize,
    ) -> Result<(RowId, Changes), Error> {
        if table.columns.len() != values.len() {
            return Err(Error("COLUMN_COUNT"));
        }
        let mut key = None;
        for (column, value) in table.columns.iter().zip(&values) {
            validate(column, value)?;
            if column.primary_key {
                key = Some(value);
            }
        }
        if key.is_some_and(|k| self.keys.contains_key(k)) {
            return Err(Error("DUPLICATE_KEY"));
        }
        let id = RowId(table.id, next);
        let next = next.checked_add(1).ok_or(Error("ID_EXHAUSTED"))?;
        Ok((
            id,
            Changes {
                edits: vec![(id, Some(values.into()))],
                next,
            },
        ))
    }

    pub(super) fn change(
        &self,
        table: &Table,
        next: usize,
        assignment: Option<(usize, Value)>,
        matches: impl Fn(&[Value]) -> bool,
    ) -> Result<(u64, Changes), Error> {
        if let Some((column, value)) = &assignment {
            validate(&table.columns[*column], value)?;
        }
        let mut edits = Vec::new();
        for (&id, version) in &self.by_id {
            let Some(row) = &version.value else { continue };
            if !matches(row) {
                continue;
            }
            let id = RowId(table.id, id);
            let value = if let Some((column, value)) = &assignment {
                // SET задаёт одно значение для всех строк. Два совпадения
                // при замене ключа всегда дают дубликат.
                if table.columns[*column].primary_key
                    && (!edits.is_empty() || self.keys.get(value).is_some_and(|&other| other != id))
                {
                    return Err(Error("DUPLICATE_KEY"));
                }
                let mut row = row.to_vec();
                row[*column] = value.clone();
                Some(row.into())
            } else {
                None
            };
            edits.push((id, value));
        }
        Ok((edits.len() as u64, Changes { edits, next }))
    }

    // Все проверки закончены. Прежние версии перемещаем в undo.
    pub(super) fn apply(&mut self, table: &Table, changes: Changes, stamp: Stamp) -> Undo {
        let key = table.columns.iter().position(|c| c.primary_key);
        let mut before = Vec::with_capacity(changes.edits.len());
        for (id, value) in changes.edits {
            let version = if stamp.commit.is_some() && value.is_none() {
                None
            } else {
                Some(Version { stamp, value })
            };
            before.push((id, self.replace(key, id, version)));
        }
        Undo { key, before }
    }

    fn replace(
        &mut self,
        key: Option<usize>,
        id: RowId,
        version: Option<Version>,
    ) -> Option<Version> {
        let prior = self.by_id.remove(&id.1);
        if let Some(row) = prior.as_ref().and_then(|v| v.value.as_ref()) {
            self.live -= 1;
            if let Some(k) = key {
                self.keys.remove(&row[k]);
            }
        }
        if let Some(version) = version {
            if let Some(row) = &version.value {
                self.live += 1;
                if let Some(k) = key {
                    self.keys.insert(row[k].clone(), id);
                }
            }
            self.by_id.insert(id.1, version);
        }
        prior
    }

    pub(super) fn undo(&mut self, undo: Undo) {
        for (id, version) in undo.before {
            self.replace(undo.key, id, version);
        }
    }

    pub(super) fn publish(&mut self, author: u64, change: u64, seq: u64) {
        self.by_id.retain(|_, version| {
            if version.stamp.author == author {
                debug_assert!(version.stamp.change <= change);
                version.stamp.commit = Some(seq);
            }
            version.value.is_some()
        });
    }
}

fn validate(column: &TableColumn, value: &Value) -> Result<(), Error> {
    match (column.column_type, value) {
        (_, Value::Null) if column.nullable => Ok(()),
        (_, Value::Null) => Err(Error("NOT_NULL")),
        (ColumnType::Number, Value::Number(_)) => Ok(()),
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
    use crate::{Database, Instance};

    #[test]
    fn drop_releases_rows_after_last_snapshot_even_with_live_metadata() {
        let instance = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = instance.open_session().unwrap();
        s.execute_ddl("create table t (id number primary key)")
            .unwrap();
        let t = s.table("t").unwrap();
        s.execute_insert("insert into t values (1)", &[]).unwrap();
        let snapshot = s.row_snapshot(&t).unwrap();
        let row = Arc::downgrade(&snapshot.0[0]);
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
                .read_rows(s.id(), table, |_, rows| Ok(rows.by_id[&row.1].stamp))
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
