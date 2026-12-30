use super::*;
use crate::journal::codec::Change;
use crate::journal_test::{Fault, Step::*};
use crate::storage::Storage;
use crate::{ColumnType, Database, TableColumn};
use std::path::PathBuf;

struct Sandbox(PathBuf);

impl Sandbox {
    fn create() -> (Self, Storage) {
        let dir =
            std::env::temp_dir().join(format!("altora-wal-{:016x}", getrandom::u64().unwrap()));
        let storage = Storage::create(&dir).unwrap();
        (Self(dir), storage)
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.0.join(NAME)).unwrap()
    }

    fn verify_reopen(&self, expected: &[u8]) {
        for _ in 0..2 {
            let (mut storage, _) = Storage::open(&self.0).unwrap();
            assert_eq!(
                file(&mut storage).position().unwrap().lsn,
                expected.len() as u64
            );
            assert_eq!(self.bytes(), expected);
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn file(storage: &mut Storage) -> &mut JournalFile {
    let Journal::Disk(file) = &mut storage.writer.get_mut().unwrap().journal else {
        panic!()
    };
    file
}

fn create(tx: u64) -> Group {
    Group {
        tx,
        last_tx: tx,
        changes: vec![
            Change::Create {
                object_id: 1,
                schema: "ALTORA".into(),
                table: "T".into(),
                columns: vec![TableColumn {
                    name: "N".into(),
                    column_type: ColumnType::Number,
                    nullable: false,
                    primary_key: true,
                }],
            },
            Change::BindSchema {
                object_id: 1,
                schema_id: 1,
            },
        ],
    }
}

fn drop_table() -> Group {
    Group {
        tx: 5,
        last_tx: 5,
        changes: vec![Change::Drop { object_id: 1 }],
    }
}

fn steps(probe: &JournalProbe) -> Vec<Step> {
    probe.events().into_iter().map(|e| e.step).collect()
}

#[test]
fn reopened_file_allows_short_writes_after_validation_failure() {
    let (dir, storage) = Sandbox::create();
    drop(storage);
    let (mut storage, _) = Storage::open(&dir.0).unwrap();
    let log = file(&mut storage);
    let header = dir.bytes();
    assert_eq!(log.append(&create(0), None), Err(Error("INVALID_JOURNAL")));
    assert_eq!(dir.bytes(), header);
    assert!(log.probe.events().is_empty());
    log.probe.set_fault(Some((1, Fault::ShortWrite(3))));
    let first = log.append(&create(4), None).unwrap();
    let second = log.append(&drop_table(), None).unwrap();
    let bytes = dir.bytes();
    assert_eq!(bytes.len() as u64, second.lsn);
    assert_eq!(&bytes[..HEADER_LEN], header);
    assert_eq!(
        codec::decode_group(WalVersion::V2, Position::START, &bytes[HEADER_LEN..]),
        Ok((create(4), first))
    );
    assert_eq!(
        codec::decode_group(WalVersion::V2, first, &bytes[first.lsn as usize..]),
        Ok((drop_table(), second))
    );
    assert_eq!(steps(&log.probe), [BeforeSync, Synced, BeforeSync, Synced]);
    drop(storage);
    dir.verify_reopen(&bytes);
}

#[test]
fn write_and_sync_failures_preserve_prefix_and_stop_append() {
    // DROP длиной 40 байтов, затем 76 байтов COMMIT.
    for (fault, count) in [
        (Fault::ShortWrite(0), 0),
        (Fault::WriteAfter(0), 0),
        (Fault::WriteAfter(35), 35),
        (Fault::WriteAfter(41), 41),
        (Fault::WriteAfter(115), 115),
        (Fault::BeforeSync, 116),
        (Fault::AfterSync, 116),
    ] {
        let (dir, mut storage) = Sandbox::create();
        let log = file(&mut storage);
        let first = log.append(&create(4), None).unwrap();
        let mut expected = dir.bytes();
        codec::encode_group(WalVersion::V2, first, &drop_table(), &mut expected).unwrap();
        expected.truncate(first.lsn as usize + count);
        log.probe.set_fault(Some((2, fault)));
        let error = log.append(&drop_table(), None).unwrap_err();
        if count == 116 {
            assert_eq!(error, SYNC);
            assert_eq!(
                steps(&log.probe),
                [BeforeSync, Synced, BeforeSync, SyncFailed]
            );
        } else {
            assert_eq!(error, WRITE);
            assert_eq!(steps(&log.probe), [BeforeSync, Synced, WriteFailed]);
        }
        let events = log.probe.events();
        log.probe.set_fault(None);
        assert_eq!(log.append(&drop_table(), None), Err(RECOVERY));
        assert_eq!(log.probe.events(), events);
        assert_eq!(dir.bytes(), expected);
        drop(storage);
        if count != 116 {
            expected.truncate(first.lsn as usize);
        }
        dir.verify_reopen(&expected);
    }
}

#[test]
fn pause_around_sync_and_lose_one_response() {
    let (dir, mut storage) = Sandbox::create();
    let probe = file(&mut storage).probe.clone();
    let before = probe.pause(1, BeforeSync);
    let after = probe.pause(1, Synced);
    probe.set_fault(Some((1, Fault::Reply)));
    let worker = std::thread::spawn(move || {
        let log = file(&mut storage);
        let group = create(4);
        let end = log.append(&group, None).unwrap();
        // Независимая проверка стенда на уровне файла.
        let attempt = log.probe.attempt(group.tx, end.seq);
        attempt.record(Published);
        let error = attempt
            .reply(|| panic!("ответ не должен уйти"))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BrokenPipe);
        end
    });
    assert_eq!(before.wait().ordinal, 1);
    assert_eq!(steps(&probe), [BeforeSync]);
    let bytes = dir.bytes();
    assert_eq!(
        Storage::open(&dir.0).err().unwrap().error,
        Error("DATABASE_BUSY")
    );
    drop(before);
    assert_eq!(after.wait().ordinal, 2);
    assert_eq!(steps(&probe), [BeforeSync, Synced]);
    drop(after);
    let end = worker.join().unwrap();
    assert_eq!(steps(&probe), [BeforeSync, Synced, Published, ReplyFailed]);
    assert!(probe.events().iter().all(|e| (e.tx, e.seq) == (4, 1)));
    assert_eq!(end.lsn, bytes.len() as u64);
    dir.verify_reopen(&bytes);
}

#[test]
fn probe_is_local_to_one_disk_database() {
    let (dir, storage) = Sandbox::create();
    drop(storage);
    let disk = Database::open(&dir.0).unwrap();
    let probe = disk.journal_probe().unwrap();
    assert!(Database::new().unwrap().journal_probe().is_none());
    let (_other, mut storage) = Sandbox::create();
    let log = file(&mut storage);
    log.append(&create(4), None).unwrap();
    let attempt = log.probe.attempt(4, 1);
    attempt.record(Published);
    attempt.reply(|| Ok(())).unwrap();
    assert_eq!(steps(&log.probe), [BeforeSync, Synced, Published, Replied]);
    assert!(probe.events().is_empty());
    assert_eq!(dir.bytes().len(), HEADER_LEN);
}
