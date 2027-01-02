//! Числа little-endian. Динамические записи имеют длину u32 без поля длины.
//! Размер файла и счётчики никогда не используются для выделения буфера.
use super::{Loaded, INVALID, IO};
use crate::{
    journal::{
        checksum::Checked,
        codec::{self, Change, PackageImage, Position, WalVersion, MAX_RECORD},
    },
    rows::Stamp,
    table_catalog::snapshot::{Row, Snapshot, TableImage},
    Error, Value,
};
use std::{
    io::{Read, Write},
    sync::Arc,
};

const MAGIC: &[u8; 8] = b"AltoraCP";
pub(crate) mod rights;
const HEADER: usize = 80;
const OVERHEAD: u64 = HEADER as u64 + 4;

fn records(
    snapshot: &Snapshot<Arc<[Value]>>,
    mut emit: impl FnMut(&[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut buf = Vec::new();
    for table in &snapshot.tables {
        let Change::Create {
            object_id,
            schema,
            table: name,
            columns,
        } = &table.create
        else {
            return Err(INVALID);
        };
        buf.clear();
        codec::encode_create(
            &mut buf,
            *object_id,
            schema,
            name,
            columns,
            snapshot.version.typed(),
        )
        .map_err(|_| INVALID)?;
        buf.extend_from_slice(&(table.next as u64).to_le_bytes());
        buf.extend_from_slice(&(table.rows.len() as u64).to_le_bytes());
        emit(&buf)?;
        for row in &table.rows {
            buf.clear();
            for n in [
                row.number as u64,
                row.stamp.author,
                row.stamp.change,
                row.stamp.commit.ok_or(INVALID)?,
            ] {
                buf.extend_from_slice(&n.to_le_bytes());
            }
            codec::encode_values(&mut buf, &row.values, snapshot.version.typed())
                .map_err(|_| INVALID)?;
            emit(&buf)?;
        }
    }
    Ok(())
}

pub(super) fn encode(
    out: &mut impl Write,
    snapshot: &Snapshot<Arc<[Value]>>,
    id: [u8; 16],
    wal_crc: u32,
) -> Result<u64, Error> {
    let mut size = 0u64;
    if let Some(rights) = &snapshot.rights {
        rights::encode(rights, |bytes| {
            size = size.checked_add(bytes.len() as u64).ok_or(INVALID)?;
            Ok(())
        })?;
    }
    records(snapshot, |bytes| {
        if bytes.len() > MAX_RECORD {
            return Err(INVALID);
        }
        size = size.checked_add(4 + bytes.len() as u64).ok_or(INVALID)?;
        Ok(())
    })?;
    if snapshot.version.packages() {
        size = size.checked_add(8).ok_or(INVALID)?;
        for image in &snapshot.packages {
            size = size
                .checked_add(4 + image.bytes().len() as u64)
                .ok_or(INVALID)?;
        }
    }
    let total = size.checked_add(OVERHEAD).ok_or(INVALID)?;
    let mut checked = Checked {
        inner: out,
        crc: crc32fast::Hasher::new(),
    };
    let mut write = |bytes: &[u8]| checked.write_all(bytes).map_err(|_| IO);
    write(MAGIC)?;
    let version = (snapshot.version as u16).to_le_bytes();
    write(&version)?;
    write(&version)?;
    write(&id)?;
    let p = snapshot.position;
    for n in [p.lsn, p.seq, p.last_tx, p.schema_version] {
        write(&n.to_le_bytes())?;
    }
    write(&wal_crc.to_le_bytes())?;
    write(&size.to_le_bytes())?;
    write(&(snapshot.tables.len() as u64).to_le_bytes())?;
    if let Some(rights) = &snapshot.rights {
        rights::encode(rights, &mut write)?;
    }
    records(snapshot, |bytes| {
        write(&(bytes.len() as u32).to_le_bytes())?;
        write(bytes)
    })?;
    if snapshot.version.packages() {
        write(&(snapshot.packages.len() as u64).to_le_bytes())?;
        for image in &snapshot.packages {
            write(&(image.bytes().len() as u32).to_le_bytes())?;
            write(image.bytes())?;
        }
    }
    checked
        .inner
        .write_all(&checked.crc.finalize().to_le_bytes())
        .map_err(|_| IO)?;
    Ok(total)
}

fn read<const N: usize>(input: &mut impl Read) -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes).map_err(|_| IO)?;
    Ok(bytes)
}

fn number(input: &mut impl Read) -> Result<u64, Error> {
    Ok(u64::from_le_bytes(read(input)?))
}

fn record<'a>(
    input: &mut std::io::Take<impl Read>,
    buf: &'a mut Vec<u8>,
    min: usize,
) -> Result<&'a [u8], Error> {
    if input.limit() < 4 {
        return Err(INVALID);
    }
    let n = u32::from_le_bytes(read(input)?) as usize;
    if !(min..=MAX_RECORD).contains(&n) || n as u64 > input.limit() {
        return Err(INVALID);
    }
    buf.resize(n, 0);
    input.read_exact(buf).map_err(|_| IO)?;
    Ok(buf)
}

pub(super) fn decode(input: impl Read, len: u64, id: [u8; 16]) -> Result<Loaded, Error> {
    if len < OVERHEAD {
        return Err(INVALID);
    }
    let mut checked = Checked {
        inner: input,
        crc: crc32fast::Hasher::new(),
    };
    if &read(&mut checked)? != MAGIC {
        return Err(INVALID);
    }
    let version = match u16::from_le_bytes(read(&mut checked)?) {
        1 => WalVersion::V1,
        2 => WalVersion::V2,
        3 => WalVersion::V3,
        4 => WalVersion::V4,
        _ => return Err(INVALID),
    };
    if read(&mut checked)? != (version as u16).to_le_bytes() || read(&mut checked)? != id {
        return Err(INVALID);
    }
    let position = Position {
        lsn: number(&mut checked)?,
        seq: number(&mut checked)?,
        last_tx: number(&mut checked)?,
        schema_version: number(&mut checked)?,
    };
    let wal_crc = u32::from_le_bytes(read(&mut checked)?);
    let size = number(&mut checked)?;
    let count = number(&mut checked)?;
    if size != len - OVERHEAD
        || count > position.schema_version
        || position.schema_version > position.seq
    {
        return Err(INVALID);
    }
    let mut input = checked.by_ref().take(size);
    let rights = match version {
        WalVersion::V1 => None,
        WalVersion::V2 | WalVersion::V3 | WalVersion::V4 | WalVersion::V5 => {
            Some(rights::decode(&mut input, count)?)
        }
    };
    let mut buf = Vec::new();
    let mut tables = Vec::new();
    let mut previous_id = 0;
    for _ in 0..count {
        let bytes = record(&mut input, &mut buf, 16)?;
        let (data, mut counters) = bytes.split_at(bytes.len() - 16);
        let next = usize::try_from(number(&mut counters)?).map_err(|_| INVALID)?;
        let row_count = number(&mut counters)?;
        let create = codec::decode_create(data, version.typed()).map_err(|_| INVALID)?;
        let Change::Create {
            object_id,
            ref columns,
            ..
        } = create
        else {
            return Err(INVALID);
        };
        if object_id <= previous_id
            || object_id > position.schema_version
            || row_count > next as u64
        {
            return Err(INVALID);
        }
        previous_id = object_id;
        let mut rows = Vec::new();
        let mut previous_row = None;
        for _ in 0..row_count {
            let mut data = record(&mut input, &mut buf, 32)?;
            let row_no = usize::try_from(number(&mut data)?).map_err(|_| INVALID)?;
            let author = number(&mut data)?;
            let change = number(&mut data)?;
            let seq = number(&mut data)?;
            if row_no >= next
                || previous_row.is_some_and(|n| n >= row_no)
                || change == 0
                || !(1..=position.last_tx).contains(&author)
                || !(1..=position.seq).contains(&seq)
            {
                return Err(INVALID);
            }
            previous_row = Some(row_no);
            let values =
                codec::decode_values(data, columns, version.typed()).map_err(|_| INVALID)?;
            rows.push(Row {
                number: row_no,
                stamp: Stamp {
                    author,
                    change,
                    commit: Some(seq),
                },
                values,
            });
        }
        tables.push(TableImage { create, next, rows });
    }
    let mut packages: Vec<PackageImage> = Vec::new();
    if version.packages() {
        if input.limit() < 8 {
            return Err(INVALID);
        }
        let count = number(&mut input)?;
        if count > position.seq || count > input.limit() / (4 + PackageImage::MIN_LEN as u64) {
            return Err(INVALID);
        }
        for _ in 0..count {
            let data = record(&mut input, &mut buf, PackageImage::MIN_LEN)?;
            let image = PackageImage::read(data, data.len()).map_err(|_| INVALID)?;
            if packages
                .last()
                .is_some_and(|prev| (prev.schema_id, &prev.name) >= (image.schema_id, &image.name))
            {
                return Err(INVALID);
            }
            packages.push(image);
        }
    }
    if input.limit() != 0
        || read(&mut checked.inner)? != checked.crc.finalize().to_le_bytes()
        || checked.inner.read(&mut [0]).map_err(|_| IO)? != 0
    {
        return Err(INVALID);
    }
    Ok(Loaded {
        snapshot: Snapshot {
            version,
            packages,
            position,
            tables,
            rights,
        },
        wal_crc,
    })
}
