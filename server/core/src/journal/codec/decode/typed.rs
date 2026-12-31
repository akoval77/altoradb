//! Чтение полной группы v4 без вызова обработчика непроверенных записей.
use super::*;
use crate::journal::codec::typed::{Group, Journal};
use crate::ResultValue as V;

impl Cell for V {
    fn valid(&self) -> bool {
        !matches!(self, V::Text(s) if !(1..=MAX_TEXT).contains(&s.len()))
    }

    fn put(buf: &mut Vec<u8>, values: &[Self], typed: bool) -> Result<(), Error> {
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
                V::Decimal(n) if typed => encode::decimal(buf, *n),
                V::Date(d) if typed => encode::date(buf, *d),
                _ => return Err(INVALID),
            }
        }
        Ok(())
    }

    fn read(r: &mut Reader<'_>, columns: Option<&[TableColumn]>) -> Result<Vec<Self>, Error> {
        Ok(crate::result::convert(
            r.values(Some(columns.ok_or(INVALID)?))?,
        ))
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
    let mut order = Order::First(WalVersion::V4);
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
        let change = body.change::<V>(rec.kind, columns, true, |_| Ok(()))?;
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
