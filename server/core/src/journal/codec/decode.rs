use super::*;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    // Тело уже целиком доступно. Нехватка вложенных байтов — порча,
    // а не допустимый при восстановлении обрыв последней записи.
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (part, rest) = self.0.split_at_checked(n).ok_or(INVALID)?;
        self.0 = rest;
        Ok(part)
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

    fn count(&mut self) -> Result<usize, Error> {
        let n = usize::from(self.byte()?);
        if !(1..=MAX_COLUMNS).contains(&n) {
            return Err(INVALID);
        }
        Ok(n)
    }

    fn text(&mut self, n: usize, max: usize) -> Result<String, Error> {
        if !(1..=max).contains(&n) {
            return Err(INVALID);
        }
        Ok(std::str::from_utf8(self.take(n)?)
            .map_err(|_| INVALID)?
            .to_owned())
    }

    fn name(&mut self) -> Result<String, Error> {
        let n = usize::from(self.byte()?);
        self.text(n, MAX_NAME)
    }

    fn column(&mut self) -> Result<TableColumn, Error> {
        let name = self.name()?;
        let tag = self.byte()?;
        let flags = self.byte()?;
        if flags > 2 {
            return Err(INVALID);
        }
        let width = usize::from(u16::from_le_bytes(self.fixed()?));
        let column_type = match (tag, width) {
            (1, 0) => ColumnType::Number,
            (2, 1..=MAX_TEXT) => ColumnType::Varchar2(width),
            _ => return Err(INVALID),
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
                let n = usize::try_from(self.u32()?).map_err(|_| OVERFLOW)?;
                Ok(Value::Text(self.text(n, MAX_TEXT)?))
            }
            _ => Err(INVALID),
        }
    }

    fn change(mut self, kind: u8) -> Result<Change, Error> {
        let object_id = self.u64()?;
        let edit = match kind {
            CREATE => Change::Create {
                object_id,
                schema: self.name()?,
                table: self.name()?,
                columns: (0..self.count()?)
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
                values: (0..self.count()?)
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
        if !self.0.is_empty() {
            return Err(INVALID);
        }
        Ok(edit)
    }
}

struct Record<'a> {
    bytes: &'a [u8],
    end: u64,
    tx: u64,
    kind: u8,
}

fn record(input: &[u8], lsn: u64) -> Result<Record<'_>, Error> {
    let mut prefix = Reader(input.get(..PREFIX).ok_or(TRUNCATED)?);
    let len = prefix.u32()?;
    if prefix.u32()? != !len || prefix.u64()? != lsn {
        return Err(INVALID);
    }
    let tx = prefix.u64()?;
    let kind = prefix.byte()?;
    if tx == 0 || prefix.take(3)? != [0; 3] {
        return Err(INVALID);
    }
    let end = lsn.checked_add(u64::from(len)).ok_or(OVERFLOW)?;
    let len = usize::try_from(len).map_err(|_| OVERFLOW)?;
    if !(PREFIX..=MAX_RECORD).contains(&len) {
        return Err(INVALID);
    }
    let valid_len = match kind {
        CREATE => (51..=PREFIX + 11 + 2 * MAX_NAME + MAX_COLUMNS * (5 + MAX_NAME)).contains(&len),
        DROP => len == PREFIX + 8,
        TABLE_STATE => len == PREFIX + 16,
        PUT => (58..=PREFIX + 25 + MAX_COLUMNS * (5 + MAX_TEXT)).contains(&len),
        DELETE => len == PREFIX + 24,
        COMMIT => len == COMMIT_LEN,
        _ => false,
    };
    if !valid_len {
        return Err(INVALID);
    }
    let bytes = input.get(..len).ok_or(TRUNCATED)?;
    if record_crc(bytes) != prefix.u32()? {
        return Err(INVALID);
    }
    Ok(Record {
        bytes,
        end,
        tx,
        kind,
    })
}

/// Читает ровно одну полную группу с заданной границы. Данные следующих
/// групп остаются у вызывающего кода. count из COMMIT не управляет памятью.
pub(crate) fn decode_group(start: Position, input: &[u8]) -> Result<(Group, Position), Error> {
    let seq = start.seq.checked_add(1).ok_or(OVERFLOW)?;
    let mut offset = 0;
    let mut lsn = start.lsn;
    let mut tx = None;
    let mut count = 0u64;
    // Сначала проверяем цепочку, включая COMMIT, без выделения памяти.
    let commit = loop {
        let rec = record(&input[offset..], lsn)?;
        if *tx.get_or_insert(rec.tx) != rec.tx {
            return Err(INVALID);
        }
        if rec.kind == COMMIT {
            break rec;
        }
        count = count.checked_add(1).ok_or(OVERFLOW)?;
        lsn = rec.end;
        offset += rec.bytes.len();
    };
    let mut fields = Reader(&commit.bytes[PREFIX..]);
    if count == 0 || fields.u64()? != seq || fields.u64()? != start.lsn || fields.u64()? != count {
        return Err(INVALID);
    }
    let last_tx = fields.u64()?;
    let schema_version = fields.u64()?;
    if fields.u32()? != crc32fast::hash(&input[..offset]) {
        return Err(INVALID);
    }

    let mut group = Group {
        tx: commit.tx,
        last_tx,
        changes: Vec::new(),
    };
    let mut changes = Reader(&input[..offset]);
    while !changes.0.is_empty() {
        // Длины и границы записей проверены в первом проходе.
        let len = usize::try_from(Reader(changes.0).u32()?).map_err(|_| OVERFLOW)?;
        let bytes = changes.take(len)?;
        group
            .changes
            .push(Reader(&bytes[PREFIX..]).change(bytes[24])?);
    }
    if group.validate(start)? != schema_version {
        return Err(INVALID);
    }
    Ok((
        group,
        Position {
            lsn: commit.end,
            seq,
            last_tx,
            schema_version,
        },
    ))
}
