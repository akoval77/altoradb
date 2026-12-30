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
        self.tables().insert(&name, values)
    }

    /// Возвращает копию строки по первичному ключу в порядке столбцов каталога.
    pub fn row_by_key(
        &self,
        table: &Table,
        key: &Value,
    ) -> Result<Option<(RowId, Vec<Value>)>, Error> {
        self.tables().read_rows(table, |current, rows| {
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
                .map(|&id| (id, rows.by_id[&id.1].to_vec())))
        })
    }

    /// Получает все строки на момент чтения, включая вставки других сессий.
    pub fn row_snapshot(&self, table: &Table) -> Result<RowSnapshot, Error> {
        self.tables().read_rows(table, |_, rows| {
            Ok(RowSnapshot(rows.by_id.values().cloned().collect()))
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct Rows {
    // Удаление не сдвигает оставшиеся RowId, новые строки не переиспользуют их.
    next: usize,
    by_id: BTreeMap<usize, Arc<[Value]>>,
    keys: BTreeMap<Value, RowId>,
}

impl Rows {
    pub(super) fn len(&self) -> usize {
        self.by_id.len()
    }

    pub(super) fn insert(&mut self, table: &Table, values: Vec<Value>) -> Result<RowId, Error> {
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
        let id = RowId(table.id, self.next);
        let next = self.next.checked_add(1).ok_or(Error("ID_EXHAUSTED"))?;
        if let Some(key) = key {
            if self.keys.contains_key(key) {
                return Err(Error("DUPLICATE_KEY"));
            }
            self.keys.insert(key.clone(), id);
        }
        self.by_id.insert(id.1, values.into());
        self.next = next;
        Ok(id)
    }

    pub(super) fn change(
        &mut self,
        table: &Table,
        assignment: Option<(usize, Value)>,
        matches: impl Fn(&[Value]) -> bool,
    ) -> Result<u64, Error> {
        if let Some((column, value)) = &assignment {
            validate(&table.columns[*column], value)?;
        }
        let selected: Vec<_> = self
            .by_id
            .iter()
            .filter_map(|(&id, row)| matches(row).then_some(id))
            .collect();
        if selected.is_empty() {
            return Ok(0);
        }
        // Исходные строки остаются у читателей. Индекс и строки публикуем вместе.
        let mut staged = self.clone();
        let key = table.columns.iter().position(|c| c.primary_key);
        if let Some(k) = key {
            for id in &selected {
                staged.keys.remove(&self.by_id[id][k]);
            }
        }
        for &id in &selected {
            if let Some((column, value)) = &assignment {
                let mut row = self.by_id[&id].to_vec();
                row[*column] = value.clone();
                if let Some(k) = key {
                    if staged
                        .keys
                        .insert(row[k].clone(), RowId(table.id, id))
                        .is_some()
                    {
                        return Err(Error("DUPLICATE_KEY"));
                    }
                }
                staged.by_id.insert(id, row.into());
            } else {
                staged.by_id.remove(&id);
            }
        }
        *self = staged;
        Ok(selected.len() as u64)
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
}
