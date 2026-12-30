//! Проверки открытия через публичный API с независимой разметкой WAL v1.
#[path = "common/wal_v1.rs"]
mod wal_v1;
use altora_core::{Database, Instance, Session, Value::Number};
use std::{env, fs, path::PathBuf, sync::Arc};

const CREATE: &str = "create table t (n number primary key)";
const INSERT: &str = "insert into t values (42)";

struct CopyDir(PathBuf);
impl Drop for CopyDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
impl CopyDir {
    fn fresh() -> (Self, Arc<Instance>) {
        let dir =
            Self(env::temp_dir().join(format!("altora-open-{:016x}", getrandom::u64().unwrap())));
        let db = Instance::new(wal_v1::create(&dir.0)).unwrap();
        (dir, db)
    }
    fn sample() -> (Self, Vec<u8>) {
        let (dir, db) = Self::fresh();
        let mut s = db.open_session().unwrap();
        s.execute_ddl(CREATE).unwrap();
        s.execute_insert(INSERT, &[]).unwrap();
        let bytes = dir.bytes();
        assert_eq!(bytes.len(), 354);
        (dir, bytes)
    }
    fn bytes(&self) -> Vec<u8> {
        fs::read(self.0.join("altora.wal")).unwrap()
    }
    fn replace(&self, data: &[u8]) {
        fs::write(self.0.join("altora.wal"), data).unwrap();
    }
    fn open(&self) -> Arc<Instance> {
        Instance::new(Database::open_with_diagnostics(&self.0).unwrap()).unwrap()
    }
    fn reject(&self, data: &[u8], lsn: u64) {
        self.replace(data);
        for _ in 0..2 {
            let err = Database::open_with_diagnostics(&self.0).err().unwrap();
            assert_eq!(err.error.code(), "INVALID_JOURNAL");
            assert_eq!(err.group_lsn, Some(lsn));
            assert_eq!(self.bytes(), data);
        }
    }
}
fn rows(s: &Session) -> Vec<i64> {
    let table = s.table("t").unwrap();
    s.row_snapshot(&table)
        .unwrap()
        .scan()
        .map(|row| {
            let [Number(n)] = row else {
                panic!("unexpected shape")
            };
            assert_eq!(s.row_by_key(&table, &Number(*n)).unwrap().unwrap().1, row);
            *n
        })
        .collect()
}
fn field(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
fn repair_record(bytes: &mut [u8], at: usize) {
    let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let mut hash = crc32fast::Hasher::new();
    hash.update(&bytes[at..at + 28]);
    hash.update(&bytes[at + 32..at + len]);
    bytes[at + 28..at + 32].copy_from_slice(&hash.finalize().to_le_bytes());
}
fn repair_group(bytes: &mut [u8], start: usize, commit: usize) {
    let crc = crc32fast::hash(&bytes[start..commit]);
    bytes[commit + 72..commit + 76].copy_from_slice(&crc.to_le_bytes());
    repair_record(bytes, commit);
}

#[test]
fn every_physical_cut_recovers_exactly_once_and_preserves_the_valid_prefix() {
    let (dir, full) = CopyDir::sample();
    for len in 32..=354 {
        dir.replace(&full[..len]);
        let expected = match len {
            32..=163 => 32,
            164..=353 => 164,
            _ => 354,
        };
        for _ in 0..2 {
            let s = dir.open().open_session().unwrap();
            if expected == 32 {
                assert_eq!(s.table("t").unwrap_err().code(), "NO_TABLE");
            } else if expected == 164 {
                assert!(rows(&s).is_empty());
            } else {
                assert_eq!(rows(&s), [42]);
            }
            assert_eq!(dir.bytes(), &full[..expected], "cut {len}");
        }
    }
}

#[test]
fn corruption_even_before_a_torn_commit_fails_closed() {
    let (dir, full) = CopyDir::sample();
    for offset in [
        32, 36, 40, 48, 56, 60, 80, 88, 100, 160, 164, 172, 192, 212, 224, 240, 276, 278, 320, 353,
    ] {
        let mut data = full.clone();
        data[offset] ^= 1;
        dir.reject(&data, if offset < 164 { 32 } else { 164 });
    }
    // Верные контрольные суммы, но несуществующий объект в обеих записях.
    let mut data = full.clone();
    for at in [164, 212] {
        data[at + 32] = 7;
        repair_record(&mut data, at);
    }
    repair_group(&mut data, 164, 278);
    dir.reject(&data, 164);
    dir.reject(&data[..280], 164);
    // Полная запись PUT с нарушенной семантикой перед оборванным COMMIT.
    let mut data = full.clone();
    data[212 + 57] = 99;
    repair_record(&mut data, 212);
    dir.reject(&data[..278], 164);
    // Правильная CRC самой записи COMMIT не спасает неверный номер версии.
    let mut data = full;
    data[278 + 32] = 9;
    repair_record(&mut data, 278);
    dir.reject(&data, 164);
}

#[test]
fn copied_databases_reissue_process_ids_and_continue_persistent_counters() {
    let (dir, full) = CopyDir::sample();
    let (copy, empty) = CopyDir::fresh();
    drop(empty);
    for name in ["altora.db", "altora.wal"] {
        fs::copy(dir.0.join(name), copy.0.join(name)).unwrap();
    }
    let original = dir.open();
    let a = original.open_session().unwrap();
    let old = a.table("t").unwrap();
    let db = copy.open();
    assert_eq!(original.database_id(), db.database_id());
    assert_ne!(original.id(), db.id());
    let mut b = db.open_session().unwrap();
    let t = b.table("t").unwrap();
    assert_eq!(t.version, old.version);
    assert_ne!(t.id, old.id);
    assert_eq!(t.columns, old.columns);
    b.execute_insert("insert into t values(43)", &[]).unwrap();
    assert_eq!(rows(&a), [42]);
    assert_eq!(rows(&b), [42, 43]);
    drop((b, db));
    let extended = copy.bytes();
    assert_eq!(&extended[..354], full);
    assert_eq!(field(&extended, 354 + 16), 3); // tx
    assert_eq!(field(&extended, 354 + 48 + 40), 1); // row_no
    assert_eq!(field(&extended, 354 + 114 + 32), 3); // seq
    let mut s = copy.open().open_session().unwrap();
    assert_eq!(rows(&s), [42, 43]);
    s.execute_ddl("drop table t").unwrap();
    drop(s);
    let mut s = copy.open().open_session().unwrap();
    s.execute_ddl(CREATE).unwrap();
    assert_eq!(s.table("t").unwrap().version, 3);
    s.execute_insert(INSERT, &[]).unwrap();
    drop(s);
    assert_eq!(rows(&copy.open().open_session().unwrap()), [42]);
    assert_eq!(dir.bytes(), full);
}

#[test]
fn ddl_precommit_survives_when_definition_is_incomplete() {
    let (dir, db) = CopyDir::fresh();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(CREATE).unwrap();
    s.enable_transactions();
    s.execute_insert(INSERT, &[]).unwrap();
    s.execute_ddl("drop table t").unwrap();
    drop((s, db));
    let bytes = dir.bytes();
    dir.replace(&bytes[..bytes.len() - 1]);
    let mut s = dir.open().open_session().unwrap();
    assert_eq!(rows(&s), [42]);
    assert_eq!(dir.bytes(), bytes[..354]);
    s.execute_ddl("drop table t").unwrap();
    drop(s);
    assert_eq!(
        dir.open()
            .open_session()
            .unwrap()
            .table("t")
            .unwrap_err()
            .code(),
        "NO_TABLE"
    );
}

#[test]
fn torn_create_still_reserves_space_for_each_required_field() {
    let (dir, full) = CopyDir::sample();
    for (at, n) in [(72, 15), (79, 7), (82, 5)] {
        let mut damaged = full[..=at].to_vec();
        damaged[at] = n;
        dir.reject(&damaged, 32);
    }
}

#[test]
fn torn_put_still_matches_the_last_published_table_definition() {
    let (dir, full) = CopyDir::sample();
    for (at, n) in [(268, 2), (269, 2), (269, 0)] {
        let mut damaged = full[..=at].to_vec();
        damaged[at] = n;
        dir.reject(&damaged, 164);
    }
}

#[test]
fn torn_text_obeys_column_width_and_reserves_space_for_the_last_number() {
    let (dir, db) = CopyDir::fresh();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (v varchar2(3), x varchar2(8), n number not null)")
        .unwrap();
    let start = dir.bytes().len();
    s.execute_insert("insert into t values ('аб', 'x', 1)", &[])
        .unwrap_err();
    s.execute_insert("insert into t values ('я', 'abcdef', 1)", &[])
        .unwrap();
    drop((s, db));
    let full = dir.bytes();
    let width = start + 48 + 58;
    assert_eq!(full[width], 2);
    for (at, n) in [(width, 4), (width + 7, 7), (width + 4, 0xf0)] {
        let mut damaged = full[..=at].to_vec();
        damaged[at] = n;
        dir.reject(&damaged, start as u64);
    }
    dir.replace(&full[..=width + 4]);
    let s = dir.open().open_session().unwrap();
    assert_eq!(
        s.row_snapshot(&s.table("t").unwrap()).unwrap().scan().len(),
        0
    );
    assert_eq!(dir.bytes(), full[..start]);
}

fn check_valid_cut(dir: &CopyDir, cut: &[u8], start: usize) {
    dir.replace(cut);
    drop(dir.open());
    assert_eq!(dir.bytes(), &cut[..start]);
}

#[test]
fn torn_text_rejects_max_u32_length_before_required_number() {
    let (dir, db) = CopyDir::fresh();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (v varchar2(3), n number not null)")
        .unwrap();
    s.execute_insert("insert into t values ('a', 42)", &[])
        .unwrap();
    drop((s, db));
    let mut cut = dir.bytes()[..280].to_vec();
    assert_eq!(&cut[276..], &1u32.to_le_bytes());
    check_valid_cut(&dir, &cut, 170);
    cut[276..].copy_from_slice(&u32::MAX.to_le_bytes());
    dir.reject(&cut, 170);
}

#[test]
fn torn_create_rejects_unknown_schema_before_table_name() {
    let (dir, full) = CopyDir::sample();
    let mut cut = full[..79].to_vec();
    assert_eq!(&cut[73..], b"ALTORA");
    check_valid_cut(&dir, &cut, 32);
    cut[73] = b'Z';
    dir.reject(&cut, 32);
}

#[test]
fn torn_table_state_rejects_dropped_object_before_next_row() {
    let (dir, _) = CopyDir::sample();
    let mut s = dir.open().open_session().unwrap();
    s.execute_ddl("drop table t").unwrap();
    s.execute_ddl(CREATE).unwrap();
    s.execute_insert(INSERT, &[]).unwrap();
    drop(s);
    let mut cut = dir.bytes()[..642].to_vec();
    assert_eq!(field(&cut, 634), 3);
    check_valid_cut(&dir, &cut, 602);
    cut[634..].copy_from_slice(&1u64.to_le_bytes());
    dir.reject(&cut, 602);
}

#[test]
fn torn_put_rejects_prefix_too_short_for_number_primary_key() {
    let (dir, full) = CopyDir::sample();
    let mut cut = full[..244].to_vec();
    assert_eq!(&cut[212..216], &66u32.to_le_bytes());
    check_valid_cut(&dir, &cut, 164);
    let len = 58u32;
    cut[212..216].copy_from_slice(&len.to_le_bytes());
    cut[216..220].copy_from_slice(&(!len).to_le_bytes());
    dir.reject(&cut, 164);
}

#[test]
fn torn_put_leaves_exactly_one_or_nine_bytes_for_nullable_number() {
    let (dir, db) = CopyDir::fresh();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (v varchar2(3), n number)")
        .unwrap();
    s.execute_insert("insert into t values ('a',42)", &[])
        .unwrap();
    drop((s, db));
    let full = dir.bytes();
    assert_eq!(&full[276..280], &1u32.to_le_bytes());
    for end in 277..=281 {
        check_valid_cut(&dir, &full[..end], 170);
        for len in [2, 3] {
            let mut cut = full[..end].to_vec();
            cut[276] = len;
            dir.reject(&cut, 170);
        }
    }
}
