use super::*;
use std::io::Write;

fn name(buf: &mut Vec<u8>, s: &str) {
    buf.push(s.len() as u8);
    buf.extend_from_slice(s.as_bytes());
}

fn number(buf: &mut Vec<u8>, n: usize) -> Result<(), Error> {
    buf.extend_from_slice(&u64::try_from(n).map_err(|_| OVERFLOW)?.to_le_bytes());
    Ok(())
}

pub(crate) fn encode_create(
    buf: &mut Vec<u8>,
    object_id: u64,
    schema: &str,
    table: &str,
    columns: &[TableColumn],
    typed: bool,
) -> Result<(), Error> {
    buf.extend_from_slice(&object_id.to_le_bytes());
    name(buf, schema);
    name(buf, table);
    buf.push(columns.len() as u8);
    for c in columns {
        name(buf, &c.name);
        let (tag, width) = match c.column_type {
            ColumnType::Decimal(ty) if typed => {
                (3, u16::from_le_bytes([ty.precision(), ty.scale()]))
            }
            ColumnType::Date if typed => (4, 0),
            ColumnType::Decimal(_) | ColumnType::Date => return Err(INVALID),
            ColumnType::Number => (1, 0),
            ColumnType::Varchar2(n) => (2, n as u16),
        };
        buf.push(tag);
        buf.push(u8::from(c.nullable) | (u8::from(c.primary_key) << 1));
        buf.extend_from_slice(&width.to_le_bytes());
    }
    Ok(())
}

pub(super) fn decimal(buf: &mut Vec<u8>, n: i128) {
    buf.push(3);
    buf.extend_from_slice(&n.to_le_bytes());
}

pub(super) fn date(buf: &mut Vec<u8>, d: crate::Date) {
    buf.push(4);
    buf.extend_from_slice(&d.year().to_le_bytes());
    buf.extend_from_slice(&[d.month(), d.day(), d.hour(), d.minute(), d.second()]);
}

pub(crate) fn encode_values(buf: &mut Vec<u8>, values: &[Value], typed: bool) -> Result<(), Error> {
    buf.push(values.len() as u8);
    for v in values {
        match v {
            Value::Decimal(n) if typed => decimal(buf, n.into()),
            Value::Date(d) if typed => date(buf, *d),
            Value::Decimal(_) | Value::Date(_) => return Err(INVALID),
            Value::Null => buf.push(0),
            Value::Number(n) => {
                buf.push(1);
                buf.extend_from_slice(&n.to_le_bytes());
            }
            Value::Text(s) => {
                buf.push(2);
                buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
                buf.extend_from_slice(s.as_bytes());
            }
        }
    }
    Ok(())
}

// После Group::validate длины имён, текста, списков и ширины помещаются
// в соответствующие поля. Буфер переиспользуется для всех записей.
fn body<V: Cell>(buf: &mut Vec<u8>, edit: &Change<V>, typed: bool) -> Result<u8, Error> {
    buf.clear();
    buf.resize(PREFIX, 0);
    let kind = match edit {
        Change::Package(image) => {
            buf.extend_from_slice(image.bytes());
            PACKAGE
        }
        Change::Principal { id, name: user } => {
            buf.extend_from_slice(&id.to_le_bytes());
            name(buf, user);
            PRINCIPAL
        }
        Change::Schema {
            id,
            name: schema,
            owner_id,
        } => {
            buf.extend_from_slice(&id.to_le_bytes());
            name(buf, schema);
            buf.extend_from_slice(&owner_id.to_le_bytes());
            SCHEMA
        }
        Change::BindSchema {
            object_id,
            schema_id,
        } => {
            buf.extend_from_slice(&object_id.to_le_bytes());
            buf.extend_from_slice(&schema_id.to_le_bytes());
            BIND_SCHEMA
        }
        Change::SetPrivileges {
            object_id,
            principal_id,
            mask,
        } => {
            buf.extend_from_slice(&object_id.to_le_bytes());
            buf.extend_from_slice(&principal_id.to_le_bytes());
            buf.push(*mask);
            SET_PRIVILEGES
        }
        Change::Create {
            object_id,
            schema,
            table,
            columns,
        } => {
            encode_create(buf, *object_id, schema, table, columns, typed)?;
            CREATE
        }
        Change::Drop { object_id } => {
            buf.extend_from_slice(&object_id.to_le_bytes());
            DROP
        }
        Change::TableState {
            object_id,
            next_row,
        } => {
            buf.extend_from_slice(&object_id.to_le_bytes());
            number(buf, *next_row)?;
            TABLE_STATE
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
            buf.extend_from_slice(&object_id.to_le_bytes());
            number(buf, *row_no)?;
            buf.extend_from_slice(&change.to_le_bytes());
            if let Change::Put { values, .. } = edit {
                V::put(buf, values, typed)?;
                PUT
            } else {
                DELETE
            }
        }
    };
    Ok(kind)
}

fn emit(out: &mut impl Write, buf: &mut [u8], lsn: u64, tx: u64, kind: u8) -> Result<(), Error> {
    let len = buf.len() as u32;
    buf[..4].copy_from_slice(&len.to_le_bytes());
    buf[4..8].copy_from_slice(&(!len).to_le_bytes());
    buf[8..16].copy_from_slice(&lsn.to_le_bytes());
    buf[16..24].copy_from_slice(&tx.to_le_bytes());
    buf[24] = kind;
    let crc = record_crc(buf);
    buf[28..32].copy_from_slice(&crc.to_le_bytes());
    out.write_all(buf)
        .map_err(|_| Error("JOURNAL_WRITE_FAILED"))
}

impl Group {
    /// Проверяет размеры и счётчики без записи и вычисления CRC.
    pub(crate) fn end(&self, wal: WalVersion, start: Position) -> Result<Position, Error> {
        self.measure(wal, start, &mut Vec::with_capacity(COMMIT_LEN))
    }
}
impl<V> Batch<V> {
    fn measure(
        &self,
        wal: WalVersion,
        start: Position,
        buf: &mut Vec<u8>,
    ) -> Result<Position, Error>
    where
        V: Cell,
    {
        let schema_version = self.validate(wal, start)?;
        let seq = start.seq.checked_add(1).ok_or(OVERFLOW)?;
        u64::try_from(self.changes.len()).map_err(|_| OVERFLOW)?;
        let mut end = start.lsn;
        for edit in &self.changes {
            body(buf, edit, wal.typed())?;
            if buf.len() > MAX_RECORD {
                return Err(OVERFLOW);
            }
            end = end.checked_add(buf.len() as u64).ok_or(OVERFLOW)?;
        }
        end = end.checked_add(COMMIT_LEN as u64).ok_or(OVERFLOW)?;

        Ok(Position {
            lsn: end,
            seq,
            last_tx: self.last_tx,
            schema_version,
        })
    }
}

/// До первого write_all проверяем всю группу, включая место под COMMIT.
/// Синхронизация и публикация принадлежат вызывающему коду.
pub(crate) fn encode_group(
    wal: WalVersion,
    start: Position,
    group: &Group,
    out: &mut impl Write,
) -> Result<Position, Error> {
    encode_batch(wal, start, group, out)
}

pub(super) fn encode_batch<V: Cell>(
    wal: WalVersion,
    start: Position,
    group: &Batch<V>,
    out: &mut impl Write,
) -> Result<Position, Error> {
    let mut buf = Vec::with_capacity(COMMIT_LEN);
    let end = group.measure(wal, start, &mut buf)?;
    let count = group.changes.len() as u64;
    let mut lsn = start.lsn;
    let mut crc = crc32fast::Hasher::new();
    for edit in &group.changes {
        let kind = body(&mut buf, edit, wal.typed())?;
        emit(out, &mut buf, lsn, group.tx, kind)?;
        crc.update(&buf);
        lsn += buf.len() as u64;
    }
    buf.clear();
    buf.resize(PREFIX, 0);
    for n in [end.seq, start.lsn, count, end.last_tx, end.schema_version] {
        buf.extend_from_slice(&n.to_le_bytes());
    }
    buf.extend_from_slice(&crc.finalize().to_le_bytes());
    emit(out, &mut buf, lsn, group.tx, COMMIT)?;
    Ok(end)
}
