//! Владеет всем необходимым для установки. Пакет можно отбросить до
//! публикации, сохранив активную транзакцию, её точки и блокировки.
use super::{
    check_columns,
    identity::NewSchema,
    packages::{Definition, Invalidations, Key},
    privileges::SetPrivileges,
    tx::next,
    Catalog, Ddl, Name, Stored, Table, TableId, NO_TABLE, UNAVAILABLE,
};
use crate::{
    journal::codec::{Change, Group, Position, WalVersion},
    rows::{Changes, Delta, PreparedInsert, Stamp},
    Error, Session, SessionId,
};
use std::sync::Arc;

#[must_use]
pub(super) struct Publication {
    pub(super) start: Position,
    pub(super) end: Position,
    body: Body,
}

impl Publication {
    pub(super) fn disk_group(&self) -> Result<&Group, Error> {
        match &self.body {
            Body::Logged(group, _) => Ok(group),
            Body::Memory(_) => Err(Error("UNSUPPORTED_JOURNAL_METADATA")),
        }
    }
}

enum Body {
    Logged(Group, Install),
    // Нет записей для этих изменений. Дисковый путь обязан
    // отклонить такой пакет до записи и установки.
    Memory(Install),
}

pub(super) enum Metadata {
    Schema(NewSchema),
    Privileges(SetPrivileges, Invalidations),
    Package(Key, Arc<Definition>),
}

enum Install {
    Metadata(Metadata),
    Insert {
        table: TableId,
        row: PreparedInsert,
        next: usize,
    },
    Rows {
        replacements: Vec<(TableId, Stored)>,
        finish: Option<SessionId>,
    },
    Create(Name, Arc<Table>),
    Drop(Name, Arc<Table>, Invalidations),
}

impl Catalog {
    fn prepare_group(
        &self,
        tx: u64,
        changes: Vec<Change>,
        install: Install,
    ) -> Result<Publication, Error> {
        let group = Group {
            tx,
            last_tx: self.last_tx.max(tx),
            changes,
        };
        Ok(Publication {
            start: self.position,
            end: group.end(self.wal.unwrap_or(WalVersion::V1), self.position)?,
            body: Body::Logged(group, install),
        })
    }

    pub(super) fn prepare_metadata(&self, change: Metadata) -> Result<Publication, Error> {
        if let Some(wal) = self.wal {
            if wal == WalVersion::V1 {
                return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
            }
            let changes = match &change {
                Metadata::Schema(schema) => schema.changes(),
                Metadata::Privileges(event, _) => vec![event.change()],
                Metadata::Package(key, definition) if wal.packages() => {
                    vec![Change::Package(definition.image(key.0)?)]
                }
                Metadata::Package(..) => return Err(Error("UNSUPPORTED_JOURNAL_METADATA")),
            };
            next(self.position.seq)?;
            return self.prepare_group(next(self.last_tx)?, changes, Install::Metadata(change));
        }
        Ok(Publication {
            start: self.position,
            end: Position {
                last_tx: next(self.last_tx)?,
                seq: next(self.position.seq)?,
                ..self.position
            },
            body: Body::Memory(Install::Metadata(change)),
        })
    }

    // Нельзя измерять группу с точными значениями кодеком WAL старого
    // формата. В смешанной транзакции публикуем сразу все таблицы.
    fn prepare_row_group(
        &self,
        tx: u64,
        exact: bool,
        changes: Vec<Change>,
        install: Install,
    ) -> Result<Publication, Error> {
        if !exact || self.wal.is_some_and(WalVersion::typed) {
            return self.prepare_group(tx, changes, install);
        }
        if self.wal.is_some() {
            return Err(Error("UNSUPPORTED_COLUMN_TYPE"));
        }
        Ok(Publication {
            start: self.position,
            end: Position {
                last_tx: self.last_tx.max(tx),
                seq: next(self.position.seq)?,
                ..self.position
            },
            body: Body::Memory(install),
        })
    }

    pub(super) fn prepare_auto(
        &self,
        table: &Table,
        changes: Changes,
        next_row: usize,
    ) -> Result<Publication, Error> {
        let author = next(self.last_tx)?;
        let stored = self.rows.get(&table.id).ok_or(UNAVAILABLE)?;
        let mut stamp = Stamp {
            author,
            change: 1,
            commit: None,
        };
        // Только INSERT выдаёт новый RowId. UPDATE и DELETE сохраняют next.
        if next_row != stored.next {
            if stored.next.checked_add(1) != Some(next_row) {
                return Err(UNAVAILABLE);
            }
            stamp.commit = Some(next(self.position.seq)?);
            let (row, put) = stored
                .committed
                .prepare_insert(table, changes, stored.next, stamp)?;
            let state = Change::TableState {
                object_id: table.version,
                next_row,
            };
            return self.prepare_row_group(
                author,
                table.has_exact_columns(),
                vec![state, put],
                Install::Insert {
                    table: table.id,
                    row,
                    next: next_row,
                },
            );
        }
        let mut delta = Delta::new(table);
        delta.apply(changes, stamp);
        self.prepare_rows(author, None, vec![(table.id, &delta, next_row)])
    }

    pub(super) fn prepare_rows(
        &self,
        tx: u64,
        finish: Option<SessionId>,
        mut tables: Vec<(TableId, &Delta, usize)>,
    ) -> Result<Publication, Error> {
        let seq = next(self.position.seq)?;
        tables.sort_unstable_by_key(|(_, delta, _)| delta.object_id);
        let mut changes = Vec::new();
        let mut replacements = Vec::with_capacity(tables.len());
        let exact = tables.iter().any(|(_, delta, _)| delta.exact);
        for (id, delta, next) in tables {
            let stored = self.rows.get(&id).ok_or(UNAVAILABLE)?;
            let committed = stored
                .committed
                .prepare(id, delta, next, seq, &mut changes)?;
            replacements.push((
                id,
                Stored {
                    next,
                    committed_next: next,
                    committed,
                },
            ));
        }
        self.prepare_row_group(
            tx,
            exact,
            changes,
            Install::Rows {
                replacements,
                finish,
            },
        )
    }

    pub(super) fn prepare_ddl(
        &mut self,
        session: &Session,
        operation: Ddl,
    ) -> Result<Publication, Error> {
        // Незавершённая вставка без PK не захватывает ключ, но DROP
        // лишил бы её цели публикации. Пустые точки не мешают DDL.
        if self.active.values().any(|tx| tx.has_writes()) {
            return Err(Error("WRITE_BUSY"));
        }
        let tx = next(self.last_tx)?;
        let seq = next(self.position.seq)?;
        let version = self
            .position
            .schema_version
            .checked_add(1)
            .ok_or(Error("VERSION_EXHAUSTED"))?;
        let (change, install) = match operation {
            Ddl::Create(name, mut columns, key) => {
                let name = name.writable(session)?.resolve(session);
                if matches!(name.1.as_str(), "DUAL" | "V$VERSION") {
                    return Err(Error("BUILTIN_TABLE"));
                }
                self.require_owner(&name.0, session.principal_id())?;
                if self.tables.contains_key(&name) {
                    return Err(Error("TABLE_EXISTS"));
                }
                check_columns(&mut columns, key)?;
                let table = Table::allocate(&name, version, columns)?;
                self.rows.reserve(1);
                self.tables.reserve(1);
                if table.has_exact_columns() && !self.wal.is_some_and(WalVersion::typed) {
                    // У старых форматов нет представления этих типов. Как и для
                    // временных пакетов, меняем каталог без синтетической записи WAL.
                    if self.wal.is_some() || !session.typed_columns() {
                        return Err(Error("UNSUPPORTED_COLUMN_TYPE"));
                    }
                    return Ok(Publication {
                        start: self.position,
                        end: Position {
                            last_tx: tx,
                            seq,
                            schema_version: version,
                            ..self.position
                        },
                        body: Body::Memory(Install::Create(name, table)),
                    });
                }
                let change = Change::Create {
                    object_id: table.version,
                    schema: table.schema.clone(),
                    table: table.name.clone(),
                    columns: table.columns.clone(),
                };
                (change, Install::Create(name, table))
            }
            Ddl::Drop(name) => {
                let name = name.writable(session)?.resolve(session);
                self.require_owner(&name.0, session.principal_id())?;
                let table = self.tables.get(&name).ok_or(NO_TABLE)?.clone();
                let change = Change::Drop {
                    object_id: table.version,
                };
                let invalidations = self.invalidations(table.version, None)?;
                (change, Install::Drop(name, table, invalidations))
            }
        };
        let mut changes = vec![change];
        if matches!(
            self.wal,
            Some(WalVersion::V2 | WalVersion::V3 | WalVersion::V4)
        ) {
            if let Install::Create(_, table) = &install {
                changes.push(Change::BindSchema {
                    object_id: table.version,
                    schema_id: self.identities.schema(&table.schema)?.number(),
                });
            }
        }
        self.prepare_group(tx, changes, install)
    }

    fn install_metadata(&mut self, change: Metadata) {
        match change {
            Metadata::Schema(schema) => self.identities.install(schema),
            Metadata::Privileges(change, invalidations) => {
                self.privileges.install(change);
                self.install_invalidations(invalidations);
            }
            Metadata::Package(key, definition) => {
                self.packages.insert(key, definition);
            }
        }
    }

    // Установка целиком под записью каталога. Проверки завершены до sync_all.
    pub(super) fn publish(&mut self, publication: Publication) {
        debug_assert_eq!(self.position, publication.start);
        let mut finished = None;
        let install = match publication.body {
            Body::Logged(group, install) => {
                debug_assert_eq!(group.last_tx, publication.end.last_tx);
                install
            }
            Body::Memory(install) => install,
        };
        match install {
            Install::Metadata(change) => self.install_metadata(change),
            Install::Insert { table, row, next } => {
                let stored = self.rows.get_mut(&table).unwrap();
                stored.committed.install_insert(row);
                stored.next = next;
                stored.committed_next = next;
            }
            Install::Rows {
                replacements,
                finish,
            } => {
                for (id, stored) in replacements {
                    *self.rows.get_mut(&id).unwrap() = stored;
                }
                finished = finish;
            }
            Install::Create(name, table) => self.install_table(name, table),
            Install::Drop(name, table, invalidations) => {
                self.remove_table(&name, &table);
                self.install_invalidations(invalidations);
            }
        }
        self.last_tx = publication.end.last_tx;
        self.position = publication.end;
        if let Some(session) = finished {
            self.finish(session);
        }
    }
}

#[cfg(test)]
mod tests;
