//! Независимые запуски штатного altorad. Все изменения касаются одноразовых каталогов.
use super::*;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) struct Sandbox(PathBuf);

impl Sandbox {
    pub(crate) fn new() -> Self {
        let root = std::env::temp_dir().join(format!("altora-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn dir(&self) -> PathBuf {
        self.0.join("База 1")
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&self.0).args(["--port", "0"]);
        cmd
    }

    pub(crate) fn start(&self, mode: &str) -> Server {
        self.start_with(mode, &[])
    }

    pub(crate) fn start_with(&self, mode: &str, flags: &[&str]) -> Server {
        Server::launch(self.command().arg(mode).arg(self.dir()).args(flags))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn v5_two_restarts_keep_only_committed_rows() {
    let db = Sandbox::new();
    let server = db.start("--create");
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let one = [Number(1), Text("ёж"), Number(7)];
    let two = [Number(2), Text("x"), Number(8)];
    let three = [Number(3), Null, Number(9)];
    let insert = a.app_insert();
    let left = a.table_select(8);
    let right = b.table_select(8);
    a.affected(insert, &one, 1);
    a.check_rows(left, &[one]);
    b.check_rows::<3>(right, &[]);
    a.tx("commit");
    b.check_rows(right, &[one]);
    a.affected(insert, &two, 1);
    a.tx("rollback");
    a.check_rows(left, &[one]);
    a.close();
    b.close();
    assert_eq!(
        rejected(db.command().arg("--open").arg(db.dir()), 1),
        "altorad: DATABASE_BUSY\n"
    );

    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    let left = a.table_select(8);
    let right = b.table_select(8);
    let update = a.plan(UPDATE, 3, &[], &["V", "G"]);
    let insert = a.app_insert();
    a.affected(update, &[Text("edit"), Number(7)], 1);
    a.affected(insert, &two, 1);
    a.check_rows(left, &[[Number(1), Text("edit"), Number(7)], two]);
    b.check_rows(right, &[one]);
    drop(server);
    drop((a, b));

    let server = db.start("--open");
    let mut a = Multi::open_v5(&server);
    let mut b = Multi::open_v5(&server);
    let left = a.table_select(8);
    a.check_rows(left, &[one]);
    let insert = a.app_insert();
    a.affected(insert, &three, 1);
    a.tx("commit");
    let right = b.table_select(8);
    b.check_rows(right, &[one, three]);
    a.close();
    b.close();
    drop(server);

    let server = db.start("--open");
    let mut a = Multi::open_v5(&server);
    let left = a.table_select(8);
    a.check_rows(left, &[one, three]);
    let insert = a.app_insert();
    assert_eq!(a.call(b'E', &execution(insert, &one)), b"\x01DUPLICATE_KEY");
    a.affected(insert, &two, 1);
    a.tx("commit");
    a.check_rows(left, &[one, two, three]);
    a.close();
}

#[test]
fn default_is_temporary_and_modes_are_exclusive() {
    let db = Sandbox::new();
    for flags in [
        &["--create"][..],
        &["--open", ""],
        &["--create", "--open"],
        &["--create", "test", "--open", "test"],
        &["--open", "test", "extra"],
        &["--create", "test", "--create", "test"],
    ] {
        assert!(rejected(db.command().args(flags), 2).starts_with("usage:"));
    }
    for _ in 0..2 {
        let server = Server::launch(&mut db.command());
        let mut a = Multi::open_v5(&server);
        assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
        a.close();
    }
    assert_eq!(fs::read_dir(&db.0).unwrap().count(), 0);
}

fn files(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|item| {
            let path = item.unwrap().path();
            let data = fs::read(&path).unwrap();
            (path, data)
        })
        .collect()
}

#[test]
fn v8_rejects_plain_disk_and_mixed_memory_flags() {
    let db = Sandbox::new();
    let flag = "--typed-memory";
    for extra in [flag, "extra"] {
        rejected(db.command().args([flag, extra]), 2);
    }
    let dir = db.dir();
    for mode in ["--create", "--open"] {
        let before = dir.exists().then(|| files(&dir));
        rejected(db.command().args([flag, mode]).arg(&dir), 2);
        rejected(db.command().arg(mode).arg(&dir).arg(flag), 2);
        assert_eq!(dir.exists().then(|| files(&dir)), before);
        let server = db.start(mode);
        let mut c = server.connect();
        assert_eq!(c.call(b"H\x08"), b"\x01BAD_VERSION");
        assert_eq!(c.call(b"H\x09"), b"\x01BAD_VERSION");
        assert_eq!(c.call(b"H\x01"), [0, 1]);
        c.close();
        Multi::handshake(&server, 7, 63).close();
    }
}

#[test]
fn v8_disk_rejects_invalid_options_before_creating_files() {
    let db = Sandbox::new();
    for mode in ["--create-typed", "--open-typed"] {
        for flags in [
            &[mode][..],
            &[mode, ""],
            &[mode, "-db"],
            &[mode, "db", "extra"],
            &[mode, "db", mode, "db"],
            &[mode, "db", "--typed-memory"],
            &["--typed-memory", mode, "db"],
            &[mode, "db", "--open", "db"],
            &["--create", "db", mode, "db"],
            &[mode, "db", "--open-typed", "other"],
        ] {
            let usage = rejected(db.command().args(flags), 2);
            assert!(usage.contains("--create-typed DIR"));
            assert!(usage.contains("--open-typed DIR"));
        }
    }
    assert_eq!(fs::read_dir(&db.0).unwrap().count(), 0);
}

#[test]
fn v8_disk_requires_matching_profile_even_before_ddl() {
    for (mode, wrong) in [("--create", "--open-typed"), ("--create-typed", "--open")] {
        let db = Sandbox::new();
        drop(db.start(mode));
        let before = files(&db.dir());
        assert_eq!(
            rejected(db.command().arg(wrong).arg(db.dir()), 1),
            "altorad: UNSUPPORTED_DATABASE_FORMAT\n"
        );
        assert_eq!(files(&db.dir()), before);
    }
}

#[test]
fn errors_leave_the_directory_intact() {
    let db = Sandbox::new();
    let dir = db.dir();
    let failure = |mode: &str, code: &str| {
        let before = dir.exists().then(|| files(&dir));
        assert_eq!(
            rejected(db.command().arg(mode).arg(&dir), 1),
            format!("altorad: {code}\n")
        );
        assert_eq!(dir.exists().then(|| files(&dir)), before);
    };
    failure("--open-typed", "DATABASE_NOT_FOUND");
    failure("--open", "DATABASE_NOT_FOUND");
    fs::create_dir(&dir).unwrap();
    failure("--create", "DATABASE_EXISTS");
    failure("--create-typed", "DATABASE_EXISTS");
    fs::remove_dir(&dir).unwrap();
    let server = db.start("--create");
    let mut a = Multi::open_v5(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    a.close();
    drop(server);
    failure("--create", "DATABASE_EXISTS");

    let wal = dir.join("altora.wal");
    let data = fs::read(&wal).unwrap();
    fs::remove_file(&wal).unwrap();
    failure("--open", "JOURNAL_NOT_FOUND");
    let mut corrupt = data.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&wal, corrupt).unwrap();
    failure("--open", "INVALID_JOURNAL");
    fs::write(wal, data).unwrap();

    let header = dir.join("altora.db");
    let mut bytes = fs::read(&header).unwrap();
    bytes[0] ^= 1;
    fs::write(header, bytes).unwrap();
    failure("--open", "INVALID_DATABASE_HEADER");
}

#[test]
fn recovery_before_ready_truncates_only_incomplete_last_group() {
    let db = Sandbox::new();
    let path = db.dir().join("altora.wal");
    let server = db.start("--create");
    let mut a = Multi::open_v5(&server);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let insert = a.app_insert();
    let row = [Number(4), Null, Number(1)];
    a.affected(insert, &row, 1);
    a.tx("commit");
    let end = fs::metadata(&path).unwrap().len() as usize;
    a.affected(insert, &[Number(5), Null, Number(2)], 1);
    a.tx("commit");
    a.close();
    drop(server);
    let all = fs::read(&path).unwrap();
    assert!(all.len() > end + 1);
    fs::write(&path, &all[..all.len() - 1]).unwrap();
    let server = db.start("--open");
    assert_eq!(fs::read(&path).unwrap(), &all[..end]);
    let mut b = Multi::open_v5(&server);
    let select = b.table_select(8);
    b.check_rows(select, &[row]);
    b.close();
}

#[test]
fn failed_bind_releases_the_created_database() {
    let db = Sandbox::new();
    let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let error = rejected(
        Command::new(BIN)
            .arg("--port")
            .arg(port.to_string())
            .arg("--create")
            .arg(db.dir()),
        1,
    );
    assert!(error.starts_with("altorad: "));
    db.start("--open").session().close();
}

#[cfg(unix)]
#[test]
fn snapshot_plus_journal_with_non_unicode_directory() {
    use altora_core::{Database, Instance};
    use std::os::unix::ffi::OsStrExt;
    let db = Sandbox::new();
    let dir = db.0.join(std::ffi::OsStr::from_bytes(b"db-\xff"));
    {
        let instance = Instance::new(Database::create(&dir).unwrap()).unwrap();
        let mut a = instance.open_session().unwrap();
        a.execute_ddl(CREATE).unwrap();
        a.execute_insert("insert into app.t values (1, null, 3)", &[])
            .unwrap();
        instance.checkpoint().unwrap();
        a.execute_insert("insert into app.t values (2, null, 4)", &[])
            .unwrap();
    }
    let server = Server::launch(db.command().arg("--open").arg(dir));
    let mut a = Multi::open_v5(&server);
    let select = a.table_select(8);
    a.check_rows(
        select,
        &[[Number(1), Null, Number(3)], [Number(2), Null, Number(4)]],
    );
    a.close();
}

#[test]
fn join_needs_read_access_to_each_input() {
    use altora_core::{Database, Instance, Privilege};

    // Протокол не меняет пользователя. Готовим права до запуска процесса.
    let db = Sandbox::new();
    {
        let instance = Instance::new(Database::create(db.dir()).unwrap()).unwrap();
        instance.create_principal("owner").unwrap();
        let mut owner = instance.open_session_as("owner").unwrap();
        for name in ["a", "b", "hidden"] {
            owner
                .execute_ddl(&format!("create table {name}(k number)"))
                .unwrap();
            owner
                .execute_insert(&format!("insert into {name} values(1)"), &[])
                .unwrap();
            if name != "hidden" {
                owner
                    .grant(&owner.table(name).unwrap(), "altora", &[Privilege::Select])
                    .unwrap();
            }
        }
    }
    let server = db.start("--open");
    let mut c = Multi::open_v5(&server);
    let both = c.plan(
        "select a.k from owner.a join owner.b on a.k=b.k",
        1,
        &[("K", 0)],
        &[],
    );
    let cursor = c.cursor(both, &[]);
    for sql in [
        "select a.k from owner.a join owner.hidden on a.k=hidden.k",
        "select a.k from owner.hidden join owner.a on a.k=hidden.k",
    ] {
        assert!(c.call(b'P', sql.as_bytes()) == b"\x01NO_TABLE");
    }
    c.fetch_typed(cursor, 1, &[[Number(1)]]);
    c.fetch_typed::<1>(cursor, 1, &[]);
    c.close();
}

#[test]
fn v12_package_flag_requires_typed_storage_and_is_not_persistent() {
    let db = Sandbox::new();
    let flag = "--allow-package-ddl";
    let dict = "--package-dictionary";
    for flags in [
        &[flag][..],
        &["--create", "db", flag],
        &["--open", "db", flag],
        &["--typed-memory", flag, flag],
        &["--create-typed", "db", flag, "extra"],
        &["--create-typed", "db", dict],
        &["--typed-memory", dict, flag],
        &["--typed-memory", flag, dict, dict],
        &["--create", "db", flag, dict],
    ] {
        assert!(rejected(db.command().args(flags), 2).contains(flag));
    }
    assert_eq!(fs::read_dir(&db.0).unwrap().count(), 0);
    for mode in ["--create-typed", "--open-typed"] {
        let server = Server::launch(db.command().arg(mode).arg(db.dir()).arg(flag));
        Multi::handshake(&server, 12, 4095).close();
    }
    let server = db.start("--open-typed");
    assert!(server.connect().call(b"H\x0c") == b"\x01BAD_VERSION");
    Multi::handshake(&server, 8, 127).close();
}
