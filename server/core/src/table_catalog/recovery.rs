//! Каталог принадлежит только открывающему базу потоку. Проверка не оставляет
//! следов даже при обрыве до COMMIT. После ошибки любого прохода вызывающий
//! отбрасывает Replay целиком, поэтому откат или копия таблицы не нужны.
use super::{ddl, Rows, Table, TableCatalog, UNAVAILABLE};
use crate::{
    journal::codec::{Change, Check, Position},
    rows::Stamp,
    Error,
};
use std::{collections::HashMap, sync::Arc};

const INVALID: Error = Error("INVALID_JOURNAL");

#[derive(Clone, Copy)]
pub(crate) enum Pass {
    Validate,
    Remove,
    Install { tx: u64, seq: u64 },
}

pub(crate) struct Replay {
    tables: TableCatalog,
    // Только живые определения. В журнале нет процессного TableId.
    objects: HashMap<u64, Arc<Table>>,
}

impl Replay {
    pub(crate) fn new(tables: TableCatalog) -> Self {
        Self {
            tables,
            objects: HashMap::new(),
        }
    }

    // Кодек на каждом проходе уже проверил структуру, границы и порядок
    // секций и строк. Здесь сверяем каждую запись с состоянием базы.
    pub(crate) fn validate(&mut self, check: Check<'_>) -> Result<Option<Arc<Table>>, Error> {
        let catalog = self.tables.0.get_mut().map_err(|_| UNAVAILABLE)?;
        let change = match check {
            Check::Complete(change) => change,
            Check::Schema(schema) => {
                catalog.identities.schema(schema).map_err(|_| INVALID)?;
                return Ok(None);
            }
            Check::Table(schema, table) => {
                if catalog
                    .tables
                    .contains_key(&(schema.to_owned(), table.to_owned()))
                    || matches!(table, "DUAL" | "V$VERSION")
                    || ddl::identifier(table).is_err()
                {
                    return Err(INVALID);
                }
                return Ok(None);
            }
            Check::Column(name) => {
                ddl::identifier(name).map_err(|_| INVALID)?;
                return Ok(None);
            }
            Check::Object(id) => {
                self.objects.get(&id).ok_or(INVALID)?;
                return Ok(None);
            }
            Check::Delete(id, row) => {
                let table = self.objects.get(&id).ok_or(INVALID)?;
                if !catalog
                    .rows
                    .get(&table.id)
                    .ok_or(INVALID)?
                    .committed
                    .contains(row)
                {
                    return Err(INVALID);
                }
                return Ok(None);
            }
        };
        let table = match &change {
            Change::TableState { object_id, .. } => self.objects.get(object_id).cloned(),
            _ => None,
        };
        self.visit(Pass::Validate, change)?;
        Ok(table)
    }

    pub(crate) fn visit(&mut self, pass: Pass, change: Change) -> Result<(), Error> {
        let catalog = self.tables.0.get_mut().map_err(|_| UNAVAILABLE)?;
        match change {
            Change::Create {
                object_id,
                schema,
                table,
                columns,
            } => {
                let name = (schema, table);
                if catalog.identities.schema(&name.0).is_err()
                    || catalog.tables.contains_key(&name)
                    || matches!(name.1.as_str(), "DUAL" | "V$VERSION")
                    || ddl::identifier(&name.1).is_err()
                    || columns
                        .iter()
                        .any(|column| ddl::identifier(&column.name).is_err())
                {
                    return Err(INVALID);
                }
                if let Pass::Install { .. } = pass {
                    let table = Table::allocate(&name, object_id, columns)?;
                    self.objects.insert(object_id, table.clone());
                    catalog.install_table(name, table);
                }
            }
            Change::Drop { object_id } => {
                let table = self.objects.get(&object_id).ok_or(INVALID)?;
                if let Pass::Install { .. } = pass {
                    catalog.remove_table(&(table.schema.clone(), table.name.clone()), table);
                    self.objects.remove(&object_id);
                }
            }
            Change::TableState {
                object_id,
                next_row,
            } => {
                let table = self.objects.get(&object_id).ok_or(INVALID)?;
                let stored = catalog.rows.get_mut(&table.id).ok_or(INVALID)?;
                if next_row < stored.next {
                    return Err(INVALID);
                }
                if let Pass::Install { .. } = pass {
                    // Даже у пустой секции могут быть выданные номера строк.
                    stored.next = next_row;
                    stored.committed_next = next_row;
                }
            }
            Change::Put {
                object_id,
                row_no,
                change,
                values,
            } => {
                let table = self.objects.get(&object_id).ok_or(INVALID)?;
                let rows = &mut catalog.rows.get_mut(&table.id).ok_or(INVALID)?.committed;
                match pass {
                    Pass::Validate => {
                        Rows::validate_values(table, &values).map_err(|_| INVALID)?;
                    }
                    Pass::Remove => rows.replay_remove(table, row_no),
                    Pass::Install { tx, seq } => {
                        let stamp = Stamp {
                            author: tx,
                            change,
                            commit: Some(seq),
                        };
                        rows.replay_put(table, row_no, values, stamp)
                            .map_err(|_| INVALID)?;
                    }
                }
            }
            Change::Delete {
                object_id, row_no, ..
            } => {
                let table = self.objects.get(&object_id).ok_or(INVALID)?;
                let rows = &mut catalog.rows.get_mut(&table.id).ok_or(INVALID)?.committed;
                match pass {
                    Pass::Validate if !rows.contains(row_no) => return Err(INVALID),
                    Pass::Remove => rows.replay_remove(table, row_no),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    // Граница уже сверена с COMMIT на всех проходах.
    pub(crate) fn commit(&mut self, end: Position) -> Result<(), Error> {
        let catalog = self.tables.0.get_mut().map_err(|_| UNAVAILABLE)?;
        catalog.position = end;
        catalog.last_tx = end.last_tx;
        Ok(())
    }

    pub(crate) fn position(&mut self) -> Result<Position, Error> {
        Ok(self.tables.0.get_mut().map_err(|_| UNAVAILABLE)?.position)
    }

    pub(crate) fn finish(self) -> TableCatalog {
        self.tables
    }
}

#[cfg(test)]
mod tests;
