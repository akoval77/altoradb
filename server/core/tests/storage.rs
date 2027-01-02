mod common;

#[path = "common/wal_v1.rs"]
mod wal_v1;
use altora_core::{Database, Instance};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let dir = env::temp_dir().join(format!("altora-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("db")
    }

    fn child_report(&self) -> String {
        let status = Command::new(env::current_exe().unwrap())
            .args(["--exact", "ownership_across_processes"])
            .env("ALTORA_TEST_SANDBOX", &self.0)
            .status()
            .unwrap();
        assert!(status.success());
        let report = self.0.join("report");
        let result = fs::read_to_string(&report).unwrap();
        fs::remove_file(report).unwrap();
        result
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn ownership_across_processes() {
    if let Some(dir) = env::var_os("ALTORA_TEST_SANDBOX") {
        let dir = Path::new(&dir);
        let report = match Database::open(dir.join("db")).and_then(Instance::new) {
            Ok(instance) => format!("{:?}\n{:?}", instance.database_id(), instance.id()),
            Err(error) => error.code().to_owned(),
        };
        fs::write(dir.join("report"), report).unwrap();
        return;
    }

    let sandbox = Sandbox::new();
    let db = Database::create(sandbox.db()).unwrap();
    let id = db.id();
    assert_eq!(
        Database::open(sandbox.db()).err().unwrap().code(),
        "DATABASE_BUSY"
    );
    let instance = Instance::new(db).unwrap();
    let first = instance.id();
    let a = instance.open_session().unwrap();
    let b = instance.open_session().unwrap();
    drop(instance);
    drop(a);
    assert_eq!(sandbox.child_report(), "DATABASE_BUSY");
    assert_eq!(b.database_id(), id);
    drop(b);

    let report = sandbox.child_report();
    let (database, second) = report.split_once('\n').unwrap();
    assert_eq!(database, format!("{id:?}"));
    assert_ne!(second, format!("{first:?}"));

    let reopened = Instance::new(Database::open(sandbox.db()).unwrap()).unwrap();
    assert_eq!(reopened.database_id(), id);
    assert_ne!(reopened.id(), first);
    assert_ne!(format!("{:?}", reopened.id()), second);
    assert_eq!(sandbox.child_report(), "DATABASE_BUSY");
}

#[test]
fn independent_databases() {
    let sandbox = Sandbox::new();
    let disk = Database::create(sandbox.db()).unwrap();
    let other = Database::create(sandbox.0.join("other")).unwrap();
    assert_ne!(disk.id(), other.id());

    let a = Instance::new(Database::new().unwrap()).unwrap();
    let b = Instance::new(Database::new().unwrap()).unwrap();
    assert_ne!(a.database_id(), b.database_id());
    assert_ne!(a.id(), b.id());
    assert_ne!(a.database_id(), disk.id());
    assert_ne!(b.database_id(), disk.id());
    let mut a = a.open_session().unwrap();
    let b = b.open_session().unwrap();
    let stmt = a.prepare("select 1 from dual").unwrap();
    assert_eq!(b.describe(stmt).unwrap_err().code(), "NO_STATEMENT");
}

#[test]
fn open_never_creates_and_create_never_replaces() {
    let sandbox = Sandbox::new();
    let db = sandbox.db();
    assert_eq!(
        Database::open(&db).err().unwrap().code(),
        "DATABASE_NOT_FOUND"
    );
    assert!(!db.exists());
    fs::create_dir(&db).unwrap();
    assert_eq!(
        Database::create(&db).err().unwrap().code(),
        "DATABASE_EXISTS"
    );
    assert_eq!(
        Database::open(&db).err().unwrap().code(),
        "DATABASE_NOT_FOUND"
    );
    assert_eq!(fs::read_dir(&db).unwrap().count(), 0);
}

fn checksum(header: &mut [u8]) {
    let crc = crc32fast::hash(&header[..28]);
    header[28..].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn format_and_corruption() {
    let sandbox = Sandbox::new();
    let db = sandbox.db();
    let id = Database::create(&db).unwrap().id();
    let path = db.join("altora.db");
    let valid = fs::read(&path).unwrap();
    assert_eq!(valid.len(), 32);
    assert_eq!(&valid[..12], b"AltoraDB\x02\x00\x20\x00");
    assert_eq!(valid[28..], crc32fast::hash(&valid[..28]).to_le_bytes());

    let reject = |bytes: &[u8], code| {
        fs::write(&path, bytes).unwrap();
        assert_eq!(Database::open(&db).err().unwrap().code(), code);
        assert_eq!(
            Database::create(&db).err().unwrap().code(),
            "DATABASE_EXISTS"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    };

    let invalid = "INVALID_DATABASE_HEADER";
    let mut unknown = valid.clone();
    unknown[8..10].copy_from_slice(&3u16.to_le_bytes());
    checksum(&mut unknown);
    reject(&unknown, "UNSUPPORTED_DATABASE_FORMAT");
    for offset in [0, 10] {
        let mut damaged = valid.clone();
        damaged[offset] ^= 1;
        checksum(&mut damaged);
        reject(&damaged, invalid);
    }
    for offset in [8, 12, 27, 31] {
        let mut damaged = valid.clone();
        damaged[offset] ^= 1;
        reject(&damaged, invalid);
    }
    reject(&valid[..0], invalid);
    reject(&valid[..31], invalid);
    let mut oversized = valid.clone();
    oversized.push(0);
    reject(&oversized, invalid);

    fs::write(&path, valid).unwrap();
    assert_eq!(Database::open(db).unwrap().id(), id);
}

#[test]
fn journal_header_is_never_repaired_but_a_torn_prefix_is_removed() {
    let sandbox = Sandbox::new();
    let db = sandbox.db();
    let id = Database::create(&db).unwrap().id();
    let header = fs::read(db.join("altora.db")).unwrap();
    let path = db.join("altora.wal");
    let valid = fs::read(&path).unwrap();
    assert_eq!(valid.len(), 32);
    assert_eq!(&valid[..12], b"AltoraWL\x02\x00\x20\x00");
    assert_eq!(valid[12..28], header[12..28]);
    assert_eq!(valid[28..], crc32fast::hash(&valid[..28]).to_le_bytes());

    fs::remove_file(&path).unwrap();
    assert_eq!(
        Database::open(&db).err().unwrap().code(),
        "JOURNAL_NOT_FOUND"
    );
    assert!(!path.exists());
    fs::create_dir(&path).unwrap();
    assert_eq!(
        Database::open(&db).err().unwrap().code(),
        "INVALID_JOURNAL_HEADER"
    );
    fs::remove_dir(&path).unwrap();

    let reject = |bytes: &[u8], code| {
        fs::write(&path, bytes).unwrap();
        assert_eq!(Database::open(&db).err().unwrap().code(), code);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(db.join("altora.db")).unwrap(), header);
    };
    for len in [0, 1, 31] {
        reject(&valid[..len], "INVALID_JOURNAL_HEADER");
    }
    for (offset, expected) in [
        (0, "INVALID_JOURNAL_HEADER"),
        (8, "UNSUPPORTED_JOURNAL_FORMAT"),
        (10, "INVALID_JOURNAL_HEADER"),
        (12, "JOURNAL_DATABASE_MISMATCH"),
        (31, "INVALID_JOURNAL_HEADER"),
    ] {
        let mut damaged = valid.clone();
        damaged[offset] ^= 2;
        if offset < 28 {
            checksum(&mut damaged);
        }
        reject(&damaged, expected);
    }
    let mut tail = valid.clone();
    tail.push(56);
    fs::write(&path, &tail).unwrap();
    for _ in 0..2 {
        assert_eq!(Database::open(&db).unwrap().id(), id);
        assert_eq!(fs::read(&path).unwrap(), valid);
    }
}

#[cfg(unix)]
#[test]
fn journal_cannot_be_shared_by_a_link() {
    let sandbox = Sandbox::new();
    let db = sandbox.db();
    drop(Database::create(&db).unwrap());
    let path = db.join("altora.wal");
    let original = sandbox.0.join("shared");
    fs::rename(&path, &original).unwrap();
    let valid = fs::read(&original).unwrap();
    std::os::unix::fs::symlink(&original, &path).unwrap();
    assert_eq!(
        Database::open(&db).err().unwrap().code(),
        "INVALID_JOURNAL_HEADER"
    );
    fs::remove_file(&path).unwrap();
    fs::hard_link(&original, &path).unwrap();
    assert_eq!(
        Database::open(&db).err().unwrap().code(),
        "INVALID_JOURNAL_HEADER"
    );
    assert_eq!(fs::read(original).unwrap(), valid);
}

fn assert_read_only(db: Database, code: &str) {
    let instance = Instance::new(db).unwrap();
    assert_eq!(instance.create_principal("P").unwrap_err().code(), code);
    assert_eq!(
        instance.create_schema("S", "ALTORA").unwrap_err().code(),
        code
    );
    let mut session = instance.open_session().unwrap();
    let select = session.prepare("select 1 from dual").unwrap();
    let cursor = session.execute(select, &[]).unwrap();
    assert_eq!(session.fetch(cursor, 1).unwrap().len(), 1);
    assert_eq!(
        session
            .execute_ddl("create table t (n number)")
            .unwrap_err()
            .code(),
        code
    );
    session.enable_transactions();
    assert_eq!(session.savepoint("P").unwrap_err().code(), code);
    assert_eq!(session.commit().unwrap_err().code(), code);
    session.rollback().unwrap();
    assert_eq!(session.table("t").unwrap_err().code(), "NO_TABLE");
}

#[test]
fn legacy_header_is_read_only_and_never_adds_a_journal() {
    let sandbox = Sandbox::new();
    let db = sandbox.db();
    common::create_v1(&db);
    let header = fs::read(db.join("altora.db")).unwrap();
    let wal = db.join("altora.wal");
    let first = Database::open(&db).unwrap();
    let id = first.id();
    assert_eq!(Database::open(&db).err().unwrap().code(), "DATABASE_BUSY");
    assert_read_only(first, "DATABASE_UPGRADE_REQUIRED");
    assert_eq!(Database::open(&db).unwrap().id(), id);
    assert!(!wal.exists());
    fs::write(&wal, b"unexpected").unwrap();
    assert_eq!(
        Database::open(&db).err().unwrap().code(),
        "UNEXPECTED_JOURNAL"
    );
    assert_eq!(fs::read(wal).unwrap(), b"unexpected");
    assert_eq!(fs::read(db.join("altora.db")).unwrap(), header);
}

#[test]
fn disk_writes_and_recovers_reference_groups_without_rewriting_wal() {
    let sandbox = Sandbox::new();
    let db = sandbox.db();
    drop(wal_v1::create(&db));
    let path = db.join("altora.wal");
    let header = fs::read(&path).unwrap();
    let instance = Instance::new(Database::open(&db).unwrap()).unwrap();
    let mut session = instance.open_session().unwrap();
    session
        .execute_ddl("create table t (n number primary key)")
        .unwrap();
    session
        .execute_insert("insert into t values (42)", &[])
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..32], header);
    assert_eq!(bytes.len(), 354);
    for (lsn, crc) in [
        (32, 0xf169093du32),
        (88, 0x027a0a68),
        (164, 0x51438200),
        (212, 0xdc3e6102),
        (278, 0xe708c85a),
    ] {
        assert_eq!(bytes[lsn + 28..lsn + 32], crc.to_le_bytes());
    }
    drop(session);
    drop(instance);
    for _ in 0..2 {
        let opened = Instance::new(Database::open(&db).unwrap()).unwrap();
        let s = opened.open_session().unwrap();
        let t = s.table("t").unwrap();
        assert_eq!(s.row_snapshot(&t).unwrap().scan().len(), 1);
        assert!(s
            .row_by_key(&t, &altora_core::Value::Number(42))
            .unwrap()
            .is_some());
    }
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn exact_columns_are_rejected_on_disk_before_implicit_commit() {
    for packages in [false, true] {
        let dir = Sandbox::new();
        let db = if packages {
            Database::create_with_packages(dir.db())
        } else {
            Database::create(dir.db())
        };
        {
            let mut s = Instance::new(db.unwrap()).unwrap().open_session().unwrap();
            s.enable_transactions();
            s.execute_ddl("create table guard(id number primary key)")
                .unwrap();
            s.execute_insert("insert into guard values(1)", &[])
                .unwrap();
            s.savepoint("p").unwrap();
            for kind in ["date", "number(5,2)"] {
                assert_eq!(
                    s.execute_ddl(&format!("create table t(n {kind})"))
                        .unwrap_err()
                        .code(),
                    "SYNTAX"
                );
                s.rollback_to("p").unwrap();
            }
            s.rollback().unwrap();
        }
        let s = Instance::new(Database::open(dir.db()).unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        assert_eq!(s.table("t").unwrap_err().code(), "NO_TABLE");
        assert!(s
            .row_by_key(&s.table("guard").unwrap(), &altora_core::Value::Number(1))
            .unwrap()
            .is_none());
    }
}

#[cfg(feature = "typed-codec")]
#[test]
fn normal_open_rejects_typed_headers_before_touching_the_tail() {
    use altora_core::typed_codec::{headers, Journal, Rights, Snapshot};
    let sandbox = Sandbox::new();
    let dir = sandbox.db();
    fs::create_dir(&dir).unwrap();
    let (db, wal) = headers([13; 16]);
    let journal = Journal::open(&db, &wal).unwrap();
    let snapshot = Snapshot {
        rights: Rights {
            principals: vec![(1, "ALTORA".into())],
            schemas: vec![(1, "ALTORA".into(), 1), (2, "APP".into(), 1)],
            ..Rights::default()
        },
        tables: Vec::new(),
        packages: Vec::new(),
    };
    let checkpoint = journal.encode_checkpoint(&snapshot).unwrap();
    assert_eq!(journal.decode_checkpoint(&checkpoint).unwrap(), snapshot);
    for (dv, wv, code) in [
        (4, 5, "UNSUPPORTED_DATABASE_FORMAT"),
        (2, 5, "UNSUPPORTED_JOURNAL_FORMAT"),
        (3, 4, "UNSUPPORTED_DATABASE_FORMAT"),
        (3, 3, "UNSUPPORTED_DATABASE_FORMAT"),
        (2, 4, "UNSUPPORTED_JOURNAL_FORMAT"),
        (2, 3, "INVALID_CHECKPOINT"),
    ] {
        let (mut db, mut wal) = (db, wal);
        db[8] = dv;
        wal[8] = wv;
        for bytes in [&mut db, &mut wal] {
            let crc = crc32fast::hash(&bytes[..28]);
            bytes[28..].copy_from_slice(&crc.to_le_bytes());
        }
        let bytes = [wal.as_slice(), &[56]].concat();
        fs::write(dir.join("altora.db"), db).unwrap();
        fs::write(dir.join("altora.wal"), &bytes).unwrap();
        let with_checkpoint = (dv, wv) == (2, 3);
        if with_checkpoint {
            fs::write(dir.join("altora.ckp"), &checkpoint).unwrap();
        }
        assert_eq!(Database::open(&dir).err().unwrap().code(), code);
        if with_checkpoint {
            assert_eq!(fs::read(dir.join("altora.ckp")).unwrap(), checkpoint);
        }
        assert_eq!(fs::read(dir.join("altora.db")).unwrap(), db);
        assert_eq!(fs::read(dir.join("altora.wal")).unwrap(), bytes);
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            2 + usize::from(with_checkpoint)
        );
    }
}
