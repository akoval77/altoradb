//! Реальный журнал каждой проверки живёт только в её временном каталоге.
#[path = "common/wal_v1.rs"]
mod wal_v1;
use altora_core::{Database, Instance, Privilege, Session, Value::Number};
use std::{env, fs, path::PathBuf, sync::Arc};

const CREATE: &str = "create table t (n number primary key)";
const INSERT: &str = "insert into t values (:n)";

struct Dir(PathBuf);

impl Dir {
    fn create() -> (Self, Database) {
        let path =
            env::temp_dir().join(format!("altora-commit-{:016x}", getrandom::u64().unwrap()));
        let disk = Database::create(&path).unwrap();
        (Self(path), disk)
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.0.join("altora.wal")).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn manual(db: &Arc<Instance>) -> Session {
    let mut s = db.open_session().unwrap();
    s.enable_transactions();
    s
}

fn present(s: &Session, n: i64) -> bool {
    s.row_by_key(&s.table("t").unwrap(), &Number(n))
        .unwrap()
        .is_some()
}

fn change(s: &mut Session, sql: &str, count: u64) {
    let plan = s.prepare_dml(sql).unwrap();
    assert_eq!(s.execute_dml(&plan, &[]), Ok(count));
}

// Смещения и размеры по формату v1, независимо от кодека.
fn field(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

#[test]
fn manual_merges_two_tables_in_reverse_author_order_and_logs_only_final_edits() {
    let (dir, disk) = Dir::create();
    let db = Instance::new(disk).unwrap();
    let mut auto = db.open_session().unwrap();
    auto.execute_ddl(CREATE).unwrap();
    auto.execute_ddl("create table u (n number)").unwrap();
    for n in [1, 2] {
        auto.execute_insert(INSERT, &[Number(n)]).unwrap();
    }
    let start = dir.bytes();
    let mut a = manual(&db);
    let mut b = manual(&db);
    let mut c = manual(&db);
    change(&mut a, "update t set n=11 where n=1", 1);
    change(&mut a, "update t set n=12 where n=11", 1);
    a.savepoint("keep").unwrap();
    change(&mut a, "delete from t where n=12", 1);
    a.rollback_to("keep").unwrap();
    a.execute_insert("insert into u values (8)", &[]).unwrap();
    change(&mut b, "update t set n=22 where n=2", 1);
    c.savepoint("empty").unwrap();
    c.commit().unwrap();
    assert_eq!(dir.bytes(), start);
    b.commit().unwrap();
    assert!(present(&auto, 1) && present(&auto, 22));
    assert!(present(&a, 12) && present(&a, 22));
    let middle = dir.bytes();
    let first = &middle[start.len()..];
    assert_eq!(first.len(), 48 + 66 + 76);
    assert_eq!(
        (
            field(first, 16),
            field(first, 114 + 32),
            field(first, 114 + 56)
        ),
        (6, 5, 7)
    );
    a.commit().unwrap();
    let bytes = dir.bytes();
    let second = &bytes[middle.len()..];
    assert_eq!(second.len(), 2 * (48 + 66) + 76);
    for (base, object, change, value) in [(0, 1, 2, 12), (114, 2, 4, 8)] {
        assert_eq!((second[base + 24], field(second, base + 32)), (3, object));
        let put = &second[base + 48..];
        assert_eq!(
            (put[24], field(put, 48), field(put, 58)),
            (4, change, value)
        );
    }
    let commit = &second[228..];
    assert_eq!(
        (
            commit[24],
            field(commit, 16),
            field(commit, 32),
            field(commit, 56)
        ),
        (6, 5, 6, 7)
    );
    assert!(present(&auto, 12) && present(&auto, 22));
    assert_eq!(
        auto.row_snapshot(&auto.table("u").unwrap())
            .unwrap()
            .scan()
            .len(),
        1
    );
    drop((a, b, c, auto, db));
    for _ in 0..2 {
        let reopened = Instance::new(Database::open(&dir.0).unwrap()).unwrap();
        let s = reopened.open_session().unwrap();
        assert!(present(&s, 12) && present(&s, 22) && !present(&s, 1) && !present(&s, 2));
        assert_eq!(
            s.row_snapshot(&s.table("u").unwrap()).unwrap().scan().len(),
            1
        );
        assert_eq!(dir.bytes(), bytes);
    }
}

#[test]
fn empty_groups_rollbacks_disconnect_and_unsupported_metadata_do_not_append() {
    let dir = Dir(env::temp_dir().join(format!("altora-v1-{:016x}", getrandom::u64().unwrap())));
    let disk = wal_v1::create(&dir.0);
    let db = Instance::new(disk).unwrap();
    let mut auto = db.open_session().unwrap();
    auto.execute_ddl(CREATE).unwrap();
    let start = dir.bytes();
    let table = auto.table("t").unwrap();
    let code = "UNSUPPORTED_JOURNAL_METADATA";
    assert_eq!(db.create_principal("beta").unwrap_err().code(), code);
    assert_eq!(
        db.create_schema("other", "altora").unwrap_err().code(),
        code
    );
    assert_eq!(
        auto.grant(&table, "beta", &[Privilege::Select])
            .unwrap_err()
            .code(),
        code
    );
    assert_eq!(
        auto.revoke(&table, "beta", &[Privilege::Select])
            .unwrap_err()
            .code(),
        code
    );
    assert!(db.open_session_as("beta").is_err());
    change(&mut auto, "delete from t where n=1", 0);
    let mut a = manual(&db);
    a.commit().unwrap();
    a.savepoint("keep").unwrap();
    let skipped = a.execute_insert(INSERT, &[Number(1)]).unwrap();
    a.rollback_to("keep").unwrap();
    a.commit().unwrap();
    a.execute_insert(INSERT, &[Number(1)]).unwrap();
    a.rollback().unwrap();
    a.execute_insert(INSERT, &[Number(1)]).unwrap();
    drop(a);
    assert_eq!(dir.bytes(), start);
    let id = auto.execute_insert(INSERT, &[Number(1)]).unwrap();
    assert_ne!(id, skipped);
    let bytes = dir.bytes();
    let group = &bytes[start.len()..];
    assert_eq!((field(group, 40), field(group, 48 + 40)), (4, 3));
    assert!(auto.execute_insert(INSERT, &[Number(1)]).is_err());
    assert_eq!(dir.bytes(), bytes);
}

#[test]
fn ddl_parses_before_commit_and_recreates_with_fresh_identity() {
    let (dir, disk) = Dir::create();
    let db = Instance::new(disk).unwrap();
    let mut a = manual(&db);
    let mut reader = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    let old = reader.table("t").unwrap();
    let plan = reader.prepare("select * from t").unwrap();
    let start = dir.bytes();
    a.execute_insert(INSERT, &[Number(1)]).unwrap();
    a.savepoint("keep").unwrap();
    assert!(a.execute_ddl("create table").is_err());
    a.rollback_to("keep").unwrap();
    assert_eq!(dir.bytes(), start);
    assert_eq!(a.execute_ddl(CREATE).unwrap_err().code(), "TABLE_EXISTS");
    assert!(present(&reader, 1));
    assert_eq!(dir.bytes().len(), start.len() + 190);
    a.execute_ddl("drop table t").unwrap();
    a.execute_ddl(CREATE).unwrap();
    let new = reader.table("t").unwrap();
    assert_ne!(old.id, new.id);
    assert_eq!(new.version, 3);
    assert_eq!(reader.execute(plan, &[]).unwrap_err().code(), "STALE_TABLE");
    assert!(!present(&reader, 1));
}

#[cfg(feature = "journal-test")]
mod probe {
    use super::*;
    use altora_core::{
        journal_test::{
            Fault, JournalProbe,
            Step::{self, *},
        },
        Checkpoint, Execution, Outcome,
    };
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    const LIMIT: Duration = Duration::from_secs(5);

    fn fixture() -> (Dir, Arc<Instance>, JournalProbe) {
        let (dir, disk) = Dir::create();
        let probe = disk.journal_probe().unwrap();
        let db = Instance::new(disk).unwrap();
        let mut auto = db.open_session().unwrap();
        auto.execute_ddl(CREATE).unwrap();
        auto.execute_insert(INSERT, &[Number(1)]).unwrap();
        (dir, db, probe)
    }

    fn steps(probe: &JournalProbe, after: u64) -> Vec<Step> {
        probe
            .events()
            .into_iter()
            .filter(|e| e.seq > after)
            .map(|e| e.step)
            .collect()
    }

    fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
        let (send, result) = mpsc::channel();
        thread::spawn(move || {
            let _ = send.send(work());
        });
        result
    }

    #[test]
    fn blocked_sync_allows_reads_and_serializes_private_ids_but_publication_frees_writer() {
        let (dir, db, probe) = fixture();
        let mut a = manual(&db);
        let id_a = a.execute_insert(INSERT, &[Number(2)]).unwrap();
        let start = a.journal_position().unwrap();
        let before = probe.pause(3, BeforeSync);
        let after = probe.pause(3, Synced);
        let published = probe.pause(3, Published);
        probe.set_fault(Some((3, Fault::ShortWrite(2))));
        let commit = run(move || a.commit());
        before.wait();
        let (started, entered) = mpsc::channel();
        let mut results = Vec::new();
        for n in [3, 4] {
            let started = started.clone();
            let mut s = manual(&db);
            results.push(run(move || {
                started.send(()).unwrap();
                if n == 3 {
                    s.savepoint("s").unwrap();
                }
                let id = s.execute_insert(INSERT, &[Number(n)]).unwrap();
                (s, id)
            }));
        }
        for _ in 0..2 {
            entered.recv_timeout(LIMIT).unwrap();
        }
        for (index, pause) in [before, after].into_iter().enumerate() {
            if index == 1 {
                pause.wait();
            }
            let db = db.clone();
            let read = run(move || {
                let mut reader = db.open_session().unwrap();
                let plan = reader.prepare("select n from t").unwrap();
                let cursor = reader.execute(plan, &[]).unwrap();
                assert_eq!(reader.fetch(cursor, 3).unwrap(), [[Number(1)]]);
                assert!(!present(&reader, 2));
                reader.journal_position().unwrap()
            });
            assert_eq!(read.recv_timeout(LIMIT).unwrap(), start);
            for result in &results {
                assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
            }
            drop(pause);
        }
        published.wait();
        assert!(matches!(commit.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let reader = db.open_session().unwrap();
        assert!(present(&reader, 2));
        assert_eq!(
            reader.journal_position().unwrap(),
            (3, dir.bytes().len() as u64)
        );
        let mut ids = vec![id_a];
        for result in results {
            let (mut writer, id) = result.recv_timeout(LIMIT).unwrap();
            assert!(!ids.contains(&id));
            ids.push(id);
            assert_eq!(
                run(move || writer.commit()).recv_timeout(LIMIT).unwrap(),
                Ok(())
            );
        }
        assert!(present(&reader, 3) && present(&reader, 4));
        drop(published);
        assert_eq!(commit.recv_timeout(LIMIT).unwrap(), Ok(()));
        let mut authors: Vec<_> = probe
            .events()
            .into_iter()
            .filter(|e| e.step == Published)
            .map(|e| e.tx)
            .collect();
        authors.sort_unstable();
        assert_eq!(authors, [1, 2, 3, 4, 5]);
        assert_eq!(steps(&probe, 2), [BeforeSync, Synced, Published].repeat(3));
    }

    #[test]
    fn cancellation_while_waiting_for_writer_or_before_append_but_not_after_write() {
        let (dir, db, probe) = fixture();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        let (insert, _) = a.prepare_statement(INSERT).unwrap();
        let start = dir.bytes();
        let stop = |point| point == Checkpoint::Apply;
        let err = a
            .execute_prepared_with(insert, &[Number(2)], &Execution::new(&stop, &|| false))
            .unwrap_err();
        assert_eq!(err.code(), "CANCELLED");
        assert_eq!(dir.bytes(), start);
        let before = probe.pause(3, BeforeSync);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let commit = run(move || {
            let stop = |_| flag.load(Ordering::Acquire);
            a.execute_prepared_with(insert, &[Number(2)], &Execution::new(&stop, &|| false))
        });
        before.wait();
        cancel.store(true, Ordering::Release);
        let cancelled = run(move || {
            let (insert, _) = b.prepare_statement(INSERT).unwrap();
            let stop = |point| point == Checkpoint::Wait;
            b.execute_prepared_with(insert, &[Number(3)], &Execution::new(&stop, &|| false))
        });
        assert_eq!(
            cancelled.recv_timeout(LIMIT).unwrap().unwrap_err().code(),
            "CANCELLED"
        );
        drop(before);
        assert_eq!(
            commit.recv_timeout(LIMIT).unwrap(),
            Ok(Outcome::Affected(1))
        );
        assert_eq!(steps(&probe, 2), [BeforeSync, Synced, Published]);
        let reader = db.open_session().unwrap();
        assert!(present(&reader, 2) && !present(&reader, 3));
    }

    #[test]
    fn write_or_sync_failure_wakes_waiter_aborts_all_sessions_and_preserves_tail() {
        for (fault, len) in [
            (Fault::WriteAfter(0), 0),
            (Fault::WriteAfter(50), 50),
            (Fault::WriteAfter(189), 189),
            (Fault::BeforeSync, 190),
            (Fault::AfterSync, 190),
        ] {
            let (dir, db, probe) = fixture();
            let mut a = manual(&db);
            let mut b = manual(&db);
            let mut c = manual(&db);
            change(&mut a, "update t set n=11 where n=1", 1);
            c.execute_insert(INSERT, &[Number(9)]).unwrap();
            let (registered, wait) = mpsc::channel();
            let waiter = run(move || {
                let (plan, _) = b.prepare_statement("delete from t where n=1").unwrap();
                let check = |point| {
                    if point == Checkpoint::Wait {
                        let _ = registered.send(());
                    }
                    false
                };
                b.execute_prepared_with(plan, &[], &Execution::new(&check, &|| false))
            });
            wait.recv_timeout(LIMIT).unwrap();
            let original = dir.bytes();
            let position = a.journal_position().unwrap();
            probe.set_fault(Some((3, fault)));
            let failure = a.commit().unwrap_err();
            if len == 190 {
                assert_eq!(failure.code(), "JOURNAL_SYNC_FAILED");
                assert_eq!(steps(&probe, 2), [BeforeSync, SyncFailed]);
            } else {
                assert_eq!(failure.code(), "JOURNAL_WRITE_FAILED");
                assert_eq!(steps(&probe, 2), [WriteFailed]);
            }
            let recovery = "RECOVERY_REQUIRED";
            assert_eq!(
                waiter.recv_timeout(LIMIT).unwrap().unwrap_err().code(),
                recovery
            );
            probe.set_fault(None);
            let stopped = dir.bytes();
            assert_eq!(&stopped[..original.len()], original);
            assert_eq!(stopped.len(), original.len() + len);
            assert_eq!(db.create_principal("x").unwrap_err().code(), recovery);
            let mut auto = db.open_session().unwrap();
            let table = auto.table("t").unwrap();
            assert_eq!(
                auto.grant(&table, "x", &[Privilege::Select])
                    .unwrap_err()
                    .code(),
                recovery
            );
            assert_eq!(
                auto.execute_insert(INSERT, &[Number(55)])
                    .unwrap_err()
                    .code(),
                recovery
            );
            let miss = auto.prepare_dml("delete from t where n=555").unwrap();
            assert_eq!(auto.execute_dml(&miss, &[]).unwrap_err().code(), recovery);
            for mut session in [a, c, manual(&db)] {
                assert!(!session.has_pending_writes().unwrap());
                assert_eq!(session.journal_position().unwrap(), position);
                assert!(present(&session, 1) && !present(&session, 9) && !present(&session, 11));
                assert_eq!(session.commit().unwrap_err().code(), recovery);
                assert_eq!(session.rollback().unwrap_err().code(), recovery);
                assert_eq!(session.rollback_to("s").unwrap_err().code(), recovery);
                assert_eq!(session.savepoint("s").unwrap_err().code(), recovery);
                assert_eq!(
                    session.execute_ddl("drop table t").unwrap_err().code(),
                    recovery
                );
                assert_eq!(
                    session
                        .execute_insert(INSERT, &[Number(3)])
                        .unwrap_err()
                        .code(),
                    recovery
                );
                session.close_transaction();
            }
            let (_other, other, _) = fixture();
            assert!(present(&other.open_session().unwrap(), 1));
            drop(auto);
            drop(db);
            for _ in 0..2 {
                let reopened = Instance::new(Database::open(&dir.0).unwrap()).unwrap();
                let s = reopened.open_session().unwrap();
                assert_eq!(present(&s, 1), len != 190);
                assert_eq!(present(&s, 11), len == 190);
                assert!(!present(&s, 9));
                assert_eq!(&dir.bytes(), if len == 190 { &stopped } else { &original });
            }
        }
    }

    #[test]
    fn failing_drop_after_precommit_retains_definition_plan_and_first_group() {
        for seq in [3, 4] {
            let (_dir, db, probe) = fixture();
            let mut a = manual(&db);
            let mut b = db.open_session().unwrap();
            let plan = b.prepare("select n from t").unwrap();
            let table = b.table("t").unwrap();
            change(&mut a, "update t set n=2 where n=1", 1);
            a.begin_journal_request(11);
            probe.set_fault(Some((seq, Fault::AfterSync)));
            let failure = a.execute_ddl("drop table t").unwrap_err();
            assert_eq!(failure.code(), "JOURNAL_SYNC_FAILED");
            assert!(a.journal_attempt().is_none());
            assert_eq!(b.table("t").unwrap(), table);
            let cursor = b.execute(plan, &[]).unwrap();
            assert_eq!(
                b.fetch(cursor, 2).unwrap(),
                [[Number(if seq == 3 { 1 } else { 2 })]]
            );
            assert_eq!(b.journal_position().unwrap().0, seq - 1);
            let mut expected = [BeforeSync, Synced, Published].repeat((seq - 3) as usize);
            expected.extend([BeforeSync, SyncFailed]);
            assert_eq!(steps(&probe, 2), expected);
        }
    }
}
