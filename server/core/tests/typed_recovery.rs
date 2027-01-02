//! Проверяем реальные файлы, для каждого открытия запускаем новый процесс.
use altora_core::{
    AccessPath, Database, Date, Instance, Operation, OutputBind, Privilege, ResultType,
    ResultValue as V, Session, Value,
};
use std::{env, fs, path::PathBuf, process::Command};

const WAL: &str = "altora.wal";
const DB: &str = "altora.db";
const CP: &str = "altora.ckp";
const BEFORE: &str = "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";
const AFTER: &str = "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')";
const AMOUNT: &str = "cast(-12.305 as number(5,2))";
const RUN: &str = "ALTORA_TYPED_RESTART_ID";

struct Dir(PathBuf);

fn directory(run: u64) -> PathBuf {
    env::temp_dir().join(format!("altora-typed-{run:016x}"))
}

impl Dir {
    fn new() -> Self {
        Self(directory(getrandom::u64().unwrap()))
    }

    fn read(&self, file: &str) -> Vec<u8> {
        fs::read(self.0.join(file)).unwrap()
    }

    fn write(&self, file: &str, data: &[u8]) {
        fs::write(self.0.join(file), data).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        if self.0.exists() {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn change(s: &mut Session, sql: &str) {
    let (stmt, _) = s.prepare_v7(sql).unwrap();
    s.execute_prepared(stmt, &[]).unwrap();
    assert!(s.release_stmt(stmt));
}

fn package(s: &mut Session, n: i64) {
    s.execute_package_ddl(&format!(
        "create or replace package body p as
         procedure q(v out number) as begin v := {n}; end; end;"
    ))
    .unwrap();
}

fn seed(db: &std::sync::Arc<Instance>, snapshot: bool) -> ! {
    db.create_principal("ada").unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table amounts(id number primary key, v number(5,2))")
        .unwrap();
    s.execute_ddl("create table dates(id number primary key, v date)")
        .unwrap();
    let amounts = s.table("amounts").unwrap();
    let dates = s.table("dates").unwrap();
    s.grant(&amounts, "ada", &[Privilege::Select]).unwrap();
    s.execute_package_ddl("create package p as procedure q(v out number); end;")
        .unwrap();
    package(&mut s, 1);
    s.enable_transactions();
    for (table, first, second) in [
        ("amounts", AMOUNT, "cast(1 as number(5,2))"),
        ("dates", BEFORE, AFTER),
    ] {
        for (id, value) in [(3, first), (1, second), (2, "null")] {
            s.execute_insert(&format!("insert into {table} values ({id},{value})"), &[])
                .unwrap();
        }
    }
    s.commit().unwrap();
    if snapshot {
        db.checkpoint().unwrap();
    }
    change(&mut s, &format!("update amounts set v={AMOUNT} where id=1"));
    change(&mut s, &format!("update dates set v={BEFORE} where id=1"));
    s.commit().unwrap();
    s.grant(&dates, "ada", &[Privilege::Select]).unwrap();
    package(&mut s, 2);
    let mut other = db.open_session().unwrap();
    other.enable_transactions();
    change(&mut other, "delete from amounts where id=3");
    // Не выполняем откат или деструкторы сессии перед завершением процесса.
    std::process::exit(0);
}

fn verify_rows(s: &mut Session, second: bool) {
    for (table, bound, ty, value) in [
        (
            "amounts",
            AMOUNT,
            ResultType::Decimal {
                precision: 5,
                scale: 2,
            },
            V::Decimal(-1231),
        ),
        (
            "dates",
            BEFORE,
            ResultType::Date,
            V::Date(Date::new(2024, 2, 29, 23, 59, 59).unwrap()),
        ),
    ] {
        let (stmt, _) = s
            .prepare_v7(&format!("select id,v from altora.{table} order by id"))
            .unwrap();
        let desc = s.describe_result(stmt).unwrap();
        assert_eq!(desc.descriptors[1].data_type, ty);
        let cursor = s.execute_result(stmt, &[]).unwrap();
        let mut expected = vec![
            vec![V::Number(1), value.clone()],
            vec![V::Number(2), V::Null],
            vec![V::Number(3), value],
        ];
        if second && table == "dates" {
            expected.push(vec![
                V::Number(4),
                V::Date(Date::new(2024, 3, 1, 0, 0, 0).unwrap()),
            ]);
        }
        assert_eq!(s.fetch_result(cursor, 10).unwrap(), expected);
        assert!(s.release_stmt(stmt));
        let stmt = s
            .prepare(&format!(
                "select id from altora.{table} where v <= {bound} order by v"
            ))
            .unwrap();
        for path in [AccessPath::TableScan, AccessPath::IndexRange] {
            let (cursor, report) = s.analyze_with_access(stmt, &[], path).unwrap();
            assert!(matches!(
                (path, &report[0].operation),
                (AccessPath::TableScan, Operation::TableScan(_))
                    | (AccessPath::IndexRange, Operation::IndexRange { .. })
            ));
            assert_eq!(
                s.fetch(cursor, 10).unwrap(),
                [[Value::Number(3)], [Value::Number(1)]]
            );
        }
    }
}

#[test]
#[ignore = "дочерний процесс typed_restarts"]
fn child() {
    let Ok(run) = env::var(RUN) else { return };
    let path = directory(run.parse().unwrap());
    let stage = env::var("ALTORA_TYPED_STAGE").unwrap();
    if stage.starts_with("seed") {
        let db = Instance::new(Database::create_typed(path).unwrap()).unwrap();
        seed(&db, stage == "seed-cp");
    }
    let db = Instance::new(Database::open_typed(path).unwrap()).unwrap();
    let mut owner = db.open_session().unwrap();
    let mut ada = db.open_session_as("ada").unwrap();
    assert!(owner.typed_columns());
    verify_rows(&mut owner, stage == "second");
    let call = owner.prepare_output("begin p.q(:v); end;").unwrap();
    assert_eq!(
        owner.execute_output(&call, &[OutputBind::Out(8)]).unwrap(),
        [Value::Number(2)]
    );
    if stage == "first" {
        verify_rows(&mut ada, false);
        let amounts = owner.table("amounts").unwrap();
        owner.revoke(&amounts, "ada", &[Privilege::Select]).unwrap();
        owner.enable_transactions();
        owner
            .execute_insert(&format!("insert into dates values (4,{AFTER})"), &[])
            .unwrap();
        owner.commit().unwrap();
    } else {
        assert_eq!(
            ada.prepare("select id from altora.amounts")
                .unwrap_err()
                .code(),
            "NO_TABLE"
        );
        ada.prepare("select id from altora.dates").unwrap();
    }
}

#[test]
fn typed_restarts() {
    for snapshot in [false, true] {
        if snapshot && !cfg!(unix) {
            continue;
        }
        let run = getrandom::u64().unwrap();
        let dir = Dir(directory(run));
        for stage in [if snapshot { "seed-cp" } else { "seed" }, "first", "second"] {
            let status = Command::new(env::current_exe().unwrap())
                .args(["--ignored", "--exact", "child"])
                .env(RUN, run.to_string())
                .env("ALTORA_TYPED_STAGE", stage)
                .status()
                .unwrap();
            assert!(status.success(), "{stage}");
            assert_eq!(&dir.read(DB)[8..10], &[3, 0]);
            assert_eq!(&dir.read(WAL)[8..10], &[4, 0]);
            assert_eq!(dir.0.join(CP).exists(), snapshot);
            if snapshot {
                assert_eq!(&dir.read(CP)[8..12], &[4, 0, 4, 0]);
            }
        }
    }
}

fn reseal(data: &mut [u8]) {
    let end = data.len() - 4;
    let crc = crc32fast::hash(&data[..end]);
    data[end..].copy_from_slice(&crc.to_le_bytes());
}

impl Dir {
    fn reject(&self, typed: bool, code: &str, group: Option<usize>) {
        let files = || {
            fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| {
                    let path = entry.unwrap().path();
                    let bytes = fs::read(&path).unwrap();
                    (path, bytes)
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = files();
        for _ in 0..2 {
            let e = if typed {
                Database::open_typed_with_diagnostics(&self.0)
            } else {
                Database::open_with_diagnostics(&self.0)
            }
            .err()
            .expect("открыта несовместимая или повреждённая база");
            assert_eq!(e.error.code(), code);
            if let Some(lsn) = group {
                assert_eq!(e.group_lsn, Some(lsn as u64));
            }
            assert_eq!(files(), before);
        }
    }
}

#[test]
fn empty_database_requires_matching_versions_before_recovery() {
    let dir = Dir::new();
    drop(Database::create_typed(&dir.0).unwrap());
    dir.reject(false, "UNSUPPORTED_DATABASE_FORMAT", None);
    let mut header = dir.read(WAL);
    for other in [3, 5] {
        header[8] = other;
        reseal(&mut header);
        dir.write(WAL, &[header.as_slice(), &[56]].concat());
        dir.reject(true, "UNSUPPORTED_JOURNAL_FORMAT", None);
    }
    let old = Dir::new();
    drop(Database::create_with_packages(&old.0).unwrap());
    old.reject(true, "UNSUPPORTED_DATABASE_FORMAT", None);
    let mut header = old.read(WAL);
    header[8] = 4;
    reseal(&mut header);
    old.write(WAL, &header);
    old.reject(false, "UNSUPPORTED_JOURNAL_FORMAT", None);
}

fn sample(snapshot: bool) -> (Dir, usize) {
    let dir = Dir::new();
    let db = Instance::new(Database::create_typed(&dir.0).unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t(id number primary key, v number(5,2), d date)")
        .unwrap();
    let start = dir.read(WAL).len();
    s.execute_insert(&format!("insert into t values (1,{AMOUNT},{BEFORE})"), &[])
        .unwrap();
    if snapshot {
        db.checkpoint().unwrap();
    }
    (dir, start)
}

#[test]
fn only_a_possible_torn_group_is_discarded() {
    let (dir, start) = sample(false);
    let wal = dir.read(WAL);
    for cut in start + 1..wal.len() {
        dir.write(WAL, &wal[..cut]);
        let db = Instance::new(Database::open_typed(&dir.0).unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        let stmt = s.prepare("select id from t").unwrap();
        let cursor = s.execute(stmt, &[]).unwrap();
        assert!(s.fetch(cursor, 10).unwrap().is_empty());
        assert_eq!(dir.read(WAL), &wal[..start]);
    }
    for (at, bad) in [
        (coefficient(&wal), &100000i128.to_le_bytes()[..3]),
        (coefficient(&wal) + 17, &[0, 0][..]),
    ] {
        let mut impossible = wal[..at].to_vec();
        impossible.extend_from_slice(bad);
        dir.write(WAL, &impossible);
        dir.reject(true, "INVALID_JOURNAL", Some(start));
    }
}

fn coefficient(data: &[u8]) -> usize {
    data.windows(16)
        .position(|n| n == (-1231i128).to_le_bytes())
        .unwrap()
}

fn corrupt(data: &mut [u8], decimal: bool) {
    let at = coefficient(data);
    if decimal {
        data[at..at + 16].copy_from_slice(&100000i128.to_le_bytes());
    } else {
        assert_eq!(data[at + 16], 4);
        data[at + 20] = 30; // 30 февраля
    }
}

fn record_crc(record: &mut [u8]) {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&record[..28]);
    crc.update(&record[32..]);
    record[28..32].copy_from_slice(&crc.finalize().to_le_bytes());
}

// Последняя группа состоит из TABLE_STATE, PUT и COMMIT.
fn reseal_insert(wal: &mut [u8], start: usize) {
    let commit = wal.len() - 76;
    record_crc(&mut wal[start + 48..commit]);
    let crc = crc32fast::hash(&wal[start..commit]);
    wal[commit + 72..].copy_from_slice(&crc.to_le_bytes());
    record_crc(&mut wal[commit..]);
}

#[test]
fn rejected_committed_changes_do_not_truncate_the_files() {
    let (dir, start) = sample(false);
    let wal = dir.read(WAL);
    for decimal in [true, false] {
        let mut bad = wal.clone();
        corrupt(&mut bad, decimal);
        reseal_insert(&mut bad, start);
        dir.write(WAL, &bad);
        dir.reject(true, "INVALID_JOURNAL", Some(start));
    }
}

#[cfg(unix)]
#[test]
fn checkpoint_and_its_wal_prefix_validate_exact_columns() {
    let (dir, start) = sample(true);
    let cp = dir.read(CP);
    for decimal in [true, false] {
        let mut bad = cp.clone();
        corrupt(&mut bad, decimal);
        reseal(&mut bad);
        dir.write(CP, &bad);
        dir.reject(true, "INVALID_CHECKPOINT", None);
    }
    let mut bad = cp.clone();
    bad[8] = 3;
    bad[10] = 3;
    reseal(&mut bad);
    dir.write(CP, &bad);
    dir.reject(true, "INVALID_CHECKPOINT", None);

    // Совпадающие CRC снимка и всего префикса не отменяют проверку PUT.
    let mut wal = dir.read(WAL);
    corrupt(&mut wal, true);
    reseal_insert(&mut wal, start);
    dir.write(WAL, &wal);
    let mut bad = cp;
    bad[60..64].copy_from_slice(&crc32fast::hash(&wal[32..]).to_le_bytes());
    reseal(&mut bad);
    dir.write(CP, &bad);
    dir.reject(true, "INVALID_JOURNAL", Some(start));
}

#[cfg(all(unix, feature = "typed-codec"))]
#[test]
fn disk_bytes_match_the_standalone_codec() {
    use altora_core::typed_codec::Journal;
    let (dir, _) = sample(true);
    let db = dir.read(DB);
    let wal = dir.read(WAL);
    let mut reader = Journal::open(&db, &wal[..32]).unwrap();
    let mut writer = Journal::open(&db, &wal[..32]).unwrap();
    while (reader.position().lsn as usize) < wal.len() {
        let at = reader.position().lsn as usize;
        let group = reader.decode_group(&wal[at..]).unwrap();
        assert_eq!(
            writer.encode_group(&group).unwrap(),
            wal[at..reader.position().lsn as usize]
        );
    }
    let cp = dir.read(CP);
    let snapshot = reader.decode_checkpoint(&cp).unwrap();
    assert_eq!(writer.encode_checkpoint(&snapshot).unwrap(), cp);
}
