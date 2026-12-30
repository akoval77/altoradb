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
    // Парные записи идут подряд. Проверяем обе до изменения идентичностей.
    principal: Option<(u64, String)>,
    binding: Option<(u64, u64)>,
}

fn verify(ok: bool) -> Result<(), Error> {
    ok.then_some(()).ok_or(INVALID)
}

impl Replay {
    pub(crate) fn new(tables: TableCatalog) -> Self {
        Self {
            tables,
            objects: HashMap::new(),
            principal: None,
            binding: None,
        }
    }

    // Кодек на каждом проходе уже проверил структуру, границы и порядок
    // секций и строк. Здесь сверяем каждую запись с состоянием базы.
    pub(crate) fn validate(&mut self, check: Check<'_>) -> Result<Option<Arc<Table>>, Error> {
        let catalog = self.tables.0.get_mut().map_err(|_| UNAVAILABLE)?;
        let change = match check {
            Check::Complete(change) => change,
            Check::PackageSchema(bytes) => {
                verify(catalog.identities.possible_schema(bytes))?;
                return Ok(None);
            }
            Check::PackagePrefix(image, header) => {
                match catalog.recover_package(&image, Some(header)) {
                    Ok(_) | Err(crate::journal::codec::TRUNCATED) => return Ok(None),
                    Err(e) => return Err(e),
                }
            }
            Check::PrincipalId(bytes) => {
                verify(
                    catalog
                        .identities
                        .next_principal()?
                        .to_le_bytes()
                        .starts_with(bytes),
                )?;
                return Ok(None);
            }
            Check::SchemaId(bytes) => {
                verify(
                    catalog
                        .identities
                        .next_schema()?
                        .to_le_bytes()
                        .starts_with(bytes),
                )?;
                return Ok(None);
            }
            Check::SchemaOwner(name, bytes) => {
                verify(catalog.identities.available(name) && ddl::identifier(name).is_ok())?;
                if self.principal.is_none() {
                    verify(catalog.identities.possible_principal(bytes, None))?;
                }
                return Ok(None);
            }
            Check::Binding(bytes) => {
                verify(
                    self.binding
                        .ok_or(INVALID)?
                        .1
                        .to_le_bytes()
                        .starts_with(bytes),
                )?;
                return Ok(None);
            }
            Check::Recipient(id, bytes) => {
                let table = self.objects.get(&id).ok_or(INVALID)?;
                let owner = catalog
                    .identities
                    .owner(&table.schema)
                    .map_err(|_| INVALID)?;
                verify(catalog.identities.possible_principal(bytes, Some(owner)))?;
                return Ok(None);
            }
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
            Check::ObjectPrefix { bytes, ids, grant } => {
                // Удалённые номера попадают в диапазон версий. Проверяем
                // все возможные старшие байты, не дополняя префикс нулями.
                verify(
                    self.objects
                        .keys()
                        .any(|id| ids.contains(id) && id.to_le_bytes().starts_with(bytes)),
                )?;
                if grant {
                    verify(catalog.identities.has_grantee())?;
                }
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
            Change::Package(image) => {
                if !matches!(pass, Pass::Remove) {
                    let (key, definition) = catalog.recover_package(&image, None)?;
                    if let Pass::Install { seq, .. } = pass {
                        verify(catalog.position.seq.checked_add(1) == Some(seq))?;
                        catalog.packages.insert(key, definition);
                    }
                }
            }
            Change::Principal { id, name } => {
                verify(
                    id == catalog.identities.next_principal()?
                        && catalog.identities.available(&name)
                        && ddl::identifier(&name).is_ok(),
                )?;
                self.principal = Some((id, name));
            }
            Change::Schema { id, name, owner_id } => {
                verify(
                    id == catalog.identities.next_schema()?
                        && catalog.identities.available(&name)
                        && ddl::identifier(&name).is_ok(),
                )?;
                let principal = self.principal.take();
                if let Some((user, expected)) = &principal {
                    verify(*user == owner_id && *expected == name)?;
                } else {
                    catalog
                        .identities
                        .by_number(owner_id)
                        .map_err(|_| INVALID)?;
                }
                if matches!(pass, Pass::Install { .. }) {
                    catalog
                        .identities
                        .restore_schema(name, id, owner_id, principal.is_some())?;
                }
            }
            Change::BindSchema {
                object_id,
                schema_id,
            } => {
                verify(self.binding.take() == Some((object_id, schema_id)))?;
            }
            Change::SetPrivileges {
                object_id,
                principal_id,
                mask,
            } => {
                let table = self.objects.get(&object_id).ok_or(INVALID)?;
                let principal = catalog
                    .identities
                    .by_number(principal_id)
                    .map_err(|_| INVALID)?;
                verify(
                    catalog
                        .identities
                        .owner(&table.schema)
                        .map_err(|_| INVALID)?
                        != principal
                        && mask & !crate::journal::codec::PRIVILEGE_MASK == 0
                        && catalog.privileges.mask(table, principal) != mask,
                )?;
                if matches!(pass, Pass::Install { .. }) {
                    let invalidations = catalog.privilege_invalidations(table, principal, mask)?;
                    catalog.privileges.restore(table, principal, mask);
                    catalog.install_invalidations(invalidations);
                }
            }
            Change::Create {
                object_id,
                schema,
                table,
                columns,
            } => {
                let name = (schema, table);
                let schema = catalog.identities.schema(&name.0).map_err(|_| INVALID)?;
                self.binding = Some((object_id, schema.number()));
                if catalog.tables.contains_key(&name)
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
                    let invalidations = catalog.invalidations(object_id, None)?;
                    catalog.remove_table(&(table.schema.clone(), table.name.clone()), table);
                    catalog.install_invalidations(invalidations);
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
        self.binding = None;
        catalog.position = end;
        catalog.last_tx = end.last_tx;
        Ok(())
    }

    pub(crate) fn position(&mut self) -> Result<Position, Error> {
        Ok(self.tables.0.get_mut().map_err(|_| UNAVAILABLE)?.position)
    }

    pub(crate) fn tables(&self) -> &TableCatalog {
        &self.tables
    }

    pub(crate) fn finish(self) -> TableCatalog {
        self.tables
    }
}

#[cfg(test)]
mod tests;
