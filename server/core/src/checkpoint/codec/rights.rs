//! Секция v2. У записей 7 и 8 длина переменная, 9 и 10 имеют ровно
//! 16 и 17 байт. Совпадение с каталогом префикса проверяется до установки.
use super::{number, read, INVALID};
use crate::{journal::codec::PRIVILEGE_MASK, table_catalog::snapshot::Rights, Error};
use std::io::{Read, Take};

pub(crate) fn encode(
    rights: &Rights,
    mut write: impl FnMut(&[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let principals = (rights.principals.len() as u64).to_le_bytes();
    let schemas = (rights.schemas.len() as u64).to_le_bytes();
    write(&principals)?;
    write(&schemas)?;
    write(&principals)?;
    for (id, name) in &rights.principals {
        write(&((9 + name.len()) as u32).to_le_bytes())?;
        write(&id.to_le_bytes())?;
        write(&[name.len() as u8])?;
        write(name.as_bytes())?;
    }
    write(&schemas)?;
    for (id, name, owner) in &rights.schemas {
        write(&((17 + name.len()) as u32).to_le_bytes())?;
        write(&id.to_le_bytes())?;
        write(&[name.len() as u8])?;
        write(name.as_bytes())?;
        write(&owner.to_le_bytes())?;
    }
    write(&(rights.bindings.len() as u64).to_le_bytes())?;
    for (object, schema) in &rights.bindings {
        write(&object.to_le_bytes())?;
        write(&schema.to_le_bytes())?;
    }
    write(&(rights.grants.len() as u64).to_le_bytes())?;
    for (object, principal, mask) in &rights.grants {
        write(&object.to_le_bytes())?;
        write(&principal.to_le_bytes())?;
        write(&[*mask])?;
    }
    Ok(())
}

fn name(input: &mut Take<impl Read>, expected: u64, suffix: u32) -> Result<String, Error> {
    if input.limit() < 13 {
        return Err(INVALID);
    }
    let len = u32::from_le_bytes(read(input)?);
    let id = number(input)?;
    let n = read::<1>(input)?[0];
    if id != expected
        || !(1..=30).contains(&n)
        || len != 9 + u32::from(n) + suffix
        || input.limit() < u64::from(n) + u64::from(suffix)
    {
        return Err(INVALID);
    }
    let mut bytes = vec![0; usize::from(n)];
    input.read_exact(&mut bytes).map_err(|_| super::IO)?;
    String::from_utf8(bytes).map_err(|_| INVALID)
}

fn count(input: &mut Take<impl Read>, min: u64) -> Result<u64, Error> {
    if input.limit() < 8 {
        return Err(INVALID);
    }
    let n = number(input)?;
    if n > input.limit() / min {
        return Err(INVALID);
    }
    Ok(n)
}

pub(crate) fn decode(input: &mut Take<impl Read>, tables: u64) -> Result<Rights, Error> {
    if input.limit() < 48 {
        return Err(INVALID);
    }
    let mut rights = Rights::default();
    let users = number(input)?;
    let schemas = number(input)?;
    if users == 0 || schemas < 2 || count(input, 14)? != users {
        return Err(INVALID);
    }
    for id in 1..=users {
        rights.principals.push((id, name(input, id, 0)?));
    }
    if count(input, 22)? != schemas {
        return Err(INVALID);
    }
    for id in 1..=schemas {
        let name = name(input, id, 8)?;
        let owner = number(input)?;
        if !(1..=users).contains(&owner) {
            return Err(INVALID);
        }
        rights.schemas.push((id, name, owner));
    }
    if count(input, 16)? != tables {
        return Err(INVALID);
    }
    for _ in 0..tables {
        let object = number(input)?;
        let schema = number(input)?;
        if object == 0 || !(1..=schemas).contains(&schema) {
            return Err(INVALID);
        }
        rights.bindings.push((object, schema));
    }
    for _ in 0..count(input, 17)? {
        let object = number(input)?;
        let principal = number(input)?;
        let mask = read::<1>(input)?[0];
        if object == 0
            || !(1..=users).contains(&principal)
            || mask == 0
            || mask & !PRIVILEGE_MASK != 0
        {
            return Err(INVALID);
        }
        rights.grants.push((object, principal, mask));
    }
    Ok(rights)
}
