//! Снимок удерживает только подтверждённые версии строк и определения таблиц.
use super::{Pass, Replay, TableCatalog, UNAVAILABLE};
use crate::{
    checkpoint::INVALID,
    journal::codec::{Change, Position, WalVersion},
    rows::Stamp,
    Error, Value,
};
use std::sync::Arc;

// Канонический порядок по постоянному номеру, выдачи по паре номеров.
// Номера пользователей и схем непрерывны, поэтому их границы равны длинам списков.
#[derive(Default, PartialEq, Eq)]
pub(crate) struct Rights {
    pub principals: Vec<(u64, String)>,
    pub schemas: Vec<(u64, String, u64)>,
    pub bindings: Vec<(u64, u64)>,
    pub grants: Vec<(u64, u64, u8)>,
}

pub(crate) struct Snapshot<V> {
    pub rights: Option<Rights>,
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

impl<V> Snapshot<V> {
    pub(crate) fn version(&self) -> WalVersion {
        if self.rights.is_some() {
            WalVersion::V2
        } else {
            WalVersion::V1
        }
    }
}

impl TableCatalog {
    pub(crate) fn empty_copy(&self) -> Result<Self, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        Ok(Self::new(catalog.identities.database()?))
    }

    pub(crate) fn snapshot(&self, version: WalVersion) -> Result<Snapshot<Arc<[Value]>>, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        if !catalog.packages.is_empty() {
            return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
        }
        let mut rights = match version {
            WalVersion::V1 => {
                if !catalog.identities.initial() || !catalog.privileges.is_empty() {
                    return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
                }
                None
            }
            WalVersion::V2 => {
                let mut rights = Rights::default();
                catalog.identities.snapshot(&mut rights);
                rights.grants = catalog.privileges.snapshot();
                Some(rights)
            }
        };
        let mut definitions: Vec<_> = catalog.tables.values().collect();
        definitions.sort_unstable_by_key(|table| table.version);
        let mut tables = Vec::with_capacity(definitions.len());
        for table in definitions {
            if let Some(rights) = &mut rights {
                rights.bindings.push((
                    table.version,
                    catalog.identities.schema(&table.schema)?.number(),
                ));
            }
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
            rights,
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
        if let Some(rights) = &snapshot.rights {
            catalog.identities.restore_identities(rights)?;
        }
        let mut replay = Self::new(tables);
        let install = Pass::Install {
            tx: snapshot.position.last_tx,
            seq: snapshot.position.seq,
        };
        for table in snapshot.tables {
            let Change::Create { object_id, .. } = table.create else {
                return Err(INVALID);
            };
            // Для CREATE и TABLE_STATE метка не нужна. Выполняем штатные
            // проверки имён, назначение TableId и установку счётчика.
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
        if let Some(rights) = snapshot.rights {
            for (object_id, principal_id, mask) in rights.grants {
                replay
                    .visit(
                        install,
                        Change::SetPrivileges {
                            object_id,
                            principal_id,
                            mask,
                        },
                    )
                    .map_err(|_| INVALID)?;
            }
        }
        Ok(replay)
    }
}
