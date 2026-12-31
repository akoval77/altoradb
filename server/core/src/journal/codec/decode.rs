use super::*;
mod package;
#[cfg(any(test, feature = "typed-codec"))]
mod typed;
pub use package::PackageImage;
use std::{io::Read, sync::Arc};
#[cfg(any(test, feature = "typed-codec"))]
pub(super) use typed::read_group;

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

// При обрыве проверяем уже прочитанные ссылки по тому же каталогу,
// что и полные записи. Частичное изменение никогда не передаётся в visit.
pub(crate) enum Check<'a> {
    Complete(Change),
    PackageSchema(&'a [u8]),
    PackagePrefix(PackageImage, &'a [u8]),
    PrincipalId(&'a [u8]),
    SchemaId(&'a [u8]),
    SchemaOwner(&'a str, &'a [u8]),
    Binding(&'a [u8]),
    Recipient(u64, &'a [u8]),
    Schema(&'a str),
    Table(&'a str, &'a str),
    Column(&'a str),
    Object(u64),
    ObjectPrefix {
        bytes: &'a [u8],
        ids: std::ops::RangeInclusive<u64>,
        grant: bool,
    },
    Delete(u64, usize),
}

pub(crate) struct Reader<'a> {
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
            if let Err(e) = std::str::from_utf8(self.data) {
                let start = e.valid_up_to();
                let width = match self.data[start] {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => return Err(INVALID),
                };
                if e.error_len().is_some() || start + width > n {
                    return Err(INVALID);
                }
            }
            return Err(TRUNCATED);
        }
        Ok(std::str::from_utf8(self.take(n)?)
            .map_err(|_| INVALID)?
            .to_owned())
    }

    // Проверяем не только длину текущего поля. Даже при обрыве
    // оставшиеся обязательные поля должны помещаться в это тело.
    fn reserve_suffix(&self, n: usize, (min, max): (usize, usize)) -> Result<(), Error> {
        if !(min..=max).contains(&self.left.checked_sub(n).ok_or(INVALID)?) {
            return Err(INVALID);
        }
        Ok(())
    }

    fn name(&mut self, suffix: (usize, usize)) -> Result<String, Error> {
        let n = usize::from(self.byte()?);
        self.reserve_suffix(n, suffix)?;
        let available = &self.data[..n.min(self.data.len())];
        if !available.is_empty()
            && !valid_name(std::str::from_utf8(available).map_err(|_| INVALID)?)
        {
            return Err(INVALID);
        }
        self.text(n, MAX_NAME)
    }

    fn column(
        &mut self,
        more: usize,
        prior: &[TableColumn],
        typed: bool,
        check: &mut impl FnMut(Check<'_>) -> Result<(), Error>,
    ) -> Result<TableColumn, Error> {
        let name = self.name((4 + more * 6, 4 + more * (5 + MAX_NAME)))?;
        check(Check::Column(&name))?;
        if prior.iter().any(|c| c.name == name) {
            return Err(INVALID);
        }
        let tag = self.byte()?;
        if !(matches!(tag, 1 | 2) || typed && matches!(tag, 3 | 4)) {
            return Err(INVALID);
        }
        let flags = self.byte()?;
        if flags > 2 || flags == 2 && (tag >= 3 || prior.iter().any(|c| c.primary_key)) {
            return Err(INVALID);
        }
        let column_type = match tag {
            1 | 4 => {
                self.expect(&[0; 2])?;
                if tag == 1 {
                    ColumnType::Number
                } else {
                    ColumnType::Date
                }
            }
            2 => {
                let width = usize::from(u16::from_le_bytes(self.fixed()?));
                if !(1..=MAX_TEXT).contains(&width) {
                    return Err(INVALID);
                }
                ColumnType::Varchar2(width)
            }
            3 => {
                let p = self.byte()?;
                if !(1..=38).contains(&p) {
                    return Err(INVALID);
                }
                let s = self.byte()?;
                ColumnType::Decimal(
                    crate::DecimalType::new(p.into(), s.into()).map_err(|_| INVALID)?,
                )
            }
            _ => return Err(INVALID),
        };
        Ok(TableColumn {
            name,
            column_type,
            nullable: flags == 1,
            primary_key: flags == 2,
        })
    }

    fn value(
        &mut self,
        column: Option<&TableColumn>,
        suffix: (usize, usize),
    ) -> Result<Value, Error> {
        let tag = self.byte()?;
        match tag {
            0 if column.is_none_or(|c| c.nullable) => {
                self.reserve_suffix(0, suffix)?;
                Ok(Value::Null)
            }
            1 if column.is_none_or(|c| c.column_type == ColumnType::Number) => {
                self.reserve_suffix(8, suffix)?;
                Ok(Value::Number(i64::from_le_bytes(self.fixed()?)))
            }
            3 => {
                let Some(ColumnType::Decimal(ty)) = column.map(|c| c.column_type) else {
                    return Err(INVALID);
                };
                self.reserve_suffix(16, suffix)?;
                let n = i128::from_le_bytes(self.fixed()?);
                Ok(Value::Decimal(ty.coefficient(n).map_err(|_| INVALID)?))
            }
            4 if column.is_some_and(|c| c.column_type == ColumnType::Date) => {
                self.reserve_suffix(7, suffix)?;
                let year = u16::from_le_bytes(self.fixed()?);
                let [m, d, h, min, s] = self.fixed()?;
                Ok(Value::Date(
                    crate::Date::new(year, m, d, h, min, s).map_err(|_| INVALID)?,
                ))
            }
            2 => {
                let width = match column.map(|c| c.column_type) {
                    Some(ColumnType::Number | ColumnType::Date | ColumnType::Decimal(_)) => {
                        return Err(INVALID)
                    }
                    Some(ColumnType::Varchar2(width)) => width,
                    None => MAX_TEXT,
                };
                let max = self.left.saturating_sub(4 + suffix.0).min(width);
                let min = self.left.saturating_sub(4 + suffix.1).max(1);
                if min > max || (self.data.len() < 4 && !fits(self.data, min as u64, max as u64)) {
                    return Err(INVALID);
                }
                let n = usize::try_from(self.u32()?).map_err(|_| OVERFLOW)?;
                self.reserve_suffix(n, suffix)?;
                Ok(Value::Text(self.text(n, width)?))
            }
            _ => Err(INVALID),
        }
    }

    pub(super) fn values(&mut self, columns: Option<&[TableColumn]>) -> Result<Vec<Value>, Error> {
        let bounds = |i: usize| match columns.map(|c| &c[i]) {
            Some(c) => {
                let (min, max) = value_size(c.column_type);
                (if c.nullable { 1 } else { min }, max)
            }
            None => (1, 5 + MAX_TEXT),
        };
        if let Some(cols) = columns {
            if self
                .data
                .first()
                .is_some_and(|n| usize::from(*n) != cols.len())
            {
                return Err(INVALID);
            }
            // Учитываем размер счётчика, даже если обрыв произошёл перед ним.
            let mut size = (1, 1);
            for i in 0..cols.len() {
                let (min, max) = bounds(i);
                size.0 += min;
                size.1 += max;
            }
            self.reserve_suffix(0, size)?;
        }
        let count = self.count(1, 5 + MAX_TEXT)?;
        let mut after = (0, 0);
        for i in 0..count {
            let (min, max) = bounds(i);
            after.0 += min;
            after.1 += max;
        }
        let mut values = Vec::with_capacity(count);
        for i in 0..count {
            let (min, max) = bounds(i);
            after.0 -= min;
            after.1 -= max;
            let (prefix, left) = (self.data, self.left);
            let value = self.value(columns.map(|c| &c[i]), after);
            if matches!(value, Err(TRUNCATED))
                && columns.is_some_and(|cols| !possible_values(prefix, left, &cols[i..]))
            {
                return Err(INVALID);
            }
            values.push(value?);
        }
        Ok(values)
    }

    fn commit(
        mut self,
        start: Position,
        count: u64,
        expected: Position,
        group_crc: u32,
        package: bool,
    ) -> Result<Position, Error> {
        self.expect(&expected.seq.to_le_bytes())?;
        self.expect(&start.lsn.to_le_bytes())?;
        self.expect(&count.to_le_bytes())?;
        if !fits(
            &self.data[..self.data.len().min(8)],
            expected.last_tx,
            if package { expected.last_tx } else { u64::MAX },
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

    fn change<V: Cell>(
        mut self,
        kind: u8,
        columns: Option<&[TableColumn]>,
        typed: bool,
        mut check: impl FnMut(Check<'_>) -> Result<(), Error>,
    ) -> Result<Change<V>, Error> {
        if kind == PACKAGE {
            let image = PackageImage::read(self.data, self.left)?;
            return Ok(Change::Package(image));
        }
        let object_id = self.u64()?;
        let edit = match kind {
            PRINCIPAL => Change::Principal {
                id: object_id,
                name: self.name((0, 0))?,
            },
            SCHEMA => {
                let name = self.name((8, 8))?;
                check(Check::SchemaOwner(&name, self.data))?;
                Change::Schema {
                    id: object_id,
                    name,
                    owner_id: self.u64()?,
                }
            }
            BIND_SCHEMA => {
                check(Check::Binding(self.data))?;
                Change::BindSchema {
                    object_id,
                    schema_id: self.u64()?,
                }
            }
            SET_PRIVILEGES => {
                check(Check::Recipient(
                    object_id,
                    &self.data[..self.data.len().min(8)],
                ))?;
                Change::SetPrivileges {
                    object_id,
                    principal_id: self.u64()?,
                    mask: self.byte()?,
                }
            }
            CREATE => {
                let schema =
                    self.name((2 + 1 + 6, 1 + MAX_NAME + 1 + MAX_COLUMNS * (5 + MAX_NAME)))?;
                check(Check::Schema(&schema))?;
                let table = self.name((1 + 6, 1 + MAX_COLUMNS * (5 + MAX_NAME)))?;
                check(Check::Table(&schema, &table))?;
                let n = self.count(6, 5 + MAX_NAME)?;
                let mut columns = Vec::with_capacity(n);
                for more in (0..n).rev() {
                    let column = self.column(more, &columns, typed, &mut check)?;
                    columns.push(column);
                }
                Change::Create {
                    object_id,
                    schema,
                    table,
                    columns,
                }
            }
            DROP => Change::Drop { object_id },
            TABLE_STATE => Change::TableState {
                object_id,
                next_row: {
                    check(Check::Object(object_id))?;
                    self.row_no()?
                },
            },
            PUT => Change::Put {
                object_id,
                row_no: self.row_no()?,
                change: self.u64()?,
                values: {
                    if typed && columns.is_none() {
                        return Err(INVALID);
                    }
                    V::read(&mut self, columns)?
                },
            },
            DELETE => Change::Delete {
                object_id,
                row_no: {
                    let row_no = self.row_no()?;
                    check(Check::Delete(object_id, row_no))?;
                    row_no
                },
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

pub(crate) fn decode_create(data: &[u8], typed: bool) -> Result<Change, Error> {
    Reader {
        data,
        left: data.len(),
    }
    .change(CREATE, None, typed, |_| Ok(()))
}

pub(crate) fn decode_values(
    data: &[u8],
    columns: &[TableColumn],
    typed: bool,
) -> Result<Vec<Value>, Error> {
    if !typed && columns.iter().any(|c| c.column_type.is_exact()) {
        return Err(INVALID);
    }
    let mut reader = Reader {
        data,
        left: data.len(),
    };
    let values = reader.values(Some(columns))?;
    if reader.left != 0 {
        return Err(INVALID);
    }
    Ok(values)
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
fn check_partial_ids(
    bytes: &[u8],
    order: &Order,
    kind: u8,
    version: u64,
    visit: &mut impl FnMut(Check<'_>) -> Result<Option<Arc<crate::Table>>, Error>,
) -> Result<(), Error> {
    let (min, max) = order.objects(kind, version)?;
    let id = &bytes[..bytes.len().min(8)];
    if !fits(id, min, max) {
        return Err(INVALID);
    }
    match kind {
        PACKAGE => {
            visit(Check::PackageSchema(id))?;
        }
        PRINCIPAL => {
            visit(Check::PrincipalId(id))?;
        }
        SCHEMA => {
            visit(Check::SchemaId(id))?;
        }
        DROP | TABLE_STATE | SET_PRIVILEGES if id.len() < 8 => {
            visit(Check::ObjectPrefix {
                bytes: id,
                ids: min..=max,
                grant: kind == SET_PRIVILEGES,
            })?;
        }
        _ => {}
    }
    if let Order::NeedSchema { id, name } = order {
        if bytes.len() > 8 {
            let mut suffix = vec![name.len() as u8];
            suffix.extend_from_slice(name.as_bytes());
            suffix.extend_from_slice(&id.to_le_bytes());
            if !suffix.starts_with(&bytes[8..]) {
                return Err(INVALID);
            }
        }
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
fn possible_len(kind: u8, bytes: &[u8], torn_table: Option<&crate::Table>) -> bool {
    if let (PUT, Some(t)) = (kind, torn_table) {
        return possible_put(bytes, &t.columns);
    }
    let (min, max) = match kind {
        CREATE => (
            51,
            PREFIX + 11 + 2 * MAX_NAME + MAX_COLUMNS * (5 + MAX_NAME),
        ),
        PACKAGE => (PREFIX + package::MIN_IMAGE, PREFIX + package::MAX_IMAGE),
        PRINCIPAL => (PREFIX + 10, PREFIX + 9 + MAX_NAME),
        SCHEMA => (PREFIX + 18, PREFIX + 17 + MAX_NAME),
        BIND_SCHEMA => (PREFIX + 16, PREFIX + 16),
        SET_PRIVILEGES => (PREFIX + 17, PREFIX + 17),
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

fn value_size(ty: ColumnType) -> (usize, usize) {
    match ty {
        ColumnType::Decimal(_) => (17, 17),
        ColumnType::Date => (8, 8),
        ColumnType::Number => (9, 9),
        ColumnType::Varchar2(width) => (6, 5 + width),
    }
}

// Вызывается только на последней неполной записи. У nullable NUMBER
// есть два размера (1 и 9), промежуточные значения недопустимы.
// После объединения соседних интервалов число разрывов ограничено
// суммой минимальных размеров, а не произведением вариантов колонок.
fn value_sizes(columns: &[TableColumn], base: usize) -> Vec<(usize, usize)> {
    let mut sizes = vec![(base, base)];
    for c in columns {
        let (min, max) = value_size(c.column_type);
        let mut next = Vec::with_capacity(2 * sizes.len());
        for (a, b) in sizes.drain(..) {
            next.push((a + min, b + max));
            if c.nullable {
                next.push((a + 1, b + 1));
            }
        }
        next.sort_unstable();
        for (a, b) in next {
            if let Some(last) = sizes.last_mut() {
                if a <= last.1 + 1 {
                    last.1 = last.1.max(b);
                    continue;
                }
            }
            sizes.push((a, b));
        }
    }
    sizes
}

// Вызывается один раз при физическом обрыве внутри значений. Размеры
// уже прочитанных значений вычтены. Сверяем тег и даже младшие байты
// длины текста с каждым возможным интервалом оставшихся колонок.
fn possible_values(prefix: &[u8], left: usize, columns: &[TableColumn]) -> bool {
    let Some((&tag, bytes)) = prefix.split_first() else {
        return value_sizes(columns, 0)
            .into_iter()
            .any(|(a, b)| (a..=b).contains(&left));
    };
    let width = match (tag, columns[0].column_type) {
        (1, ColumnType::Number) | (3, ColumnType::Decimal(_)) | (4, ColumnType::Date) => {
            let ty = columns[0].column_type;
            if !possible_fixed(bytes, ty) {
                return false;
            }
            let size = value_size(ty).0;
            return value_sizes(&columns[1..], size)
                .into_iter()
                .any(|(a, b)| (a..=b).contains(&left));
        }
        (2, ColumnType::Varchar2(width)) => width,
        _ => return false,
    };
    let len = &bytes[..bytes.len().min(4)];
    value_sizes(&columns[1..], 5).into_iter().any(|(a, b)| {
        let min = left.saturating_sub(b).max(1);
        let max = left.saturating_sub(a).min(width);
        min <= max && fits(len, min as u64, max as u64)
    })
}

// При обрыве внутри фиксированного поля прочитанные байты должны
// допускать хотя бы одно корректное завершение в типе колонки.
fn possible_fixed(bytes: &[u8], ty: ColumnType) -> bool {
    match ty {
        ColumnType::Decimal(ty) => {
            // Знаковое расширение даёт ближайший к нулю коэффициент
            // с заданными младшими байтами, в том числе для отрицательных.
            let negative = bytes.last().is_some_and(|byte| *byte >= 128);
            let mut n = [if negative { 0xff } else { 0 }; 16];
            n[..bytes.len()].copy_from_slice(bytes);
            ty.check(i128::from_le_bytes(n)).is_ok()
        }
        ColumnType::Date => {
            // Для одного байта года старший байт 1 всегда даёт допустимый год.
            let mut date = [0, 1, 1, 1, 0, 0, 0];
            date[..bytes.len()].copy_from_slice(bytes);
            let [lo, hi, m, d, h, min, s] = date;
            crate::Date::new(u16::from_le_bytes([lo, hi]), m, d, h, min, s).is_ok()
        }
        _ => true,
    }
}

fn possible_put(bytes: &[u8], columns: &[TableColumn]) -> bool {
    let len = &bytes[..bytes.len().min(4)];
    value_sizes(columns, PREFIX + 25)
        .into_iter()
        .any(|(a, b)| fits(len, a as u64, b as u64))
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
    torn_table: Option<&crate::Table>,
) -> Result<Prefix, Error> {
    let allowed = |kind| {
        let valid = match (kind, order) {
            (COMMIT, _) => order.schema_version(version) != Err(INVALID),
            (SCHEMA, Order::NeedSchema { name, .. }) => {
                let n = (PREFIX + 17 + name.len()) as u64;
                fits(&bytes[..bytes.len().min(4)], n, n)
            }
            (PUT | DELETE, _) => order.rows().is_ok(),
            _ => order.objects(kind, version) != Err(INVALID),
        };
        valid && possible_len(kind, bytes, torn_table)
    };
    if !bytes
        .get(24)
        .copied()
        .map_or_else(|| (CREATE..=PACKAGE).any(allowed), allowed)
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
#[cfg(test)]
pub(crate) fn scan(
    wal: WalVersion,
    reader: &mut impl Read,
    start: Position,
    limit: u64,
    mut visit: impl FnMut(Change) -> Result<(), Error>,
) -> Result<Scan, Error> {
    scan_checked(wal, reader, start, limit, |check| {
        if let Check::Complete(edit) = check {
            visit(edit)?;
        }
        Ok(None)
    })
}

// При восстановлении TABLE_STATE задаёт схему для проверки даже
// неполного PUT. У автономной проверки кодека нет каталога.
pub(crate) fn scan_checked(
    wal: WalVersion,
    reader: &mut impl Read,
    start: Position,
    limit: u64,
    mut visit: impl FnMut(Check<'_>) -> Result<Option<Arc<crate::Table>>, Error>,
) -> Result<Scan, Error> {
    let mut table: Option<Arc<crate::Table>> = None;
    if start.lsn < HEADER_LEN as u64 || start.lsn > limit {
        return Err(INVALID);
    }
    if start.lsn == limit {
        return Ok(Scan::Eof);
    }
    let seq = start.seq.checked_add(1).ok_or(OVERFLOW)?;
    let mut lsn = start.lsn;
    let mut tx = None;
    let mut order = Order::First(wal);
    let mut count = 0u64;
    let mut crc = crc32fast::Hasher::new();
    let mut bytes = Vec::new();
    while lsn < limit {
        let available = limit - lsn;
        let mut header = [0; PREFIX];
        let header = &mut header[..available.min(PREFIX as u64) as usize];
        reader.read_exact(header).map_err(|_| Error("STORAGE_IO"))?;
        let torn = header.len() < PREFIX
            || u64::from(u32::from_le_bytes(
                header[..4].try_into().map_err(|_| INVALID)?,
            )) > available;
        let torn_table = if torn { table.as_deref() } else { None };
        if header.get(24) == Some(&PACKAGE)
            && u64::from_le_bytes(header[16..24].try_into().unwrap()) <= start.last_tx
        {
            return Err(INVALID);
        }
        // У PACKAGE после записи определения все поля COMMIT уже известны.
        // Проверяем даже первые 1–3 байта CRC до возможного TRUNCATED в prefix.
        if torn && matches!(order, Order::Package) && header.len() > 28 {
            let mut expected = crc32fast::Hasher::new();
            expected.update(&header[..28]);
            for n in [
                seq,
                start.lsn,
                count,
                tx.ok_or(INVALID)?,
                start.schema_version,
            ] {
                expected.update(&n.to_le_bytes());
            }
            expected.update(&crc.clone().finalize().to_le_bytes());
            if !expected.finalize().to_le_bytes().starts_with(&header[28..]) {
                return Err(INVALID);
            }
        }
        let rec = match prefix(header, lsn, tx, &order, start.schema_version, torn_table) {
            Err(TRUNCATED) => {
                // Если код уже прочитан, даже пустой префикс номера должен
                // допускать хотя бы одну живую таблицу.
                if let Some(&kind @ (DROP | TABLE_STATE | SET_PRIVILEGES)) = header.get(24) {
                    check_partial_ids(&[], &order, kind, start.schema_version, &mut visit)?;
                }
                return Ok(Scan::Tail);
            }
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
            return match body.commit(
                start,
                count,
                expected,
                group_crc,
                matches!(order, Order::Package),
            ) {
                Ok(end) => Ok(Scan::Complete {
                    tx: rec.tx,
                    end,
                    group_crc,
                }),
                Err(TRUNCATED) => {
                    // После last_tx весь недостающий суффикс однозначен.
                    // Даже при обрыве уже можно проверить CRC самого COMMIT.
                    if size >= 64 && !matches!(order, Order::Package) {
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
            check_partial_ids(
                body.data,
                &order,
                rec.kind,
                start.schema_version,
                &mut visit,
            )?;
            if rec.kind == PACKAGE {
                match PackageImage::read(body.data, body.left) {
                    Ok(image) => {
                        visit(Check::PackagePrefix(image, header))?;
                    }
                    Err(TRUNCATED) => {}
                    Err(error) => return Err(error),
                }
                return Ok(Scan::Tail);
            }
        }
        let edit = match body.change(
            rec.kind,
            table.as_ref().map(|t| t.columns.as_slice()),
            wal.typed(),
            |part| {
                if torn {
                    visit(part)?;
                }
                Ok(())
            },
        ) {
            Err(TRUNCATED) => return Ok(Scan::Tail),
            result => result?,
        };
        order.push(start.schema_version, &edit)?;
        count = count.checked_add(1).ok_or(OVERFLOW)?;
        crc.update(&bytes);
        let schema = visit(Check::Complete(edit))?;
        if rec.kind == TABLE_STATE {
            table = schema;
        }
        lsn = rec.end;
    }
    Ok(Scan::Tail)
}

#[cfg(test)]
pub(crate) fn decode_group(
    wal: WalVersion,
    start: Position,
    mut input: &[u8],
) -> Result<(Group, Position), Error> {
    let limit = start.lsn.checked_add(input.len() as u64).ok_or(OVERFLOW)?;
    let mut changes = Vec::new();
    match scan(wal, &mut input, start, limit, |change| {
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
