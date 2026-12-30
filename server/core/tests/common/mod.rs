use std::{fs, path::Path};

/// Самостоятельная фикстура исходного формата ALT-44 без журнала.
pub fn create_v1(dir: &Path) {
    fs::create_dir(dir).unwrap();
    let mut header = *b"AltoraDB\x01\x00\x20\x00synthetic-id-001\0\0\0\0";
    let crc = crc32fast::hash(&header[..28]);
    header[28..].copy_from_slice(&crc.to_le_bytes());
    fs::write(dir.join("altora.db"), header).unwrap();
}
