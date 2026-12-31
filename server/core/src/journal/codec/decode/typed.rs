//! Чтение полной группы v4 без вызова обработчика непроверенных записей.
use super::*;
use crate::journal::codec::typed::{Group, Journal};
use crate::{Date, ResultValue as V};

impl Cell for V {
    const TYPED: bool = true;

    fn valid(&self) -> bool {
        !matches!(self, V::Text(s) if !(1..=MAX_TEXT).contains(&s.len()))
    }

    fn put(buf: &mut Vec<u8>, values: &[Self]) -> Result<(), Error> {
        buf.push(values.len() as u8);
        for value in values {
            match value {
                V::Null => buf.push(0),
                V::Number(n) => {
                    buf.push(1);
                    buf.extend_from_slice(&n.to_le_bytes());
                }
                V::Text(s) => {
                    buf.push(2);
                    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    buf.extend_from_slice(s.as_bytes());
                }
                V::Decimal(n) => {
                    buf.push(3);
                    buf.extend_from_slice(&n.to_le_bytes());
                }
                V::Date(d) => {
                    buf.push(4);
                    buf.extend_from_slice(&d.year().to_le_bytes());
                    buf.extend_from_slice(&[d.month(), d.day(), d.hour(), d.minute(), d.second()]);
                }
            }
        }
        Ok(())
    }

    fn read(r: &mut Reader<'_>, columns: Option<&[TableColumn]>) -> Result<Vec<Self>, Error> {
        let columns = columns.ok_or(INVALID)?;
        if usize::from(r.byte()?) != columns.len() {
            return Err(INVALID);
        }
        let mut values = Vec::with_capacity(columns.len());
        for column in columns {
            values.push(match (r.byte()?, column.column_type) {
                (0, _) if column.nullable => V::Null,
                (1, ColumnType::Number) => V::Number(i64::from_le_bytes(r.fixed()?)),
                (2, ColumnType::Varchar2(width)) => {
                    let n = r.u32()? as usize;
                    V::Text(r.text(n, width)?)
                }
                (3, ColumnType::Decimal(ty)) => {
                    let n = i128::from_le_bytes(r.fixed()?);
                    ty.coefficient(n).map_err(|_| INVALID)?;
                    V::Decimal(n)
                }
                (4, ColumnType::Date) => {
                    let year = u16::from_le_bytes(r.fixed()?);
                    let [m, d, h, min, s] = r.fixed()?;
                    V::Date(Date::new(year, m, d, h, min, s).map_err(|_| INVALID)?)
                }
                _ => return Err(INVALID),
            })
        }
        Ok(values)
    }
}

impl Reader<'_> {
    pub(in crate::journal::codec) fn typed_values(
        data: &[u8],
        columns: &[TableColumn],
    ) -> Result<Vec<V>, Error> {
        let mut r = Reader {
            data,
            left: data.len(),
        };
        let values = V::read(&mut r, Some(columns))?;
        if r.left != 0 {
            return Err(INVALID);
        }
        Ok(values)
    }
}

pub(in crate::journal::codec) fn read_group(
    journal: &Journal,
    mut bytes: &[u8],
) -> Result<(Group, Position), Error> {
    let start = journal.position();
    let mut lsn = start.lsn;
    let mut order = Order::First(WalVersion::V3);
    let mut changes = Vec::new();
    let mut tx = None;
    let mut crc = crc32fast::Hasher::new();
    let mut columns = None;
    loop {
        let header = bytes.get(..PREFIX).ok_or(TRUNCATED)?;
        let rec = prefix(header, lsn, tx, &order, start.schema_version, None)?;
        let (record, rest) = bytes.split_at_checked(rec.len).ok_or(TRUNCATED)?;
        if record_crc(record) != rec.crc {
            return Err(INVALID);
        }
        let data = &record[PREFIX..];
        let body = Reader {
            data,
            left: data.len(),
        };
        if rec.kind == COMMIT {
            let package = matches!(order, Order::Package);
            let expected = Position {
                lsn: rec.end,
                seq: start.seq.checked_add(1).ok_or(OVERFLOW)?,
                last_tx: start.last_tx.max(rec.tx),
                schema_version: order.schema_version(start.schema_version)?,
            };
            let end = body.commit(
                start,
                changes.len() as u64,
                expected,
                crc.finalize(),
                package,
            )?;
            return Ok((
                Group {
                    tx: rec.tx,
                    last_tx: end.last_tx,
                    changes,
                },
                end,
            ));
        }
        if rec.kind == PACKAGE && rec.tx <= start.last_tx {
            return Err(INVALID);
        }
        let change = body.change::<V>(rec.kind, columns, |_| Ok(()))?;
        order.push(start.schema_version, &change)?;
        if let Change::TableState { object_id, .. } = change {
            columns = Some(journal.columns(object_id)?);
        }
        changes.push(change);
        crc.update(record);
        tx = Some(rec.tx);
        lsn = rec.end;
        bytes = rest;
    }
}
