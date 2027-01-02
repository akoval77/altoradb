//! Журнал v1–v5. Работа с байтами без файлов и блокировок.
use crate::{storage::DatabaseFormat, ColumnType, Error, TableColumn, Value};

mod decode;
pub use decode::PackageImage;
mod encode;
pub(crate) use decode::{decode_create, decode_values};
#[cfg(test)]
pub(crate) use decode::{decode_group, scan};
pub(crate) use decode::{scan_checked, Check, Scan};
pub(crate) use encode::{encode_create, encode_group, encode_values};
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "typed-codec"))]
pub mod typed;

pub(crate) const HEADER_LEN: usize = 32;
const MAGIC: &[u8; 8] = b"AltoraWL";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub(crate) enum WalVersion {
    V1 = 1,
    V2 = 2,
    V3 = 3,
    V4 = 4,
    V5 = 5,
}

impl WalVersion {
    pub(crate) fn typed(self) -> bool {
        self == Self::V4 || self.functions()
    }

    pub(crate) fn rights(self) -> bool {
        self != Self::V1
    }

    pub(crate) fn packages(self) -> bool {
        matches!(self, Self::V3 | Self::V4 | Self::V5)
    }

    pub(crate) fn functions(self) -> bool {
        self == Self::V5
    }
}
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
const PRINCIPAL: u8 = 7;
const SCHEMA: u8 = 8;
const BIND_SCHEMA: u8 = 9;
const SET_PRIVILEGES: u8 = 10;
const PACKAGE: u8 = 11;
pub(crate) const PRIVILEGE_MASK: u8 = 0x1f;

const INVALID: Error = Error("INVALID_JOURNAL");
pub(crate) const TRUNCATED: Error = Error("INCOMPLETE_JOURNAL_GROUP");
const OVERFLOW: Error = Error("JOURNAL_OVERFLOW");

pub(crate) fn encode_header(wal: WalVersion, id: [u8; 16]) -> [u8; HEADER_LEN] {
    let mut bytes = [0; HEADER_LEN];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..10].copy_from_slice(&(wal as u16).to_le_bytes());
    bytes[10..12].copy_from_slice(&(HEADER_LEN as u16).to_le_bytes());
    bytes[12..28].copy_from_slice(&id);
    let crc = crc32fast::hash(&bytes[..28]);
    bytes[28..].copy_from_slice(&crc.to_le_bytes());
    bytes
}

pub(crate) fn check_header(
    bytes: &[u8],
    id: [u8; 16],
    format: DatabaseFormat,
) -> Result<WalVersion, Error> {
    if bytes.len() != HEADER_LEN
        || &bytes[..8] != MAGIC
        || bytes[10..12] != (HEADER_LEN as u16).to_le_bytes()
        || bytes[28..] != crc32fast::hash(&bytes[..28]).to_le_bytes()
    {
        return Err(Error("INVALID_JOURNAL_HEADER"));
    }
    let wal = match u16::from_le_bytes([bytes[8], bytes[9]]) {
        1 => WalVersion::V1,
        2 => WalVersion::V2,
        3 => WalVersion::V3,
        4 => WalVersion::V4,
        5 => WalVersion::V5,
        _ => return Err(Error("UNSUPPORTED_JOURNAL_FORMAT")),
    };
    if DatabaseFormat::for_wal(wal) != format {
        return Err(Error("UNSUPPORTED_JOURNAL_FORMAT"));
    }
    if bytes[12..28] != id {
        return Err(Error("JOURNAL_DATABASE_MISMATCH"));
    }
    Ok(wal)
}

/// Граница после последнего целого COMMIT. lsn — начало следующей записи.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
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

pub(crate) type Group = Batch<Value>;

#[derive(Debug, PartialEq, Eq)]
pub struct Batch<V> {
    pub tx: u64,
    pub last_tx: u64,
    pub changes: Vec<Change<V>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Change<V = Value> {
    Package(PackageImage),
    Principal {
        id: u64,
        name: String,
    },
    Schema {
        id: u64,
        name: String,
        owner_id: u64,
    },
    BindSchema {
        object_id: u64,
        schema_id: u64,
    },
    SetPrivileges {
        object_id: u64,
        principal_id: u64,
        mask: u8,
    },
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
        values: Vec<V>,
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

// Файлы работают с Value, автономный кодек — с ResultValue.
// Допустимые теги CREATE и PUT определяет версия WAL.
pub(crate) trait Cell: Sized {
    fn valid(&self) -> bool;
    fn put(buf: &mut Vec<u8>, values: &[Self], typed: bool) -> Result<(), Error>;
    fn read(
        reader: &mut decode::Reader<'_>,
        columns: Option<&[TableColumn]>,
    ) -> Result<Vec<Self>, Error>;
}

impl Cell for Value {
    fn valid(&self) -> bool {
        match self {
            Value::Text(s) => (1..=MAX_TEXT).contains(&s.len()),
            _ => true,
        }
    }
    fn put(buf: &mut Vec<u8>, values: &[Self], typed: bool) -> Result<(), Error> {
        encode_values(buf, values, typed)
    }
    fn read(
        reader: &mut decode::Reader<'_>,
        columns: Option<&[TableColumn]>,
    ) -> Result<Vec<Self>, Error> {
        reader.values(columns)
    }
}

fn valid_columns(columns: &[TableColumn], typed: bool) -> bool {
    (1..=MAX_COLUMNS).contains(&columns.len())
        && columns.iter().filter(|c| c.primary_key).count() <= 1
        && columns.iter().enumerate().all(|(i, c)| {
            valid_name(&c.name)
                && !columns[..i].iter().any(|prev| c.name == prev.name)
                && !(c.nullable && c.primary_key)
                && ((typed && c.column_type.is_exact() && !c.primary_key)
                    || matches!(
                        c.column_type,
                        ColumnType::Number | ColumnType::Varchar2(1..=MAX_TEXT)
                    ))
        })
}

// Одинаковая проверка порядка для записи и восстановления. Наличие
// объекта и соответствие значений его схеме проверяет каталог.
enum Order {
    First(WalVersion),
    NeedSchema {
        id: u64,
        name: String,
    },
    NeedBinding(u64),
    Metadata,
    Package,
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
            Self::First(_) | Self::NeedSchema { .. } | Self::NeedBinding(_) => Err(INVALID),
            Self::Ddl => version.checked_add(1).ok_or(OVERFLOW),
            Self::Rows { .. } | Self::Metadata | Self::Package => Ok(version),
        }
    }

    fn objects(&self, kind: u8, version: u64) -> Result<(u64, u64), Error> {
        match (self, kind) {
            (Self::First(wal), PRINCIPAL | SCHEMA) if wal.rights() => Ok((1, u64::MAX)),
            (Self::NeedSchema { .. }, SCHEMA) => Ok((1, u64::MAX)),
            (Self::First(wal), SET_PRIVILEGES) if wal.rights() && version > 0 => Ok((1, version)),
            (Self::NeedBinding(id), BIND_SCHEMA) => Ok((*id, *id)),
            (Self::First(wal), PACKAGE) if wal.packages() => Ok((1, u64::MAX)),
            (Self::First(_), CREATE) => {
                let id = version.checked_add(1).ok_or(OVERFLOW)?;
                Ok((id, id))
            }
            (Self::First(_), DROP | TABLE_STATE) if version > 0 => Ok((1, version)),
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

    fn push<V: Cell>(&mut self, version: u64, edit: &Change<V>) -> Result<(), Error> {
        let (kind, id) = match *edit {
            Change::Package(ref image) => (PACKAGE, image.schema_id),
            Change::Principal { id, .. } => (PRINCIPAL, id),
            Change::Schema { id, .. } => (SCHEMA, id),
            Change::BindSchema { object_id, .. } => (BIND_SCHEMA, object_id),
            Change::SetPrivileges { object_id, .. } => (SET_PRIVILEGES, object_id),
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
            Change::Package(_) => *self = Self::Package,
            Change::Principal { name, .. } => {
                if !valid_name(name) {
                    return Err(INVALID);
                }
                *self = Self::NeedSchema {
                    id,
                    name: name.clone(),
                };
            }
            Change::Schema { name, owner_id, .. } => {
                if !valid_name(name) || *owner_id == 0 {
                    return Err(INVALID);
                }
                if let Self::NeedSchema { id, name: expected } = self {
                    if id != owner_id || expected != name {
                        return Err(INVALID);
                    }
                }
                *self = Self::Metadata;
            }
            Change::BindSchema { schema_id, .. } => {
                if *schema_id == 0 {
                    return Err(INVALID);
                }
                *self = Self::Ddl;
            }
            Change::SetPrivileges {
                principal_id, mask, ..
            } => {
                if *principal_id == 0 || mask & !PRIVILEGE_MASK != 0 {
                    return Err(INVALID);
                }
                *self = Self::Metadata;
            }
            Change::Create {
                schema,
                table,
                columns,
                ..
            } => {
                let Self::First(wal) = self else {
                    return Err(INVALID);
                };
                if !valid_name(schema) || !valid_name(table) || !valid_columns(columns, wal.typed())
                {
                    return Err(INVALID);
                }
                *self = if wal.rights() {
                    Self::NeedBinding(id)
                } else {
                    Self::Ddl
                };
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
                    if !(1..=MAX_COLUMNS).contains(&values.len()) || !values.iter().all(Cell::valid)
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

impl<V> Batch<V> {
    fn validate(&self, wal: WalVersion, start: Position) -> Result<u64, Error>
    where
        V: Cell,
    {
        if start.lsn < HEADER_LEN as u64
            || self.tx == 0
            || self.last_tx < self.tx.max(start.last_tx)
        {
            return Err(INVALID);
        }
        let mut order = Order::First(wal);
        for edit in &self.changes {
            order.push(start.schema_version, edit)?;
        }
        if matches!(order, Order::Package) && (self.tx <= start.last_tx || self.tx != self.last_tx)
        {
            return Err(INVALID);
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
