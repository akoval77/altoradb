//! Снимок v4 принимается в точке COMMIT, до чтения дальнейших групп.
//! Определения и next_row восстанавливаются из проверенного префикса WAL.
//! В файле снимка они обязательны и должны совпадать побайтно.
use super::*;
use crate::{
    checkpoint::codec::rights,
    journal::codec::{encode, valid_name, Cell, MAX_RECORD, PRIVILEGE_MASK},
};
use std::io::Read;

const HEADER: usize = 80;

#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub rights: Rights,
    pub tables: Vec<Table>,
    pub packages: Vec<PackageImage>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Table {
    pub object_id: u64,
    pub rows: Vec<Row>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub number: usize,
    pub author: u64,
    pub change: u64,
    pub commit: u64,
    pub values: Vec<V>,
}

fn record(bytes: &mut Vec<u8>, body: &[u8]) -> Result<(), Error> {
    if body.len() > MAX_RECORD {
        return Err(CHECKPOINT);
    }
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(body);
    Ok(())
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
    let (data, rest) = bytes.split_at_checked(n).ok_or(CHECKPOINT)?;
    *bytes = rest;
    Ok(data)
}

fn number(bytes: &mut &[u8]) -> Result<u64, Error> {
    Ok(u64::from_le_bytes(take(bytes, 8)?.try_into().unwrap()))
}

fn next_record<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let n = u32::from_le_bytes(take(bytes, 4)?.try_into().unwrap()) as usize;
    if n > MAX_RECORD {
        return Err(CHECKPOINT);
    }
    take(bytes, n)
}

fn definition(id: u64, table: &Definition) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    encode::encode_create(
        &mut buf,
        id,
        &table.schema,
        &table.name,
        &table.columns,
        true,
    )
    .map_err(|_| CHECKPOINT)?;
    buf.extend_from_slice(&(table.next as u64).to_le_bytes());
    Ok(buf)
}

impl Journal {
    fn checkpoint_header(&self, len: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(HEADER);
        buf.extend_from_slice(b"AltoraCP");
        buf.extend_from_slice(&WAL.to_le_bytes());
        buf.extend_from_slice(&WAL.to_le_bytes());
        buf.extend_from_slice(&self.id);
        let p = self.position;
        for n in [p.lsn, p.seq, p.last_tx, p.schema_version] {
            buf.extend_from_slice(&n.to_le_bytes());
        }
        buf.extend_from_slice(&self.crc.clone().finalize().to_le_bytes());
        buf.extend_from_slice(&(len as u64).to_le_bytes());
        buf.extend_from_slice(&(self.tables.len() as u64).to_le_bytes());
        buf
    }

    fn check_snapshot(&self, s: &Snapshot) -> Result<(), Error> {
        let r = &s.rights;
        let users = r.principals.len() as u64;
        let schemas = r.schemas.len() as u64;
        if users == 0
            || schemas < 2
            || r.bindings.len() != self.tables.len()
            || s.tables.len() != self.tables.len()
            || r.principals
                .iter()
                .enumerate()
                .any(|(i, (id, name))| *id != i as u64 + 1 || !valid_name(name))
            || r.schemas.iter().enumerate().any(|(i, (id, name, owner))| {
                *id != i as u64 + 1 || !valid_name(name) || !(1..=users).contains(owner)
            })
            || !r
                .grants
                .iter()
                .map(|(t, u, _)| (*t, *u))
                .is_sorted_by(|a, b| a < b)
            || r.grants.iter().any(|(t, u, m)| {
                !self.tables.contains_key(t)
                    || !(1..=users).contains(u)
                    || *m == 0
                    || m & !PRIVILEGE_MASK != 0
            })
            || s.packages.len() as u64 > self.position.seq
            || s.packages
                .iter()
                .any(|i| !(1..=schemas).contains(&i.schema_id))
            || !s
                .packages
                .iter()
                .map(|i| (i.schema_id, &i.name))
                .is_sorted_by(|a, b| a < b)
        {
            return Err(CHECKPOINT);
        }
        for ((table, binding), (&id, def)) in s.tables.iter().zip(&r.bindings).zip(&self.tables) {
            if table.object_id != id
                || *binding != (id, def.schema_id)
                || !(1..=schemas).contains(&def.schema_id)
                || r.schemas[def.schema_id as usize - 1].1 != def.schema
                || !table
                    .rows
                    .iter()
                    .map(|r| r.number)
                    .is_sorted_by(|a, b| a < b)
            {
                return Err(CHECKPOINT);
            }
            for row in &table.rows {
                if row.number >= def.next
                    || row.change == 0
                    || !(1..=self.position.last_tx).contains(&row.author)
                    || !(1..=self.position.seq).contains(&row.commit)
                {
                    return Err(CHECKPOINT);
                }
                check_values(&def.columns, &row.values).map_err(|_| CHECKPOINT)?;
            }
        }
        Ok(())
    }

    pub fn encode_checkpoint(&self, snapshot: &Snapshot) -> Result<Vec<u8>, Error> {
        self.check_snapshot(snapshot)?;
        let mut bytes = vec![0; HEADER];
        rights::encode(&snapshot.rights, |part| {
            bytes.extend_from_slice(part);
            Ok(())
        })?;
        for (table, (&id, def)) in snapshot.tables.iter().zip(&self.tables) {
            let mut body = definition(id, def)?;
            body.extend_from_slice(&(table.rows.len() as u64).to_le_bytes());
            record(&mut bytes, &body)?;
            for row in &table.rows {
                body.clear();
                for n in [row.number as u64, row.author, row.change, row.commit] {
                    body.extend_from_slice(&n.to_le_bytes());
                }
                V::put(&mut body, &row.values, true)?;
                record(&mut bytes, &body)?;
            }
        }
        bytes.extend_from_slice(&(snapshot.packages.len() as u64).to_le_bytes());
        for package in &snapshot.packages {
            record(&mut bytes, package.bytes())?;
        }
        let header = self.checkpoint_header(bytes.len() - HEADER);
        bytes[..HEADER].copy_from_slice(&header);
        bytes.extend_from_slice(&crc32fast::hash(&bytes).to_le_bytes());
        Ok(bytes)
    }

    pub fn decode_checkpoint(&self, bytes: &[u8]) -> Result<Snapshot, Error> {
        if bytes.len() < HEADER + 4 {
            return Err(CHECKPOINT);
        }
        let (data, crc) = bytes.split_at(bytes.len() - 4);
        if data[..HEADER] != self.checkpoint_header(data.len() - HEADER)
            || crc != crc32fast::hash(data).to_le_bytes()
        {
            return Err(CHECKPOINT);
        }
        let mut stream = data[HEADER..].take((data.len() - HEADER) as u64);
        let rights =
            rights::decode(&mut stream, self.tables.len() as u64).map_err(|_| CHECKPOINT)?;
        let mut input = stream.into_inner();
        let mut tables = Vec::new();
        for (&id, def) in &self.tables {
            let mut body = next_record(&mut input)?;
            let expected = definition(id, def)?;
            if take(&mut body, expected.len())? != expected {
                return Err(CHECKPOINT);
            }
            let count = number(&mut body)?;
            if !body.is_empty() || count > def.next as u64 {
                return Err(CHECKPOINT);
            }
            let mut rows = Vec::new();
            for _ in 0..count {
                let mut data = next_record(&mut input)?;
                rows.push(Row {
                    number: usize::try_from(number(&mut data)?).map_err(|_| CHECKPOINT)?,
                    author: number(&mut data)?,
                    change: number(&mut data)?,
                    commit: number(&mut data)?,
                    values: decode::Reader::typed_values(data, &def.columns)
                        .map_err(|_| CHECKPOINT)?,
                });
            }
            tables.push(Table {
                object_id: id,
                rows,
            });
        }
        let count = number(&mut input)?;
        if count > self.position.seq {
            return Err(CHECKPOINT);
        }
        let mut packages = Vec::new();
        for _ in 0..count {
            packages
                .push(PackageImage::from_bytes(next_record(&mut input)?).map_err(|_| CHECKPOINT)?);
        }
        if !input.is_empty() {
            return Err(CHECKPOINT);
        }
        let snapshot = Snapshot {
            rights,
            tables,
            packages,
        };
        self.check_snapshot(&snapshot)?;
        Ok(snapshot)
    }
}
