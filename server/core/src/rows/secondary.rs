//! Вторичный индекс принадлежит тому же снимку Rows, что и первичный.
use super::{ReadView, RowSnapshot, Rows, UNAVAILABLE};
use crate::{ColumnType, Error, Execution, Session, Table, Value, TYPE_MISMATCH};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{self, Excluded, Included, Unbounded},
};

#[derive(Clone)]
pub(super) struct Secondary {
    column: usize,
    groups: BTreeMap<Value, BTreeSet<usize>>,
}

impl Secondary {
    pub(super) fn new(table: &Table) -> Option<Self> {
        let column = table.columns.iter().position(|c| !c.primary_key)?;
        Some(Self {
            column,
            groups: BTreeMap::new(),
        })
    }

    pub(super) fn insert(&mut self, row: &[Value], id: usize) {
        let key = &row[self.column];
        if key != &Value::Null {
            self.groups.entry(key.clone()).or_default().insert(id);
        }
    }

    pub(super) fn remove(&mut self, row: &[Value], id: usize) {
        let key = &row[self.column];
        if let Some(group) = self.groups.get_mut(key) {
            group.remove(&id);
            if group.is_empty() {
                self.groups.remove(key);
            }
        }
    }
}

// Сравнение с NULL даёт пустой результат даже для NOT NULL.
// Ширина VARCHAR2 ограничивает запись, но не значение для сравнения.
fn null_bound(ty: ColumnType, bound: Bound<&Value>) -> Result<bool, Error> {
    let (Included(value) | Excluded(value)) = bound else {
        return Ok(false);
    };
    match (ty, value) {
        (_, Value::Null) => Ok(true),
        // В SQL exact_bound уже сверил масштаб CAST с колонкой. Точность
        // границы может превышать точность хранимых значений.
        (ColumnType::Number, Value::Number(_))
        | (ColumnType::Date, Value::Date(_))
        | (ColumnType::Decimal(_), Value::Decimal(_)) => Ok(false),
        (ColumnType::Varchar2(_), Value::Text(s)) => Ok(s.is_empty()),
        _ => Err(TYPE_MISMATCH),
    }
}

// BTreeMap::range не принимает обратные и некоторые пустые интервалы.
fn empty(lower: Bound<&Value>, upper: Bound<&Value>) -> bool {
    match (lower, upper) {
        (Unbounded, _) | (_, Unbounded) => false,
        (Included(a), Included(b)) => a > b,
        (Included(a) | Excluded(a), Included(b) | Excluded(b)) => a >= b,
    }
}

impl Rows {
    pub(crate) fn collect_stats(&mut self) -> Result<crate::TableStats, Error> {
        let index = self.secondary.as_ref().ok_or(Error("NO_SECONDARY_INDEX"))?;
        let groups = index.groups.iter().map(|(key, group)| (key, group.len()));
        let (stats, summary) = crate::cost::Distribution::collect(self.len(), groups);
        self.stats = Some(stats.into());
        Ok(summary)
    }

    pub(crate) fn stats(&self) -> Option<&crate::cost::Distribution> {
        self.stats.as_deref()
    }

    pub(crate) fn secondary_column(&self) -> Option<usize> {
        self.secondary.as_ref().map(|index| index.column)
    }

    // Вызывается под блокировкой каталога. Закрепляем только совпадения.
    pub(crate) fn pin_range(
        &self,
        table: &Table,
        view: ReadView,
        column: usize,
        (lower, upper): (Bound<&Value>, Bound<&Value>),
        execution: &Execution<'_>,
    ) -> Result<RowSnapshot, Error> {
        let index = self
            .secondary
            .as_ref()
            .filter(|index| index.column == column)
            .ok_or(Error("NO_SECONDARY_INDEX"))?;
        let ty = table.columns[column].column_type;
        let left_null = null_bound(ty, lower)?;
        let right_null = null_bound(ty, upper)?;
        if left_null || right_null || empty(lower, upper) {
            return Ok(RowSnapshot {
                view,
                rows: Vec::new(),
            });
        }
        let versions = index
            .groups
            .range::<Value, _>((lower, upper))
            .flat_map(|(_, group)| group)
            .map(|id| self.by_id.get_key_value(id).ok_or(UNAVAILABLE));
        RowSnapshot::pin(table.id, view, versions, execution)
    }
}

impl Session {
    /// Снимок диапазона вторичного индекса в порядке номеров строк.
    /// Нумерация столбцов начинается с нуля. NULL в индекс не попадает.
    /// У Value::Decimal нет масштаба. Для такой границы нужен CAST в SQL.
    pub fn index_range(
        &self,
        table: &Table,
        column: usize,
        lower: Bound<&Value>,
        upper: Bound<&Value>,
    ) -> Result<RowSnapshot, Error> {
        let mut snapshot = self
            .tables()
            .read_rows(self, table, |current, rows, view| {
                if rows.secondary_column() == Some(column)
                    && [lower, upper].into_iter().any(|bound| {
                        matches!(
                            bound,
                            Included(Value::Decimal(_)) | Excluded(Value::Decimal(_))
                        )
                    })
                {
                    return Err(TYPE_MISMATCH);
                }
                rows.pin_range(current, view, column, (lower, upper), &Execution::default())
            })?;
        // Восстанавливаем порядок полного обхода уже без блокировки каталога.
        snapshot.rows.sort_unstable_by_key(|row| row.id.1);
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Instance, Value::Number};
    use std::sync::Arc;

    #[test]
    fn only_candidates_are_pinned_and_last_delete_frees_the_group() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl("create table t (v number)").unwrap();
        let t = s.table("t").unwrap();
        for value in [Number(10), Number(20), Number(10), Value::Null] {
            s.execute_insert("insert into t values (:v)", &[value])
                .unwrap();
        }
        let versions: Vec<_> = s
            .row_snapshot(&t)
            .unwrap()
            .rows
            .iter()
            .map(|row| Arc::downgrade(&row.values))
            .collect();
        let saved = s
            .index_range(&t, 0, Included(&Number(10)), Included(&Number(10)))
            .unwrap();
        let delete = s.prepare_dml("delete from t where v >= 10").unwrap();
        assert_eq!(s.execute_dml(&delete, &[]), Ok(3));
        s.tables()
            .read_rows(&s, &t, |_, rows, _| {
                assert!(rows.secondary.as_ref().unwrap().groups.is_empty());
                Ok(())
            })
            .unwrap();
        s.execute_ddl("drop table t").unwrap();
        assert_eq!(
            versions
                .iter()
                .map(|v| v.strong_count())
                .collect::<Vec<_>>(),
            [1, 0, 1, 0]
        );
        drop(saved);
        assert!(versions.iter().all(|v| v.upgrade().is_none()));
    }
}
