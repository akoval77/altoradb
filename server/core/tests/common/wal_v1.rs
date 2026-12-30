//! База v2 с журналом v1, независимо от формата по умолчанию.
use altora_core::Database;
use std::{fs, path::Path};

pub fn create(dir: &Path) -> Database {
    drop(Database::create(dir).unwrap());
    let path = dir.join("altora.wal");
    let mut header = fs::read(&path).unwrap();
    assert_eq!(header.len(), 32);
    header[8..10].copy_from_slice(&1u16.to_le_bytes());
    let crc = crc32fast::hash(&header[..28]);
    header[28..].copy_from_slice(&crc.to_le_bytes());
    fs::write(path, header).unwrap();
    Database::open(dir).unwrap()
}
