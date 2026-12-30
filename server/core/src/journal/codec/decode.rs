use super::*;
use std::io::Read;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scan {
    Eof,
    Tail,
    Complete {
        tx: u64,
        end: Position,
        group_crc: u32,
    },
}

struct Reader<'a> {
    data: &'a [u8],
    left: usize,
}

impl<'a> Reader<'a> {
    // left — остаток по формату. Только нехватка физических байтов
    // в пределах объявленной длины может быть обрывом.
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        self.left = self.left.checked_sub(n).ok_or(INVALID)?;
        let (part, rest) = self.data.split_at_checked(n).ok_or(TRUNCATED)?;
        self.data = rest;
        Ok(part)
    }

    // Проверяем даже младшие байты оборванного поля.
    fn expect(&mut self, expected: &[u8]) -> Result<(), Error> {
        if !expected.starts_with(&self.data[..self.data.len().min(expected.len())]) {
            return Err(INVALID);
        }
        self.take(expected.len())?;
        Ok(())
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        self.take(N)?.try_into().map_err(|_| INVALID)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }

    fn row_no(&mut self) -> Result<usize, Error> {
        usize::try_from(self.u64()?).map_err(|_| OVERFLOW)
    }

    fn count(&mut self, min: usize, max: usize) -> Result<usize, Error> {
        let n = usize::from(self.byte()?);
        if !(1..=MAX_COLUMNS).contains(&n) || !(n * min..=n * max).contains(&self.left) {
            return Err(INVALID);
        }
        Ok(n)
    }

    fn text(&mut self, n: usize, max: usize) -> Result<String, Error> {
        if !(1..=max).contains(&n) || n > self.left {
            return Err(INVALID);
        }
        if n > self.data.len() {
            if std::str::from_utf8(self.data).is_err_and(|e| e.error_len().is_some()) {
                return Err(INVALID);
            }
            return Err(TRUNCATED);
        }
        Ok(std::str::from_utf8(self.take(n)?)
            .map_err(|_| INVALID)?
            .to_owned())
    }

    fn name(&mut self) -> Result<String, Error> {
        let n = usize::from(self.byte()?);
        let available = &self.data[..n.min(self.data.len())];
        if !available.is_empty()
            && !valid_name(std::str::from_utf8(available).map_err(|_| INVALID)?)
        {
            return Err(INVALID);
        }
        self.text(n, MAX_NAME)
    }

    fn column(&mut self) -> Result<TableColumn, Error> {
        let name = self.name()?;
        let tag = self.byte()?;
        if !matches!(tag, 1 | 2) {
            return Err(INVALID);
        }
        let flags = self.byte()?;
        if flags > 2 {
            return Err(INVALID);
        }
        let column_type = if tag == 1 {
            self.expect(&[0; 2])?;
            ColumnType::Number
        } else {
            let width = usize::from(u16::from_le_bytes(self.fixed()?));
            if !(1..=MAX_TEXT).contains(&width) {
                return Err(INVALID);
            }
            ColumnType::Varchar2(width)
        };
        Ok(TableColumn {
            name,
            column_type,
            nullable: flags == 1,
            primary_key: flags == 2,
        })
    }

    fn value(&mut self) -> Result<Value, Error> {
        match self.byte()? {
            0 => Ok(Value::Null),
            1 => Ok(Value::Number(i64::from_le_bytes(self.fixed()?))),
            2 => {
                let max = self.left.saturating_sub(4).min(MAX_TEXT);
                if self.data.len() < 4 && !fits(self.data, 1, max as u64) {
                    return Err(INVALID);
                }
                let n = usize::try_from(self.u32()?).map_err(|_| OVERFLOW)?;
                Ok(Value::Text(self.text(n, MAX_TEXT)?))
            }
            _ => Err(INVALID),
        }
    }

    fn commit(
        mut self,
        start: Position,
        count: u64,
        expected: Position,
        group_crc: u32,
    ) -> Result<Position, Error> {
        self.expect(&expected.seq.to_le_bytes())?;
        self.expect(&start.lsn.to_le_bytes())?;
        self.expect(&count.to_le_bytes())?;
        if !fits(
            &self.data[..self.data.len().min(8)],
            expected.last_tx,
            u64::MAX,
        ) {
            return Err(INVALID);
        }
        let last_tx = self.u64()?;
        self.expect(&expected.schema_version.to_le_bytes())?;
        self.expect(&group_crc.to_le_bytes())?;
        Ok(Position {
            last_tx,
            ..expected
        })
    }

    fn change(mut self, kind: u8) -> Result<Change, Error> {
        let object_id = self.u64()?;
        let edit = match kind {
            CREATE => Change::Create {
                object_id,
                schema: self.name()?,
                table: self.name()?,
                columns: (0..self.count(6, 5 + MAX_NAME)?)
                    .map(|_| self.column())
                    .collect::<Result<_, _>>()?,
            },
            DROP => Change::Drop { object_id },
            TABLE_STATE => Change::TableState {
                object_id,
                next_row: self.row_no()?,
            },
            PUT => Change::Put {
                object_id,
                row_no: self.row_no()?,
                change: self.u64()?,
                values: (0..self.count(1, 5 + MAX_TEXT)?)
                    .map(|_| self.value())
                    .collect::<Result<_, _>>()?,
            },
            DELETE => Change::Delete {
                object_id,
                row_no: self.row_no()?,
                change: self.u64()?,
            },
            _ => return Err(INVALID),
        };
        if self.left != 0 {
            return Err(INVALID);
        }
        Ok(edit)
    }
}

// Числа little-endian. Выбираем младшие байты из записи и старшие
// из нижней границы, при необходимости переходим к следующему блоку.
fn fits(bytes: &[u8], min: u64, max: u64) -> bool {
    let mut candidate = min.to_le_bytes();
    candidate[..bytes.len()].copy_from_slice(bytes);
    let value = u64::from_le_bytes(candidate);
    if value >= min {
        return value <= max;
    }
    bytes.len() < 8
        && value
            .checked_add(1u64 << (8 * bytes.len()))
            .is_some_and(|n| n <= max)
}

// Проверяет доступные номера до разбора оставшейся части оборванного тела.
fn check_partial_ids(bytes: &[u8], order: &Order, kind: u8, version: u64) -> Result<(), Error> {
    let (min, max) = order.objects(kind, version)?;
    if !fits(&bytes[..bytes.len().min(8)], min, max) {
        return Err(INVALID);
    }
    if matches!(kind, PUT | DELETE) && bytes.len() > 8 {
        let (first, last) = order.rows()?;
        if !fits(&bytes[8..bytes.len().min(16)], first as u64, last as u64)
            || (bytes.len() >= 24 && bytes[16..24] == [0; 8])
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

// Совместимы ли доступные младшие байты len с длиной записи данного типа?
fn possible_len(kind: u8, bytes: &[u8]) -> bool {
    let (min, max) = match kind {
        CREATE => (
            51,
            PREFIX + 11 + 2 * MAX_NAME + MAX_COLUMNS * (5 + MAX_NAME),
        ),
        DROP => (PREFIX + 8, PREFIX + 8),
        TABLE_STATE => (PREFIX + 16, PREFIX + 16),
        PUT => (58, PREFIX + 25 + MAX_COLUMNS * (5 + MAX_TEXT)),
        DELETE => (PREFIX + 24, PREFIX + 24),
        COMMIT => (COMMIT_LEN, COMMIT_LEN),
        _ => return false,
    };
    fits(
        &bytes[..bytes.len().min(4)],
        min as u64,
        max.min(MAX_RECORD) as u64,
    )
}

struct Prefix {
    len: usize,
    end: u64,
    tx: u64,
    kind: u8,
    crc: u32,
}

fn prefix(
    bytes: &[u8],
    lsn: u64,
    tx: Option<u64>,
    order: &Order,
    version: u64,
) -> Result<Prefix, Error> {
    let allowed = |kind| {
        let valid = match kind {
            COMMIT => !matches!(order, Order::First),
            PUT | DELETE => order.rows().is_ok(),
            _ => order.objects(kind, version) != Err(INVALID),
        };
        valid && possible_len(kind, bytes)
    };
    if !bytes
        .get(24)
        .copied()
        .map_or_else(|| (CREATE..=COMMIT).any(allowed), allowed)
    {
        return Err(INVALID);
    }
    let mut p = Reader {
        data: bytes,
        left: PREFIX,
    };
    let len = p.u32()?;
    let end = lsn.checked_add(u64::from(len)).ok_or(OVERFLOW)?;
    p.expect(&(!len).to_le_bytes())?;
    p.expect(&lsn.to_le_bytes())?;
    let tx = match tx {
        Some(tx) => {
            p.expect(&tx.to_le_bytes())?;
            tx
        }
        None => p.u64()?,
    };
    if tx == 0 {
        return Err(INVALID);
    }
    let kind = p.byte()?;
    if matches!(kind, CREATE | DROP) && version == u64::MAX {
        return Err(OVERFLOW);
    }
    p.expect(&[0; 3])?;
    Ok(Prefix {
        len: usize::try_from(len).map_err(|_| OVERFLOW)?,
        end,
        tx,
        kind,
        crc: p.u32()?,
    })
}

/// Читает одну группу с текущей позиции до абсолютного limit.
/// visit получает проверенные изменения до проверки COMMIT, в том числе
/// при обрыве. Публиковать их можно только после Complete.
pub(crate) fn scan(
    reader: &mut impl Read,
    start: Position,
    limit: u64,
    mut visit: impl FnMut(Change) -> Result<(), Error>,
) -> Result<Scan, Error> {
    if start.lsn < HEADER_LEN as u64 || start.lsn > limit {
        return Err(INVALID);
    }
    if start.lsn == limit {
        return Ok(Scan::Eof);
    }
    let seq = start.seq.checked_add(1).ok_or(OVERFLOW)?;
    let mut lsn = start.lsn;
    let mut tx = None;
    let mut order = Order::First;
    let mut count = 0u64;
    let mut crc = crc32fast::Hasher::new();
    let mut bytes = Vec::new();
    while lsn < limit {
        let available = limit - lsn;
        let mut header = [0; PREFIX];
        let header = &mut header[..available.min(PREFIX as u64) as usize];
        reader.read_exact(header).map_err(|_| Error("STORAGE_IO"))?;
        let rec = match prefix(header, lsn, tx, &order, start.schema_version) {
            Err(TRUNCATED) => return Ok(Scan::Tail),
            result => result?,
        };
        tx = Some(rec.tx);
        let size = available.min(rec.len as u64) as usize;
        bytes.clear();
        bytes.reserve_exact(size);
        bytes.extend_from_slice(header);
        bytes.resize(size, 0);
        reader
            .read_exact(&mut bytes[PREFIX..])
            .map_err(|_| Error("STORAGE_IO"))?;
        if size == rec.len && record_crc(&bytes) != rec.crc {
            return Err(INVALID);
        }

        let body = Reader {
            data: &bytes[PREFIX..],
            left: rec.len - PREFIX,
        };
        if rec.kind == COMMIT {
            let schema_version = order.schema_version(start.schema_version)?;
            let group_crc = crc.finalize();
            let expected = Position {
                lsn: rec.end,
                seq,
                last_tx: start.last_tx.max(rec.tx),
                schema_version,
            };
            return match body.commit(start, count, expected, group_crc) {
                Ok(end) => Ok(Scan::Complete {
                    tx: rec.tx,
                    end,
                    group_crc,
                }),
                Err(TRUNCATED) => {
                    // После last_tx весь недостающий суффикс однозначен.
                    // Даже при обрыве уже можно проверить CRC самого COMMIT.
                    if size >= 64 {
                        let mut crc = crc32fast::Hasher::new();
                        crc.update(&bytes[..28]);
                        crc.update(&bytes[PREFIX..64]);
                        crc.update(&schema_version.to_le_bytes());
                        crc.update(&group_crc.to_le_bytes());
                        if rec.crc != crc.finalize() {
                            return Err(INVALID);
                        }
                    }
                    Ok(Scan::Tail)
                }
                Err(e) => Err(e),
            };
        }

        if size < rec.len {
            check_partial_ids(body.data, &order, rec.kind, start.schema_version)?;
        }
        let edit = match body.change(rec.kind) {
            Err(TRUNCATED) => return Ok(Scan::Tail),
            result => result?,
        };
        order.push(start.schema_version, &edit)?;
        count = count.checked_add(1).ok_or(OVERFLOW)?;
        crc.update(&bytes);
        visit(edit)?;
        lsn = rec.end;
    }
    Ok(Scan::Tail)
}

#[cfg(test)]
pub(crate) fn decode_group(start: Position, mut input: &[u8]) -> Result<(Group, Position), Error> {
    let limit = start.lsn.checked_add(input.len() as u64).ok_or(OVERFLOW)?;
    let mut changes = Vec::new();
    match scan(&mut input, start, limit, |change| {
        changes.push(change);
        Ok(())
    })? {
        Scan::Eof | Scan::Tail => Err(TRUNCATED),
        Scan::Complete { tx, end, .. } => Ok((
            Group {
                tx,
                last_tx: end.last_tx,
                changes,
            },
            end,
        )),
    }
}
