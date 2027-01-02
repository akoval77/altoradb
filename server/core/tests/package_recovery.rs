//! Одноразовые базы с журналами v3 и v4. Публикация через публичный API ядра.
use altora_core::{
    Database, Instance, OutputBind, PackageDependency,
    PackageInvalidation::*,
    PackagePart,
    PackageStatus::*,
    Privilege::{Metadata, Select},
    Session,
    Value::Number,
};
use std::{env, fs, path::PathBuf, sync::Arc};

const WAL: &str = "altora.wal";
#[cfg(unix)]
const CKP: &str = "altora.ckp";
const TABLE: &str = "create table app.t(n number)";
const SPEC: &str = "create package p as procedure q(v out number); end;";
const BODY: &str = "create or replace package body p as\r\nprocedure q(v out number) as begin\r\n/* ёж */ select n into v from app.t; end; end;";
const COMPILE: &str = "alter package ada.p compile body";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self(env::temp_dir().join(format!("altora-pkg-{:016x}", getrandom::u64().unwrap())))
    }
    fn create() -> Self {
        let dir = Self::new();
        drop(Database::create_with_packages(&dir.0).unwrap());
        assert_eq!(&dir.read("altora.db")[8..10], &[2, 0]);
        assert_eq!(&dir.read(WAL)[8..10], &[3, 0]);
        dir
    }
    fn open(&self) -> Arc<Instance> {
        Instance::new(Database::open_with_diagnostics(&self.0).unwrap()).unwrap()
    }
    fn read(&self, file: &str) -> Vec<u8> {
        fs::read(self.0.join(file)).unwrap()
    }
    fn write(&self, file: &str, bytes: &[u8]) {
        fs::write(self.0.join(file), bytes).unwrap()
    }
    fn files(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }
    #[track_caller]
    fn reject(&self, file: &str, bytes: &[u8], code: &str, lsn: Option<usize>) {
        self.write(file, bytes);
        let before = self.files();
        for _ in 0..2 {
            let err = Database::open_with_diagnostics(&self.0)
                .err()
                .expect("corruption accepted");
            assert_eq!(err.error.code(), code);
            if let Some(at) = lsn {
                assert_eq!(err.group_lsn, Some(at as u64));
            }
            assert_eq!(self.files(), before);
        }
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn recovery_cases(scenario: fn(bool, bool)) {
    for typed in [false, true] {
        for snapshot in [false, true] {
            if snapshot && !cfg!(unix) {
                continue;
            }
            scenario(typed, snapshot);
        }
    }
}

fn recovery_database(
    typed: bool,
    snapshot: bool,
) -> (
    Arc<Instance>,
    impl Fn(Arc<Instance>, usize) -> Arc<Instance>,
) {
    let dir = Dir::new();
    let storage = if typed {
        Database::create_typed(&dir.0).unwrap()
    } else {
        Database::create_with_packages(&dir.0).unwrap()
    };
    let wal_version = if typed { 4 } else { 3 };
    assert_eq!(&dir.read(WAL)[8..10], &[wal_version, 0]);
    let reopen = move |db: Arc<Instance>, _groups: usize| {
        if snapshot {
            db.checkpoint().unwrap();
            #[cfg(unix)]
            assert_eq!(&dir.read(CKP)[8..12], &[wal_version, 0, wal_version, 0]);
        }
        drop(db);
        let recovered = if typed {
            Database::open_typed(&dir.0).unwrap()
        } else {
            Database::open(&dir.0).unwrap()
        };
        #[cfg(feature = "journal-test")]
        assert_eq!(
            recovered.journal_probe().unwrap().replayed(),
            if snapshot { 0 } else { _groups }
        );
        Instance::new(recovered).unwrap()
    };

    (Instance::new(storage).unwrap(), reopen)
}

#[test]
fn loop_diagnostics_and_repaired_code_survive_wal_and_checkpoint_recovery() {
    recovery_cases(recover_loop);
}

fn recover_loop(typed: bool, snapshot: bool) {
    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    let version = s.table("app.t").unwrap().version;
    for n in [1, 2] {
        s.execute_insert("insert into app.t values (:n)", &[Number(n)])
            .unwrap();
    }
    s.execute_package_ddl(SPEC).unwrap();
    let source = concat!(
        "create or replace package body p as\r\n",
        "procedure q(v out number) as x number; begin\r\n",
        "  v := 0; for i in reverse 1..2 loop\r\n",
        "    select n into x from app.t where n = i;\r\n",
        "    /*ёж*/ v := v * 10 + x;\r\n",
        "  end loop; end; end;"
    );
    let bad = s
        .execute_package_ddl(&source.replace("v := v", "i := v"))
        .unwrap();
    let body = bad.body.as_ref().unwrap();
    assert_eq!(body.status, Invalid);
    let d = body.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "WRITE_TO_INDEX", 5, 12)
    );
    drop(s);

    let db = reopen(db, 5);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("p").unwrap(), bad);
    let call = "begin p.q(:v); end;";
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(source).unwrap();
    let body = fixed.body.as_ref().unwrap();
    assert_eq!(body.status, Valid);
    assert_eq!(body.diagnostic, None);
    assert_eq!(
        body.dependencies.as_ref(),
        [PackageDependency {
            schema: "APP".into(),
            name: "T".into(),
            version
        }]
    );
    drop(s);

    let db = reopen(db, 6);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("p").unwrap(), fixed);
    let plan = s.prepare_output(call).unwrap();
    assert_eq!(
        s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
        [Number(21)]
    );
}

#[test]
fn while_and_exit_identifiers_survive_wal_and_checkpoint_recovery() {
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        for (name, member) in [("WhIlE", "ExIt"), ("ExIt", "WhIlE")] {
            s.execute_package_ddl(&format!(
                "create package app.{name} as procedure {member}(exit out number); end {name};"
            ))
            .unwrap();
            let p = s
                .execute_package_ddl(&format!(
                    "create package body app.{name} as
                    procedure {member}(exit out number) as while number;
                    begin while /*ёж*/ := 6; exit := while + 1; end {member};
                 end {name};"
                ))
                .unwrap();
            assert_eq!(p.body.as_ref().unwrap().status, Valid);
        }
        drop(s);

        let db = reopen(db, 4);
        let mut s = db.open_session().unwrap();
        for procedure in ["app.while.exit", "app.exit.while"] {
            let plan = s
                .prepare_output(&format!("begin {procedure}(:v); end;"))
                .unwrap();
            assert_eq!(
                s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
                [Number(7)]
            );
        }
    });
}

#[test]
fn stock_search_diagnostic_and_repair_survive_wal_and_checkpoint_recovery() {
    recovery_cases(recover_stock_search);
}

fn recover_stock_search(typed: bool, snapshot: bool) {
    use altora_core::Value::{Null, Text};

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table altora.stock(id number, qty number)")
        .unwrap();
    let version = s.table("altora.stock").unwrap().version;
    for (id, qty) in [
        (1, Number(0)),
        (2, Null),
        (3, Number(7)),
        (4, Number(1)),
        (4, Number(2)),
    ] {
        s.execute_insert(
            "insert into altora.stock values (:id, :qty)",
            &[Number(id), qty],
        )
        .unwrap();
    }
    let header =
        "procedure first_available(p_max in number, p_id out number, p_status out varchar2(16))";
    s.execute_package_ddl(&format!(
        "create package altora.stock_search as {header}; end;"
    ))
    .unwrap();
    let source = format!(
        "create or replace package body altora.stock_search as\r\n\
         {header} as i number := 1; stock_qty number; begin\r\n\
         p_id := null; p_status := 'нет';\r\n\
         while i <= p_max loop\r\n\
           select qty into stock_qty from altora.stock where id = i;\r\n\
           if stock_qty > 0 then p_id := i; p_status := 'найден'; end if;\r\n\
           /*ёж*/ exit when stock_qty > 0;\r\n\
           i := i + 1;\r\n\
         end loop;\r\n\
         exception when no_data_found then p_id := null; p_status := 'пропуск';\r\n\
         when too_many_rows then p_id := null; p_status := 'дубль';\r\n\
         end; end;"
    );
    let broken = source.replace("exit when stock_qty", "exit when missing_qty");
    let bad = s.execute_package_ddl(&broken).unwrap();
    let body = bad.body.as_ref().unwrap();
    assert_eq!(body.status, Invalid);
    assert_eq!(body.source.as_ref(), broken);
    assert!(body.dependencies.is_empty());
    let d = body.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 7, 18)
    );
    drop(s);

    let db = reopen(db, 8);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.stock_search").unwrap(), bad);
    let call = "begin altora.stock_search.first_available(:max_id, :id, :status); end;";
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(&source).unwrap();
    let body = fixed.body.as_ref().unwrap();
    assert_eq!(body.status, Valid);
    assert_eq!(body.source.as_ref(), source);
    assert_eq!(body.diagnostic, None);
    assert_eq!(
        body.dependencies.as_ref(),
        [PackageDependency {
            schema: "ALTORA".into(),
            name: "STOCK".into(),
            version,
        }]
    );
    drop(s);

    let db = reopen(db, 9);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.stock_search").unwrap(), fixed);
    let plan = s.prepare_output(call).unwrap();
    for (limit, id, status) in [
        (Number(4), Number(3), "найден"),
        (Number(2), Null, "нет"),
        (Number(0), Null, "нет"),
        (Null, Null, "нет"),
        (Number(3), Number(3), "найден"),
    ] {
        let args = [
            OutputBind::In(limit),
            OutputBind::Out(8),
            OutputBind::Out(16),
        ];
        assert_eq!(
            s.execute_output(&plan, &args).unwrap(),
            [id, Text(status.into())]
        );
    }
}

#[test]
fn handler_diagnostics_dependencies_and_outcomes_survive_wal_and_checkpoint_recovery() {
    recovery_cases(recover_handlers);
}

fn recover_handlers(typed: bool, snapshot: bool) {
    use altora_core::Value::{Null, Text};

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.stock(id number, qty number)")
        .unwrap();
    s.execute_ddl("create table app.flags(label varchar2(16))")
        .unwrap();
    for (id, qty) in [
        (1, Number(17)),
        (2, Number(0)),
        (3, Null),
        (4, Number(7)),
        (4, Number(8)),
    ] {
        s.execute_insert(
            "insert into app.stock values (:id, :qty)",
            &[Number(id), qty],
        )
        .unwrap();
    }
    s.execute_insert("insert into app.flags values ('missing')", &[])
        .unwrap();
    let dependencies = ["STOCK", "FLAGS"].map(|name| PackageDependency {
        schema: "APP".into(),
        name: name.into(),
        version: s.table(&format!("app.{name}")).unwrap().version,
    });
    let header = "procedure lookup(p_id in number, p_qty out number, p_status out varchar2(16))";
    s.execute_package_ddl(&format!(
        "create package altora.stock_status as {header}; end;"
    ))
    .unwrap();
    let source = format!(
        "create or replace package body altora.stock_status as\r\n\
         {header} as begin\r\n\
         select qty into p_qty from app.stock where id = p_id;\r\n\
         p_status := 'ok';\r\n\
         exception when no_data_found then\r\n\
         /*ёж*/ p_qty := null; select label into p_status from app.flags;\r\n\
         when too_many_rows then p_qty := null; p_status := 'many';\r\n\
         end; end;"
    );
    let broken = source.replace("/*ёж*/ p_qty", "/*ёж*/ unknown_var");
    let bad = s.execute_package_ddl(&broken).unwrap();
    let body = bad.body.as_ref().unwrap();
    assert_eq!(body.status, Invalid);
    assert_eq!(body.source.as_ref(), broken);
    assert!(body.dependencies.is_empty());
    let d = body.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 6, 8)
    );
    drop(s);

    let db = reopen(db, 10);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.stock_status").unwrap(), bad);
    let call = "begin altora.stock_status.lookup(:id, :qty, :status); end;";
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(&source).unwrap();
    let body = fixed.body.as_ref().unwrap();
    assert_eq!(body.status, Valid);
    assert_eq!(body.source.as_ref(), source);
    assert_eq!(body.diagnostic, None);
    assert_eq!(body.dependencies.as_ref(), dependencies);
    drop(s);

    let db = reopen(db, 11);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.stock_status").unwrap(), fixed);
    let plan = s.prepare_output(call).unwrap();
    for (id, qty, status) in [
        (1, Number(17), "ok"),
        (2, Number(0), "ok"),
        (3, Null, "ok"),
        (5, Null, "missing"),
        (1, Number(17), "ok"),
        (4, Null, "many"),
        (1, Number(17), "ok"),
    ] {
        let args = [
            OutputBind::In(Number(id)),
            OutputBind::Out(8),
            OutputBind::Out(16),
        ];
        assert_eq!(
            s.execute_output(&plan, &args).unwrap(),
            [qty, Text(status.into())]
        );
    }
}

#[test]
fn rights_dependencies_and_first_invalidation_survive_checkpoint_and_tail() {
    let dir = Dir::create();
    let db = dir.open();
    db.create_principal("ada").unwrap();
    let mut owner = db.open_session().unwrap();
    let mut a = db.open_session_as("ada").unwrap();
    owner.execute_ddl(TABLE).unwrap();
    let t = owner.table("app.t").unwrap();
    owner.grant(&t, "ada", &[Metadata]).unwrap();
    let mut copies = Vec::new();
    let mut save = |seq: usize, s: &Session| {
        let info = s.package_info("ada.p").unwrap();
        #[cfg(feature = "journal-test")]
        assert_eq!(
            s.journal_position().unwrap(),
            (seq as u64, dir.read(WAL).len() as u64)
        );
        let mut copy = |at, files| copies.push((seq, at, files, info.clone()));
        let mut files = dir.files();
        files.retain(|path, _| !path.ends_with("altora.ckp"));
        copy(0, files);
        #[cfg(unix)]
        {
            db.checkpoint().unwrap();
            assert_eq!(&dir.read(CKP)[8..12], &[3, 0, 3, 0]);
            copy(seq, dir.files());
        }
    };
    let spec = a.execute_package_ddl(SPEC).unwrap();
    assert_eq!(spec.specification.generation, 4);
    save(4, &a);
    let bad = a.execute_package_ddl(BODY).unwrap();
    let d = bad.body.as_ref().unwrap().diagnostic.unwrap();
    assert_eq!((d.error.code(), d.line, d.column), ("NO_TABLE", 3, 31));
    save(5, &a);
    a.set_current_schema("app").unwrap();
    owner.grant(&t, "ada", &[Select]).unwrap();
    assert_eq!(a.package_info("ada.p").unwrap(), bad);
    save(6, &a);
    let good = a.execute_package_ddl(COMPILE).unwrap();
    let b = good.body.as_ref().unwrap();
    assert_eq!(
        (b.generation, b.status, b.specification_generation),
        (7, Valid, Some(4))
    );
    assert_eq!(b.dependencies[0].version, 1);
    assert_eq!(&*b.source, BODY);
    save(7, &a);
    owner.revoke(&t, "ada", &[Select]).unwrap();
    owner.grant(&t, "ada", &[Select]).unwrap();
    let invalid = a.package_info("ada.p").unwrap();
    assert_eq!(
        invalid.body.as_ref().unwrap().invalidation,
        Some(SelectRevoked)
    );
    save(9, &a);
    a.execute_package_ddl(COMPILE).unwrap();
    let replaced = a
        .execute_package_ddl("alter package ada.p compile specification")
        .unwrap();
    let b = replaced.body.as_ref().unwrap();
    assert_eq!(
        (b.generation, b.invalidation, b.specification_generation),
        (10, Some(SpecificationChanged), Some(4))
    );
    save(11, &a);
    a.execute_package_ddl(COMPILE).unwrap();
    owner.execute_ddl("drop table app.t").unwrap();
    owner.execute_ddl(TABLE).unwrap();
    let dropped = a.package_info("ada.p").unwrap();
    let b = dropped.body.as_ref().unwrap();
    assert_eq!(
        (b.generation, b.invalidation, b.dependencies[0].version),
        (12, Some(TableDropped), 1)
    );
    save(14, &a);
    let newer = owner.table("app.t").unwrap();
    owner.grant(&newer, "ada", &[Select]).unwrap();
    let final_info = a.execute_package_ddl(COMPILE).unwrap();
    let b = final_info.body.as_ref().unwrap();
    assert_eq!(
        (
            b.generation,
            b.specification_generation,
            b.dependencies[0].version
        ),
        (16, Some(11), 3)
    );
    a.dbms_output().enable();
    a.dbms_output().put_line("session-only").unwrap();
    save(16, &a);
    #[cfg(unix)]
    {
        let mut tail = dir.files();
        let cp = &copies.iter().find(|(_, at, _, _)| *at == 7).unwrap().2[&dir.0.join(CKP)];
        tail.insert(dir.0.join(CKP), cp.clone());
        copies.push((16, 7, tail, final_info));
    }
    drop((a, owner, db));
    for (seq, _at, files, info) in copies {
        for path in dir.files().keys() {
            if !files.contains_key(path) {
                fs::remove_file(path).unwrap();
            }
        }
        for (path, bytes) in &files {
            assert!(!bytes.windows(12).any(|w| w == b"session-only"));
            fs::write(path, bytes).unwrap();
        }
        for _ in 0..2 {
            let db = Database::open_with_diagnostics(&dir.0).unwrap();
            #[cfg(feature = "journal-test")]
            assert_eq!(db.journal_probe().unwrap().replayed(), seq - _at);
            let db = Instance::new(db).unwrap();
            let mut ada = db.open_session_as("ada").unwrap();
            let other = db.open_session().unwrap();
            assert_eq!(
                other.package_info("ada.p").unwrap_err().code(),
                "NO_PACKAGE"
            );
            assert_eq!(ada.package_info("p").unwrap(), info);
            assert_ne!(other.table("app.t").unwrap().id, t.id);
            assert_eq!(
                ada.has_privilege(&other.table("app.t").unwrap(), Select)
                    .unwrap(),
                matches!(seq, 6..=11 | 16)
            );
            assert_eq!(ada.dbms_output().get_line(), (None, 1));
            ada.dbms_output().put_line("ignored").unwrap();
            assert_eq!(ada.dbms_output().get_line(), (None, 1));
            assert_eq!(dir.files(), files);
        }
    }
}

#[test]
fn package_image_has_a_stable_signature_and_is_shared_by_wal_and_snapshot() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    let source = "create package p as procedure q(x in number, v out varchar2(32767)); end;";
    s.execute_package_ddl(source).unwrap();
    let mut expected = Vec::from(1u64.to_le_bytes());
    expected.extend_from_slice(&[1, b'P']);
    expected.extend_from_slice(&1u64.to_le_bytes());
    expected.push(1);
    expected.extend_from_slice(&(source.len() as u32).to_le_bytes());
    expected.extend_from_slice(source.as_bytes());
    expected.extend_from_slice(&17u32.to_le_bytes());
    expected.extend_from_slice(&[
        1, 0, 1, b'Q', 2, 1, b'X', 1, 1, 0, 0, 1, b'V', 2, 2, 255, 127,
    ]);
    expected.push(0);
    let wal = dir.read(WAL);
    assert_eq!(&wal[64..wal.len() - 76], expected);
    #[cfg(unix)]
    {
        db.checkpoint().unwrap();
        let ckp = dir.read(CKP);
        assert_eq!(
            &ckp[ckp.len() - 4 - expected.len()..ckp.len() - 4],
            expected
        );
    }
}

#[test]
fn every_cut_excludes_the_whole_ddl_but_retains_precommit() {
    let dir = Dir::create();
    let db = dir.open();
    let mut a = db.open_session().unwrap();
    a.execute_ddl(TABLE).unwrap();
    let first = dir.read(WAL).len();
    let before = a.execute_package_ddl(SPEC).unwrap();
    let second = dir.read(WAL).len();
    a.enable_transactions();
    a.execute_insert("insert into app.t values (7)", &[])
        .unwrap();
    let after = a.execute_package_ddl(BODY).unwrap();
    assert_eq!(after.body.as_ref().unwrap().generation, 4);
    drop((db, a));
    let wal = dir.read(WAL);
    let commit = wal.len() - 76;
    let start = u64::from_le_bytes(wal[commit + 40..commit + 48].try_into().unwrap()) as usize;
    for (from, to) in [(first, second), (start, wal.len())] {
        assert_eq!(wal[from + 24], 11);
        for cut in from..=to {
            dir.write(WAL, &wal[..cut]);
            for _ in 0..2 {
                let s = dir.open().open_session().unwrap();
                let info = s.package_info("p").ok();
                let expected = match (from == first, cut == to) {
                    (true, false) => None,
                    (false, true) => Some(&after),
                    _ => Some(&before),
                };
                assert_eq!(info.as_ref(), expected, "cut {cut}");
                let table = s.table("app.t").unwrap();
                assert_eq!(
                    s.row_snapshot(&table).unwrap().scan().next(),
                    (from == start).then_some(&[Number(7)][..])
                );
                assert_eq!(dir.read(WAL), wal[..if cut == to { to } else { from }]);
            }
        }
    }
}

#[test]
fn source_limit_and_invalid_specification_round_trip() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    let mut snapshots = Vec::new();
    for n in [65535, 65536, 65537] {
        let base = "create or replace package p as procedure q; procedure q; end;";
        let sql = format!("{}{}", base, " ".repeat(n - base.len()));
        let result = s.execute_package_ddl(&sql);
        if n == 65537 {
            assert_eq!(result.unwrap_err().code(), "SQL_LENGTH");
        } else {
            let info = result.unwrap();
            assert_eq!(info.specification.status, Invalid);
            assert_eq!(
                info.specification.diagnostic.unwrap().error.code(),
                "DUPLICATE_PROCEDURE"
            );
            snapshots.push((dir.read(WAL), info));
        }
    }
    drop((db, s));
    for (wal, info) in snapshots {
        dir.write(WAL, &wal);
        for _ in 0..2 {
            assert_eq!(
                dir.open()
                    .open_session()
                    .unwrap()
                    .package_info("p")
                    .unwrap(),
                info
            );
        }
    }
}

fn fix_record(record: &mut [u8]) {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&record[..28]);
    crc.update(&record[32..]);
    record[28..32].copy_from_slice(&crc.finalize().to_le_bytes());
}

fn fix_group(wal: &mut [u8], start: usize, commit: usize) {
    fix_record(&mut wal[start..commit]);
    let group = crc32fast::hash(&wal[start..commit]);
    wal[commit + 72..commit + 76].copy_from_slice(&group.to_le_bytes());
    fix_record(&mut wal[commit..commit + 76]);
}

fn offset(bytes: &[u8], text: &str) -> usize {
    bytes
        .windows(text.len())
        .position(|w| w == text.as_bytes())
        .unwrap()
}

#[test]
fn impossible_prefixes_and_semantic_damage_fail_even_with_fresh_checksums() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    s.execute_package_ddl(SPEC).unwrap();
    let start = dir.read(WAL).len();
    s.execute_package_ddl(BODY).unwrap();
    let commit = dir.read(WAL).len() - 76;
    // Следующая подтверждённая группа и допустимый обрыв не маскируют порчу.
    s.execute_ddl("create table u (n number)").unwrap();
    drop((db, s));
    let mut wal = dir.read(WAL);
    wal.push(40);
    let sql = offset(&wal, BODY);
    let spec = start + offset(&wal[start..], SPEC);
    let utf = offset(&wal, "ёж");
    let reject = |data: &[u8]| dir.reject(WAL, data, "INVALID_JOURNAL", Some(start));
    for (at, byte) in [
        (start + 32, 255),
        (start + 41, b'R'),
        (spec - 13, 0),
        (spec, b'-'),
        (spec + SPEC.len() + 6, 0),
        (sql - 13, 1),
        (sql - 5, 3),
        (sql - 2, 1),
        (utf, 0xff),
        (utf, 0),
        (commit - 24, 99),
        (commit - 10, b'U'),
        (commit - 8, 2),
    ] {
        assert_ne!(wal[at], byte);
        let mut bad = wal.clone();
        bad[at] = byte;
        reject(&bad);
        // Смену имени пакета доказывает первый байт старого поколения.
        reject(&bad[..(at + 1).max(spec - 12)]);
        fix_group(&mut bad, start, commit);
        reject(&bad);
        reject(&bad[..commit]);
    }
    for (record, cut) in [(start, commit - 1), (commit, commit + 32)] {
        let mut bad = wal[..cut].to_vec();
        bad[record + 28] ^= 1;
        reject(&bad);
    }
    let mut bad = wal.clone();
    bad[commit + 56] += 1;
    fix_record(&mut bad[commit..commit + 76]);
    reject(&bad);
    reject(&bad[..commit + 57]);
    for version in [1, 2, 4] {
        let mut bytes = wal.clone();
        bytes[8] = version;
        let crc = crc32fast::hash(&bytes[..28]);
        bytes[28..32].copy_from_slice(&crc.to_le_bytes());
        if version == 4 {
            dir.reject(WAL, &bytes, "UNSUPPORTED_JOURNAL_FORMAT", None);
        } else {
            dir.reject(WAL, &bytes, "INVALID_JOURNAL", None);
        }
    }
}

#[test]
#[cfg(unix)]
fn checkpoint_must_match_invalid_text_diagnostics_interface_and_order() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    db.checkpoint().unwrap();
    let empty = dir.read(CKP);
    s.execute_package_ddl(SPEC).unwrap();
    let invalid = s.execute_package_ddl(BODY).unwrap();
    let other = s
        .execute_package_ddl("create package app.other as procedure f; end;")
        .unwrap();
    db.checkpoint().unwrap();
    drop((db, s));
    let mut wal = dir.read(WAL);
    wal.push(40);
    dir.write(WAL, &wal);
    let ckp = dir.read(CKP);
    let spec = offset(&ckp, SPEC);
    let sql = offset(&ckp, BODY);
    let diag = offset(&ckp, "NO_TABLE");
    for at in [
        8,
        10,
        spec + SPEC.len() + 6,
        sql - 5,
        sql + offset(BODY.as_bytes(), "ёж"),
        diag,
        diag + 8,
        diag + 12,
        ckp.len() - 5,
    ] {
        let mut bad = ckp.clone();
        bad[at] ^= 1;
        let last = bad.len() - 4;
        let crc = crc32fast::hash(&bad[..last]);
        bad[last..].copy_from_slice(&crc.to_le_bytes());
        dir.reject(CKP, &bad, "INVALID_CHECKPOINT", None);
    }
    // Независимая разметка секции с двумя определениями.
    let first = spec - (4 + 8 + 2 + 13);
    let second = first + 4 + u32::from_le_bytes(ckp[first..first + 4].try_into().unwrap()) as usize;
    let a = &ckp[first..second];
    let b = &ckp[second..ckp.len() - 4];
    for images in [vec![b, a], vec![a, a], vec![b]] {
        let mut bad = ckp[..first - 8].to_vec();
        bad.extend_from_slice(&(images.len() as u64).to_le_bytes());
        for image in images {
            bad.extend_from_slice(image);
        }
        let body = (bad.len() - 80) as u64;
        bad[64..72].copy_from_slice(&body.to_le_bytes());
        bad.extend_from_slice(&crc32fast::hash(&bad).to_le_bytes());
        dir.reject(CKP, &bad, "INVALID_CHECKPOINT", None);
    }
    for bytes in [ckp, empty] {
        dir.write(CKP, &bytes);
        for _ in 0..2 {
            let s = dir.open().open_session().unwrap();
            assert_eq!(s.package_info("p").unwrap(), invalid);
            assert_eq!(s.package_info("app.other").unwrap(), other);
        }
    }
}

#[cfg(feature = "journal-test")]
mod crash {
    use super::*;
    use altora_core::journal_test::{
        Fault,
        Step::{self, *},
    };
    use std::{
        io::{self, BufRead, Read, Write},
        process::{Command, Stdio},
        thread,
    };

    #[test]
    fn failed_ddl_keeps_last_version_readable_and_blocks_writes_until_open() {
        for (fault, code, complete) in [
            (Fault::ShortWrite(0), "JOURNAL_WRITE_FAILED", false),
            (Fault::WriteAfter(70), "JOURNAL_WRITE_FAILED", false),
            (Fault::BeforeSync, "JOURNAL_SYNC_FAILED", true),
            (Fault::AfterSync, "JOURNAL_SYNC_FAILED", true),
        ] {
            let dir = Dir::create();
            let db = Database::open(&dir.0).unwrap();
            let probe = db.journal_probe().unwrap();
            let db = Instance::new(db).unwrap();
            let mut s = db.open_session().unwrap();
            let before = s.execute_package_ddl(SPEC).unwrap();
            probe.set_fault(Some((2, fault)));
            assert_eq!(s.execute_package_ddl(BODY).unwrap_err().code(), code);
            assert_eq!(s.package_info("p").unwrap(), before);
            assert_eq!(
                s.execute_package_ddl(BODY).unwrap_err().code(),
                "RECOVERY_REQUIRED"
            );
            drop((db, s));
            for _ in 0..2 {
                let s = dir.open().open_session().unwrap();
                assert_eq!(s.package_info("p").unwrap().body.is_some(), complete);
                assert_eq!(
                    s.journal_position().unwrap().0,
                    if complete { 2 } else { 1 }
                );
            }
        }
    }

    #[test]
    fn old_pair_is_visible_until_install_and_no_retry_on_lost_reply() {
        let dir = Dir::create();
        let db = Database::open(&dir.0).unwrap();
        let probe = db.journal_probe().unwrap();
        let db = Instance::new(db).unwrap();
        let mut s = db.open_session().unwrap();
        let old = s.execute_package_ddl(SPEC).unwrap();
        let peer = db.open_session().unwrap();
        probe.set_fault(Some((2, Fault::ShortWrite(3))));
        let synced = probe.pause(2, Synced);
        let worker = thread::spawn(move || s.execute_package_ddl(BODY).unwrap());
        synced.wait();
        assert_eq!(peer.package_info("p").unwrap(), old);
        drop(synced);
        let new = worker.join().unwrap();
        assert_eq!(peer.package_info("p").unwrap(), new);
        probe.set_fault(Some((2, Fault::Reply)));
        assert!(probe.attempt(2, 2).reply(|| Ok(())).is_err());
        let steps: Vec<Step> = probe
            .events()
            .iter()
            .filter(|e| e.seq == 2)
            .map(|e| e.step)
            .collect();
        assert_eq!(steps, [BeforeSync, Synced, Published, ReplyFailed]);
        drop((peer, db));
        for _ in 0..2 {
            let s = dir.open().open_session().unwrap();
            assert_eq!(s.package_info("p").unwrap(), new);
            assert_eq!(s.journal_position().unwrap().0, 2);
        }
    }

    #[test]
    #[cfg(unix)]
    fn checkpoint_failure_keeps_an_entire_old_or_new_image() {
        for (fault, tail) in [(Fault::Rename, 1), (Fault::DirectorySync, 0)] {
            let dir = Dir::create();
            let db = Database::open(&dir.0).unwrap();
            let probe = db.journal_probe().unwrap();
            let db = Instance::new(db).unwrap();
            let mut session = db.open_session().unwrap();
            session.execute_package_ddl(SPEC).unwrap();
            db.checkpoint().unwrap();
            let old = dir.read(CKP);
            let current = session.execute_package_ddl(BODY).unwrap();
            probe.set_fault(Some((2, fault)));
            assert_eq!(db.checkpoint().unwrap_err().code(), "STORAGE_IO");
            assert_eq!(dir.read(CKP) == old, tail == 1);
            drop((session, db));
            for _ in 0..2 {
                let db = Database::open(&dir.0).unwrap();
                assert_eq!(db.journal_probe().unwrap().replayed(), tail);
                let reopened = Instance::new(db).unwrap().open_session().unwrap();
                assert_eq!(reopened.package_info("p").unwrap(), current);
            }
        }
    }

    const PATH: &str = "ALTORA_TEST_PKG_PATH";
    const STAGE: &str = "ALTORA_TEST_PKG_STAGE";
    #[test]
    #[ignore = "вспомогательный процесс"]
    fn child() {
        let Ok(path) = env::var(PATH) else { return };
        let db = Database::open(path).unwrap();
        let probe = db.journal_probe().unwrap();
        let db = Instance::new(db).unwrap();
        let mut s = db.open_session().unwrap();
        let stage = env::var(STAGE).unwrap();
        let step = [Synced, Published, BeforeRename, Renamed, DirectorySynced]
            .into_iter()
            .find(|step| format!("{step:?}") == stage);
        let pause = step.map(|step| probe.pause(2, step));
        let worker = thread::spawn(move || {
            s.execute_package_ddl(BODY).unwrap();
            if matches!(step, Some(BeforeRename | Renamed | DirectorySynced)) {
                db.checkpoint().unwrap();
            }
            db
        });
        let _owner = match &pause {
            Some(p) => {
                p.wait();
                None
            }
            None => Some(worker.join().unwrap()),
        };
        println!("\nALTORA_PACKAGE_READY");
        io::stdout().flush().unwrap();
        let _ = io::stdin().read(&mut [0]);
    }

    #[test]
    fn process_dies_after_sync_after_publish_after_return_and_during_checkpoint() {
        for stage in [
            "Synced",
            "Published",
            "Returned",
            #[cfg(unix)]
            "BeforeRename",
            #[cfg(unix)]
            "Renamed",
            #[cfg(unix)]
            "DirectorySynced",
        ] {
            let dir = Dir::create();
            let db = dir.open();
            let mut s = db.open_session().unwrap();
            s.execute_package_ddl(SPEC).unwrap();
            #[cfg(unix)]
            db.checkpoint().unwrap();
            drop((s, db));
            let mut child = Command::new(env::current_exe().unwrap())
                .args(["--ignored", "--exact", "crash::child", "--nocapture"])
                .env(PATH, &dir.0)
                .env(STAGE, stage)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let (notify, ready) = std::sync::mpsc::channel();
            let reader = thread::spawn(move || {
                for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
                    if line == "ALTORA_PACKAGE_READY" {
                        let _ = notify.send(());
                        break;
                    }
                }
            });
            let result = ready.recv_timeout(std::time::Duration::from_secs(15));
            let _ = child.kill();
            child.wait().unwrap();
            reader.join().unwrap();
            assert!(result.is_ok(), "{stage}");
            for _ in 0..2 {
                let s = dir.open().open_session().unwrap();
                let info = s.package_info("p").unwrap();
                assert_eq!(info.body.as_ref().unwrap().generation, 2);
                assert_eq!(s.journal_position().unwrap().0, 2);
            }
        }
    }
}

#[test]
fn torn_package_commit_checks_each_available_checksum_byte() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    let start = dir.read(WAL).len();
    s.execute_package_ddl(SPEC).unwrap();
    drop((s, db));
    let wal = dir.read(WAL);
    let commit = wal.len() - 76;
    for count in 1..=3 {
        for index in 0..count {
            let mut bad = wal[..commit + 28 + count].to_vec();
            bad[commit + 28 + index] ^= 1;
            dir.reject(WAL, &bad, "INVALID_JOURNAL", Some(start));
        }
    }
}

#[test]
fn torn_package_requires_a_possible_dependency_list() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    s.execute_package_ddl(SPEC).unwrap();
    let start = dir.read(WAL).len();
    s.execute_package_ddl(BODY).unwrap();
    drop((s, db));
    let wal = dir.read(WAL);
    let sql = offset(&wal, BODY);
    assert_eq!(wal.len() - 76 - sql - BODY.len(), 24);
    for len in 11..=21 {
        let mut bad = wal[..sql].to_vec();
        let claimed = (BODY.len() + 24 - len) as u32;
        bad[sql - 4..].copy_from_slice(&claimed.to_le_bytes());
        for cut in 0..4 {
            dir.reject(WAL, &bad[..sql - cut], "INVALID_JOURNAL", Some(start));
        }
    }
}

#[test]
fn torn_package_rejects_reserved_names_before_source() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    let start = dir.read(WAL).len();
    s.execute_package_ddl(&SPEC.replace("package p ", "package px "))
        .unwrap();
    drop((s, db));
    let wal = dir.read(WAL);
    let end = start + 32 + 8 + 1 + 2;
    assert_eq!(&wal[end - 2..end], b"PX");
    for name in [b"AS", b"IF", b"IN"] {
        let mut bad = wal[..end].to_vec();
        bad[end - 2..].copy_from_slice(name);
        dir.reject(WAL, &bad, "INVALID_JOURNAL", Some(start));
    }
}

#[test]
fn elsif_diagnostics_dependencies_and_identifiers_survive_wal_and_checkpoint_recovery() {
    recovery_cases(|typed, snapshot| {
        let (mut db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        let version = s.table("app.t").unwrap().version;
        s.execute_package_ddl(SPEC).unwrap();
        let source = concat!(
            "create or replace package body p as\r\n",
            "procedure q(v out number) as is number; elsif number; msg varchar2(16); begin\r\n",
            "  is := 6;\r\n",
            "  if is is not null then\r\n",
            "    is := is + 1; elsif /*ёж*/ := is + 2;\r\n",
            "    /*ёж*/ elsif msg is null then select n into v from app.t;\r\n",
            "  end if;\r\n",
            "  if v is not null then v := 0; elsif elsif is not null then v := elsif + is; end if;\r\n",
            "end; end;"
        );
        let call = "begin p.q(:v); end;";
        for (expr, code, groups) in [
            ("absent", "UNKNOWN_NAME", 3),
            ("msg + 1", "TYPE_MISMATCH", 4),
        ] {
            let broken = source.replace("elsif msg is null", &format!("elsif {expr} is null"));
            let bad = s.execute_package_ddl(&broken).unwrap();
            let body = bad.body.as_ref().unwrap();
            assert_eq!(body.status, Invalid);
            assert_eq!(body.source.as_ref(), broken);
            assert!(body.dependencies.is_empty());
            let d = body.diagnostic.unwrap();
            assert_eq!(
                (d.part, d.error.code(), d.line, d.column),
                (PackagePart::Body, code, 6, 18)
            );
            drop(s);

            db = reopen(db, groups);
            s = db.open_session().unwrap();
            assert_eq!(s.package_info("p").unwrap(), bad);
            assert_eq!(
                s.prepare_output(call).unwrap_err().code(),
                "INVALID_PACKAGE"
            );
        }
        let fixed = s.execute_package_ddl(source).unwrap();
        let body = fixed.body.as_ref().unwrap();
        assert_eq!(body.status, Valid);
        assert_eq!(body.source.as_ref(), source);
        assert_eq!(body.diagnostic, None);
        assert_eq!(
            body.dependencies.as_ref(),
            [PackageDependency {
                schema: "APP".into(),
                name: "T".into(),
                version,
            }]
        );
        drop(s);

        let db = reopen(db, 5);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("p").unwrap(), fixed);
        let plan = s.prepare_output(call).unwrap();
        assert_eq!(
            s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
            [Number(16)]
        );
    });
}

#[test]
fn and_or_identifiers_and_compound_conditions_survive_wal_and_checkpoint_recovery() {
    recovery_cases(|typed, snapshot| {
        let (mut db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        let version = s.table("app.t").unwrap().version;
        let spec = s.execute_package_ddl(SPEC).unwrap();
        assert_eq!(spec.specification.generation, 2);
        let header = concat!(
            "create or replace package body p as\r\n",
            "procedure q(v out number) as and number; or number; begin\r\n",
            "    and := 6; or /*ёж*/ := and;\r\n"
        );
        let legacy = format!("{header}    if and = or then v := or; end if; end; end;");
        let old = s.execute_package_ddl(&legacy).unwrap();
        let body = old.body.as_ref().unwrap();
        assert_eq!(body.generation, 3);
        assert_eq!(body.status, Valid);
        drop(s);

        db = reopen(db, 3);
        s = db.open_session().unwrap();
        assert_eq!(s.package_info("p").unwrap(), old);
        let call = "begin p.q(:v); end;";
        let plan = s.prepare_output(call).unwrap();
        assert_eq!(
            s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
            [Number(6)]
        );
        drop(plan);

        let source = format!(
            concat!(
                "{}    if and = or /*ёж*/ or or is null then v := and + or; end if;\r\n",
                "    if and <> or /*ёж*/ and not (v = 12) then select n into v from app.t; end if;\r\n",
                "end; end;"
            ),
            header
        );
        for (broken, code, line, column, groups) in [
            (
                source.replace("or or is null", "or absent is null"),
                "UNKNOWN_NAME",
                4,
                27,
                4,
            ),
            (
                source.replace("and not (v = 12)", "and 'нет' = 0"),
                "TYPE_MISMATCH",
                5,
                29,
                5,
            ),
        ] {
            let bad = s.execute_package_ddl(&broken).unwrap();
            assert_eq!(bad.specification, spec.specification);
            let body = bad.body.as_ref().unwrap();
            assert_eq!(body.generation, groups as u64);
            assert_eq!(body.status, Invalid);
            assert_eq!(body.source.as_ref(), broken);
            assert_eq!(body.specification_generation, None);
            assert!(body.dependencies.is_empty());
            let d = body.diagnostic.unwrap();
            assert_eq!(
                (d.part, d.error.code(), d.line, d.column),
                (PackagePart::Body, code, line, column)
            );
            drop(s);

            db = reopen(db, groups);
            s = db.open_session().unwrap();
            assert_eq!(s.package_info("p").unwrap(), bad);
            assert_eq!(
                s.prepare_output(call).unwrap_err().code(),
                "INVALID_PACKAGE"
            );
        }
        let fixed = s.execute_package_ddl(&source).unwrap();
        assert_eq!(fixed.specification, spec.specification);
        let body = fixed.body.as_ref().unwrap();
        assert_eq!(body.generation, 6);
        assert_eq!(body.specification_generation, Some(2));
        assert_eq!(body.status, Valid);
        assert_eq!(body.source.as_ref(), source);
        assert_eq!(body.diagnostic, None);
        assert_eq!(
            body.dependencies.as_ref(),
            [PackageDependency {
                schema: "APP".into(),
                name: "T".into(),
                version,
            }]
        );
        drop(s);

        let db = reopen(db, 6);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("p").unwrap(), fixed);
        let plan = s.prepare_output(call).unwrap();
        assert_eq!(
            s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
            [Number(12)]
        );
    });
}

#[test]
fn sql_dictionary_matches_catalog_after_replay_and_checkpoint() {
    use altora_core::Value;
    fn image(s: &mut Session) -> Vec<Vec<Vec<Value>>> {
        s.enable_package_dictionary();
        ["objects", "source", "errors", "procedures", "arguments"]
            .map(|view| {
                let sql = format!("select * from user_{view}");
                let stmt = s.prepare_additional(&sql).unwrap();
                let cursor = s.execute(stmt, &[]).unwrap();
                let mut rows = s.fetch(cursor, 1024).unwrap();
                assert!(s.close_cursor(cursor));
                assert!(s.release_stmt(stmt));
                rows.sort();
                rows
            })
            .into()
    }
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        s.execute_package_ddl(SPEC).unwrap();
        let bad = s
            .execute_package_ddl(&BODY.replace("select n", "select missing"))
            .unwrap();
        let invalid = image(&mut s);
        assert_eq!(invalid[2].len(), 1);
        assert_eq!(invalid[3].len(), 1);
        assert_eq!(invalid[4].len(), 1);
        drop(s);
        let db = reopen(db, 3);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("p").unwrap(), bad);
        assert!(image(&mut s) == invalid);
        let good = s.execute_package_ddl(BODY).unwrap();
        let fixed = image(&mut s);
        assert!(fixed[2].is_empty());
        assert!(fixed[1] != invalid[1]);
        drop(s);
        let db = reopen(db, 4);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("p").unwrap(), good);
        assert!(image(&mut s) == fixed);
    });
}

#[test]
fn continue_identifier_survives_wal_and_checkpoint_recovery() {
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        let header = "procedure continue(continue out number)";
        s.execute_package_ddl(&format!("create package app.continue as {header}; end;"))
            .unwrap();
        let info = s
            .execute_package_ddl(&format!(
                "create package body app.continue as {header} as begin
             continue /* имя */ := 7; end continue; end continue;"
            ))
            .unwrap();
        assert_eq!(info.body.as_ref().unwrap().status, Valid);
        drop(s);

        let db = reopen(db, 2);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("app.continue").unwrap(), info);
        let plan = s
            .prepare_output("begin app.continue.continue(:v); end;")
            .unwrap();
        assert_eq!(
            s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
            [Number(7)]
        );
    });
}

#[test]
fn stock_audit_diagnostic_and_repair_survive_wal_and_checkpoint_recovery() {
    recovery_cases(recover_stock_audit);
}

fn recover_stock_audit(typed: bool, snapshot: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Null,
    };

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table altora.stock(id number, qty number)")
        .unwrap();
    let version = s.table("altora.stock").unwrap().version;
    for row in ["1,3", "3,null", "4,7", "5,0", "6,-8", "7,1", "7,2"] {
        s.execute_insert(&format!("insert into altora.stock values({row})"), &[])
            .unwrap();
    }
    let header = "procedure audit_stock(p_last in number, p_total out number, p_gaps out number)";
    s.execute_package_ddl(&format!(
        "create package altora.inventory as {header}; end;"
    ))
    .unwrap();
    let source = format!(
        "create or replace package body altora.inventory as
         {header} as begin
             p_total := 0; p_gaps := 0;
             for i in 1..p_last loop
                 declare v_qty number; begin
                     select qty into v_qty from altora.stock where id = i;
                     if v_qty is null or v_qty <= 0 then continue; end if;
                     p_total := p_total + v_qty;
                 exception when no_data_found then
                     /*ёж*/ p_gaps := p_gaps + 1;
                 end;
             end loop;
         exception when too_many_rows then p_total := null; p_gaps := null;
         end; end;"
    )
    .replace('\n', "\r\n");
    let broken = source.replace("/*ёж*/ p_gaps", "/*ёж*/ absent");
    let bad = s.execute_package_ddl(&broken).unwrap();
    let body = bad.body.as_ref().unwrap();
    assert_eq!(body.status, Invalid);
    assert_eq!(body.source.as_ref(), broken);
    assert!(body.dependencies.is_empty());
    let d = body.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 10, 29)
    );
    drop(s);

    let db = reopen(db, 10);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.inventory").unwrap(), bad);
    let call = "begin altora.inventory.audit_stock(:last, :total, :gaps); end;";
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(&source).unwrap();
    let body = fixed.body.as_ref().unwrap();
    assert_eq!(body.status, Valid);
    assert_eq!(body.diagnostic, None);
    assert_eq!(body.source.as_ref(), source);
    assert_eq!(
        body.dependencies.as_ref(),
        [PackageDependency {
            schema: "ALTORA".into(),
            name: "STOCK".into(),
            version
        }]
    );
    drop(s);

    let db = reopen(db, 11);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.inventory").unwrap(), fixed);
    let plan = s.prepare_output(call).unwrap();
    for (last, expected) in [
        (4, [Number(10), Number(1)]),
        (0, [Number(0), Number(0)]),
        (7, [Null, Null]),
        (6, [Number(10), Number(1)]),
    ] {
        assert_eq!(
            s.execute_output(&plan, &[In(Number(last)), Out(8), Out(8)])
                .unwrap(),
            expected
        );
    }
}

#[test]
fn a_nested_handler_keeps_its_own_table_dependency_after_recovery() {
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        s.execute_ddl("create table app.fallback(n number)")
            .unwrap();
        s.execute_insert("insert into app.fallback values(3)", &[])
            .unwrap();
        let dependencies = ["T", "FALLBACK"].map(|name| PackageDependency {
            schema: "APP".into(),
            name: name.into(),
            version: s.table(&format!("app.{name}")).unwrap().version,
        });
        s.execute_package_ddl(SPEC).unwrap();
        let info = s
            .execute_package_ddl(
                "create package body p as procedure q(v out number) as begin
                    v := 0;
                    for i in 1..2 loop
                        declare x number; begin
                            select n into x from app.t;
                        exception when no_data_found then
                            select n into x from app.fallback;
                            v := v + x;
                            continue;
                        end;
                        v := 1/0;
                    end loop;
                 end; end;",
            )
            .unwrap();
        let body = info.body.as_ref().unwrap();
        assert_eq!(body.status, Valid);
        assert_eq!(body.dependencies.as_ref(), dependencies);
        drop(s);

        let db = reopen(db, 5);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("p").unwrap(), info);
        let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
        let args = [OutputBind::Out(8)];
        assert_eq!(s.execute_output(&plan, &args).unwrap(), [Number(6)]);
        s.execute_ddl("drop table app.fallback").unwrap();
        assert_eq!(
            s.execute_output(&plan, &args).unwrap_err().code(),
            "STALE_PACKAGE"
        );
        let p = s.package_info("p").unwrap();
        assert_eq!(p.body.as_ref().unwrap().invalidation, Some(TableDropped));
    });
}

#[test]
fn local_and_legacy_bodies_keep_diagnostics_dependencies_and_generations() {
    recovery_cases(recover_local_helpers);
}

fn recover_local_helpers(typed: bool, snapshot: bool) {
    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    s.execute_ddl("create table app.u(n number)").unwrap();
    s.execute_insert("insert into app.t values (20)", &[])
        .unwrap();
    let dependencies = ["T", "U"].map(|name| PackageDependency {
        schema: "APP".into(),
        name: name.into(),
        version: s.table(&format!("app.{name}")).unwrap().version,
    });

    s.execute_package_ddl(SPEC).unwrap();
    let legacy = s.execute_package_ddl(BODY).unwrap();
    let good = legacy.body.as_ref().unwrap();
    assert_eq!((good.status, good.generation), (Valid, 5));
    assert_eq!(good.source.as_bytes(), BODY.as_bytes());
    s.execute_package_ddl(&SPEC.replace("package p as", "package broken as"))
        .unwrap();
    let missing = BODY
        .replace("body p as", "body broken as")
        .replace("select n", "select missing");
    let broken = s.execute_package_ddl(&missing).unwrap();
    let bad = broken.body.as_ref().unwrap();
    assert_eq!((bad.status, bad.generation), (Invalid, 7));
    assert_eq!(bad.source.as_bytes(), missing.as_bytes());
    let d = bad.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 3, 17)
    );
    let check_legacy = |s: &mut Session| {
        assert_eq!(s.package_info("p").unwrap(), legacy);
        assert_eq!(s.package_info("broken").unwrap(), broken);
        let call = s.prepare_output("begin p.q(:v); end;").unwrap();
        assert_eq!(
            s.execute_output(&call, &[OutputBind::Out(8)]).unwrap(),
            [Number(20)]
        );
        let err = s.prepare_output("begin broken.q(:v); end;").unwrap_err();
        assert_eq!(err.code(), "INVALID_PACKAGE");
    };

    s.execute_package_ddl(&SPEC.replace("package p as", "package pricing as"))
        .unwrap();
    let source = concat!(
        "create or replace package body pricing as\r\n",
        " procedure q(v out number) as\r\n",
        " function discounted(x in number, pct in number default 5) return number is ",
        "begin return x - x * pct / 100; end;\r\n",
        " procedure apply_rate(z out number) as r number; begin select n into r from app.t;\r\n",
        "   /*ёж*/ z := discounted(pct => r, x => 100);\r\n",
        " end;\r\n",
        " function unused return number is r number; begin ",
        "select n into r from app.u; return r; end;\r\n",
        " begin apply_rate(v); end; end;"
    );
    let typo = source.replace("pct =>", "bad =>");
    let invalid = s.execute_package_ddl(&typo).unwrap();
    let body = invalid.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Invalid, 9));
    assert_eq!(body.source.as_bytes(), typo.as_bytes());
    assert!(body.dependencies.is_empty());
    assert_eq!(body.specification_generation, None);
    let d = body.diagnostic.unwrap();
    let column = "   /*ёж*/ z := discounted(".chars().count() + 1;
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 5, column)
    );
    drop(s);

    let db = reopen(db, 9);
    let mut s = db.open_session().unwrap();
    check_legacy(&mut s);
    assert_eq!(s.package_info("pricing").unwrap(), invalid);
    let call = "begin pricing.q(:v); end;";
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(source).unwrap();
    let body = fixed.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Valid, 10));
    assert_eq!(body.source.as_bytes(), source.as_bytes());
    assert_eq!(body.specification_generation, Some(8));
    assert_eq!(body.dependencies.as_ref(), dependencies);
    assert_eq!(body.diagnostic, None);
    drop(s);

    let db = reopen(db, 10);
    let mut s = db.open_session().unwrap();
    check_legacy(&mut s);
    assert_eq!(s.package_info("pricing").unwrap(), fixed);
    let plan = s.prepare_output(call).unwrap();
    let args = [OutputBind::Out(8)];
    assert_eq!(s.execute_output(&plan, &args).unwrap(), [Number(80)]);
    let rebuilt = s
        .execute_package_ddl("alter package pricing compile body")
        .unwrap();
    assert_eq!(rebuilt.specification, fixed.specification);
    let body = rebuilt.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Valid, 11));
    assert_eq!(body.source.as_bytes(), source.as_bytes());
    assert_eq!(body.specification_generation, Some(8));
    assert_eq!(body.dependencies.as_ref(), dependencies);
    assert_eq!(
        s.execute_output(&plan, &args).unwrap_err().code(),
        "STALE_PACKAGE"
    );
    let fresh = s.prepare_output(call).unwrap();
    assert_eq!(s.execute_output(&fresh, &args).unwrap(), [Number(80)]);
    drop((plan, fresh, s));

    let db = reopen(db, 11);
    let mut s = db.open_session().unwrap();
    check_legacy(&mut s);
    assert_eq!(s.package_info("pricing").unwrap(), rebuilt);
    let plan = s.prepare_output(call).unwrap();
    assert_eq!(s.execute_output(&plan, &args).unwrap(), [Number(80)]);
}

#[test]
fn local_code_and_frames_do_not_extend_the_package_image() {
    for typed in [false, true] {
        let dir = Dir::new();
        let storage = if typed {
            Database::create_typed(&dir.0).unwrap()
        } else {
            Database::create_with_packages(&dir.0).unwrap()
        };
        let db = Instance::new(storage).unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_package_ddl(SPEC).unwrap();
        // В образе есть одна публичная сигнатура Q(V OUT NUMBER) и исходник тела.
        let mut expected = 1u64.to_le_bytes().to_vec();
        expected.extend_from_slice(&[1, b'P']);
        expected.extend_from_slice(&1u64.to_le_bytes());
        expected.push(1);
        expected.extend_from_slice(&(SPEC.len() as u32).to_le_bytes());
        expected.extend_from_slice(SPEC.as_bytes());
        expected.extend_from_slice(&11u32.to_le_bytes());
        expected.extend_from_slice(&[1, 0, 1, b'Q', 1, 1, b'V', 2, 1, 0, 0]);
        expected.push(1);
        let prefix = expected;
        let legacy = "create package body p as procedure q(v out number) as
                      begin v := 7; end; end;";
        let invalid = "create or replace package body p as procedure q(v out number) as\r\n\
                       begin /*ёж*/ absent := 7; end; end;";
        let local = "create or replace package body p as procedure q(v out number) as
            function inc(x in number default 6) return number is begin return x + 1; end;
            begin v := inc(); end; end;";
        for (generation, source) in [(2u64, legacy), (3, invalid), (4, local)] {
            let start = dir.read(WAL).len();
            s.execute_package_ddl(source).unwrap();
            let before = dir.read(WAL);
            let mut expected = prefix.clone();
            expected.extend_from_slice(&generation.to_le_bytes());
            expected.push(if source == invalid { 2 } else { 1 });
            expected.extend_from_slice(&(source.len() as u32).to_le_bytes());
            expected.extend_from_slice(source.as_bytes());
            if source == invalid {
                expected.push(12);
                expected.extend_from_slice(b"UNKNOWN_NAME");
                expected.extend_from_slice(&2u32.to_le_bytes());
                let column = "begin /*ёж*/ ".chars().count() as u32 + 1;
                expected.extend_from_slice(&column.to_le_bytes());
                expected.extend_from_slice(&0u64.to_le_bytes());
            } else {
                expected.extend_from_slice(&1u64.to_le_bytes());
                let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
                assert_eq!(
                    s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
                    [Number(7)]
                );
                assert_eq!(dir.read(WAL), before);
            }
            expected.extend_from_slice(&0u16.to_le_bytes());
            assert_eq!(&before[start + 32..before.len() - 76], expected);
            #[cfg(unix)]
            {
                db.checkpoint().unwrap();
                let ckp = dir.read(CKP);
                assert_eq!(
                    &ckp[ckp.len() - 4 - expected.len()..ckp.len() - 4],
                    expected
                );
            }
        }
    }
}

fn check_ddl_rejections(mismatch: &str, cases: &[(String, &str)]) {
    let dir = Dir::create();
    let db = dir.open();
    let mut owner = db.open_session().unwrap();
    let peer = db.open_session().unwrap();
    owner.execute_ddl(TABLE).unwrap();
    owner.execute_package_ddl(SPEC).unwrap();
    let old = owner.execute_package_ddl(BODY).unwrap();
    let table = owner.table("app.t").unwrap();
    owner.enable_transactions();
    owner
        .execute_insert("insert into app.t values (7)", &[])
        .unwrap();
    owner.savepoint("keep").unwrap();
    let wal = dir.read(WAL);
    let spec = owner.compile_package_specification(SPEC).unwrap();
    assert_eq!(
        owner
            .compile_package_body(mismatch, &spec)
            .unwrap_err()
            .error
            .code(),
        "DIRECTION_MISMATCH"
    );
    for (sql, code) in cases {
        assert_eq!(
            owner.execute_package_ddl(sql).unwrap_err().code(),
            *code,
            "{sql}"
        );
        assert_eq!(peer.package_info("p").unwrap(), old);
        assert_eq!(dir.read(WAL), wal);
        assert!(peer.row_snapshot(&table).unwrap().scan().next().is_none());
        owner.rollback_to("keep").unwrap();
        assert_eq!(
            owner.row_snapshot(&table).unwrap().scan().next(),
            Some(&[Number(7)][..])
        );
    }
}

#[test]
fn invalid_duplicate_handlers_reject_ddl_before_commit_despite_a_signature_mismatch() {
    let mismatch = BODY.replace("v out number", "v in number");
    let cases = [
        "when dup_val_on_index then v := 1; when DUP_VAL_ON_INDEX then v := 2;",
        "when duplicate_key then v := 1;",
        "when dup_val_on_index then",
        "when dup_val_on_index or no_data_found then v := 1;",
        "when dup_val_on_index then raise duplicate_key;",
    ]
    .map(|branches| {
        (
            mismatch.replace("end; end;", &format!("exception {branches} end; end;")),
            "SYNTAX",
        )
    });
    check_ddl_rejections(&mismatch, &cases);
}

#[test]
fn delete_checks_the_entire_ddl_before_commit_even_after_a_signature_mismatch() {
    let body = BODY.replace(
        "select n into v from app.t;",
        "delete from app.t where id = p_id and held = v_old; v := sql%rowcount;",
    );
    let mismatch = body.replace("v out number", "v in number");
    check_ddl_rejections(
        &mismatch,
        &[
            (mismatch.replace("app.t", "t"), "TABLE_SCHEMA_REQUIRED"),
            (mismatch.replace("v_old", ":v_old"), "BIND_IN_PACKAGE"),
            (mismatch.replace("and held", "or held"), "SYNTAX"),
            (mismatch.replace("v := sql%rowcount;", ""), "SYNTAX"),
            (
                mismatch.replace("end; end;", "end; end wrong;"),
                "END_NAME_MISMATCH",
            ),
            (
                mismatch.replace("end; end;", "v := :bad; end; end;"),
                "BIND_IN_PACKAGE",
            ),
            (format!("{mismatch} rollback;"), "SYNTAX"),
            (body.replace("sql%rowcount", "sql%rowcount + 1"), "SYNTAX"),
        ],
    );
    check_bound_change_after_ddl(mismatch, body);
}

#[test]
fn update_checks_the_entire_ddl_before_commit_even_after_a_signature_mismatch() {
    let body = BODY.replace(
        "select n into v from app.t;",
        "update app.t set held = v_new where id = p_id and held = v_old; v := sql%rowcount;",
    );
    let mismatch = body.replace("v out number", "v in number");
    let cases = [
        (mismatch.replace("app.t", "t"), "TABLE_SCHEMA_REQUIRED"),
        (mismatch.replace("v_old", ":v_old"), "BIND_IN_PACKAGE"),
        (mismatch.replace("and held", "or held"), "SYNTAX"),
        (mismatch.replace("v := sql%rowcount;", ""), "SYNTAX"),
        (mismatch.replace("v :=", "v := 0; v :="), "SYNTAX"),
        (mismatch.replace("sql%rowcount", "sql%found"), "SYNTAX"),
        (
            mismatch.replace("end; end;", "end; end wrong;"),
            "END_NAME_MISMATCH",
        ),
        (
            mismatch.replace("end; end;", "v := :bad; end; end;"),
            "BIND_IN_PACKAGE",
        ),
        (format!("{mismatch} rollback;"), "SYNTAX"),
        (
            mismatch.replace("v_old", "v_old returning held into v"),
            "SYNTAX",
        ),
        (body.replace("sql%rowcount", "sql%rowcount + 1"), "SYNTAX"),
    ];
    check_ddl_rejections(&mismatch, &cases);

    check_bound_change_after_ddl(mismatch, body);
}

fn check_bound_change_after_ddl(mismatch: String, body: String) {
    // Полная пара проходит синтаксическую проверку. Ошибки сигнатуры
    // и привязки к таблице без ключа теперь публикуются как INVALID.
    let dir = Dir::create();
    let db = dir.open();
    let mut owner = db.open_session().unwrap();
    owner.set_current_schema("app").unwrap();
    owner.execute_ddl(TABLE).unwrap();
    owner.execute_package_ddl(SPEC).unwrap();
    owner.enable_transactions();
    for (sql, expected) in [(mismatch, "DIRECTION_MISMATCH"), (body, "NO_PRIMARY_KEY")] {
        owner
            .execute_insert("insert into app.t values (7)", &[])
            .unwrap();
        let wal = dir.read(WAL);
        let result = owner.execute_package_ddl_status(&sql).unwrap();
        assert_eq!(result.status, Invalid);
        assert_eq!(result.diagnostic.unwrap().error.code(), expected);
        assert!(!owner.has_pending_writes().unwrap());
        assert!(dir.read(WAL).len() > wal.len());
    }
}

#[test]
fn insert_checks_the_entire_ddl_before_commit_even_after_a_signature_mismatch() {
    let body = BODY.replace(
        "select n into v from app.t;",
        "insert into app.t values (7);",
    );
    let mismatch = body.replace("v out number", "v in number");
    let cases = [
        (mismatch.replace("app.t", "t"), "TABLE_SCHEMA_REQUIRED"),
        (mismatch.replace("(7)", "(7,)"), "SYNTAX"),
        (mismatch.replace("(7)", "(:bad)"), "BIND_IN_PACKAGE"),
        (
            mismatch.replace("end; end;", "end; end wrong;"),
            "END_NAME_MISMATCH",
        ),
        (
            mismatch.replace("end; end;", "v := :bad; end; end;"),
            "BIND_IN_PACKAGE",
        ),
        (format!("{mismatch} rollback;"), "SYNTAX"),
        (mismatch.replace("(7)", "(v.id)"), "SYNTAX"),
        (body.replace("(7)", "(unknown_name,)"), "SYNTAX"),
        (body.replace("(7)", "(7) returning n into v"), "SYNTAX"),
    ];
    check_ddl_rejections(&mismatch, &cases);
}

#[test]
fn complete_insert_ddl_publishes_diagnostics_and_does_not_execute_the_body() {
    let dir = Dir::create();
    let db = dir.open();
    let mut owner = db.open_session().unwrap();
    let mut peer = db.open_session().unwrap();
    owner.set_current_schema("app").unwrap();
    peer.set_current_schema("app").unwrap();
    owner.execute_ddl(TABLE).unwrap();
    owner.execute_package_ddl(SPEC).unwrap();
    let table = owner.table("app.t").unwrap();
    owner.enable_transactions();
    let body = BODY.replace(
        "select n into v from app.t;",
        "insert into app.t values (7);",
    );
    for (sql, expected) in [
        (
            body.replace("v out number", "v in number"),
            Some("DIRECTION_MISMATCH"),
        ),
        (body.replace("(7)", "(unknown_name)"), Some("UNKNOWN_NAME")),
        (body, None),
    ] {
        owner
            .execute_insert("insert into app.t values (9)", &[])
            .unwrap();
        let before = dir.read(WAL);
        let info = owner.execute_package_ddl(&sql).unwrap();
        assert_eq!(peer.package_info("p").unwrap(), info);
        let installed = info.body.as_ref().unwrap();
        assert_eq!(installed.diagnostic.map(|d| d.error.code()), expected);
        assert_eq!(
            installed.status,
            if expected.is_some() { Invalid } else { Valid }
        );
        assert!(dir.read(WAL).len() > before.len());
        assert!(!owner.has_pending_writes().unwrap());
        let visible = peer.row_snapshot(&table).unwrap();
        assert!(visible.scan().all(|row| row == [Number(9)]));
    }
    assert_eq!(peer.row_snapshot(&table).unwrap().scan().len(), 3);
}

#[test]
fn cursor_for_checks_the_entire_ddl_before_commit_even_after_a_signature_mismatch() {
    let cursor = BODY.replace(
        "select n into v from app.t;",
        "for r in (select n from app.t order by 1) loop v := r.n; end loop;",
    );
    let mismatch = cursor.replace("v out number", "v in number");
    let cases = [
        (mismatch.replace("order by 1", "order by 1, n"), "SYNTAX"),
        (
            mismatch.replace("app.t order", "t order"),
            "TABLE_SCHEMA_REQUIRED",
        ),
        (mismatch.replace("r.n;", "r.;"), "SYNTAX"),
        (mismatch.replace("end loop;", "end;"), "SYNTAX"),
        (
            mismatch.replace("end loop;", "end loop; exit when 1=1;"),
            "SYNTAX",
        ),
        (
            mismatch.replace("end loop;", "end loop; continue;"),
            "SYNTAX",
        ),
        (
            mismatch.replace("end loop;", "end loop; v := :bad;"),
            "BIND_IN_PACKAGE",
        ),
        (
            mismatch.replace("end; end;", "end q; end wrong;"),
            "END_NAME_MISMATCH",
        ),
        (format!("{mismatch} rollback;"), "SYNTAX"),
        (cursor.replace("select n", "select *"), "SYNTAX"),
    ];
    check_ddl_rejections(&mismatch, &cases);
}

#[test]
fn column_type_checks_the_entire_ddl_before_commit_even_after_a_signature_mismatch() {
    let body = BODY.replace("as begin", "as x app.t.n%TYPE; begin");
    let mismatch = body.replace("v out number", "v in number");
    let cases = [
        (body.replace("app.t.n", "app.t."), "SYNTAX"),
        (mismatch.replace("app.t.n", "t.n"), "TABLE_SCHEMA_REQUIRED"),
        (mismatch.replace("%TYPE", "%ROWTYPE"), "SYNTAX"),
        (mismatch.replace("%TYPE", "%TYPE(8)"), "SYNTAX"),
        (
            mismatch.replace("end; end;", "end; end wrong;"),
            "END_NAME_MISMATCH",
        ),
        (
            mismatch.replace("end; end;", "x := :bad; end; end;"),
            "BIND_IN_PACKAGE",
        ),
        (format!("{mismatch} rollback;"), "SYNTAX"),
    ];
    check_ddl_rejections(&mismatch, &cases);
}

#[test]
fn rowtype_checks_the_entire_ddl_before_commit_even_after_a_signature_mismatch() {
    let body = BODY
        .replace("as begin", "as r app.t%ROWTYPE; begin")
        .replace("select n into v from app.t;", "r.n := 7; v := r.n;");
    let mismatch = body.replace("v out number", "v in number");
    let cases = [
        (mismatch.replace("app.t%", "t%"), "TABLE_SCHEMA_REQUIRED"),
        (mismatch.replace("app.t%", "app.t.n%"), "SYNTAX"),
        (mismatch.replace("%ROWTYPE;", "%ROWTYPE := null;"), "SYNTAX"),
        (mismatch.replace("v := r.n;", "v := r.;"), "SYNTAX"),
        (mismatch.replace("r.n := 7", "r. := 7"), "SYNTAX"),
        (
            mismatch.replace("r.n := 7", "r.n := :bad"),
            "BIND_IN_PACKAGE",
        ),
        (
            mismatch.replace("end; end;", "end; end wrong;"),
            "END_NAME_MISMATCH",
        ),
        (format!("{mismatch} rollback;"), "SYNTAX"),
        (
            body.replace("r.n := 7", "select * into r. from app.t"),
            "SYNTAX",
        ),
    ];
    check_ddl_rejections(&mismatch, &cases);
}

#[test]
fn cursor_for_semantic_error_publishes_invalid_after_committing_pending_work() {
    let dir = Dir::create();
    let db = dir.open();
    let mut owner = db.open_session().unwrap();
    let peer = db.open_session().unwrap();
    owner.execute_ddl(TABLE).unwrap();
    owner.execute_package_ddl(SPEC).unwrap();
    let valid = owner.execute_package_ddl(BODY).unwrap();
    let table = owner.table("app.t").unwrap();
    owner.enable_transactions();
    owner
        .execute_insert("insert into app.t values (7)", &[])
        .unwrap();
    owner.savepoint("keep").unwrap();
    let before = dir.read(WAL);
    let sql = BODY.replace(
        "select n into v from app.t;",
        "for r in (select n from app.t) loop /* поле */ v := r.absent; end loop;",
    );
    let spec = owner.compile_package_specification(SPEC).unwrap();
    let err = owner.compile_package_body(&sql, &spec).unwrap_err();
    let column = sql
        .lines()
        .nth(2)
        .unwrap()
        .split_once("absent")
        .unwrap()
        .0
        .chars()
        .count()
        + 1;
    assert_eq!(
        (err.error.code(), err.line, err.column),
        ("UNKNOWN_NAME", 3, column)
    );
    assert_eq!(peer.package_info("p").unwrap(), valid);
    assert_eq!(dir.read(WAL), before);
    assert!(peer.row_snapshot(&table).unwrap().scan().next().is_none());
    owner.rollback_to("keep").unwrap();
    let invalid = owner.execute_package_ddl(&sql).unwrap();
    assert_eq!(peer.package_info("p").unwrap(), invalid);
    let body = invalid.body.as_ref().unwrap();
    assert_eq!(body.status, Invalid);
    assert!(body.generation > valid.body.as_ref().unwrap().generation);
    assert_eq!(body.source.as_bytes(), sql.as_bytes());
    let d = body.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 3, column)
    );
    assert!(dir.read(WAL).len() > before.len());
    assert_eq!(
        peer.row_snapshot(&table).unwrap().scan().next(),
        Some(&[Number(7)][..])
    );
    assert_eq!(
        owner.rollback_to("keep").unwrap_err().code(),
        "NO_SAVEPOINT"
    );
}

#[test]
fn cursor_for_scalar_syntax_is_lexical_before_ddl() {
    let dir = Dir::create();
    let db = dir.open();
    let mut owner = db.open_session().unwrap();
    let peer = db.open_session().unwrap();
    owner.execute_ddl("create table app.t(id number)").unwrap();
    let spec = "create package p as procedure q; procedure z; end;";
    owner.execute_package_ddl(spec).unwrap();
    let interface = owner.compile_package_specification(spec).unwrap();
    let body = "create or replace package body p as
        procedure q as v varchar2(8); n number; begin
          for r in (select id from app.t) loop continue; end loop;
          n := 1;
        end;
        procedure z as v varchar2(8); begin v := 'a'; end;
    end;";
    let old = owner.execute_package_ddl(body).unwrap();
    assert_eq!(old.body.as_ref().unwrap().status, Valid);
    let table = owner.table("app.t").unwrap();
    owner.enable_transactions();
    owner
        .execute_insert("insert into app.t values (7)", &[])
        .unwrap();
    owner.savepoint("keep").unwrap();
    let before = dir.read(WAL);
    for (from, to) in [
        ("v := 'a';", "v := ('a');"),
        ("n := 1;", "v := 'a' + 1;"),
        ("n := 1;", "v := ('a');"),
        (
            "n := 1;",
            "declare x varchar2(8) := ('a'); begin v := x; end;",
        ),
        ("z as v varchar2(8);", "z as v varchar2(8) := ('a');"),
        ("n := 1;", "select id into n from app.t where id = ('a');"),
        ("continue;", "select id into n from app.t where id = r.id;"),
        ("n := 1;", "select id into n from app.t where id = r.id;"),
        ("n := 1;", "n := (r.id + );"),
        ("n := 1;", "n := r.id + 'a';"),
        ("n := 1;", "n := f(r.id);"),
        ("v := 'a';", "v := r.id;"),
        ("n := 1;", "n := null.id;"),
        ("n := 1;", "n := r.id.x;"),
        ("n := 1;", "n := r.;"),
    ] {
        let sql = body.replace(from, to);
        let result = owner.execute_package_ddl(&sql);
        let visible = peer.row_snapshot(&table).unwrap().scan().count();
        let rollback = owner.rollback_to("keep");
        assert_eq!(
            result.as_ref().err().map(|e| e.code()),
            Some("SYNTAX"),
            "{sql}, result={result:?}, peer={visible}, rollback={rollback:?}"
        );
        assert_eq!(visible, 0);
        rollback.unwrap();
        assert_eq!(owner.row_snapshot(&table).unwrap().scan().count(), 1);
        assert_eq!(peer.package_info("p").unwrap(), old);
        assert_eq!(dir.read(WAL), before);
    }
    // Форма ссылки корректна, за границей цикла недоступно само имя записи.
    let escaped = body.replace("n := 1;", "n := 1 + (r.id * 2);");
    let error = owner
        .compile_package_body(&escaped, &interface)
        .unwrap_err();
    assert_eq!(error.error.code(), "UNKNOWN_NAME");
    let info = owner.execute_package_ddl(&escaped).unwrap();
    let invalid = info.body.as_ref().unwrap();
    assert_eq!(invalid.status, Invalid);
    assert_eq!(invalid.diagnostic, Some(error));
    assert_eq!(peer.row_snapshot(&table).unwrap().scan().count(), 1);
    assert_eq!(
        owner.rollback_to("keep").unwrap_err().code(),
        "NO_SAVEPOINT"
    );
}

#[test]
fn stock_cursor_preserves_field_diagnostics_dependencies_and_results_after_recovery() {
    recovery_cases(recover_stock_cursor);
}

fn recover_stock_cursor(typed: bool, snapshot: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Null,
    };

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table altora.stock(id number, qty number)")
        .unwrap();
    let version = s.table("altora.stock").unwrap().version;
    for row in ["4,7", "9,null", "1,3", "12,0", "1000000,-1"] {
        s.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
            .unwrap();
    }
    let header =
        "procedure totals(p_last in number, p_rows out number, p_total out number, p_first out number)";
    let spec = format!("create package altora.stock_cursor as {header}; end stock_cursor;");
    let source = format!(
        "create or replace package body altora.stock_cursor as
         {header} as
         begin
           p_rows := 0; p_total := 0; p_first := null;
           if p_last is not null then
             for r in (select id, qty from altora.stock where id <= p_last order by id asc) loop
               if p_rows = 0 then
                 /*ёж*/ p_first := r.id;
               end if;
               p_rows := p_rows + 1;
               if r.qty is null then continue; end if;
               p_total := p_total + r.qty;
             end loop;
           end if;
         end totals; end stock_cursor;"
    )
    .replace('\n', "\r\n");
    let call = "begin altora.stock_cursor.totals(:last, :rows, :total, :first); end;";
    let signature = s.execute_package_ddl(&spec).unwrap();
    assert_eq!(signature.specification.generation, 7);
    assert_eq!(signature.specification.source.as_bytes(), spec.as_bytes());
    assert_eq!(signature.specification.status, Valid);

    let typo = source.replace("r.id;", "r.absent;");
    let invalid = s.execute_package_ddl(&typo).unwrap();
    assert_eq!(invalid.specification, signature.specification);
    let body = invalid.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Invalid, 8));
    assert_eq!(body.source.as_bytes(), typo.as_bytes());
    assert_eq!(body.specification_generation, None);
    assert!(body.dependencies.is_empty());
    assert_eq!(body.invalidation, None);
    let d = body.diagnostic.unwrap();
    let column = "                 /*ёж*/ p_first := r.".chars().count() + 1;
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 8, column)
    );
    drop(s);

    let db = reopen(db, 8);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.stock_cursor").unwrap(), invalid);
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(&source).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    let body = fixed.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Valid, 9));
    assert_eq!(body.source.as_bytes(), source.as_bytes());
    assert_eq!(body.specification_generation, Some(7));
    assert_eq!(body.invalidation, None);
    assert_eq!(body.diagnostic, None);
    assert_eq!(
        body.dependencies.as_ref(),
        [PackageDependency {
            schema: "ALTORA".into(),
            name: "STOCK".into(),
            version
        }]
    );
    let args = |last| [In(last), Out(8), Out(8), Out(8)];
    let plan = s.prepare_output(call).unwrap();
    assert_eq!(
        s.execute_output(&plan, &args(Number(4))).unwrap(),
        [Number(2), Number(10), Number(1)]
    );
    drop(s);

    let db = reopen(db, 9);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.stock_cursor").unwrap(), fixed);
    let plan = s.prepare_output(call).unwrap();
    for (last, rows, total, first) in [
        (Null, 0, 0, Null),
        (Number(0), 0, 0, Null),
        (Number(1), 1, 3, Number(1)),
        (Number(4), 2, 10, Number(1)),
        (Number(9), 3, 10, Number(1)),
        (Number(12), 4, 10, Number(1)),
        (Number(1_000_000), 5, 9, Number(1)),
    ] {
        assert_eq!(
            s.execute_output(&plan, &args(last)).unwrap(),
            [Number(rows), Number(total), first]
        );
    }
    let desc = source.replace("id asc", "id desc");
    let replaced = s.execute_package_ddl(&desc).unwrap();
    assert_eq!(replaced.specification, signature.specification);
    let changed = replaced.body.as_ref().unwrap();
    assert_eq!((changed.status, changed.generation), (Valid, 10));
    assert_eq!(changed.source.as_bytes(), desc.as_bytes());
    assert_eq!(changed.specification_generation, Some(7));
    assert_eq!(changed.dependencies, body.dependencies);
    let four = args(Number(4));
    assert_eq!(
        s.execute_output(&plan, &four).unwrap_err().code(),
        "STALE_PACKAGE"
    );
    let fresh = s.prepare_output(call).unwrap();
    assert_eq!(
        s.execute_output(&fresh, &four).unwrap(),
        [Number(2), Number(10), Number(4)]
    );
    s.execute_insert("insert into altora.stock values (4,2)", &[])
        .unwrap();
    assert_eq!(
        s.execute_output(&fresh, &four).unwrap(),
        [Number(3), Number(12), Number(4)]
    );
    drop(s);

    let db = reopen(db, 11);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info("altora.stock_cursor").unwrap(), replaced);
    let plan = s.prepare_output(call).unwrap();
    assert_eq!(
        s.execute_output(&plan, &four).unwrap(),
        [Number(3), Number(12), Number(4)]
    );
}

#[test]
fn cursor_plan_and_current_row_do_not_extend_the_package_image() {
    for typed in [false, true] {
        let dir = Dir::new();
        let storage = if typed {
            Database::create_typed(&dir.0).unwrap()
        } else {
            Database::create_with_packages(&dir.0).unwrap()
        };
        let db = Instance::new(storage).unwrap();
        let mut s = db.open_session().unwrap();
        let spec_start = dir.read(WAL).len();
        s.execute_package_ddl(SPEC).unwrap();
        let wal = dir.read(WAL);
        // Сохраняем образ спецификации из первой группы, меняем признак тела.
        let mut expected = wal[spec_start + 32..wal.len() - 76].to_vec();
        assert_eq!(expected.pop(), Some(0));
        expected.push(1);

        s.execute_ddl(TABLE).unwrap();
        let version = s.table("app.t").unwrap().version;
        s.execute_insert("insert into app.t values (7)", &[])
            .unwrap();
        let source = BODY.replace(
            "select n into v from app.t;",
            "for r in (select n from app.t order by 1) loop v := r.n; end loop;",
        );
        let start = dir.read(WAL).len();
        let installed = s.execute_package_ddl(&source).unwrap();
        assert_eq!(installed.body.as_ref().unwrap().status, Valid);
        let before = dir.read(WAL);
        // Поколение, статус, текст, поколение спецификации и одна зависимость APP.T.
        expected.extend_from_slice(&4u64.to_le_bytes());
        expected.push(1);
        expected.extend_from_slice(&(source.len() as u32).to_le_bytes());
        expected.extend_from_slice(source.as_bytes());
        expected.extend_from_slice(&1u64.to_le_bytes());
        expected.extend_from_slice(&1u16.to_le_bytes());
        expected.extend_from_slice(b"\x03APP\x01T");
        expected.extend_from_slice(&version.to_le_bytes());
        assert_eq!(&before[start + 32..before.len() - 76], expected);

        let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
        assert_eq!(
            s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
            [Number(7)]
        );
        assert_eq!(dir.read(WAL), before);
        #[cfg(unix)]
        {
            db.checkpoint().unwrap();
            let ckp = dir.read(CKP);
            let end = ckp.len() - 4;
            let start = end - expected.len();
            assert_eq!(
                &ckp[start - 4..start],
                &(expected.len() as u32).to_le_bytes()
            );
            assert_eq!(&ckp[start..end], expected);
        }
    }
}

const PICK_SIGNATURE: &str =
    "procedure preview(p_need in number, p_id out number, p_zone out varchar2(16))";
const PICK_CALL: &str = "begin altora.stock_pick.preview(:need, :id, :zone); end;";
const PICK_LIST: &str = "create table altora.pick_list(stock_id number not null, zone varchar2(8))";

fn pick_body() -> String {
    format!(
        "create or replace package body altora.stock_pick as
         {PICK_SIGNATURE} as
           v_id altora.pick_list.stock_id%type;
           /*ёж*/ v_zone altora.pick_list.zone%type;
         begin
           p_id := null; p_zone := null;
           if p_need > 0 then
             for r in (select id, zone from altora.stock where qty >= p_need order by id asc) loop
               v_id := r.id; v_zone := r.zone;
               if v_zone is null then v_zone := 'вход'; end if;
               p_id := v_id; p_zone := v_zone;
               exit when v_id is not null;
             end loop;
           end if;
         end preview; end stock_pick;"
    )
    .replace('\n', "\r\n")
}

fn pick_schema(s: &mut Session) -> (u64, u64) {
    s.execute_ddl(
        "create table altora.stock(id number primary key, qty number, zone varchar2(16))",
    )
    .unwrap();
    s.execute_ddl(PICK_LIST).unwrap();
    for row in ["4,7,null", "9,12,'север'", "1,3,'юг'", "2,null,'запад'"] {
        s.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
            .unwrap();
    }
    (
        s.table("altora.stock").unwrap().version,
        s.table("altora.pick_list").unwrap().version,
    )
}

fn preview_after_recovery(s: &mut Session, wide: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::{Null, Text},
    };

    let plan = s.prepare_output(PICK_CALL).unwrap();
    let args = |need| [In(need), Out(8), Out(16)];
    for (need, id, zone) in [
        (Number(3), Number(1), Text("юг".into())),
        (Null, Null, Null),
        (Number(0), Null, Null),
        (Number(-1), Null, Null),
        (Number(4), Number(4), Text("вход".into())),
        (Number(13), Null, Null),
        (Number(7), Number(4), Text("вход".into())),
    ] {
        assert_eq!(s.execute_output(&plan, &args(need)).unwrap(), [id, zone]);
    }
    let result = s.execute_output(&plan, &args(Number(8)));
    if wide {
        assert_eq!(result.unwrap(), [Number(9), Text("север".into())]);
    } else {
        assert_eq!(result.unwrap_err().code(), "STRING_LENGTH");
    }
    assert_eq!(
        s.execute_output(&plan, &args(Number(4))).unwrap(),
        [Number(4), Text("вход".into())]
    );
    let list = s.table("altora.pick_list").unwrap();
    assert!(s.row_snapshot(&list).unwrap().scan().next().is_none());
}

#[test]
fn column_types_keep_diagnostics_versions_and_width_after_wal_and_checkpoint_recovery() {
    recovery_cases(recover_pick);
}

fn recover_pick(typed: bool, snapshot: bool) {
    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    let (stock, list) = pick_schema(&mut s);
    let package = "altora.stock_pick";
    let compile = "alter package altora.stock_pick compile body";
    let spec = format!("create package {package} as {PICK_SIGNATURE}; end;");
    let signature = s.execute_package_ddl(&spec).unwrap();
    assert_eq!(signature.specification.generation, 7);
    assert_eq!(signature.specification.source.as_bytes(), spec.as_bytes());
    assert_eq!(signature.specification.status, Valid);
    let source = pick_body();
    let typo = source.replace(".zone%type", ".absent%type");
    let check_error = |info: &altora_core::PackageInfo, text: &str, generation: u64| {
        assert_eq!(info.specification, signature.specification);
        let b = info.body.as_ref().unwrap();
        assert_eq!((b.status, b.generation), (Invalid, generation));
        assert_eq!(b.source.as_bytes(), text.as_bytes());
        assert_eq!(b.specification_generation, None);
        assert!(b.dependencies.is_empty());
        assert_eq!(b.invalidation, None);
        let d = b.diagnostic.unwrap();
        let column = "           /*ёж*/ v_zone altora.pick_list.".chars().count() + 1;
        assert_eq!(
            (d.part, d.error.code(), d.line, d.column),
            (PackagePart::Body, "UNKNOWN_NAME", 4, column)
        );
    };
    let check_valid = |info: &altora_core::PackageInfo, generation: u64, version: u64| {
        assert_eq!(info.specification, signature.specification);
        let b = info.body.as_ref().unwrap();
        assert_eq!((b.status, b.generation), (Valid, generation));
        assert_eq!(b.source.as_bytes(), source.as_bytes());
        assert_eq!(b.specification_generation, Some(7));
        assert_eq!(b.diagnostic, None);
        assert_eq!(b.invalidation, None);
        assert_eq!(
            b.dependencies.as_ref(),
            [
                PackageDependency {
                    schema: "ALTORA".into(),
                    name: "PICK_LIST".into(),
                    version,
                },
                PackageDependency {
                    schema: "ALTORA".into(),
                    name: "STOCK".into(),
                    version: stock,
                },
            ]
        );
    };
    let invalid = s.execute_package_ddl(&typo).unwrap();
    check_error(&invalid, &typo, 8);
    drop(s);

    let db = reopen(db, 8);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), invalid);
    assert_eq!(
        s.prepare_output(PICK_CALL).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(&source).unwrap();
    check_valid(&fixed, 9, list);
    preview_after_recovery(&mut s, false);
    drop(s);

    let db = reopen(db, 9);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    preview_after_recovery(&mut s, false);
    s.execute_ddl("drop table altora.pick_list").unwrap();
    let dropped = s.package_info(package).unwrap();
    let b = dropped.body.as_ref().unwrap();
    assert_eq!((b.status, b.generation), (Invalid, 9));
    assert_eq!(b.invalidation, Some(TableDropped));
    assert_eq!(b.dependencies, fixed.body.as_ref().unwrap().dependencies);
    s.execute_ddl(&PICK_LIST.replace("zone varchar2", "other_zone varchar2"))
        .unwrap();
    let other = s.table("altora.pick_list").unwrap().version;
    assert_ne!(other, list);
    assert_eq!(s.package_info(package).unwrap(), dropped);
    drop(s);

    let db = reopen(db, 11);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), dropped);
    assert_eq!(
        s.prepare_output(PICK_CALL).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let missing = s.execute_package_ddl(compile).unwrap();
    check_error(&missing, &source, 12);
    drop(s);

    let db = reopen(db, 12);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), missing);
    s.execute_ddl("drop table altora.pick_list").unwrap();
    s.execute_ddl(&PICK_LIST.replace("(8)", "(12)")).unwrap();
    let wide = s.table("altora.pick_list").unwrap().version;
    assert_ne!(wide, list);
    assert_ne!(wide, other);
    assert_eq!(s.package_info(package).unwrap(), missing);
    assert_eq!(
        s.prepare_output(PICK_CALL).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let recompiled = s.execute_package_ddl(compile).unwrap();
    check_valid(&recompiled, 15, wide);
    preview_after_recovery(&mut s, true);
    drop(s);

    let db = reopen(db, 15);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), recompiled);
    assert_eq!(s.table("altora.stock").unwrap().version, stock);
    assert_eq!(s.table("altora.pick_list").unwrap().version, wide);
    preview_after_recovery(&mut s, true);
}

#[test]
fn column_type_slots_and_values_do_not_extend_package_images() {
    for typed in [false, true] {
        let dir = Dir::new();
        let storage = if typed {
            Database::create_typed(&dir.0).unwrap()
        } else {
            Database::create_with_packages(&dir.0).unwrap()
        };
        let db = Instance::new(storage).unwrap();
        let mut s = db.open_session().unwrap();
        let (stock, list) = pick_schema(&mut s);
        let spec = format!("create package altora.stock_pick as {PICK_SIGNATURE}; end;");
        let start = dir.read(WAL).len();
        s.execute_package_ddl(&spec).unwrap();
        let wal = dir.read(WAL);
        // Фиксируем тот же формат для обеих версий журнала. Ширина OUT
        // относится к сигнатуре PREVIEW, ширина локальной зоны в образ не входит.
        let mut expected = Vec::from(1u64.to_le_bytes());
        expected.extend_from_slice(b"\x0aSTOCK_PICK");
        expected.extend_from_slice(&7u64.to_le_bytes());
        expected.push(1);
        expected.extend_from_slice(&(spec.len() as u32).to_le_bytes());
        expected.extend_from_slice(spec.as_bytes());
        let signature = b"\x01\x00\x07PREVIEW\x03\
                          \x06P_NEED\x01\x01\x00\x00\
                          \x04P_ID\x02\x01\x00\x00\
                          \x06P_ZONE\x02\x02\x10\x00";
        expected.extend_from_slice(&(signature.len() as u32).to_le_bytes());
        expected.extend_from_slice(signature);
        expected.push(0);
        assert_eq!(&wal[start + 32..wal.len() - 76], expected);
        *expected.last_mut().unwrap() = 1;
        let source = pick_body();
        let info = s.execute_package_ddl(&source).unwrap();
        assert_eq!(info.body.as_ref().unwrap().status, Valid);
        expected.extend_from_slice(&8u64.to_le_bytes());
        expected.push(1);
        expected.extend_from_slice(&(source.len() as u32).to_le_bytes());
        expected.extend_from_slice(source.as_bytes());
        expected.extend_from_slice(&7u64.to_le_bytes());
        expected.extend_from_slice(&2u16.to_le_bytes());
        expected.extend_from_slice(b"\x06ALTORA\x09PICK_LIST");
        expected.extend_from_slice(&list.to_le_bytes());
        expected.extend_from_slice(b"\x06ALTORA\x05STOCK");
        expected.extend_from_slice(&stock.to_le_bytes());
        let published = dir.read(WAL);
        assert_eq!(&published[wal.len() + 32..published.len() - 76], expected);
        preview_after_recovery(&mut s, false);
        assert_eq!(dir.read(WAL), published);
        #[cfg(unix)]
        {
            db.checkpoint().unwrap();
            let ckp = dir.read(CKP);
            let end = ckp.len() - 4;
            let start = end - expected.len();
            assert_eq!(
                &ckp[start - 4..start],
                &(expected.len() as u32).to_le_bytes()
            );
            assert_eq!(&ckp[start..end], expected);
        }
    }
}

#[test]
fn column_type_recovery_uses_the_package_owners_select_privilege() {
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        db.create_principal("ada").unwrap();
        let mut owner = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        owner.execute_ddl(TABLE).unwrap();
        let t = owner.table("app.t").unwrap();
        owner.grant(&t, "ada", &[Metadata]).unwrap();
        ada.execute_package_ddl(SPEC).unwrap();
        let source = concat!(
            "create package body p as\r\n",
            "procedure q(v out number) as /*ёж*/ x app.t.n%type := 7;\r\n",
            "begin v := x; end; end;"
        );
        let call = "begin ada.p.q(:v); end;";
        let denied = ada.execute_package_ddl(source).unwrap();
        let d = denied.body.as_ref().unwrap().diagnostic.unwrap();
        let column = "procedure q(v out number) as /*ёж*/ x ".chars().count() + 1;
        assert_eq!(
            (d.part, d.error.code(), d.line, d.column),
            (PackagePart::Body, "NO_TABLE", 2, column)
        );
        drop((ada, owner));

        let db = reopen(db, 5);
        let mut owner = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        assert_eq!(ada.package_info("p").unwrap(), denied);
        let t = owner.table("app.t").unwrap();
        owner.revoke(&t, "ada", &[Metadata]).unwrap();
        owner.grant(&t, "ada", &[Select]).unwrap();
        let bound = ada.execute_package_ddl(COMPILE).unwrap();
        let body = bound.body.as_ref().unwrap();
        assert_eq!((body.status, body.generation), (Valid, 8));
        assert_eq!(body.specification_generation, Some(4));
        assert_eq!(
            body.dependencies.as_ref(),
            [PackageDependency {
                schema: "APP".into(),
                name: "T".into(),
                version: t.version,
            }]
        );
        drop((ada, owner));

        let db = reopen(db, 8);
        let mut owner = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        assert_eq!(ada.package_info("p").unwrap(), bound);
        assert_eq!(owner.prepare_output(call).unwrap_err().code(), "NO_PACKAGE");
        let t = owner.table("app.t").unwrap();
        assert!(ada.has_privilege(&t, Select).unwrap());
        assert!(!ada.has_privilege(&t, Metadata).unwrap());
        let plan = ada.prepare_output(call).unwrap();
        let args = [OutputBind::Out(8)];
        assert_eq!(ada.execute_output(&plan, &args).unwrap(), [Number(7)]);
        owner.revoke(&t, "ada", &[Select]).unwrap();
        owner.grant(&t, "ada", &[Select]).unwrap();
        let revoked = ada.package_info("p").unwrap();
        let body = revoked.body.as_ref().unwrap();
        assert_eq!((body.status, body.generation), (Invalid, 8));
        assert_eq!(body.invalidation, Some(SelectRevoked));
        drop((plan, ada, owner));

        let db = reopen(db, 10);
        let mut ada = db.open_session_as("ada").unwrap();
        assert_eq!(ada.package_info("p").unwrap(), revoked);
        assert_eq!(
            ada.prepare_output(call).unwrap_err().code(),
            "INVALID_PACKAGE"
        );
        let repaired = ada.execute_package_ddl(COMPILE).unwrap();
        assert_eq!(repaired.specification, bound.specification);
        let body = repaired.body.as_ref().unwrap();
        assert_eq!((body.status, body.generation), (Valid, 11));
        assert_eq!(body.source.as_bytes(), source.as_bytes());
        assert_eq!(body.dependencies, bound.body.as_ref().unwrap().dependencies);
        let fresh = ada.prepare_output(call).unwrap();
        assert_eq!(ada.execute_output(&fresh, &args).unwrap(), [Number(7)]);
    });
}

const QUOTE_TABLE: &str =
    "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))";
const QUOTE_CALL: &str = "begin altora.stock_quote.check_pick(:id, :free, :need, :status); end;";
const QUOTE_SIGNATURE: &str = concat!(
    "procedure check_pick(p_id in number, p_free out number, ",
    "p_need in number, p_status out varchar2(16))"
);

fn quote_body() -> String {
    format!(
        "create or replace package body altora.stock_quote as
         {QUOTE_SIGNATURE} as
           v_bin altora.stock%rowtype;
           v_need altora.stock.qty%type := p_need;
         begin
           p_free := null;
           if p_id is null or p_id <= 0 or v_need is null or v_need <= 0 then
             p_status := 'ввод';
           else
             select * into v_bin from altora.stock where id = p_id;
             /*ёж*/ if v_bin.held is null or v_bin.qty is null or v_bin.held < 0
                or v_bin.qty < 0 or v_bin.held > v_bin.qty then
               p_status := 'сверка';
             else
               v_bin.qty := v_bin.qty - v_bin.held;
               p_free := v_bin.qty;
               if v_bin.qty < v_need then p_status := 'мало';
               elsif v_bin.zone is null then p_status := 'без зоны';
               else p_status := 'готово'; end if;
             end if;
           end if;
         exception
           when no_data_found then p_status := 'пропуск';
           when too_many_rows then p_status := 'дубль';
         end check_pick; end stock_quote;"
    )
    .replace('\n', "\r\n")
}

fn quote_schema(s: &mut Session) -> u64 {
    s.execute_ddl(QUOTE_TABLE).unwrap();
    for row in [
        "1,7,2,'юг'",
        "2,5,5,'юг'",
        "3,null,0,'юг'",
        "4,7,0,null",
        "6,2,0,'юг'",
        "6,3,0,'север'",
    ] {
        s.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
            .unwrap();
    }
    s.table("altora.stock").unwrap().version
}

fn quote_after_recovery(s: &mut Session, reordered: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::{Null, Text},
    };

    let plan = s.prepare_output(QUOTE_CALL).unwrap();
    for (id, need, free, status) in [
        (Number(1), Number(5), Number(5), "готово"),
        (Number(1), Number(6), Number(5), "мало"),
        (Null, Number(5), Null, "ввод"),
        (Number(6), Number(0), Null, "ввод"),
        (Number(5), Number(1), Null, "пропуск"),
        (Number(1), Number(5), Number(5), "готово"),
    ] {
        let args = [In(id), Out(8), In(need), Out(16)];
        assert_eq!(
            s.execute_output(&plan, &args).unwrap(),
            [free, Text(status.into())]
        );
    }
    if !reordered {
        for (id, free, status) in [
            (2, Number(0), "мало"),
            (3, Null, "сверка"),
            (4, Number(7), "без зоны"),
            (6, Null, "дубль"),
        ] {
            let args = [In(Number(id)), Out(8), In(Number(1)), Out(16)];
            assert_eq!(
                s.execute_output(&plan, &args).unwrap(),
                [free, Text(status.into())]
            );
        }
    }
    let table = s.table("altora.stock").unwrap();
    let (second, third) = if reordered { (2, 7) } else { (7, 2) };
    assert!(s
        .row_snapshot(&table)
        .unwrap()
        .scan()
        .any(|row| { row == [Number(1), Number(second), Number(third), Text("юг".into())] }));
}

#[test]
fn rowtype_diagnostics_and_reordered_fields_survive_wal_and_checkpoint_recovery() {
    recovery_cases(recover_stock_quote);
}

fn recover_stock_quote(typed: bool, snapshot: bool) {
    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    let stock = quote_schema(&mut s);
    let package = "altora.stock_quote";
    let compile = "alter package altora.stock_quote compile body";
    let spec = format!("create package {package} as {QUOTE_SIGNATURE}; end;");
    let signature = s.execute_package_ddl(&spec).unwrap();
    assert_eq!(signature.specification.generation, 8);
    assert_eq!(signature.specification.source.as_bytes(), spec.as_bytes());
    assert_eq!(signature.specification.status, Valid);
    let source = quote_body();
    let typo = source.replacen("v_bin.held", "v_bin.absent", 1);
    let check_error = |info: &altora_core::PackageInfo, text: &str, generation: u64| {
        assert_eq!(info.specification, signature.specification);
        let b = info.body.as_ref().unwrap();
        assert_eq!((b.status, b.generation), (Invalid, generation));
        assert_eq!(b.source.as_bytes(), text.as_bytes());
        assert_eq!(b.specification_generation, None);
        assert!(b.dependencies.is_empty());
        assert_eq!(b.invalidation, None);
        let d = b.diagnostic.unwrap();
        let column = "             /*ёж*/ if v_bin.".chars().count() + 1;
        assert_eq!(
            (d.part, d.error.code(), d.line, d.column),
            (PackagePart::Body, "UNKNOWN_NAME", 11, column)
        );
    };
    let check_valid = |info: &altora_core::PackageInfo, generation: u64, version: u64| {
        assert_eq!(info.specification, signature.specification);
        let b = info.body.as_ref().unwrap();
        assert_eq!((b.status, b.generation), (Valid, generation));
        assert_eq!(b.source.as_bytes(), source.as_bytes());
        assert_eq!(b.specification_generation, Some(8));
        assert_eq!(b.diagnostic, None);
        assert_eq!(b.invalidation, None);
        assert_eq!(
            b.dependencies.as_ref(),
            [PackageDependency {
                schema: "ALTORA".into(),
                name: "STOCK".into(),
                version,
            }]
        );
    };
    let invalid = s.execute_package_ddl(&typo).unwrap();
    check_error(&invalid, &typo, 9);
    drop(s);

    let db = reopen(db, 9);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), invalid);
    assert_eq!(
        s.prepare_output(QUOTE_CALL).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(&source).unwrap();
    check_valid(&fixed, 10, stock);
    quote_after_recovery(&mut s, false);
    drop(s);

    let db = reopen(db, 10);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    assert_eq!(s.table("altora.stock").unwrap().version, stock);
    quote_after_recovery(&mut s, false);
    s.execute_ddl("drop table altora.stock").unwrap();
    let dropped = s.package_info(package).unwrap();
    let b = dropped.body.as_ref().unwrap();
    assert_eq!((b.status, b.generation), (Invalid, 10));
    assert_eq!(b.invalidation, Some(TableDropped));
    assert_eq!(b.dependencies, fixed.body.as_ref().unwrap().dependencies);
    s.execute_ddl(&QUOTE_TABLE.replace("held number, ", ""))
        .unwrap();
    let missing = s.table("altora.stock").unwrap().version;
    assert_ne!(missing, stock);
    assert_eq!(s.package_info(package).unwrap(), dropped);
    drop(s);

    let db = reopen(db, 12);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), dropped);
    assert_eq!(s.table("altora.stock").unwrap().version, missing);
    assert_eq!(
        s.prepare_output(QUOTE_CALL).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let broken = s.execute_package_ddl(compile).unwrap();
    check_error(&broken, &source, 13);
    drop(s);

    let db = reopen(db, 13);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), broken);
    s.execute_ddl("drop table altora.stock").unwrap();
    s.execute_ddl(&QUOTE_TABLE.replace("qty number, held", "held number, qty"))
        .unwrap();
    s.execute_insert("insert into altora.stock values (1,2,7,'юг')", &[])
        .unwrap();
    let reordered = s.table("altora.stock").unwrap().version;
    assert_ne!(reordered, stock);
    assert_ne!(reordered, missing);
    assert_eq!(s.package_info(package).unwrap(), broken);
    assert_eq!(
        s.prepare_output(QUOTE_CALL).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let rebound = s.execute_package_ddl(compile).unwrap();
    check_valid(&rebound, 17, reordered);
    quote_after_recovery(&mut s, true);
    drop(s);

    let db = reopen(db, 17);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), rebound);
    assert_eq!(s.table("altora.stock").unwrap().version, reordered);
    quote_after_recovery(&mut s, true);
}

#[test]
fn rowtype_slots_and_values_do_not_extend_the_package_image() {
    for typed in [false, true] {
        let dir = Dir::new();
        let storage = if typed {
            Database::create_typed(&dir.0).unwrap()
        } else {
            Database::create_with_packages(&dir.0).unwrap()
        };
        let db = Instance::new(storage).unwrap();
        let mut s = db.open_session().unwrap();
        let version = quote_schema(&mut s);
        let spec = format!("create package altora.stock_quote as {QUOTE_SIGNATURE}; end;");
        let start = dir.read(WAL).len();
        s.execute_package_ddl(&spec).unwrap();
        let wal = dir.read(WAL);
        // Сверяем весь образ спецификации, включая четыре скалярных параметра.
        let mut expected = Vec::from(1u64.to_le_bytes());
        expected.extend_from_slice(b"\x0bSTOCK_QUOTE");
        expected.extend_from_slice(&8u64.to_le_bytes());
        expected.push(1);
        expected.extend_from_slice(&(spec.len() as u32).to_le_bytes());
        expected.extend_from_slice(spec.as_bytes());
        let signature = b"\x01\x00\x0aCHECK_PICK\x04\
                          \x04P_ID\x01\x01\x00\x00\
                          \x06P_FREE\x02\x01\x00\x00\
                          \x06P_NEED\x01\x01\x00\x00\
                          \x08P_STATUS\x02\x02\x10\x00";
        expected.extend_from_slice(&(signature.len() as u32).to_le_bytes());
        expected.extend_from_slice(signature);
        expected.push(0);
        assert_eq!(&wal[start + 32..wal.len() - 76], expected);

        // В теле остаются поколение, статус, исходник, версия спецификации
        // и единственная зависимость от STOCK. Слоты полей здесь не хранятся.
        *expected.last_mut().unwrap() = 1;
        let source = quote_body();
        let installed = s.execute_package_ddl(&source).unwrap();
        assert_eq!(installed.body.as_ref().unwrap().status, Valid);
        expected.extend_from_slice(&9u64.to_le_bytes());
        expected.push(1);
        expected.extend_from_slice(&(source.len() as u32).to_le_bytes());
        expected.extend_from_slice(source.as_bytes());
        expected.extend_from_slice(&8u64.to_le_bytes());
        expected.extend_from_slice(&1u16.to_le_bytes());
        expected.extend_from_slice(b"\x06ALTORA\x05STOCK");
        expected.extend_from_slice(&version.to_le_bytes());
        let published = dir.read(WAL);
        assert_eq!(&published[wal.len() + 32..published.len() - 76], expected);
        quote_after_recovery(&mut s, false);
        assert_eq!(dir.read(WAL), published);
        #[cfg(unix)]
        {
            db.checkpoint().unwrap();
            let ckp = dir.read(CKP);
            let end = ckp.len() - 4;
            let start = end - expected.len();
            assert_eq!(
                &ckp[start - 4..start],
                &(expected.len() as u32).to_le_bytes()
            );
            assert_eq!(&ckp[start..end], expected);
        }
    }
}

#[test]
fn rowtype_as_an_identifier_survives_wal_and_checkpoint_recovery() {
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        let header = "procedure rowtype(v out number)";
        s.execute_package_ddl(&format!("create package app.rowtype as {header}; end;"))
            .unwrap();
        let old = s
            .execute_package_ddl(&format!(
                "create package body app.rowtype as {header} as
                 RoWtYpE number := 6; begin v := rowtype + 1; end rowtype; end rowtype;"
            ))
            .unwrap();
        assert_eq!(old.body.as_ref().unwrap().status, Valid);
        drop(s);

        let db = reopen(db, 2);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("app.rowtype").unwrap(), old);
        let plan = s
            .prepare_output("begin app.rowtype.rowtype(:v); end;")
            .unwrap();
        assert_eq!(
            s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
            [Number(7)]
        );
    });
}

#[test]
fn rowtype_only_dependency_uses_the_package_owners_select_during_recovery() {
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        db.create_principal("ada").unwrap();
        let mut admin = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        admin.execute_ddl(TABLE).unwrap();
        let table = admin.table("app.t").unwrap();
        admin.grant(&table, "ada", &[Metadata]).unwrap();
        let signature = ada.execute_package_ddl(SPEC).unwrap();
        let source = concat!(
            "create package body p as\r\n",
            "procedure q(v out number) as\r\n",
            "  function pick(k in number) return number is\r\n",
            "  begin if k = 1 then declare\r\n",
            "    /*ёж*/ r app.t%rowtype;\r\n",
            "  begin r.n := 1; return r.n; end; end if; return 7; end pick;\r\n",
            "begin v := pick(0); end; end;"
        );
        let call = "begin ada.p.q(:v); end;";
        let denied = ada.execute_package_ddl(source).unwrap();
        let b = denied.body.as_ref().unwrap();
        assert_eq!((b.status, b.generation), (Invalid, 5));
        let d = b.diagnostic.unwrap();
        let column = "    /*ёж*/ r ".chars().count() + 1;
        assert_eq!(
            (d.part, d.error.code(), d.line, d.column),
            (PackagePart::Body, "NO_TABLE", 5, column)
        );
        drop((ada, admin));

        let db = reopen(db, 5);
        let mut admin = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        assert_eq!(ada.package_info("p").unwrap(), denied);
        let t = admin.table("app.t").unwrap();
        assert_eq!(t.version, table.version);
        admin.revoke(&t, "ada", &[Metadata]).unwrap();
        admin.grant(&t, "ada", &[Select]).unwrap();
        let bound = ada.execute_package_ddl(COMPILE).unwrap();
        assert_eq!(bound.specification, signature.specification);
        let body = bound.body.as_ref().unwrap();
        assert_eq!((body.status, body.generation), (Valid, 8));
        assert_eq!(body.specification_generation, Some(4));
        assert_eq!(
            body.dependencies.as_ref(),
            [PackageDependency {
                schema: "APP".into(),
                name: "T".into(),
                version: t.version,
            }]
        );
        drop((ada, admin));

        let db = reopen(db, 8);
        let mut admin = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        assert_eq!(ada.package_info("p").unwrap(), bound);
        assert_eq!(admin.prepare_output(call).unwrap_err().code(), "NO_PACKAGE");
        let t = admin.table("app.t").unwrap();
        assert!(ada.has_privilege(&t, Select).unwrap());
        assert!(!ada.has_privilege(&t, Metadata).unwrap());
        let plan = ada.prepare_output(call).unwrap();
        let args = [OutputBind::Out(8)];
        assert_eq!(ada.execute_output(&plan, &args).unwrap(), [Number(7)]);
        admin.revoke(&t, "ada", &[Select]).unwrap();
        admin.grant(&t, "ada", &[Select]).unwrap();
        let revoked = ada.package_info("p").unwrap();
        let body = revoked.body.as_ref().unwrap();
        assert_eq!((body.status, body.generation), (Invalid, 8));
        assert_eq!(body.invalidation, Some(SelectRevoked));
        assert_eq!(body.dependencies, bound.body.as_ref().unwrap().dependencies);
        drop((plan, ada, admin));

        let db = reopen(db, 10);
        let mut ada = db.open_session_as("ada").unwrap();
        assert_eq!(ada.package_info("p").unwrap(), revoked);
        assert_eq!(
            ada.prepare_output(call).unwrap_err().code(),
            "INVALID_PACKAGE"
        );
        let repaired = ada.execute_package_ddl(COMPILE).unwrap();
        assert_eq!(repaired.specification, bound.specification);
        let body = repaired.body.as_ref().unwrap();
        assert_eq!((body.status, body.generation), (Valid, 11));
        assert_eq!(body.source.as_bytes(), source.as_bytes());
        assert_eq!(body.dependencies, bound.body.as_ref().unwrap().dependencies);
        let fresh = ada.prepare_output(call).unwrap();
        assert_eq!(ada.execute_output(&fresh, &args).unwrap(), [Number(7)]);
    });
}

#[test]
fn package_insert_recovers_diagnostics_versions_and_only_committed_requests() {
    recovery_cases(recover_request);
}

fn recover_request(typed: bool, snapshot: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Text,
    };

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl(QUOTE_TABLE).unwrap();
    s.execute_ddl(concat!(
        "create table altora.pick_request(request_id number primary key, ",
        "stock_id number not null, need number not null, zone varchar2(16) not null)"
    ))
    .unwrap();
    s.execute_insert("insert into altora.stock values (1,7,2,'юг')", &[])
        .unwrap();
    let stock_version = s.table("altora.stock").unwrap().version;
    let request_version = s.table("altora.pick_request").unwrap().version;
    let rows = |s: &Session, expected: &[i64]| {
        let stock = s.table("altora.stock").unwrap();
        let target = s.table("altora.pick_request").unwrap();
        assert_eq!(stock.version, stock_version);
        assert_eq!(target.version, request_version);
        let original = [Number(1), Number(7), Number(2), Text("юг".into())];
        let snapshot = s.row_snapshot(&stock).unwrap();
        assert!(snapshot.scan().eq([original.as_slice()]));
        assert_eq!(
            s.row_snapshot(&target).unwrap().scan().len(),
            expected.len()
        );
        for &id in expected {
            let (_, row) = s.row_by_key(&target, &Number(id)).unwrap().unwrap();
            assert_eq!(row, [Number(id), Number(1), Number(5), Text("юг".into())]);
        }
    };

    let package = "altora.pick_api";
    let header = concat!(
        "procedure submit(p_request in number, p_id in number, ",
        "p_need in number, p_status out varchar2(16))"
    );
    let call = "begin altora.pick_api.submit(:request, :id, :need, :status); end;";
    let spec = format!("create package {package} as {header}; end;");
    let source = format!(
        "create or replace package body {package} as\r\n\
         {header} as\r\n\
         v_bin altora.stock%rowtype;\r\n\
         v_zone altora.pick_request.zone%type;\r\n\
         begin\r\n\
         select * into v_bin from altora.stock where id = p_id;\r\n\
         v_zone := v_bin.zone;\r\n\
         insert into altora.pick_request values (p_request, p_id, p_need, /*ёж*/ v_zone);\r\n\
         p_status := 'очередь'; end submit; end pick_api;"
    );
    let typo = source.replace("v_zone);", "v_zon);");
    let signature = s.execute_package_ddl(&spec).unwrap();
    assert_eq!(signature.specification.generation, 4);
    assert_eq!(signature.specification.status, Valid);
    assert_eq!(signature.specification.source.as_bytes(), spec.as_bytes());
    let invalid = s.execute_package_ddl(&typo).unwrap();
    assert_eq!(invalid.specification, signature.specification);
    let bad = invalid.body.as_ref().unwrap();
    assert_eq!((bad.status, bad.generation), (Invalid, 5));
    assert_eq!(bad.source.as_bytes(), typo.as_bytes());
    assert_eq!(bad.specification_generation, None);
    assert!(bad.dependencies.is_empty());
    assert_eq!(bad.invalidation, None);
    let d = bad.diagnostic.unwrap();
    let (prefix, _) = typo.split_once("v_zon);").unwrap();
    let column = prefix.lines().last().unwrap().chars().count() + 1;
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", 8, column)
    );
    rows(&s, &[]);
    drop(s);

    let db = reopen(db, 5);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), invalid);
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    rows(&s, &[]);
    let fixed = s.execute_package_ddl(&source).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    let body = fixed.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Valid, 6));
    assert_eq!(body.source.as_bytes(), source.as_bytes());
    assert_eq!(body.specification_generation, Some(4));
    assert_eq!(body.diagnostic, None);
    assert_eq!(body.invalidation, None);
    assert_eq!(body.dependencies.len(), 2);
    for (name, version) in [("STOCK", stock_version), ("PICK_REQUEST", request_version)] {
        assert!(body.dependencies.contains(&PackageDependency {
            schema: "ALTORA".into(),
            name: name.into(),
            version,
        }));
    }
    rows(&s, &[]);
    let submit = |s: &mut Session, plan: &altora_core::OutputPlan, id| {
        let args = [In(Number(id)), In(Number(1)), In(Number(5)), Out(16)];
        assert_eq!(
            s.execute_output(plan, &args).unwrap(),
            [Text("очередь".into())]
        );
    };
    s.enable_transactions();
    s.enable_package_insert();
    let plan = s.prepare_output(call).unwrap();
    submit(&mut s, &plan, 101);
    rows(&s, &[101]);
    s.commit().unwrap();
    submit(&mut s, &plan, 108);
    rows(&s, &[101, 108]);
    s.rollback().unwrap();
    submit(&mut s, &plan, 109);
    rows(&s, &[101, 109]);
    drop(plan);
    drop(s); // Незавершённая 109 не образует группы WAL.

    let db = reopen(db, 7);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    // Сверяем состояние до включения записи и до первого вызова после открытия.
    rows(&s, &[101]);
    assert!(!s.has_pending_writes().unwrap());
    s.enable_transactions();
    let plan = s.prepare_output(call).unwrap();
    let args = [In(Number(110)), In(Number(1)), In(Number(5)), Out(16)];
    assert_eq!(
        s.execute_output(&plan, &args).unwrap_err().code(),
        "PACKAGE_INSERT_DISABLED"
    );
    rows(&s, &[101]);
    assert!(!s.has_pending_writes().unwrap());
    s.enable_package_insert();
    submit(&mut s, &plan, 110);
    rows(&s, &[101, 110]);
    s.commit().unwrap();
    drop(plan);
    drop(s);

    let db = reopen(db, 8);
    let s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    rows(&s, &[101, 110]);
}

#[test]
fn insert_as_a_variable_and_local_procedure_survives_wal_and_checkpoint_recovery() {
    recovery_cases(|typed, snapshot| {
        for (code, expected) in [
            (
                "insert number; begin insert /* into */ := 7; v := insert;",
                7,
            ),
            (
                "procedure insert(x out number) is begin x := 8; end insert;
                 begin insert(v);",
                8,
            ),
        ] {
            let (db, reopen) = recovery_database(typed, snapshot);
            let mut s = db.open_session().unwrap();
            s.execute_package_ddl(SPEC).unwrap();
            let source = format!(
                "create package body p as procedure q(v out number) as {code} end q; end p;"
            );
            let old = s.execute_package_ddl(&source).unwrap();
            let body = old.body.as_ref().unwrap();
            assert_eq!((body.status, body.generation), (Valid, 2));
            assert_eq!(body.source.as_bytes(), source.as_bytes());
            assert!(body.dependencies.is_empty());
            drop(s);

            let db = reopen(db, 2);
            let mut s = db.open_session().unwrap();
            assert_eq!(s.package_info("p").unwrap(), old);
            // Ранее допустимые имена не требуют разрешения на запись или ручного режима.
            let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
            assert_eq!(
                s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
                [Number(expected)]
            );
            assert!(!s.has_pending_writes().unwrap());
        }
    });
}

#[test]
fn package_update_recovers_diagnostics_versions_and_only_committed_reservations() {
    recovery_cases(recover_reservation);
}

fn recover_reservation(typed: bool, snapshot: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Text,
    };

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    let balance = "altora.stock_balance";
    let hold = "altora.stock_hold";
    s.execute_ddl(concat!(
        "create table altora.stock_balance(id number primary key, ",
        "qty number, held number, zone varchar2(16))"
    ))
    .unwrap();
    s.execute_ddl(concat!(
        "create table altora.stock_hold(request_id number primary key, ",
        "stock_id number not null, need number not null, zone varchar2(16) not null)"
    ))
    .unwrap();
    for row in ["1,7,0,'юг'", "6,9,1,'север'", "7,8,2,'запад'"] {
        s.execute_insert(&format!("insert into {balance} values ({row})"), &[])
            .unwrap();
    }
    let balance_version = s.table(balance).unwrap().version;
    let hold_version = s.table(hold).unwrap().version;
    let rows = |s: &Session, held: [i64; 3], expected: &[(i64, i64, i64, &str)]| {
        let stock = s.table(balance).unwrap();
        let requests = s.table(hold).unwrap();
        assert_eq!(stock.version, balance_version);
        assert_eq!(requests.version, hold_version);
        let bins = [(1, 7, "юг"), (6, 9, "север"), (7, 8, "запад")];
        assert_eq!(s.row_snapshot(&stock).unwrap().scan().len(), bins.len());
        for ((id, qty, zone), n) in bins.into_iter().zip(held) {
            let (_, row) = s.row_by_key(&stock, &Number(id)).unwrap().unwrap();
            assert_eq!(row, [Number(id), Number(qty), Number(n), Text(zone.into())]);
        }
        assert_eq!(
            s.row_snapshot(&requests).unwrap().scan().len(),
            expected.len()
        );
        for &(request, id, need, zone) in expected {
            let (_, row) = s.row_by_key(&requests, &Number(request)).unwrap().unwrap();
            assert_eq!(
                row,
                [Number(request), Number(id), Number(need), Text(zone.into())]
            );
        }
    };

    let package = "altora.reserve_api";
    let header = concat!(
        "procedure place(p_request in number, p_id in number, p_need in number, ",
        "p_changed out number, p_free out number, p_status out varchar2(16))"
    );
    let call = "begin altora.reserve_api.place(:req,:id,:need,:changed,:free,:status); end;";
    let spec = format!("create package {package} as {header}; end;");
    let source = format!(
        "create or replace package body {package} as
         {header} as
           v_bin altora.stock_balance%rowtype;
           v_qty number; v_old number; v_new number; v_count number;
           v_zone altora.stock_hold.zone%type;
         begin
           p_changed := 0; p_free := null;
           if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
              or p_need is null or p_need <= 0 then
             p_status := 'ввод';
           else
             select * into v_bin from altora.stock_balance where id = p_id;
             if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
                or v_bin.held < 0 or v_bin.held > v_bin.qty then
               p_status := 'сверка';
             elsif v_bin.qty - v_bin.held < p_need then
               p_status := 'мало';
             elsif v_bin.zone is null then
               p_status := 'без зоны';
             else
               v_qty := v_bin.qty; v_old := v_bin.held; v_zone := v_bin.zone;
               v_new := v_old + p_need;
               update altora.stock_balance set held = v_new
                 where id = p_id and qty = v_qty and held = /*ёж*/ v_old and zone = v_zone;
               v_count := sql%rowcount;
               p_changed := v_count;
               if v_count = 0 then
                 p_status := 'повтор';
               else
                 insert into altora.stock_hold values (p_request, p_id, p_need, v_zone);
                 p_free := v_qty - v_new;
                 p_status := 'резерв';
               end if;
             end if;
           end if;
         exception when no_data_found then p_status := 'пропуск';
         end place; end reserve_api;"
    )
    .replace('\n', "\r\n");
    let typo = source.replace("/*ёж*/ v_old", "/*ёж*/ v_oldd");
    let signature = s.execute_package_ddl(&spec).unwrap();
    assert_eq!(signature.specification.generation, 6);
    assert_eq!(signature.specification.status, Valid);
    assert_eq!(signature.specification.source.as_bytes(), spec.as_bytes());
    let invalid = s.execute_package_ddl(&typo).unwrap();
    assert_eq!(invalid.specification, signature.specification);
    let bad = invalid.body.as_ref().unwrap();
    assert_eq!((bad.status, bad.generation), (Invalid, 7));
    assert_eq!(bad.source.as_bytes(), typo.as_bytes());
    assert_eq!(bad.specification_generation, None);
    assert_eq!(bad.invalidation, None);
    assert!(bad.dependencies.is_empty());
    let d = bad.diagnostic.unwrap();
    let (prefix, _) = typo.split_once("v_oldd").unwrap();
    let line = prefix.lines().count();
    let column = prefix.lines().last().unwrap().chars().count() + 1;
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (PackagePart::Body, "UNKNOWN_NAME", line, column)
    );
    rows(&s, [0, 1, 2], &[]);
    drop(s);

    let db = reopen(db, 7);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), invalid);
    rows(&s, [0, 1, 2], &[]);
    assert_eq!(
        s.prepare_output(call).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    let fixed = s.execute_package_ddl(&source).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    let body = fixed.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Valid, 8));
    assert_eq!(body.source.as_bytes(), source.as_bytes());
    assert_eq!(body.specification_generation, Some(6));
    assert_eq!(body.diagnostic, None);
    assert_eq!(body.invalidation, None);
    assert_eq!(body.dependencies.len(), 2);
    for (name, version) in [
        ("STOCK_BALANCE", balance_version),
        ("STOCK_HOLD", hold_version),
    ] {
        assert!(body.dependencies.contains(&PackageDependency {
            schema: "ALTORA".into(),
            name: name.into(),
            version,
        }));
    }
    rows(&s, [0, 1, 2], &[]);

    let args = |[request, id, need]: [i64; 3]| {
        [
            In(Number(request)),
            In(Number(id)),
            In(Number(need)),
            Out(8),
            Out(8),
            Out(16),
        ]
    };
    let place = |s: &mut Session, plan: &altora_core::OutputPlan, input, free| {
        assert_eq!(
            s.execute_output(plan, &args(input)).unwrap(),
            [Number(1), Number(free), Text("резерв".into())]
        );
    };
    s.enable_transactions();
    s.enable_package_update();
    s.enable_package_insert();
    let plan = s.prepare_output(call).unwrap();
    let committed = (201, 1, 3, "юг");
    place(&mut s, &plan, [201, 1, 3], 4);
    s.savepoint("keep").unwrap();
    place(&mut s, &plan, [202, 1, 4], 0);
    rows(&s, [7, 1, 2], &[committed, (202, 1, 4, "юг")]);
    s.rollback_to("keep").unwrap();
    rows(&s, [3, 1, 2], &[committed]);
    // Неудачный INSERT откатывает изменение другого остатка внутри той же транзакции.
    assert_eq!(
        s.execute_output(&plan, &args([201, 6, 1]))
            .unwrap_err()
            .code(),
        "DUPLICATE_KEY"
    );
    rows(&s, [3, 1, 2], &[committed]);
    rows(&db.open_session().unwrap(), [0, 1, 2], &[]);
    s.commit().unwrap();
    rows(&db.open_session().unwrap(), [3, 1, 2], &[committed]);
    place(&mut s, &plan, [203, 6, 5], 3);
    rows(&s, [3, 6, 2], &[committed, (203, 6, 5, "север")]);
    s.rollback().unwrap();
    rows(&s, [3, 1, 2], &[committed]);
    place(&mut s, &plan, [204, 7, 2], 4);
    rows(&s, [3, 1, 4], &[committed, (204, 7, 2, "запад")]);
    drop(plan);
    drop(s);

    // Восьмая группа исправила тело, девятая содержит обе записи резерва 201.
    let db = reopen(db, 9);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    rows(&s, [3, 1, 2], &[committed]);
    assert!(!s.has_pending_writes().unwrap());
    s.enable_transactions();
    s.enable_package_insert();
    let plan = s.prepare_output(call).unwrap();
    assert_eq!(
        s.execute_output(&plan, &args([202, 1, 4]))
            .unwrap_err()
            .code(),
        "PACKAGE_UPDATE_DISABLED"
    );
    rows(&s, [3, 1, 2], &[committed]);
    assert!(!s.has_pending_writes().unwrap());
    s.enable_package_update();
    place(&mut s, &plan, [202, 1, 4], 0);
    rows(&s, [7, 1, 2], &[committed, (202, 1, 4, "юг")]);
    s.rollback().unwrap();
    drop(plan);
    drop(s);

    let db = reopen(db, 9);
    let s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    rows(&s, [3, 1, 2], &[committed]);
}

#[test]
fn update_sql_and_raise_identifiers_keep_their_old_meaning_after_recovery() {
    recovery_cases(|typed, snapshot| {
        for (code, expected) in [
            (
                "update number; sql number;
                 begin update /* set */ := 6; sql := update + 1; v := sql;",
                7,
            ),
            (
                "procedure update(sql out number) is begin sql := 8; end update;
                 begin update /* set */ (v);",
                8,
            ),
            (
                "delete number; begin delete /* from */ := 6; v := delete + 1;",
                7,
            ),
            (
                "procedure delete(x out number) is begin x := 8; end delete;
                 begin delete /* from */ (v);",
                8,
            ),
            (
                "raise number; begin raise /* no_data_found */ := 6; v := raise + 1;",
                7,
            ),
            (
                "procedure raise(x out number) is begin x := 8; end raise;
                 begin raise /* no_data_found */ (v);",
                8,
            ),
            (
                "begin raise no_data_found; v := 0; exception when no_data_found then v := 9;",
                9,
            ),
        ] {
            let (db, reopen) = recovery_database(typed, snapshot);
            let mut s = db.open_session().unwrap();
            s.execute_package_ddl(SPEC).unwrap();
            let source = format!(
                "create package body p as procedure q(v out number) as {code} end q; end p;"
            );
            let original = s.execute_package_ddl(&source).unwrap();
            let body = original.body.as_ref().unwrap();
            assert_eq!((body.status, body.generation), (Valid, 2));
            assert_eq!(body.source.as_bytes(), source.as_bytes());
            assert!(body.dependencies.is_empty());
            drop(s);

            let db = reopen(db, 2);
            let mut s = db.open_session().unwrap();
            assert_eq!(s.package_info("p").unwrap(), original);
            let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
            assert_eq!(
                s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
                [Number(expected)]
            );
            assert!(!s.has_pending_writes().unwrap());
        }
    });
}

#[test]
fn recovered_insert_only_package_needs_no_update_permission() {
    use altora_core::OutputBind::{In, Out};
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        let target = "altora.pick_request";
        let package = "altora.pick_api";
        let header = "procedure submit(p_request in number, result_n out number)";
        s.execute_ddl("create table altora.pick_request(request_id number primary key)")
            .unwrap();
        let version = s.table(target).unwrap().version;
        s.execute_package_ddl(&format!("create package {package} as {header}; end;"))
            .unwrap();
        let source = format!(
            "create package body {package} as {header} as
             begin insert into altora.pick_request values (p_request);
             result_n := p_request; end submit; end pick_api;"
        );
        let original = s.execute_package_ddl(&source).unwrap();
        let body = original.body.as_ref().unwrap();
        assert_eq!((body.status, body.generation), (Valid, 3));
        assert_eq!(body.source.as_bytes(), source.as_bytes());
        assert_eq!(
            body.dependencies.as_ref(),
            [PackageDependency {
                schema: "ALTORA".into(),
                name: "PICK_REQUEST".into(),
                version,
            }]
        );
        drop(s);

        let db = reopen(db, 3);
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info(package).unwrap(), original);
        let t = s.table(target).unwrap();
        assert_eq!(t.version, version);
        let plan = s
            .prepare_output("begin altora.pick_api.submit(:req,:n); end;")
            .unwrap();
        let args = [In(Number(101)), Out(8)];
        s.enable_transactions();
        assert_eq!(
            s.execute_output(&plan, &args).unwrap_err().code(),
            "PACKAGE_INSERT_DISABLED"
        );
        assert!(!s.has_pending_writes().unwrap());
        assert_eq!(s.row_snapshot(&t).unwrap().scan().len(), 0);
        s.enable_package_insert();
        assert_eq!(s.execute_output(&plan, &args).unwrap(), [Number(101)]);
        s.commit().unwrap();
        drop(plan);
        drop(s);

        let db = reopen(db, 4);
        let s = db.open_session().unwrap();
        assert_eq!(s.package_info(package).unwrap(), original);
        let t = s.table(target).unwrap();
        assert_eq!(t.version, version);
        assert_eq!(s.row_snapshot(&t).unwrap().scan().len(), 1);
        let (_, row) = s.row_by_key(&t, &Number(101)).unwrap().unwrap();
        assert_eq!(row, [Number(101)]);
    });
}

#[path = "common/release_sql.rs"]
mod release_sql;

#[test]
fn release_recovers_only_the_committed_update_delete_pair_and_exact_body() {
    recovery_cases(recover_release);
}

fn recover_release(typed: bool, snapshot: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::{Null, Text},
    };
    use release_sql::{BODY, DELETE, PLACE_HEADER, RELEASE, RELEASE_HEADER};

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    let package = "altora.reserve_api";
    let balance = "altora.stock_balance";
    let hold = "altora.stock_hold";
    s.execute_ddl(
        "create table altora.stock_balance(id number primary key, qty number,
                    held number, zone varchar2(16))",
    )
    .unwrap();
    s.execute_ddl(
        "create table altora.stock_hold(request_id number primary key, stock_id number not null,
                    need number not null, zone varchar2(16) not null)",
    )
    .unwrap();
    s.execute_insert("insert into altora.stock_balance values (1,7,0,'юг')", &[])
        .unwrap();
    let balance_version = s.table(balance).unwrap().version;
    let hold_version = s.table(hold).unwrap().version;
    let check = |s: &Session, held: i64, requests: &[(i64, i64)]| {
        let b = s.table(balance).unwrap();
        let h = s.table(hold).unwrap();
        assert_eq!((b.version, h.version), (balance_version, hold_version));
        assert_eq!(s.row_snapshot(&b).unwrap().scan().len(), 1);
        assert_eq!(
            s.row_by_key(&b, &Number(1)).unwrap().unwrap().1,
            [Number(1), Number(7), Number(held), Text("юг".into())]
        );
        assert_eq!(s.row_snapshot(&h).unwrap().scan().len(), requests.len());
        for &(req, need) in requests {
            assert_eq!(
                s.row_by_key(&h, &Number(req)).unwrap().unwrap().1,
                [Number(req), Number(1), Number(need), Text("юг".into())]
            );
        }
    };
    let spec = format!(
        "create package {package} as {PLACE_HEADER}; {RELEASE_HEADER};
         procedure set_miss(n in number); procedure read_calls(n out number); end;"
    );
    let source = BODY
        .replacen("create package body", "create or replace package body", 1)
        .replace("@place@", PLACE_HEADER)
        .replace("@release@", RELEASE_HEADER)
        .replace("@helper@", "")
        .replace("@delete@", DELETE)
        .replace("and need = v_need", "and need = /*ёж*/ v_need")
        .replace('\n', "\r\n");
    let typo = source.replace("/*ёж*/ v_need", "/*ёж*/ v_needd");
    let signature = s.execute_package_ddl(&spec).unwrap();
    assert_eq!(signature.specification.generation, 4);
    let invalid = s.execute_package_ddl(&typo).unwrap();
    let bad = invalid.body.as_ref().unwrap();
    assert_eq!((bad.status, bad.generation), (Invalid, 5));
    assert_eq!(bad.source.as_bytes(), typo.as_bytes());
    assert!(bad.dependencies.is_empty());
    let before = typo.split_once("v_needd").unwrap().0;
    let d = bad.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code()),
        (PackagePart::Body, "UNKNOWN_NAME")
    );
    assert_eq!(
        (d.line, d.column),
        (
            before.lines().count(),
            before.lines().last().unwrap().chars().count() + 1
        )
    );
    drop(s);

    let db = reopen(db, 5);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), invalid);
    assert_eq!(
        s.prepare_output(RELEASE).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    check(&s, 0, &[]);
    let fixed = s.execute_package_ddl(&source).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    let body = fixed.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Valid, 6));
    assert_eq!(body.source.as_bytes(), source.as_bytes());
    assert_eq!(body.specification_generation, Some(4));
    assert_eq!(body.dependencies.len(), 2);
    for (name, version) in [
        ("STOCK_BALANCE", balance_version),
        ("STOCK_HOLD", hold_version),
    ] {
        assert!(body.dependencies.contains(&PackageDependency {
            schema: "ALTORA".into(),
            name: name.into(),
            version,
        }));
    }

    // Заполнение доступно с прежними флагами, без DELETE. Обе заявки в одной группе.
    s.enable_transactions();
    s.enable_package_update();
    s.enable_package_insert();
    let place = s
        .prepare_output("begin altora.reserve_api.place(:req,:id,:need,:ok,:free,:status); end;")
        .unwrap();
    for (req, need, free) in [(201, 3, 4), (202, 2, 2)] {
        let input = [
            In(Number(req)),
            In(Number(1)),
            In(Number(need)),
            Out(8),
            Out(8),
            Out(16),
        ];
        assert_eq!(
            s.execute_output(&place, &input).unwrap(),
            [Number(1), Number(free), Text("резерв".into())]
        );
    }
    s.commit().unwrap();
    drop(place);
    let both = &[(201, 3), (202, 2)];
    let remaining = &[(202, 2)];
    let args = |req| [In(Number(req)), In(Number(1)), Out(8), Out(8), Out(16)];
    let release = |s: &mut Session, plan: &altora_core::OutputPlan, req, free| {
        assert_eq!(
            s.execute_output(plan, &args(req)).unwrap(),
            [Number(1), Number(free), Text("снято".into())]
        );
    };
    s.enable_package_delete();
    let plan = s.prepare_output(RELEASE).unwrap();
    s.savepoint("keep").unwrap();
    release(&mut s, &plan, 201, 5);
    check(&s, 2, remaining);
    s.rollback_to("keep").unwrap();
    check(&s, 5, both);
    s.rollback().unwrap();
    drop(plan);
    drop(s);

    // Новый вход не наследует ни флаги, ни состояние предыдущего вызова.
    let db = reopen(db, 7);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    check(&s, 5, both);
    assert!(!s.has_pending_writes().unwrap());
    s.enable_transactions();
    s.enable_package_update();
    let plan = s.prepare_output(RELEASE).unwrap();
    assert_eq!(
        s.execute_output(&plan, &args(201)).unwrap_err().code(),
        "PACKAGE_DELETE_DISABLED"
    );
    check(&s, 5, both);
    assert!(!s.has_pending_writes().unwrap());
    s.enable_package_delete();
    let mismatch = s
        .prepare_output("begin altora.reserve_api.set_miss(:n); end;")
        .unwrap();
    assert!(s
        .execute_output(&mismatch, &[In(Number(1))])
        .unwrap()
        .is_empty());
    assert_eq!(
        s.execute_output(&plan, &args(201)).unwrap_err().code(),
        "NO_DATA_FOUND"
    );
    check(&s, 5, both);
    assert!(!s.has_pending_writes().unwrap());
    assert!(s
        .execute_output(&mismatch, &[In(Number(0))])
        .unwrap()
        .is_empty());
    drop(mismatch);
    release(&mut s, &plan, 201, 5);
    check(&s, 2, remaining);
    check(&db.open_session().unwrap(), 5, both);
    s.commit().unwrap();
    check(&db.open_session().unwrap(), 2, remaining);
    release(&mut s, &plan, 202, 7);
    check(&s, 0, &[]);
    drop(plan);
    drop(s);

    // Восьмая группа — уменьшение held и удаление 201. Незавершённая
    // отмена 202 отсутствует. До первого явного вызова проверяем обе таблицы.
    let db = reopen(db, 8);
    let mut s = db.open_session().unwrap();
    check(&s, 2, remaining);
    assert_eq!(s.package_info(package).unwrap(), fixed);
    s.enable_transactions();
    s.enable_package_delete();
    let plan = s.prepare_output(RELEASE).unwrap();
    assert_eq!(
        s.execute_output(&plan, &args(202)).unwrap_err().code(),
        "PACKAGE_UPDATE_DISABLED"
    );
    assert!(!s.has_pending_writes().unwrap());
    s.enable_package_update();
    assert_eq!(
        s.execute_output(&plan, &args(201)).unwrap(),
        [Number(0), Null, Text("нет".into())]
    );
    assert!(!s.has_pending_writes().unwrap());
    release(&mut s, &plan, 202, 7);
    check(&s, 0, &[]);
    s.rollback().unwrap();
    check(&s, 2, remaining);
    drop(plan);
    drop(s);

    let db = reopen(db, 8);
    let s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    check(&s, 2, remaining);
}

#[path = "common/submit_sql.rs"]
mod submit_sql;

#[test]
fn submit_once_recovers_exact_handler_diagnostics_and_only_the_committed_first_zone() {
    recovery_cases(|typed, snapshot| {
        for local in [false, true] {
            recover_submit_once(typed, snapshot, local);
        }
    });
}

fn recover_submit_once(typed: bool, snapshot: bool, local: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Text,
    };
    use submit_sql::{ONCE, QUEUE, SEED, STOCK, SUBMIT};

    let (db, reopen) = recovery_database(typed, snapshot);
    let mut s = db.open_session().unwrap();
    s.execute_ddl(STOCK).unwrap();
    s.execute_ddl(QUEUE).unwrap();
    for sql in SEED {
        s.execute_insert(sql, &[]).unwrap();
    }
    let stock = "altora.stock";
    let queue = "altora.pick_request";
    let package = "altora.pick_api";
    let stock_version = s.table(stock).unwrap().version;
    let queue_version = s.table(queue).unwrap().version;
    let rows = |s: &Session, zone: &str, ids: &[i64]| {
        let requests = s.table(queue).unwrap();
        let bins = s.table(stock).unwrap();
        assert_eq!(
            (bins.version, requests.version),
            (stock_version, queue_version)
        );
        let view = s.row_snapshot(&bins).unwrap();
        assert_eq!(view.scan().len(), 2);
        for expected in [
            [Number(1), Number(7), Number(2), Text(zone.into())],
            [Number(2), Number(8), Number(0), Text("север".into())],
        ] {
            assert!(view.scan().any(|row| row == expected));
        }
        assert_eq!(s.row_snapshot(&requests).unwrap().scan().len(), ids.len());
        for &id in ids {
            let expected_zone = if id == 101 { "юг" } else { zone };
            assert_eq!(
                s.row_by_key(&requests, &Number(id)).unwrap().unwrap().1,
                [Number(id), Number(1), Number(5), Text(expected_zone.into())]
            );
        }
    };
    let (spec, template) = submit_sql::package(local);
    let source = template.replace('\n', "\r\n");
    let typo = source.replace("/* ёж */ v_missing := 1", "/* ёж */ v_misssing := 1");
    let before = typo.split_once("v_misssing").unwrap().0;
    let signature = s.execute_package_ddl(&spec).unwrap();
    assert_eq!(
        (
            signature.specification.status,
            signature.specification.generation
        ),
        (Valid, 5)
    );
    assert_eq!(signature.specification.source.as_bytes(), spec.as_bytes());
    let invalid = s.execute_package_ddl(&typo).unwrap();
    assert_eq!(invalid.specification, signature.specification);
    let bad = invalid.body.as_ref().unwrap();
    assert_eq!((bad.status, bad.generation), (Invalid, 6));
    assert_eq!(bad.source.as_bytes(), typo.as_bytes());
    assert_eq!(bad.specification_generation, None);
    assert_eq!(bad.invalidation, None);
    assert!(bad.dependencies.is_empty());
    let d = bad.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code()),
        (PackagePart::Body, "UNKNOWN_NAME")
    );
    assert_eq!(
        (d.line, d.column),
        (
            before.lines().count(),
            before.lines().last().unwrap().chars().count() + 1
        )
    );
    drop(s);

    let db = reopen(db, 6);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), invalid);
    assert_eq!(
        s.prepare_output(ONCE).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
    rows(&s, "юг", &[]);
    let fixed = s.execute_package_ddl(&source).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    let body = fixed.body.as_ref().unwrap();
    assert_eq!((body.status, body.generation), (Valid, 7));
    assert_eq!(body.source.as_bytes(), source.as_bytes());
    assert_eq!(body.specification_generation, Some(5));
    assert_eq!(body.diagnostic, None);
    assert_eq!(body.invalidation, None);
    let dependencies =
        [("STOCK", stock_version), ("PICK_REQUEST", queue_version)].map(|(name, version)| {
            PackageDependency {
                schema: "ALTORA".into(),
                name: name.into(),
                version,
            }
        });
    assert_eq!(body.dependencies.as_ref(), dependencies);
    drop(s);

    // После открытия исправленного тела ни одна процедура ещё не вызвана.
    let db = reopen(db, 7);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    rows(&s, "юг", &[]);
    let args = |req, id, need| [In(Number(req)), In(Number(id)), In(Number(need)), Out(16)];
    let call = |s: &mut Session, plan: &altora_core::OutputPlan, req, status: &str| {
        assert_eq!(
            s.execute_output(plan, &args(req, 1, 5)).unwrap(),
            [Text(status.into())]
        );
    };
    s.enable_transactions();
    s.enable_package_insert();
    let plan = s.prepare_output(ONCE).unwrap();
    call(&mut s, &plan, 101, "очередь");
    s.savepoint("keep").unwrap();
    call(&mut s, &plan, 101, "повтор");
    call(&mut s, &plan, 102, "очередь");
    rows(&s, "юг", &[101, 102]);
    s.rollback_to("keep").unwrap();
    rows(&s, "юг", &[101]);
    rows(&db.open_session().unwrap(), "юг", &[]);
    s.commit().unwrap();
    let update = s
        .prepare_dml("update altora.stock set zone='запад' where id=1")
        .unwrap();
    assert_eq!(s.execute_dml(&update, &[]).unwrap(), 1);
    s.commit().unwrap();
    call(&mut s, &plan, 102, "очередь");
    rows(&s, "запад", &[101, 102]);
    rows(&db.open_session().unwrap(), "запад", &[101]);
    drop(plan);
    drop(s);

    // 8 — фиксация заявки 101, 9 — смена зоны. 102 не фиксировалась.
    let db = reopen(db, 9);
    let mut s = db.open_session().unwrap();
    assert_eq!(s.package_info(package).unwrap(), fixed);
    rows(&s, "запад", &[101]);
    s.enable_transactions();
    let plan = s.prepare_output(ONCE).unwrap();
    assert_eq!(
        s.execute_output(&plan, &args(102, 1, 5))
            .unwrap_err()
            .code(),
        "PACKAGE_INSERT_DISABLED"
    );
    assert!(!s.has_pending_writes().unwrap());
    s.enable_package_insert();
    call(&mut s, &plan, 101, "повтор");
    assert!(!s.has_pending_writes().unwrap());
    rows(&s, "запад", &[101]);
    for attempt in [args(101, 1, 4), args(101, 2, 5)] {
        assert_eq!(
            s.execute_output(&plan, &attempt).unwrap_err().code(),
            "DUPLICATE_KEY"
        );
        assert!(!s.has_pending_writes().unwrap());
        call(&mut s, &plan, 101, "повтор");
        rows(&s, "запад", &[101]);
    }
    let legacy = s.prepare_output(SUBMIT).unwrap();
    assert_eq!(
        s.execute_output(&legacy, &args(101, 1, 5))
            .unwrap_err()
            .code(),
        "DUPLICATE_KEY"
    );
    for p in [&legacy, &plan] {
        assert_eq!(
            s.execute_output(p, &args(102, 99, 1)).unwrap(),
            [Text("пропуск".into())]
        );
    }
    s.execute_insert(SEED[1], &[]).unwrap();
    for p in [&legacy, &plan] {
        assert_eq!(
            s.execute_output(p, &args(102, 2, 1)).unwrap(),
            [Text("дубль".into())]
        );
    }
    s.rollback().unwrap();
    call(&mut s, &plan, 102, "очередь");
    rows(&s, "запад", &[101, 102]);
    s.rollback().unwrap();
    drop(legacy);
    drop(plan);
    drop(s);

    let db = reopen(db, 9);
    let s = db.open_session().unwrap();
    rows(&s, "запад", &[101]);
    assert_eq!(s.package_info(package).unwrap(), fixed);
}

#[test]
fn raise_and_dup_val_on_index_keep_their_identifier_roles_beside_handlers_after_reopen() {
    recovery_cases(|typed, snapshot| {
        for (decl, action) in [
            (
                "raise number; dup_val_on_index number;",
                "raise /* dup_val_on_index */ := 4;
                 dup_val_on_index := raise + 1; v := dup_val_on_index;",
            ),
            (
                "procedure raise(x out number) is begin x := 5; end raise;
                 procedure dup_val_on_index(y out number) is
                 begin raise /* dup_val_on_index */ (y); end dup_val_on_index;",
                "dup_val_on_index(v);",
            ),
        ] {
            let (db, reopen) = recovery_database(typed, snapshot);
            let mut s = db.open_session().unwrap();
            s.execute_package_ddl(SPEC).unwrap();
            let source = format!(
                "create package body p as procedure q(v out number) as {decl}
                 begin
                   {action}
                   begin
                     begin raise dup_val_on_index;
                     exception when dup_val_on_index then
                       begin raise no_data_found;
                       exception when no_data_found then v := v + 2; end;
                       raise;
                     end;
                   exception when dup_val_on_index then v := v + 3;
                             when no_data_found then v := 0;
                   end;
                 end q; end p;"
            );
            let original = s.execute_package_ddl(&source).unwrap();
            let body = original.body.as_ref().unwrap();
            assert_eq!((body.status, body.generation), (Valid, 2));
            assert!(body.dependencies.is_empty());
            assert_eq!(body.source.as_bytes(), source.as_bytes());
            drop(s);
            let db = reopen(db, 2);
            let mut s = db.open_session().unwrap();
            assert_eq!(s.package_info("p").unwrap(), original);
            let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
            assert_eq!(
                s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
                [Number(10)]
            );
            assert!(!s.has_pending_writes().unwrap());
        }
    });
}

#[test]
fn public_functions_never_cross_before_ddl_on_package_journals() {
    recovery_cases(|typed, snapshot| {
        let (db, reopen) = recovery_database(typed, snapshot);
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        s.execute_package_ddl(SPEC).unwrap();
        // FUNCTION встречается в локальном объявлении, комментарии и литерале.
        let original = s
            .execute_package_ddl(
                "create package body p as /* function hidden(x in number) return number; */
             procedure q(v out number) as
               function twice(x in number) return number is begin return x + x; end;
             begin dbms_output.put_line('FUNCTION'); v := twice(3); end q; end p;",
            )
            .unwrap();
        drop(s);

        let db = reopen(db, 3);
        let mut s = db.open_session().unwrap();
        let peer = db.open_session().unwrap();
        let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
        let count = |s: &Session| {
            let table = s.table("app.t").unwrap();
            s.row_snapshot(&table).unwrap().scan().len()
        };
        s.enable_transactions();
        s.execute_insert("insert into app.t values (5)", &[])
            .unwrap();
        s.savepoint("keep").unwrap();
        #[cfg(feature = "journal-test")]
        let position = s.journal_position().unwrap();

        for prefix in ["create", "create or replace"] {
            for part in [
                "package p as function f(n in number) return number; end;",
                "package body p as function f(n in number) return number as begin return n; end; end;",
                // При связывании ошибка возникла бы до объявления функции.
                "package p as procedure q; procedure Q; function f(n in number) return number; end;",
                "package body p as procedure missing as begin z := 2; end;
                 function f(n in number) return number as begin return missing; end; end;",
                "package p as function f(n out number) return varchar2(5); end;",
            ] {
                let sql = format!("{prefix} {part}");
                s.execute_insert("insert into app.t values (7)", &[]).unwrap();
                for (command, code) in [
                    (format!("{sql} commit;"), "SYNTAX"),
                    (sql, "UNSUPPORTED_JOURNAL_METADATA"),
                ] {
                    assert_eq!(s.execute_package_ddl_status(&command).unwrap_err().code(), code, "{command}");
                    assert_eq!(s.package_info("p").unwrap(), original);
                    assert_eq!(s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(), [Number(6)]);
                    assert_eq!((count(&s), count(&peer)), (2, 0));
                    #[cfg(feature = "journal-test")]
                    assert_eq!(s.journal_position().unwrap(), position);
                }
                s.rollback_to("keep").unwrap();
                assert_eq!(count(&s), 1);
            }
        }
        // Опция сессии не меняет формат WAL и приоритет отказа диска.
        s.enable_package_functions();
        for ddl in [
            "create or replace package p as function f(n in number) return number; end;",
            "create or replace package body p as function f(n in number) return number as begin return n; end; end;",
        ] {
            assert_eq!(s.execute_package_ddl(ddl).unwrap_err().code(), "UNSUPPORTED_JOURNAL_METADATA");
            assert_eq!(s.package_info("p").unwrap(), original);
            assert_eq!((count(&s), count(&peer)), (1, 0));
            s.rollback_to("keep").unwrap();
            #[cfg(feature = "journal-test")]
            assert_eq!(s.journal_position().unwrap(), position);
        }
        s.commit().unwrap();
        drop((s, peer));
        let db = reopen(db, 4);
        let mut s = db.open_session().unwrap();
        let table = s.table("app.t").unwrap();
        let rows = s.row_snapshot(&table).unwrap();
        assert!(rows.scan().eq([[Number(5)].as_slice()]));
        assert_eq!(s.package_info("p").unwrap(), original);
        let plan = s.prepare_output("begin p.q(:v); end;").unwrap();
        assert_eq!(
            s.execute_output(&plan, &[OutputBind::Out(8)]).unwrap(),
            [Number(6)]
        );
    });
}

#[test]
fn invalid_procedure_diagnostic_cannot_hide_a_public_function_in_the_journal() {
    let dir = Dir::create();
    let db = dir.open();
    let mut s = db.open_session().unwrap();
    let start = dir.read(WAL).len();
    let first = "create package p as procedure q; procedure q; ";
    let function = "function f(n in number) return number;";
    let sql = format!(
        "{first}{:<width$} end;",
        "procedure f;",
        width = function.len()
    );
    let info = s.execute_package_ddl(&sql).unwrap();
    assert_eq!(info.specification.status, Invalid);
    assert_eq!(
        info.specification.diagnostic.unwrap().error.code(),
        "DUPLICATE_PROCEDURE"
    );
    drop((s, db));
    // Диагностика первого повтора совпадает, сигнатура INVALID пуста.
    // Только полный синтаксический разбор заметит новый вид в конце.
    let mut bytes = dir.read(WAL);
    let begin = offset(&bytes, &sql) + first.len();
    bytes[begin..begin + function.len()].copy_from_slice(function.as_bytes());
    let commit = bytes.len() - 76;
    fix_group(&mut bytes, start, commit);
    dir.reject(WAL, &bytes, "INVALID_JOURNAL", Some(start));
}
