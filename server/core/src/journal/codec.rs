//! Журнал v1. Отдельный файл и блокировка для работы с байтами не нужны.
use crate::{ColumnType, Error, TableColumn, Value};

mod decode;
mod encode;
#[cfg(test)]
pub(crate) use decode::decode_group;
pub(crate) use decode::{decode_create, decode_values};
pub(crate) use decode::{scan, scan_checked, Check, Scan};
pub(crate) use encode::{encode_create, encode_group, encode_values};
#[cfg(test)]
mod tests;

pub(crate) const HEADER_LEN: usize = 32;
const MAGIC: &[u8; 8] = b"AltoraWL";
pub(crate) const VERSION: u16 = 1;
const PREFIX: usize = 32;
pub(crate) const MAX_RECORD: usize = 1 << 20;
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

// Одинаковая проверка порядка для записи и восстановления. Наличие
// объекта и соответствие значений его схеме проверяет каталог.
enum Order {
    First,
    Ddl,
    Rows {
        table: u64,
        next_row: usize,
        previous: Option<usize>,
    },
}

impl Order {
    fn schema_version(&self, version: u64) -> Result<u64, Error> {
        match self {
            Self::First => Err(INVALID),
            Self::Ddl => version.checked_add(1).ok_or(OVERFLOW),
            Self::Rows { .. } => Ok(version),
        }
    }

    fn objects(&self, kind: u8, version: u64) -> Result<(u64, u64), Error> {
        match (self, kind) {
            (Self::First, CREATE) => {
                let id = version.checked_add(1).ok_or(OVERFLOW)?;
                Ok((id, id))
            }
            (Self::First, DROP | TABLE_STATE) if version > 0 => Ok((1, version)),
            (Self::Rows { table, .. }, TABLE_STATE) if *table < version => {
                Ok((*table + 1, version))
            }
            (Self::Rows { table, .. }, PUT | DELETE) => Ok((*table, *table)),
            _ => Err(INVALID),
        }
    }

    fn rows(&self) -> Result<(usize, usize), Error> {
        let Self::Rows {
            next_row, previous, ..
        } = self
        else {
            return Err(INVALID);
        };
        let first = previous.map_or(0, |n| n + 1);
        if first >= *next_row {
            return Err(INVALID);
        }
        Ok((first, next_row - 1))
    }

    fn push(&mut self, version: u64, edit: &Change) -> Result<(), Error> {
        let (kind, id) = match *edit {
            Change::Create { object_id, .. } => (CREATE, object_id),
            Change::Drop { object_id } => (DROP, object_id),
            Change::TableState { object_id, .. } => (TABLE_STATE, object_id),
            Change::Put { object_id, .. } => (PUT, object_id),
            Change::Delete { object_id, .. } => (DELETE, object_id),
        };
        let (min, max) = self.objects(kind, version)?;
        if !(min..=max).contains(&id) {
            return Err(INVALID);
        }
        match edit {
            Change::Create {
                schema,
                table,
                columns,
                ..
            } => {
                if !valid_name(schema) || !valid_name(table) || !valid_columns(columns) {
                    return Err(INVALID);
                }
                *self = Self::Ddl;
            }
            Change::Drop { .. } => *self = Self::Ddl,
            Change::TableState { next_row, .. } => {
                *self = Self::Rows {
                    table: id,
                    next_row: *next_row,
                    previous: None,
                };
            }
            Change::Put { row_no, change, .. } | Change::Delete { row_no, change, .. } => {
                let (min, max) = self.rows()?;
                if *change == 0 || !(min..=max).contains(row_no) {
                    return Err(INVALID);
                }
                if let Change::Put { values, .. } = edit {
                    let invalid_text = |v: &Value| matches!(v, Value::Text(s) if !(1..=MAX_TEXT).contains(&s.len()));
                    if !(1..=MAX_COLUMNS).contains(&values.len()) || values.iter().any(invalid_text)
                    {
                        return Err(INVALID);
                    }
                }
                if let Self::Rows { previous, .. } = self {
                    *previous = Some(*row_no);
                }
            }
        }
        Ok(())
    }
}

impl Group {
    fn validate(&self, start: Position) -> Result<u64, Error> {
        if start.lsn < HEADER_LEN as u64
            || self.tx == 0
            || self.last_tx < self.tx.max(start.last_tx)
        {
            return Err(INVALID);
        }
        let mut order = Order::First;
        for edit in &self.changes {
            order.push(start.schema_version, edit)?;
        }
        order.schema_version(start.schema_version)
    }
}

fn record_crc(bytes: &[u8]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes[..28]);
    crc.update(&bytes[PREFIX..]);
    crc.finalize()
}
