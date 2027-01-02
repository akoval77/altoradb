//! Снимок удерживает подтверждённые строки и определения каталога без планов.
use super::{Pass, Replay, TableCatalog, UNAVAILABLE};
use crate::{
    checkpoint::INVALID,
    journal::codec::{Change, PackageImage, Position, WalVersion},
    rows::Stamp,
    Error, Value,
};
use std::sync::Arc;

// Канонический порядок по постоянному номеру, выдачи по паре номеров.
// Номера пользователей и схем непрерывны, поэтому их границы равны длинам списков.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rights {
    pub principals: Vec<(u64, String)>,
    pub schemas: Vec<(u64, String, u64)>,
    pub bindings: Vec<(u64, u64)>,
    pub grants: Vec<(u64, u64, u8)>,
}

pub(crate) struct Snapshot<V> {
    pub version: WalVersion,
    pub packages: Vec<PackageImage>,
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

impl TableCatalog {
    pub(crate) fn snapshot(&self, version: WalVersion) -> Result<Snapshot<Arc<[Value]>>, Error> {
        let catalog = self.0.read().map_err(|_| UNAVAILABLE)?;
        if !version.packages() && !catalog.packages.is_empty() {
            return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
        }
        let mut rights = match version {
            WalVersion::V1 => {
                if !catalog.identities.initial() || !catalog.privileges.is_empty() {
                    return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
                }
                None
            }
            WalVersion::V2 | WalVersion::V3 | WalVersion::V4 | WalVersion::V5 => {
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
        let mut packages = catalog
            .packages
            .iter()
            .map(|((schema, _), definition)| definition.image(*schema))
            .collect::<Result<Vec<_>, _>>()?;
        packages.sort_unstable_by(|a, b| (a.schema_id, &a.name).cmp(&(b.schema_id, &b.name)));
        Ok(Snapshot {
            version,
            packages,
            rights,
            position: catalog.position,
            tables,
        })
    }
}

impl Replay {
    // Префикс уже создал новый каталог со всеми правами, номерами строк
    // и локальными TableId. Устанавливаем строки на те же объекты, с которыми
    // связаны проверенные планы пакетов, только после сверки всего снимка.
    pub(crate) fn load_snapshot(&mut self, snapshot: Snapshot<Vec<Value>>) -> Result<(), Error> {
        for table in snapshot.tables {
            let Change::Create { object_id, .. } = table.create else {
                return Err(INVALID);
            };
            for row in table.rows {
                let pass = Pass::Install {
                    tx: row.stamp.author,
                    seq: row.stamp.commit.ok_or(INVALID)?,
                };
                self.visit(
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
        Ok(())
    }
}
