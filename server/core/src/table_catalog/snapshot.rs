//! Снимок удерживает только подтверждённые версии строк и определения таблиц.
use super::{Pass, Replay, TableCatalog, UNAVAILABLE};
use crate::{
    checkpoint::INVALID,
    journal::codec::{Change, Position},
    rows::Stamp,
    Error, Value,
};
use std::sync::Arc;

pub(crate) struct Snapshot<V> {
    pub position: Position,
    pub tables: Vec<TableImage<V>>,
}

pub(crate) struct TableImage<V> {
    pub create: Change,
    pub next: usize,
    pub rows: Vec<Row<V>>,
}

pub(crate) struct Row<V> {
    pub number: usize,
    pub stamp: Stamp,
    pub values: V,
}

impl TableCatalog {
    pub(crate) fn snapshot(&self) -> Result<Snapshot<Arc<[Value]>>, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        if !catalog.identities.initial() || !catalog.privileges.is_empty() {
            return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
        }
        let mut definitions: Vec<_> = catalog.tables.values().collect();
        definitions.sort_unstable_by_key(|table| table.version);
        let mut tables = Vec::with_capacity(definitions.len());
        for table in definitions {
            let stored = catalog.rows.get(&table.id).ok_or(UNAVAILABLE)?;
            tables.push(TableImage {
                create: Change::Create {
                    object_id: table.version,
                    schema: table.schema.clone(),
                    table: table.name.clone(),
                    columns: table.columns.clone(),
                },
                next: stored.committed_next,
                rows: stored.committed.snapshot_rows()?,
            });
        }
        Ok(Snapshot {
            position: catalog.position,
            tables,
        })
    }
}

impl Replay {
    pub(crate) fn from_snapshot(
        mut tables: TableCatalog,
        snapshot: Snapshot<Vec<Value>>,
    ) -> Result<Self, Error> {
        let catalog = tables.0.get_mut().map_err(|_| UNAVAILABLE)?;
        catalog.position = snapshot.position;
        catalog.last_tx = snapshot.position.last_tx;
        let mut replay = Self::new(tables);
        for table in snapshot.tables {
            let Change::Create { object_id, .. } = table.create else {
                return Err(INVALID);
            };
            // Для CREATE и TABLE_STATE метка не нужна. Выполняем штатные
            // проверки имён, назначение TableId и установку счётчика.
            let install = Pass::Install {
                tx: snapshot.position.last_tx,
                seq: snapshot.position.seq,
            };
            replay.visit(install, table.create).map_err(|_| INVALID)?;
            replay
                .visit(
                    install,
                    Change::TableState {
                        object_id,
                        next_row: table.next,
                    },
                )
                .map_err(|_| INVALID)?;
            for row in table.rows {
                let pass = Pass::Install {
                    tx: row.stamp.author,
                    seq: row.stamp.commit.ok_or(INVALID)?,
                };
                replay
                    .visit(
                        pass,
                        Change::Put {
                            object_id,
                            row_no: row.number,
                            change: row.stamp.change,
                            values: row.values,
                        },
                    )
                    .map_err(|_| INVALID)?;
            }
        }
        Ok(replay)
    }
}
