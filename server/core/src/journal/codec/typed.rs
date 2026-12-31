//! Изолированный кодек БД v3, WAL и контрольной точки v4.
//! Вызовы работают с байтами. Ни открытие файлов, ни восстановление
//! транзакций, ни публикация состояния каталога сюда не входят.
use super::{decode, encode::encode_batch, HEADER_LEN, INVALID, OVERFLOW};
use crate::{ColumnType, Error, ResultValue as V, TableColumn};
use std::collections::BTreeMap;

pub use super::{PackageImage, Position};
pub use crate::table_catalog::snapshot::Rights;
pub type Group = super::Batch<V>;
pub type Change = super::Change<V>;

mod checkpoint;
pub use checkpoint::{Row, Snapshot, Table};
#[cfg(test)]
mod tests;

const CHECKPOINT: Error = crate::checkpoint::INVALID;
const DATABASE: &[u8; 8] = b"AltoraDB";
const WAL: u16 = 4;

pub fn headers(id: [u8; 16]) -> ([u8; HEADER_LEN], [u8; HEADER_LEN]) {
    fn header(magic: &[u8; 8], version: u16, id: [u8; 16]) -> [u8; HEADER_LEN] {
        let mut bytes = [0; HEADER_LEN];
        bytes[..8].copy_from_slice(magic);
        bytes[8..10].copy_from_slice(&version.to_le_bytes());
        bytes[10..12].copy_from_slice(&(HEADER_LEN as u16).to_le_bytes());
        bytes[12..28].copy_from_slice(&id);
        let crc = crc32fast::hash(&bytes[..28]);
        bytes[28..].copy_from_slice(&crc.to_le_bytes());
        bytes
    }
    (header(DATABASE, 3, id), header(super::MAGIC, WAL, id))
}

fn check_header(bytes: &[u8], magic: &[u8; 8], invalid: Error) -> Result<(u16, [u8; 16]), Error> {
    if bytes.len() != HEADER_LEN
        || &bytes[..8] != magic
        || bytes[10..12] != (HEADER_LEN as u16).to_le_bytes()
        || bytes[28..] != crc32fast::hash(&bytes[..28]).to_le_bytes()
    {
        return Err(invalid);
    }
    Ok((
        u16::from_le_bytes([bytes[8], bytes[9]]),
        bytes[12..28].try_into().unwrap(),
    ))
}

impl PackageImage {
    /// Содержимое PACKAGE, без префикса WAL и длины снимка.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        Self::read(bytes, bytes.len())
    }
}

struct Definition {
    schema: String,
    name: String,
    columns: Vec<TableColumn>,
    schema_id: u64,
    next: usize,
}

/// Проверенный префикс WAL. Схема нужна для проверки PUT, включая
/// коэффициенты и NULL, до передачи группы будущему восстановлению.
pub struct Journal {
    id: [u8; 16],
    position: Position,
    crc: crc32fast::Hasher,
    tables: BTreeMap<u64, Definition>,
}

impl Journal {
    /// Оба аргумента содержат ровно по одному заголовку.
    pub fn open(db: &[u8], wal: &[u8]) -> Result<Self, Error> {
        let (version, id) = check_header(db, DATABASE, Error("INVALID_DATABASE_HEADER"))?;
        if version != 3 {
            return Err(Error("UNSUPPORTED_DATABASE_FORMAT"));
        }
        let (version, wal_id) = check_header(wal, super::MAGIC, Error("INVALID_JOURNAL_HEADER"))?;
        if version != WAL {
            return Err(Error("UNSUPPORTED_JOURNAL_FORMAT"));
        }
        if id != wal_id {
            return Err(Error("JOURNAL_DATABASE_MISMATCH"));
        }
        Ok(Self {
            id,
            position: Position::START,
            crc: crc32fast::Hasher::new(),
            tables: BTreeMap::new(),
        })
    }

    pub fn position(&self) -> Position {
        self.position
    }

    pub(super) fn columns(&self, id: u64) -> Result<&[TableColumn], Error> {
        Ok(&self.tables.get(&id).ok_or(INVALID)?.columns)
    }

    /// Группа возвращается целиком. При отказе позиция и определения прежние.
    pub fn encode_group(&mut self, group: &Group) -> Result<Vec<u8>, Error> {
        self.check(group)?;
        let mut bytes = Vec::new();
        // Состав и порядок записей те же, что в v3. Кодек полей
        // определяется типом Group, номер в заголовке WAL всегда 4.
        let end = encode_batch(super::WalVersion::V3, self.position, group, &mut bytes)?;
        self.advance(group, end, &bytes);
        Ok(bytes)
    }

    /// Прочитать одну полную группу с текущей позиции. Следующую группу
    /// можно найти по разности lsn. Хвост не изменяется и не отбрасывается.
    pub fn decode_group(&mut self, input: &[u8]) -> Result<Group, Error> {
        let (group, end) = decode::read_group(self, input)?;
        let used = usize::try_from(end.lsn - self.position.lsn).map_err(|_| OVERFLOW)?;
        self.check(&group)?;
        self.advance(&group, end, &input[..used]);
        Ok(group)
    }

    fn check(&self, group: &Group) -> Result<(), Error> {
        for edit in &group.changes {
            match edit {
                Change::TableState {
                    object_id,
                    next_row,
                } => {
                    if self
                        .tables
                        .get(object_id)
                        .is_none_or(|t| *next_row < t.next)
                    {
                        return Err(INVALID);
                    }
                }
                Change::Drop { object_id } | Change::SetPrivileges { object_id, .. } => {
                    self.columns(*object_id)?;
                }
                Change::Put {
                    object_id, values, ..
                } => check_values(self.columns(*object_id)?, values)?,
                _ => {}
            }
        }
        Ok(())
    }

    // Только после проверки всей группы, включая замыкающий COMMIT.
    fn advance(&mut self, group: &Group, end: Position, bytes: &[u8]) {
        if let [Change::Create {
            object_id,
            schema,
            table,
            columns,
        }, Change::BindSchema { schema_id, .. }] = group.changes.as_slice()
        {
            self.tables.insert(
                *object_id,
                Definition {
                    schema: schema.clone(),
                    name: table.clone(),
                    columns: columns.clone(),
                    schema_id: *schema_id,
                    next: 0,
                },
            );
        }
        for edit in &group.changes {
            match edit {
                Change::TableState {
                    object_id,
                    next_row,
                } => self.tables.get_mut(object_id).unwrap().next = *next_row,
                Change::Drop { object_id } => {
                    self.tables.remove(object_id);
                }
                _ => {}
            }
        }
        self.position = end;
        self.crc.update(bytes);
    }
}

fn check_values(columns: &[TableColumn], values: &[V]) -> Result<(), Error> {
    if columns.len() != values.len() {
        return Err(INVALID);
    }
    for (c, v) in columns.iter().zip(values) {
        match (c.column_type, v) {
            (_, V::Null) if c.nullable => {}
            (ColumnType::Number, V::Number(_)) | (ColumnType::Date, V::Date(_)) => {}
            (ColumnType::Varchar2(n), V::Text(s)) if (1..=n).contains(&s.len()) => {}
            (ColumnType::Decimal(ty), V::Decimal(n)) => {
                ty.coefficient(*n).map_err(|_| INVALID)?;
            }
            _ => return Err(INVALID),
        }
    }
    Ok(())
}
