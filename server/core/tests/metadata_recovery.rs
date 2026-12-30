//! Дисковые пользователи, владельцы и привилегии. Только одноразовые базы.
use altora_core::{
    Database, Error, Instance, Outcome,
    Privilege::{self, *},
    Session,
    Value::{Number, Text},
};
use std::{env, fs, path::PathBuf, sync::Arc};

const CREATE: &str = "create table t (n number primary key)";
const GRANTS: [Privilege; 3] = [Metadata, Select, Update];

struct Dir(PathBuf);

impl Dir {
    fn create() -> Self {
        let dir =
            Self(env::temp_dir().join(format!("altora-rights-{:016x}", getrandom::u64().unwrap())));
        drop(Database::create(&dir.0).unwrap());
        assert_eq!(dir.bytes()[8..10], 2u16.to_le_bytes());
        dir
    }

    fn open(&self) -> Arc<Instance> {
        Instance::new(Database::open_with_diagnostics(&self.0).unwrap()).unwrap()
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.0.join("altora.wal")).unwrap()
    }
    fn write(&self, bytes: &[u8]) {
        fs::write(self.0.join("altora.wal"), bytes).unwrap();
    }

    fn reject(&self, bytes: &[u8], lsn: usize) {
        self.write(bytes);
        for _ in 0..2 {
            let err = Database::open_with_diagnostics(&self.0).err().unwrap();
            assert_eq!(err.error.code(), "INVALID_JOURNAL");
            assert_eq!(err.group_lsn, Some(lsn as u64));
            assert_eq!(self.bytes(), bytes);
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[track_caller]
fn denied<T>(r: Result<T, Error>, code: &str) {
    assert_eq!(r.err().map(|e| e.code()), Some(code));
}

fn assert_row(s: &Session, name: &str, value: i64) {
    let table = s.table(name).unwrap();
    let rows = s.row_snapshot(&table).unwrap();
    assert_eq!(rows.scan().collect::<Vec<_>>(), [[Number(value)]]);
}

#[test]
fn grants_then_revocations_survive_two_restarts_and_recreation() {
    let dir = Dir::create();
    let (db_id, first, user, schema, extra, old_id) = {
        let db = dir.open();
        let user = db.create_principal("alpha").unwrap();
        db.create_principal("beta").unwrap();
        let extra = db.create_schema("extra", "alpha").unwrap();
        let mut a = db.open_session_as("alpha").unwrap();
        let mut b = db.open_session_as("beta").unwrap();
        for (session, n) in [(&mut a, 11), (&mut b, 22)] {
            session.execute_ddl(CREATE).unwrap();
            session
                .execute_insert("insert into t values (:n)", &[Number(n)])
                .unwrap();
        }
        a.execute_ddl("create table extra.u (n number)").unwrap();
        denied(b.table("alpha.t"), "NO_TABLE");
        denied(a.table("beta.t"), "NO_TABLE");
        let t = a.table("t").unwrap();
        a.grant(&t, "beta", &GRANTS).unwrap();
        let granted = dir.bytes();
        a.grant(&t, "beta", &[Select]).unwrap();
        a.revoke(&t, "beta", &[Delete]).unwrap();
        a.grant(&t, "alpha", &[Select]).unwrap();
        assert_eq!(dir.bytes(), granted);
        (db.database_id(), db.id(), user, a.schema_id(), extra, t.id)
    };
    let second = {
        let db = dir.open();
        assert_eq!(db.database_id(), db_id);
        assert_ne!(db.id(), first);
        let mut a = db.open_session_as("alpha").unwrap();
        let mut b = db.open_session_as("beta").unwrap();
        assert_eq!((a.principal_id(), a.schema_id()), (user, schema));
        let t = a.table("t").unwrap();
        assert_ne!(t.id, old_id);
        assert_row(&b, "t", 22);
        b.set_current_schema("extra").unwrap();
        assert_eq!(b.schema_id(), extra);
        denied(b.execute_ddl("drop table u"), "ACCESS_DENIED");
        b.set_current_schema("alpha").unwrap();
        let who = b.prepare("select user from dual").unwrap();
        let cursor = b.execute(who, &[]).unwrap();
        assert_eq!(b.fetch(cursor, 1).unwrap(), [[Text("BETA".into())]]);
        assert_row(&b, "t", 11);
        let read = b.prepare("select n from t").unwrap();
        assert_eq!(b.describe(read).unwrap().columns, ["N"]);
        let edit = b
            .prepare_statement("update t set n=33 where n=11")
            .unwrap()
            .0;
        denied(b.prepare_statement("insert into t values (4)"), "NO_TABLE");
        denied(b.prepare_statement("delete from t where n=11"), "NO_TABLE");
        b.enable_transactions();
        assert_eq!(b.execute_prepared(edit, &[]), Ok(Outcome::Affected(1)));
        assert_row(&b, "t", 33);
        b.rollback().unwrap();
        assert_row(&b, "t", 11);
        a.revoke(&t, "beta", &[Update]).unwrap();
        denied(b.execute_prepared(edit, &[]), "ACCESS_DENIED");
        denied(b.describe(edit), "ACCESS_DENIED");
        a.revoke(&t, "beta", &[Select]).unwrap();
        denied(b.describe(read), "ACCESS_DENIED");
        denied(b.execute(read, &[]), "ACCESS_DENIED");
        denied(b.prepare("select n from t"), "NO_TABLE");
        assert_eq!(b.table("t").unwrap(), t);
        a.revoke(&t, "beta", &[Metadata]).unwrap();
        denied(b.table("t"), "NO_TABLE");
        db.id()
    };
    {
        let db = dir.open();
        assert_eq!(db.database_id(), db_id);
        assert_ne!(db.id(), second);
        let mut a = db.open_session_as("alpha").unwrap();
        let b = db.open_session_as("beta").unwrap();
        assert_row(&a, "t", 11);
        assert_row(&b, "t", 22);
        denied(b.table("alpha.t"), "NO_TABLE");
        let t = a.table("t").unwrap();
        for action in GRANTS {
            assert_eq!(b.has_privilege(&t, action), Ok(false));
        }
        db.create_principal("gamma").unwrap();
        db.create_schema("next_schema", "gamma").unwrap();
        a.grant(&t, "beta", &GRANTS).unwrap();
        a.execute_ddl("drop table t").unwrap();
        a.execute_ddl(CREATE).unwrap();
        denied(b.table("alpha.t"), "NO_TABLE");
    }
    let db = dir.open();
    let mut g = db.open_session_as("gamma").unwrap();
    g.set_current_schema("next_schema").unwrap();
    g.execute_ddl(CREATE).unwrap();
    denied(
        db.open_session_as("beta").unwrap().table("alpha.t"),
        "NO_TABLE",
    );
}

fn sample(dir: &Dir) -> Vec<usize> {
    let db = dir.open();
    let mut starts = vec![dir.bytes().len()];
    db.create_principal("beta").unwrap();
    starts.push(dir.bytes().len());
    db.create_schema("extra", "beta").unwrap();
    starts.push(dir.bytes().len());
    let mut a = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    starts.push(dir.bytes().len());
    let t = a.table("t").unwrap();
    a.grant(&t, "beta", &GRANTS).unwrap();
    starts.push(dir.bytes().len());
    a.revoke(&t, "beta", &GRANTS).unwrap();
    starts.push(dir.bytes().len());
    starts
}

#[test]
fn every_cut_before_commit_retains_only_preceding_groups() {
    let dir = Dir::create();
    let starts = sample(&dir);
    let bytes = dir.bytes();
    for (i, pair) in starts.windows(2).enumerate() {
        let start = pair[0];
        for cut in start..pair[1] {
            dir.write(&bytes[..cut]);
            for _ in 0..2 {
                let db = dir.open();
                assert_eq!(dir.bytes(), bytes[..start], "cut {cut}");
                assert_eq!(db.open_session().unwrap().table("t").is_ok(), i >= 3);
                if i == 0 {
                    denied(db.open_session_as("beta"), "NO_PRINCIPAL");
                } else {
                    let mut b = db.open_session_as("beta").unwrap();
                    assert_eq!(b.set_current_schema("extra").is_ok(), i >= 2);
                    assert_eq!(b.table("altora.t").is_ok(), i == 4);
                }
            }
        }
    }
}

#[test]
fn torn_grant_must_reference_a_live_object_after_recreation() {
    let dir = Dir::create();
    let db = dir.open();
    db.create_principal("beta").unwrap();
    let mut owner = db.open_session().unwrap();
    owner.execute_ddl(CREATE).unwrap();
    owner.execute_ddl("drop table t").unwrap();
    owner.execute_ddl(CREATE).unwrap();
    let table = owner.table("t").unwrap();
    assert_eq!(table.version, 3);
    let start = dir.bytes().len();
    owner.grant(&table, "beta", &GRANTS).unwrap();
    drop((owner, db));
    let wal = dir.bytes();
    assert_eq!(wal[start + 24], 10);
    for n in 1..=7 {
        let mut cut = wal[..start + 32 + n].to_vec();
        cut[start + 32] = 1;
        dir.reject(&cut, start);
    }
    for n in 1..=8 {
        let mut cut = wal[..start + 40 + n].to_vec();
        cut[start + 40] = 1; // У владельца нет явных выдач.
        dir.reject(&cut, start);
    }
}

#[test]
fn torn_object_fields_distinguish_live_definitions_from_dropped_ones() {
    let dir = Dir::create();
    let db = dir.open();
    let mut owner = db.open_session().unwrap();
    owner.execute_ddl(CREATE).unwrap();
    let only_owner = dir.bytes();
    owner.execute_ddl("drop table t").unwrap();
    db.create_principal("beta").unwrap();
    let no_tables = dir.bytes();
    owner.execute_ddl(CREATE).unwrap();
    let grant = dir.bytes().len();
    owner
        .grant(&owner.table("t").unwrap(), "beta", &GRANTS)
        .unwrap();
    let state = dir.bytes().len();
    owner
        .execute_insert("insert into t values (42)", &[])
        .unwrap();
    let drop_table = dir.bytes().len();
    owner.execute_ddl("drop table t").unwrap();
    drop((owner, db));
    let wal = dir.bytes();
    for (start, kind) in [(grant, 10), (state, 3), (drop_table, 2)] {
        assert_eq!(wal[start + 24], kind);
        for len in 25..40 {
            let mut cut = wal[..start + len].to_vec();
            dir.write(&cut);
            drop(dir.open());
            assert_eq!(dir.bytes(), wal[..start]);
            if len > 32 {
                cut[start + 32] = 1;
                dir.reject(&cut, start);
            }
        }
        // После DROP нет живых объектов. Для GRANT недостаточно и
        // единственного пользователя, которому принадлежит сама таблица.
        for prefix in [&no_tables, &only_owner] {
            if kind != 10 && prefix == &only_owner {
                continue;
            }
            let mut cut = prefix.clone();
            let at = prefix.len();
            cut.extend_from_slice(&wal[start..start + 39]);
            cut[at + 8..at + 16].copy_from_slice(&(at as u64).to_le_bytes());
            cut[at + 32] = 1;
            for len in [25, 32, 33, 39] {
                dir.reject(&cut[..at + len], at);
            }
        }
    }
}

fn repair(bytes: &mut [u8], at: usize) {
    let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let mut hash = crc32fast::Hasher::new();
    hash.update(&bytes[at..at + 28]);
    hash.update(&bytes[at + 32..at + len]);
    bytes[at + 28..at + 32].copy_from_slice(&hash.finalize().to_le_bytes());
}

#[test]
fn forged_references_masks_and_pairs_fail_without_truncation() {
    let dir = Dir::create();
    let starts = sample(&dir);
    let bytes = dir.bytes();
    for (i, offset, field, wrong) in [
        (0, 0, 32, 7),
        (0, 45, 32, 7),
        (0, 45, 41, b'A'),
        (0, 45, 45, 1),
        (1, 0, 32, 3),
        (1, 0, 46, 7),
        (2, 56, 32, 2),
        (2, 56, 40, 2),
        (3, 0, 32, 2),
        (3, 0, 40, 9),
        (3, 0, 40, 1),
        (3, 0, 48, 32),
        (4, 0, 48, 21),
    ] {
        let mut bad = bytes.clone();
        let start = starts[i];
        let at = start + offset;
        let commit = starts[i + 1] - 76;
        bad[at + field] = wrong;
        repair(&mut bad, at);
        let crc = crc32fast::hash(&bad[start..commit]);
        bad[commit + 72..commit + 76].copy_from_slice(&crc.to_le_bytes());
        repair(&mut bad, commit);
        dir.reject(&bad, start);
        dir.reject(&bad[..commit], start);
        if at + field + 1 < commit {
            dir.reject(&bad[..at + field + 1], start);
        }
    }
    for (i, len) in [(0, 45), (2, 56)] {
        let start = starts[i];
        let mut cut = bytes[..start + len].to_vec();
        cut.extend_from_slice(&76u32.to_le_bytes());
        dir.reject(&cut, start);
    }
}

#[cfg(feature = "journal-test")]
#[test]
fn synced_grant_remains_hidden_until_publication() {
    use altora_core::journal_test::Step;
    let dir = Dir::create();
    let disk = Database::open(&dir.0).unwrap();
    let probe = disk.journal_probe().unwrap();
    let db = Instance::new(disk).unwrap();
    db.create_principal("beta").unwrap();
    let mut a = db.open_session().unwrap();
    let b = db.open_session_as("beta").unwrap();
    a.execute_ddl(CREATE).unwrap();
    let table = a.table("t").unwrap();
    let pause = probe.pause(3, Step::Synced);
    let worker = std::thread::spawn(move || a.grant(&table, "beta", &GRANTS));
    pause.wait();
    denied(b.table("altora.t"), "NO_TABLE");
    drop(pause);
    worker.join().unwrap().unwrap();
    assert!(b.table("altora.t").is_ok());
}

#[cfg(feature = "journal-test")]
#[test]
fn failed_metadata_append_blocks_writes_and_recovers_complete_commits_once() {
    use altora_core::journal_test::Fault;
    for (fault, complete) in [
        (Fault::WriteAfter(50), false),
        (Fault::BeforeSync, true),
        (Fault::AfterSync, true),
    ] {
        let dir = Dir::create();
        let disk = Database::open(&dir.0).unwrap();
        let probe = disk.journal_probe().unwrap();
        let db = Instance::new(disk).unwrap();
        probe.set_fault(Some((1, fault)));
        denied(
            db.create_principal("beta"),
            if complete {
                "JOURNAL_SYNC_FAILED"
            } else {
                "JOURNAL_WRITE_FAILED"
            },
        );
        denied(db.open_session_as("beta"), "NO_PRINCIPAL");
        denied(db.create_principal("gamma"), "RECOVERY_REQUIRED");
        drop(db);
        for _ in 0..2 {
            let db = dir.open();
            assert_eq!(db.open_session_as("beta").is_ok(), complete);
        }
    }
}

#[cfg(unix)]
mod checkpoint {
    use super::*;

    fn open(dir: &Dir, _tail: usize) -> Arc<Instance> {
        let db = Database::open_with_diagnostics(&dir.0).unwrap();
        #[cfg(feature = "journal-test")]
        assert_eq!(db.journal_probe().unwrap().replayed(), _tail);
        Instance::new(db).unwrap()
    }

    #[test]
    fn rights_in_snapshot_and_tail_match_full_wal() {
        for granted in [true, false] {
            let dir = Dir::create();
            let db = dir.open();
            let a_id = db.create_principal("alpha").unwrap();
            let b_id = db.create_principal("beta").unwrap();
            let extra = db.create_schema("extra", "alpha").unwrap();
            let mut a = db.open_session_as("alpha").unwrap();
            a.set_current_schema("extra").unwrap();
            a.execute_ddl(CREATE).unwrap();
            a.execute_insert("insert into t values (7)", &[]).unwrap();
            let t = a.table("t").unwrap();
            a.grant(&t, "beta", &GRANTS).unwrap();
            if !granted {
                a.revoke(&t, "beta", &GRANTS).unwrap();
            }
            let before = dir.bytes();
            db.checkpoint().unwrap();
            assert_eq!(dir.bytes(), before);
            drop((a, db));
            let db = open(&dir, 0);
            let mut a = db.open_session_as("alpha").unwrap();
            let b = db.open_session_as("beta").unwrap();
            assert_eq!((a.principal_id(), b.principal_id()), (a_id, b_id));
            a.set_current_schema("extra").unwrap();
            assert_eq!(a.schema_id(), extra);
            let fresh = a.table("t").unwrap();
            assert_ne!(t.id, fresh.id);
            assert_eq!(b.table("extra.t").is_ok(), granted);
            if granted {
                a.revoke(&fresh, "beta", &GRANTS).unwrap();
            } else {
                a.grant(&fresh, "beta", &GRANTS).unwrap();
            }
            drop((a, b, db));
            let wal = dir.bytes();
            for _ in 0..2 {
                let db = open(&dir, 1);
                let b = db.open_session_as("beta").unwrap();
                let a = db.open_session_as("alpha").unwrap();
                assert_row(&a, "extra.t", 7);
                assert_eq!(b.table("extra.t").is_ok(), !granted);
                assert_eq!(dir.bytes(), wal);
            }
            let db = dir.open();
            let mut a = db.open_session_as("alpha").unwrap();
            a.execute_ddl("drop table extra.t").unwrap();
            a.execute_ddl("create table extra.t (n number primary key)")
                .unwrap();
            let gamma = db.create_principal("gamma").unwrap();
            drop((a, db));
            let db = open(&dir, 4);
            db.checkpoint().unwrap();
            drop(db);
            for from_snapshot in [true, false] {
                if !from_snapshot {
                    fs::remove_file(dir.0.join("altora.ckp")).unwrap();
                }
                let db = dir.open();
                assert_eq!(db.open_session_as("gamma").unwrap().principal_id(), gamma);
                let b = db.open_session_as("beta").unwrap();
                let t = db
                    .open_session_as("alpha")
                    .unwrap()
                    .table("extra.t")
                    .unwrap();
                for right in GRANTS {
                    assert_eq!(b.has_privilege(&t, right), Ok(false));
                }
            }
        }
    }

    fn seal(bytes: &mut [u8]) {
        let end = bytes.len() - 4;
        let crc = crc32fast::hash(&bytes[..end]);
        bytes[end..].copy_from_slice(&crc.to_le_bytes());
    }

    fn reject(dir: &Dir, wal: &[u8], mut image: Vec<u8>) {
        seal(&mut image);
        let path = dir.0.join("altora.ckp");
        fs::write(&path, &image).unwrap();
        dir.write(wal);
        for _ in 0..2 {
            denied(Database::open(&dir.0), "INVALID_CHECKPOINT");
            assert_eq!(dir.bytes(), wal);
            assert_eq!(fs::read(&path).unwrap(), image);
        }
    }

    #[test]
    fn missing_forged_or_duplicate_rights_fail_even_after_checksum_repair() {
        let dir = Dir::create();
        sample(&dir);
        let db = dir.open();
        let mut s = db.open_session().unwrap();
        s.grant(&s.table("t").unwrap(), "beta", &GRANTS).unwrap();
        db.checkpoint().unwrap();
        drop((s, db));
        let image = fs::read(dir.0.join("altora.ckp")).unwrap();
        let mut wal = dir.bytes();
        wal.push(48); // при ошибке снимка не удаляем даже допустимый неполный хвост
                      // Два пользователя, четыре схемы, одна привязка и одна выдача.
        assert_eq!(image[8..12], [2, 0, 2, 0]);
        assert_eq!(image[80], 2);
        assert_eq!(image[88], 4);
        assert_eq!(image[274], 1);
        assert_eq!(image[298], 21);
        for (offset, wrong) in [
            (8, 1),
            (10, 1),
            (8, 3),
            (80, 3),
            (88, 5),
            (96, 3),
            (104, 255),
            (127, 1),
            (136, b'X'),
            (140, 3),
            (148, 0),
            (167, 2),
            (242, 1),
            (250, 0),
            (258, 2),
            (266, 2),
            (282, 2),
            (290, 1),
            (290, 3),
            (298, 0),
            (298, 1),
            (298, 32),
        ] {
            let mut bad = image.clone();
            assert_ne!(bad[offset], wrong, "offset {offset}");
            bad[offset] = wrong;
            reject(&dir, &wal, bad);
        }
        for copies in [0, 2] {
            let mut bad = image.clone();
            bad[274] = copies;
            bad.splice(282..299, image[282..299].repeat(copies as usize));
            let size = (bad.len() - 84) as u64;
            bad[64..72].copy_from_slice(&size.to_le_bytes());
            reject(&dir, &wal, bad);
        }
        let mut bad = image;
        bad.drain(80..299);
        let size = (bad.len() - 84) as u64;
        bad[64..72].copy_from_slice(&size.to_le_bytes());
        reject(&dir, &wal, bad);
    }

    #[test]
    fn otherwise_valid_checkpoint_and_wal_must_have_same_version() {
        let dir = Dir::create();
        let path = dir.0.join("altora.ckp");
        let v2 = dir.bytes();
        dir.open().checkpoint().unwrap();
        let image2 = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let mut v1 = v2.clone();
        v1[8] = 1;
        seal(&mut v1);
        dir.write(&v1);
        dir.open().checkpoint().unwrap();
        let image1 = fs::read(path).unwrap();
        reject(&dir, &v1, image2);
        reject(&dir, &v2, image1);
    }

    #[cfg(feature = "journal-test")]
    #[test]
    fn failed_checkpoint_replacement_preserves_revoke_and_whole_wal() {
        use altora_core::journal_test::Fault;
        for (fault, tail) in [(Fault::Rename, 1), (Fault::DirectorySync, 0)] {
            let dir = Dir::create();
            let db = Database::open(&dir.0).unwrap();
            let probe = db.journal_probe().unwrap();
            let db = Instance::new(db).unwrap();
            db.create_principal("beta").unwrap();
            let mut a = db.open_session().unwrap();
            a.execute_ddl(CREATE).unwrap();
            let t = a.table("t").unwrap();
            a.grant(&t, "beta", &GRANTS).unwrap();
            db.checkpoint().unwrap();
            a.revoke(&t, "beta", &GRANTS).unwrap();
            let wal = dir.bytes();
            probe.set_fault(Some((4, fault)));
            denied(db.checkpoint(), "STORAGE_IO");
            drop((a, db));
            for _ in 0..2 {
                let db = open(&dir, tail);
                denied(
                    db.open_session_as("beta").unwrap().table("altora.t"),
                    "NO_TABLE",
                );
                assert_eq!(dir.bytes(), wal);
            }
        }
    }
}
