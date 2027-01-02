use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

const DB: &str = "altora.db";
const WAL: &str = "altora.wal";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self(
            std::env::temp_dir().join(format!("altora-profile-{:016x}", getrandom::u64().unwrap())),
        )
    }

    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }

    fn reject(&self, open: impl Fn(&Path) -> Result<Database, OpenError>, code: &str) {
        let before = self.files();
        for _ in 0..2 {
            let error = open(&self.0).err().expect("открыта несовместимая база");
            assert_eq!(error.error.code(), code);
            assert_eq!(error.group_lsn, None);
            assert_eq!(self.files(), before);
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn typed_profiles_reject_each_other_before_discarding_a_torn_group() {
    let dir = Dir::new();
    let path = &dir.0;
    let db = Database::create_typed_functions(path).unwrap();
    let id = db.id();
    assert_eq!(
        Database::open_typed_functions(path).err().unwrap().code(),
        "DATABASE_BUSY"
    );
    assert_eq!(
        Database::create_typed_functions(path).err().unwrap().code(),
        "DATABASE_EXISTS"
    );
    drop(db);

    let header = fs::read(path.join(DB)).unwrap();
    let mut wal = fs::read(path.join(WAL)).unwrap();
    assert_eq!(&header[..12], b"AltoraDB\x04\x00\x20\x00");
    assert_eq!(&wal[..12], b"AltoraWL\x05\x00\x20\x00");
    assert_eq!(header[12..28], wal[12..28]);
    for bytes in [&header, &wal] {
        assert_eq!(bytes[28..], crc32fast::hash(&bytes[..28]).to_le_bytes());
    }
    wal.push(56);
    fs::write(path.join(WAL), &wal).unwrap();
    dir.reject(
        |p| Database::open_with_diagnostics(p),
        "UNSUPPORTED_DATABASE_FORMAT",
    );
    dir.reject(
        |p| Database::open_typed_with_diagnostics(p),
        "UNSUPPORTED_DATABASE_FORMAT",
    );
    let reject = |code| dir.reject(|p| Database::open_typed_functions_with_diagnostics(p), code);
    let mut bad = header.clone();
    bad[31] ^= 1;
    fs::write(path.join(DB), &bad).unwrap();
    reject("INVALID_DATABASE_HEADER");
    fs::write(path.join(DB), &header).unwrap();
    for (at, code) in [
        (8, "UNSUPPORTED_JOURNAL_FORMAT"),
        (12, "JOURNAL_DATABASE_MISMATCH"),
        (31, "INVALID_JOURNAL_HEADER"),
    ] {
        let mut bad = wal.clone();
        bad[at] ^= 1;
        if at < 28 {
            let crc = crc32fast::hash(&bad[..28]);
            bad[28..32].copy_from_slice(&crc.to_le_bytes());
        }
        fs::write(path.join(WAL), bad).unwrap();
        reject(code);
    }

    // Тот же хвост при правильных заголовках действительно отбрасывается.
    fs::write(path.join(WAL), &wal).unwrap();
    assert_eq!(Database::open_typed_functions(path).unwrap().id(), id);
    assert_eq!(fs::read(path.join(WAL)).unwrap(), &wal[..32]);

    let old = Dir::new();
    let old_id = Database::create_typed(&old.0).unwrap().id();
    let mut bytes = fs::read(old.0.join(WAL)).unwrap();
    bytes.push(56);
    fs::write(old.0.join(WAL), bytes).unwrap();
    old.reject(
        |p| Database::open_typed_functions_with_diagnostics(p),
        "UNSUPPORTED_DATABASE_FORMAT",
    );
    assert_eq!(Database::open_typed(&old.0).unwrap().id(), old_id);
}

#[test]
fn v5_replays_bindings_privileges_and_typed_rows() {
    let dir = Dir::new();
    {
        let instance = Instance::new(Database::create_typed_functions(&dir.0).unwrap()).unwrap();
        instance.create_principal("ada").unwrap();
        let mut owner = instance.open_session().unwrap();
        owner
            .execute_ddl("create table t(v number(5,2), d date)")
            .unwrap();
        owner.execute_insert("insert into t values (cast(12.34 as number(5,2)), to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS'))", &[]).unwrap();
        owner
            .grant(&owner.table("t").unwrap(), "ada", &[Privilege::Select])
            .unwrap();
    }
    let before = dir.files();
    let instance = Instance::new(Database::open_typed_functions(&dir.0).unwrap()).unwrap();
    let mut ada = instance.open_session_as("ada").unwrap();
    assert!(ada.typed_columns());
    let (stmt, _) = ada.prepare_v7("select v, d from altora.t").unwrap();
    let cursor = ada.execute_result(stmt, &[]).unwrap();
    assert_eq!(
        ada.fetch_result(cursor, 2).unwrap(),
        [[
            ResultValue::Decimal(1234),
            ResultValue::Date(crate::Date::new(2024, 2, 29, 23, 59, 59).unwrap())
        ]]
    );
    assert_eq!(dir.files(), before);
}
