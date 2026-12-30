//! Все каталоги одноразовые. Проверяем через публичный API и независимую разметку v1.
mod common;
#[path = "common/wal_v1.rs"]
mod wal_v1;
use altora_core::{Database, Instance};
use std::{env, fs, path::PathBuf, sync::Arc};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self(env::temp_dir().join(format!("altora-ckp-{:016x}", getrandom::u64().unwrap())))
    }

    fn open(&self) -> Arc<Instance> {
        Instance::new(Database::open_with_diagnostics(&self.0).unwrap()).unwrap()
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        fs::write(self.0.join(name), bytes).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const WAL: &str = "altora.wal";
const CKP: &str = "altora.ckp";
const DB: &str = "altora.db";

fn seal(bytes: &mut [u8]) {
    let end = bytes.len() - 4;
    let crc = crc32fast::hash(&bytes[..end]);
    bytes[end..].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn unsupported_storage_does_not_publish() {
    let temp = Instance::new(Database::new().unwrap()).unwrap();
    assert_eq!(
        temp.checkpoint().unwrap_err().code(),
        "CHECKPOINT_UNSUPPORTED"
    );
    let dir = Dir::new();
    common::create_v1(&dir.0);
    assert_eq!(
        dir.open().checkpoint().unwrap_err().code(),
        "DATABASE_UPGRADE_REQUIRED"
    );
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    dir.write(CKP, b"");
    assert!(Database::open(&dir.0).is_err());
}

#[test]
fn v1_reference_bytes() {
    // Эталон struct.pack и zlib.crc32 для T(N NUMBER PRIMARY KEY), N = 42.
    let hex = concat!(
        "416c746f7261435001000100000102030405060708090a0b0c0d0e0f62010000",
        "0000000002000000000000000200000000000000010000000000000065f199e4",
        "5a00000000000000010000000000000028000000010000000000000006414c54",
        "4f5241015401014e01020000010000000000000001000000000000002a000000",
        "0000000000000000020000000000000001000000000000000200000000000000",
        "01012a00000000000000a4b965ea"
    );
    let expected: Vec<_> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let dir = Dir::new();
    drop(wal_v1::create(&dir.0));
    for name in [DB, WAL] {
        let mut header = dir.read(name);
        header[12..28].copy_from_slice(&std::array::from_fn::<_, 16, _>(|i| i as u8));
        seal(&mut header);
        dir.write(name, &header);
    }
    {
        let db = dir.open();
        let mut s = db.open_session().unwrap();
        s.execute_ddl("create table t (n number primary key)")
            .unwrap();
        s.execute_insert("insert into t values (42)", &[]).unwrap();
        #[cfg(unix)]
        {
            db.checkpoint().unwrap();
            assert_eq!(dir.read(CKP), expected);
        }
        #[cfg(not(unix))]
        {
            assert_eq!(
                db.checkpoint().unwrap_err().code(),
                "CHECKPOINT_UNSUPPORTED"
            );
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        }
    }
    dir.write(CKP, &expected);
    let s = dir.open().open_session().unwrap();
    assert!(s
        .row_by_key(&s.table("t").unwrap(), &altora_core::Value::Number(42))
        .unwrap()
        .is_some());
}

#[cfg(unix)]
mod publication {
    use super::*;
    use altora_core::{
        Session,
        Value::{self, Null, Number, Text},
    };

    impl Dir {
        fn fresh() -> (Self, Arc<Instance>) {
            let dir = Self::new();
            let db = Instance::new(wal_v1::create(&dir.0)).unwrap();
            (dir, db)
        }

        fn reject(&self, wal: &[u8], ckp: &[u8]) -> altora_core::OpenError {
            self.write(WAL, wal);
            self.write(CKP, ckp);
            let err = Database::open_with_diagnostics(&self.0).err().unwrap();
            assert_eq!(self.read(WAL), wal);
            assert_eq!(self.read(CKP), ckp);
            err
        }
    }

    fn create(s: &mut Session) {
        s.execute_ddl("create table t (n number primary key)")
            .unwrap();
    }
    fn insert(s: &mut Session, n: i64) {
        s.execute_insert("insert into t values (:n)", &[Number(n)])
            .unwrap();
    }
    fn rows(s: &Session, t: &str) -> Vec<Vec<Value>> {
        s.row_snapshot(&s.table(t).unwrap())
            .unwrap()
            .scan()
            .map(<[Value]>::to_vec)
            .collect()
    }
    fn dml(s: &mut Session, sql: &str) {
        let p = s.prepare_dml(sql).unwrap();
        assert_eq!(s.execute_dml(&p, &[]), Ok(1));
    }
    fn num(bytes: &[u8], offset: usize) -> u64 {
        u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
    }
    fn replayed(dir: &Dir, _count: usize) -> Arc<Instance> {
        let db = Database::open_with_diagnostics(&dir.0).unwrap();
        #[cfg(feature = "journal-test")]
        assert_eq!(db.journal_probe().unwrap().replayed(), _count);
        Instance::new(db).unwrap()
    }

    #[test]
    fn committed_boundary_excludes_manual_edits_and_keeps_empty_table_state() {
        let (dir, db) = Dir::fresh();
        db.checkpoint().unwrap();
        let empty = dir.read(CKP);
        assert_eq!(empty.len(), 84);
        assert_eq!(num(&empty, 28), 32);
        drop(db);
        let db = replayed(&dir, 0);
        let mut s = db.open_session().unwrap();
        create(&mut s);
        db.checkpoint().unwrap();
        let before = dir.read(CKP);
        s.enable_transactions();
        insert(&mut s, 1);
        db.checkpoint().unwrap();
        assert_eq!(dir.read(CKP), before);
        assert_eq!(rows(&s, "t"), [[Number(1)]]);
        assert!(rows(&db.open_session().unwrap(), "t").is_empty());
        s.rollback().unwrap();
        db.checkpoint().unwrap();
        assert_eq!(dir.read(CKP), before);
        insert(&mut s, 2);
        dml(&mut s, "delete from t where n=2");
        s.commit().unwrap();
        db.checkpoint().unwrap();
        let after = dir.read(CKP);
        assert_eq!(num(&after, 108), 2);
        assert_eq!(num(&after, 116), 0);
        drop(s);
        drop(db);
        let db = replayed(&dir, 0);
        db.checkpoint().unwrap();
        assert_eq!(dir.read(CKP), after);
        let mut s = db.open_session().unwrap();
        insert(&mut s, 3);
        db.checkpoint().unwrap();
        assert_eq!(num(&dir.read(CKP), 128), 2);
    }

    #[test]
    fn suffix_replays_key_swap_drop_create_and_matches_full_log() {
        let (dir, db) = Dir::fresh();
        let mut s = db.open_session().unwrap();
        create(&mut s);
        insert(&mut s, 1);
        insert(&mut s, 2);
        s.execute_ddl("create table app.u (v number)").unwrap();
        let old = s.table("app.u").unwrap();
        let mut reader = db.open_session().unwrap();
        let p = reader.prepare("select n from t").unwrap();
        let cursor = reader.execute(p, &[]).unwrap();
        db.checkpoint().unwrap();
        s.enable_transactions();
        dml(&mut s, "update t set n=3 where n=1");
        dml(&mut s, "update t set n=1 where n=2");
        dml(&mut s, "update t set n=2 where n=3");
        s.commit().unwrap();
        s.execute_ddl("drop table app.u").unwrap();
        s.execute_ddl("create table app.u (v varchar2(10), x number)")
            .unwrap();
        s.execute_insert(
            "insert into app.u values (:v,:x)",
            &[Text("ёж".into()), Null],
        )
        .unwrap();
        s.commit().unwrap();
        assert_eq!(reader.fetch(cursor, 2).unwrap(), [[Number(1)], [Number(2)]]);
        drop((s, reader, db));
        let check = |db: Arc<Instance>| {
            let s = db.open_session().unwrap();
            assert_eq!(rows(&s, "t"), [[Number(2)], [Number(1)]]);
            assert_eq!(rows(&s, "app.u"), [[Text("ёж".into()), Null]]);
            assert_eq!(s.table("app.u").unwrap().version, old.version + 2);
            assert_ne!(s.table("app.u").unwrap().id, old.id);
            let t = s.table("t").unwrap();
            assert!(s.row_by_key(&t, &Number(2)).unwrap().is_some());
            assert!(s.row_by_key(&t, &Number(3)).unwrap().is_none());
        };
        check(replayed(&dir, 4));
        let db = replayed(&dir, 4);
        check(db.clone());
        insert(&mut db.open_session().unwrap(), 4);
        db.checkpoint().unwrap();
        let image = dir.read(CKP);
        drop(db);
        let db = replayed(&dir, 0);
        assert_eq!(rows(&db.open_session().unwrap(), "t").len(), 3);
        drop(db);
        fs::remove_file(dir.0.join(CKP)).unwrap();
        replayed(&dir, 9).checkpoint().unwrap();
        assert_eq!(dir.read(CKP), image);
    }

    #[test]
    fn damaged_or_inconsistent_checkpoint_never_allows_tail_repair() {
        let (dir, db) = Dir::fresh();
        let mut s = db.open_session().unwrap();
        create(&mut s);
        insert(&mut s, 42);
        insert(&mut s, 43);
        db.checkpoint().unwrap();
        drop((db, s));
        let mut wal = dir.read(WAL);
        wal.push(48);
        let image = dir.read(CKP);
        for end in 0..image.len() {
            dir.reject(&wal, &image[..end]);
        }
        for (offset, byte) in [
            (0, 0),
            (8, 2),
            (10, 2),
            (12, image[12] ^ 1),
            (28, 0),
            (36, 2),
            (44, 4),
            (52, 2),
            (60, image[60] ^ 1),
            (64, 0),
            (72, 2),
            (80, 255),
            (84, 0),
            (93, b'Z'),
            (100, b'A'),
            (104, 0),
            (108, 3),
            (116, 1),
            (124, 0),
            (128, 2),
            (136, 4),
            (144, 0),
            (152, 0),
            (160, 2),
            (161, 2),
            (174, 0),
            (208, 42),
        ] {
            let mut broken = image.clone();
            broken[offset] = byte;
            seal(&mut broken);
            dir.reject(&wal, &broken);
        }
        let mut broken = image.clone();
        broken.push(0);
        dir.reject(&wal, &broken);
        let mut broken = image.clone();
        broken[162] ^= 1;
        dir.reject(&wal, &broken);
        dir.write(CKP, &image);
        drop(replayed(&dir, 0));
        wal.pop();
        assert_eq!(dir.read(WAL), wal);
    }

    #[test]
    fn divergent_history_and_damaged_wal_fail_on_both_sides_of_boundary() {
        let (dir, db) = Dir::fresh();
        let mut s = db.open_session().unwrap();
        create(&mut s);
        let base = dir.read(WAL);
        insert(&mut s, 42);
        db.checkpoint().unwrap();
        let first = dir.read(WAL);
        let image = dir.read(CKP);
        insert(&mut s, 43);
        drop((s, db));
        let wal = dir.read(WAL);
        for offset in [214, 360] {
            let mut bad = wal.clone();
            bad[offset] ^= 1;
            let err = dir.reject(&bad, &image);
            assert_eq!(err.group_lsn, Some(if offset == 214 { 164 } else { 354 }));
        }
        dir.reject(&first[..first.len() - 1], &image);
        fs::remove_file(dir.0.join(CKP)).unwrap();
        dir.write(WAL, &base);
        insert(&mut dir.open().open_session().unwrap(), 44);
        let other = dir.read(WAL);
        assert_eq!(other.len(), first.len());
        assert_eq!(
            dir.reject(&other, &image).error.code(),
            "INVALID_CHECKPOINT"
        );
        dir.write(WAL, &wal[..wal.len() - 1]);
        let db = replayed(&dir, 0);
        assert_eq!(dir.read(WAL), first);
        db.checkpoint().unwrap();
        assert_eq!(dir.read(CKP), image);
    }

    #[test]
    fn rejects_links_and_stops_writes_on_boundary_mismatch() {
        let (dir, db) = Dir::fresh();
        let mut active = db.open_session().unwrap();
        create(&mut active);
        db.checkpoint().unwrap();
        active.enable_transactions();
        insert(&mut active, 1);
        let old = dir.read(CKP);
        let mut wal = dir.read(WAL);
        wal.push(48);
        dir.write(WAL, &wal);
        assert_eq!(db.checkpoint().unwrap_err().code(), "RECOVERY_REQUIRED");
        assert_eq!(
            db.open_session()
                .unwrap()
                .execute_ddl("create table t (n number)")
                .unwrap_err()
                .code(),
            "RECOVERY_REQUIRED"
        );
        assert_eq!(dir.read(CKP), old);
        assert!(!active.has_pending_writes().unwrap());
        drop((active, db));
        let saved = dir.0.join("other");
        fs::rename(dir.0.join(CKP), &saved).unwrap();
        let name = dir.0.join(CKP);
        std::os::unix::fs::symlink(&saved, &name).unwrap();
        assert!(Database::open(&dir.0).is_err());
        fs::remove_file(&name).unwrap();
        fs::hard_link(saved, name).unwrap();
        assert!(Database::open(&dir.0).is_err());
        assert_eq!(dir.read(WAL), wal);
    }

    #[cfg(feature = "journal-test")]
    use altora_core::journal_test::{Fault, Step};

    #[cfg(feature = "journal-test")]
    #[test]
    fn publication_failures_keep_complete_generation_and_wal() {
        let dir = Dir::new();
        let database = wal_v1::create(&dir.0);
        let probe = database.journal_probe().unwrap();
        let db = Instance::new(database).unwrap();
        let mut s = db.open_session().unwrap();
        create(&mut s);
        db.checkpoint().unwrap();
        let old = dir.read(CKP);
        insert(&mut s, 42);
        let wal = dir.read(WAL);
        let header = dir.read(DB);
        dir.write("altora.ckp.stale.tmp", b"stale");
        for fault in [
            Fault::ShortWrite(0),
            Fault::WriteAfter(80),
            Fault::BeforeSync,
            Fault::AfterSync,
            Fault::Rename,
        ] {
            probe.set_fault(Some((2, fault)));
            assert_eq!(db.checkpoint().unwrap_err().code(), "STORAGE_IO");
            assert_eq!(dir.read(CKP), old);
            assert_eq!(dir.read(WAL), wal);
            assert_eq!(dir.read(DB), header);
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 4);
        }
        probe.set_fault(Some((2, Fault::DirectorySync)));
        assert_eq!(db.checkpoint().unwrap_err().code(), "STORAGE_IO");
        let new = dir.read(CKP);
        assert_ne!(new, old);
        probe.set_fault(Some((2, Fault::ShortWrite(3))));
        let pause = probe.pause(2, Step::BeforeRename);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| db.checkpoint());
            assert_eq!(pause.wait().seq, 2);
            assert_eq!(rows(&s, "t"), [[Number(42)]]);
            drop(pause);
            worker.join().unwrap().unwrap();
        });
        assert_eq!(dir.read(CKP), new);
        assert_eq!(dir.read(WAL), wal);
        assert_eq!(dir.read(DB), header);
        assert_eq!(dir.read("altora.ckp.stale.tmp"), b"stale");
        drop((s, db));
        drop(replayed(&dir, 0));
    }

    #[cfg(feature = "journal-test")]
    const STAGE: &str = "ALTORA_CKP_STAGE";

    #[cfg(feature = "journal-test")]
    #[test]
    #[ignore = "дочерний процесс проверки прерывания checkpoint"]
    fn kill_target() {
        use std::io::Write;
        let step = match env::var(STAGE).as_deref() {
            Ok("BeforeRename") => Step::BeforeRename,
            Ok("Renamed") => Step::Renamed,
            Ok("DirectorySynced") => Step::DirectorySynced,
            _ => return,
        };
        let database = Database::open(".").unwrap();
        let seq = env::var("ALTORA_CKP_SEQ").unwrap().parse().unwrap();
        let pause = database.journal_probe().unwrap().pause(seq, step);
        let db = Instance::new(database).unwrap();
        let _worker = std::thread::spawn(move || db.checkpoint().unwrap());
        let event = pause.wait();
        println!("\nALTORA_CKP {:?}", event.step);
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().read_line(&mut String::new());
    }

    #[cfg(feature = "journal-test")]
    #[test]
    fn kill_during_first_publication_or_replacement() {
        for v2 in [false, true] {
            interrupt_publication(v2);
        }
    }

    #[cfg(feature = "journal-test")]
    fn interrupt_publication(v2: bool) {
        use altora_core::Privilege::{Metadata, Select, Update};
        use std::{
            io::{BufRead, BufReader},
            process::{Child, Command, Stdio},
            sync::mpsc,
            time::Duration,
        };
        struct Owner(Child);
        impl Drop for Owner {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        for replace in [false, true] {
            let source = Dir::new();
            let database = if v2 {
                Database::create(&source.0).unwrap()
            } else {
                wal_v1::create(&source.0)
            };
            let db = Instance::new(database).unwrap();
            let database_id = db.database_id();
            let instance_id = db.id();
            let schema = if v2 { "extra" } else { "altora" };
            let name = if v2 { "author" } else { "altora" };
            if v2 {
                db.create_principal(name).unwrap();
                db.create_schema(schema, name).unwrap();
            }
            let as_owner = |db: &Arc<Instance>| {
                let mut s = db.open_session_as(name).unwrap();
                s.set_current_schema(schema).unwrap();
                s
            };
            let mut s = as_owner(&db);
            let ids = (s.principal_id(), s.schema_id());
            create(&mut s);
            let t = s.table("t").unwrap();
            let grantee = v2.then(|| {
                let reader = db.create_principal("reader").unwrap();
                s.grant(&t, "reader", &[Metadata, Select, Update]).unwrap();
                reader
            });
            let base = if replace {
                db.checkpoint().unwrap();
                s.journal_position().unwrap().0
            } else {
                0
            };
            insert(&mut s, 42);
            if v2 {
                s.revoke(&t, "reader", &[Update]).unwrap();
            }
            let (seq, lsn) = s.journal_position().unwrap();
            drop((s, db));
            for step in [Step::BeforeRename, Step::Renamed, Step::DirectorySynced] {
                let dir = Dir::new();
                fs::create_dir(&dir.0).unwrap();
                for entry in fs::read_dir(&source.0).unwrap() {
                    let entry = entry.unwrap();
                    fs::copy(entry.path(), dir.0.join(entry.file_name())).unwrap();
                }
                let mut child = Owner(
                    Command::new(env::current_exe().unwrap())
                        .current_dir(&dir.0)
                        .args([
                            "--ignored",
                            "--exact",
                            "publication::kill_target",
                            "--nocapture",
                        ])
                        .env("ALTORA_CKP_SEQ", seq.to_string())
                        .env(STAGE, format!("{step:?}"))
                        .stdout(Stdio::piped())
                        .stdin(Stdio::piped())
                        .spawn()
                        .unwrap(),
                );
                let out = child.0.stdout.take().unwrap();
                let (send, recv) = mpsc::channel();
                let reader = std::thread::spawn(move || {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        if line == format!("ALTORA_CKP {step:?}") {
                            send.send(()).unwrap();
                            break;
                        }
                    }
                });
                recv.recv_timeout(Duration::from_secs(15)).unwrap();
                reader.join().unwrap();
                child.0.kill().unwrap();
                assert!(!child.0.wait().unwrap().success());
                let count = if step == Step::BeforeRename {
                    if replace {
                        assert_eq!(dir.read(CKP), source.read(CKP));
                    } else {
                        assert!(!dir.0.join(CKP).exists());
                    }
                    usize::try_from(seq - base).unwrap()
                } else {
                    assert!(dir.0.join(CKP).is_file());
                    0
                };
                let mut previous = (instance_id, t.id);
                for _ in 0..2 {
                    let db = replayed(&dir, count);
                    let owner = as_owner(&db);
                    assert_eq!(db.database_id(), database_id);
                    assert_eq!((owner.principal_id(), owner.schema_id()), ids);
                    assert_eq!(owner.journal_position().unwrap(), (seq, lsn));
                    let current = owner.table("t").unwrap();
                    assert_ne!(db.id(), previous.0);
                    assert_ne!(current.id, previous.1);
                    previous = (db.id(), current.id);
                    assert_eq!(current.schema, schema.to_ascii_uppercase());
                    assert_eq!(current.name, "T");
                    assert_eq!(current.version, t.version);
                    assert_eq!(current.columns, t.columns);
                    assert!(owner.has_privilege(&current, Update).unwrap());
                    assert_eq!(rows(&owner, "t"), [[Number(42)]]);
                    assert_eq!(
                        owner.row_by_key(&current, &Number(42)).unwrap().unwrap().1,
                        [Number(42)]
                    );
                    if let Some(id) = grantee {
                        let r = db.open_session_as("reader").unwrap();
                        assert_eq!(r.principal_id(), id);
                        assert_eq!(rows(&r, "extra.t"), [[Number(42)]]);
                        assert!(!r.has_privilege(&current, Update).unwrap());
                        assert!(!db
                            .open_session()
                            .unwrap()
                            .has_privilege(&current, Update)
                            .unwrap());
                    }
                    assert_eq!(dir.read(WAL), source.read(WAL));
                    assert_eq!(dir.read(DB), source.read(DB));
                }
                let end = {
                    let mut owner = as_owner(&dir.open());
                    insert(&mut owner, 43);
                    owner.execute_ddl("create table u (k number)").unwrap();
                    let pos = owner.journal_position().unwrap();
                    assert_eq!(pos.0, seq + 2);
                    assert!(pos.1 > lsn);
                    assert!(dir.read(WAL).starts_with(&source.read(WAL)));
                    pos
                };
                let db = replayed(&dir, count + 2);
                let owner = as_owner(&db);
                assert_eq!(owner.journal_position().unwrap(), end);
                assert_eq!(end.1, dir.read(WAL).len() as u64);
                assert_eq!(owner.table("u").unwrap().version, t.version + 1);
                assert_eq!(rows(&owner, "t"), [[Number(42)], [Number(43)]]);
                println!(
                    "checkpoint v2={v2} replace={replace} step={step:?} verified=2 continued=1"
                );
            }
        }
    }
}
