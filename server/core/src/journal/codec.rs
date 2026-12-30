//! Журнал v1. Отдельный файл и блокировка для работы с байтами не нужны.
use crate::{ColumnType, Error, TableColumn, Value};

#[cfg(test)]
mod decode;
mod encode;
#[cfg(test)]
pub(crate) use decode::decode_group;
pub(crate) use encode::encode_group;
#[cfg(test)]
mod tests;

pub(crate) const HEADER_LEN: usize = 32;
const MAGIC: &[u8; 8] = b"AltoraWL";
const VERSION: u16 = 1;
const PREFIX: usize = 32;
const MAX_RECORD: usize = 1 << 20;
const COMMIT_LEN: usize = PREFIX + 44;
const MAX_COLUMNS: usize = 32;
const MAX_NAME: usize = 30;
const MAX_TEXT: usize = 4000;

const CREATE: u8 = 1;
const DROP: u8 = 2;
const TABLE_STATE: u8 = 3;
const PUT: u8 = 4;
const DELETE: u8 = 5;
const COMMIT: u8 = 6;

const INVALID: Error = Error("INVALID_JOURNAL");
#[cfg(test)]
const TRUNCATED: Error = Error("INCOMPLETE_JOURNAL_GROUP");
const OVERFLOW: Error = Error("JOURNAL_OVERFLOW");

pub(crate) fn encode_header(id: [u8; 16]) -> [u8; HEADER_LEN] {
    let mut bytes = [0; HEADER_LEN];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
    bytes[10..12].copy_from_slice(&(HEADER_LEN as u16).to_le_bytes());
    bytes[12..28].copy_from_slice(&id);
    let crc = crc32fast::hash(&bytes[..28]);
    bytes[28..].copy_from_slice(&crc.to_le_bytes());
    bytes
}

pub(crate) fn check_header(bytes: &[u8], id: [u8; 16]) -> Result<(), Error> {
    if bytes.len() != HEADER_LEN
        || &bytes[..8] != MAGIC
        || bytes[10..12] != (HEADER_LEN as u16).to_le_bytes()
        || bytes[28..] != crc32fast::hash(&bytes[..28]).to_le_bytes()
    {
        return Err(Error("INVALID_JOURNAL_HEADER"));
    }
    if bytes[8..10] != VERSION.to_le_bytes() {
        return Err(Error("UNSUPPORTED_JOURNAL_FORMAT"));
    }
    if bytes[12..28] != id {
        return Err(Error("JOURNAL_DATABASE_MISMATCH"));
    }
    Ok(())
}

/// Граница после последнего целого COMMIT. lsn — начало следующей записи.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Position {
    pub lsn: u64,
    pub seq: u64,
    pub last_tx: u64,
    pub schema_version: u64,
}

impl Default for Position {
    fn default() -> Self {
        Self::START
    }
}

impl Position {
    pub const START: Self = Self {
        lsn: HEADER_LEN as u64,
        seq: 0,
        last_tx: 0,
        schema_version: 0,
    };
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub tx: u64,
    pub last_tx: u64,
    pub changes: Vec<Change>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Create {
        object_id: u64,
        schema: String,
        table: String,
        columns: Vec<TableColumn>,
    },
    Drop {
        object_id: u64,
    },
    TableState {
        object_id: u64,
        next_row: usize,
    },
    Put {
        object_id: u64,
        row_no: usize,
        change: u64,
        values: Vec<Value>,
    },
    Delete {
        object_id: u64,
        row_no: usize,
        change: u64,
    },
}

fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'$'))
}

fn valid_columns(columns: &[TableColumn]) -> bool {
    (1..=MAX_COLUMNS).contains(&columns.len())
        && columns.iter().filter(|c| c.primary_key).count() <= 1
        && columns.iter().enumerate().all(|(i, c)| {
            valid_name(&c.name)
                && !columns[..i].iter().any(|prev| c.name == prev.name)
                && !(c.nullable && c.primary_key)
                && matches!(
                    c.column_type,
                    ColumnType::Number | ColumnType::Varchar2(1..=MAX_TEXT)
                )
        })
}

// Один DDL либо отсортированные таблицы с итоговыми версиями строк.
// Наличие объекта и соответствие значений его схеме проверяет каталог.
impl Group {
    fn validate(&self, start: Position) -> Result<u64, Error> {
        if start.lsn < HEADER_LEN as u64
            || self.tx == 0
            || self.last_tx < self.tx.max(start.last_tx)
        {
            return Err(INVALID);
        }
        let version = start.schema_version;
        match self.changes.as_slice() {
            [Change::Create {
                object_id,
                schema,
                table,
                columns,
            }] => {
                let next = version.checked_add(1).ok_or(OVERFLOW)?;
                if *object_id != next
                    || !valid_name(schema)
                    || !valid_name(table)
                    || !valid_columns(columns)
                {
                    return Err(INVALID);
                }
                Ok(next)
            }
            [Change::Drop { object_id }] if (1..=version).contains(object_id) => {
                version.checked_add(1).ok_or(OVERFLOW)
            }
            [Change::TableState { .. }, ..] => {
                self.validate_rows(version)?;
                Ok(version)
            }
            _ => Err(INVALID),
        }
    }

    fn validate_rows(&self, version: u64) -> Result<(), Error> {
        let (mut table, mut limit, mut previous) = (0, 0, None);
        for edit in &self.changes {
            match *edit {
                Change::TableState {
                    object_id,
                    next_row,
                } if table < object_id && object_id <= version => {
                    table = object_id;
                    limit = next_row;
                    previous = None;
                }
                Change::Put {
                    object_id,
                    row_no,
                    change,
                    ..
                }
                | Change::Delete {
                    object_id,
                    row_no,
                    change,
                } => {
                    if object_id != table
                        || change == 0
                        || row_no >= limit
                        || previous.is_some_and(|n| n >= row_no)
                    {
                        return Err(INVALID);
                    }
                    if let Change::Put { values, .. } = edit {
                        let invalid_text = |v: &Value| matches!(v, Value::Text(s) if !(1..=MAX_TEXT).contains(&s.len()));
                        if !(1..=MAX_COLUMNS).contains(&values.len())
                            || values.iter().any(invalid_text)
                        {
                            return Err(INVALID);
                        }
                    }
                    previous = Some(row_no);
                }
                _ => return Err(INVALID),
            }
        }
        Ok(())
    }
}

fn record_crc(bytes: &[u8]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes[..28]);
    crc.update(&bytes[PREFIX..]);
    crc.finalize()
}
