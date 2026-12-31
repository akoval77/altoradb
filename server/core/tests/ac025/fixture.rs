// Синтетическая БД для тестов AC-025. Результат вызова отличает тело в WAL
// от старого тела, сохранённого в контрольной точке.
use altora_core::{
    Database, Instance,
    OutputBind::{In, Out},
    PackageInfo,
    PackageStatus::{Invalid, Valid},
    Session,
    Value::{Number, Text},
};
use std::{env, fs, path::PathBuf};

pub const TABLE: &str = "CREATE TABLE app.t(id NUMBER, label VARCHAR2(16))";
pub const SPEC: &str = "CREATE OR REPLACE PACKAGE app.counter_pkg AS
  PROCEDURE take(p_id IN NUMBER, p_n OUT NUMBER, p_text OUT VARCHAR2(16));
END counter_pkg;";
pub const BODY: &str = "CREATE OR REPLACE PACKAGE BODY app.counter_pkg AS
  calls NUMBER := 0;
  PROCEDURE take(p_id IN NUMBER, p_n OUT NUMBER, p_text OUT VARCHAR2(16)) AS
  BEGIN
    calls := calls + 1;
    SELECT label INTO p_text FROM app.t WHERE id = p_id;
    p_n := calls;
    DBMS_OUTPUT.PUT_LINE(p_text);
  END take;
END counter_pkg;";
pub const CALL: &str = "BEGIN app.counter_pkg.take(:id, :n, :txt); END;";

pub fn insert(s: &mut Session, id: i64, label: &str) {
    s.execute_insert(
        "insert into app.t values (:id,:txt)",
        &[Number(id), Text(label.into())],
    )
    .unwrap();
}

pub fn setup(s: &mut Session) {
    s.execute_ddl(TABLE).unwrap();
    insert(s, 1, "ёж");
    let spec = s.execute_package_ddl(SPEC).unwrap();
    assert_eq!(spec.specification.status, Valid);
    assert!(spec.body.is_none());
    let bad = BODY.replace("p_n OUT", "p_n IN");
    let p = s.execute_package_ddl(&bad).unwrap();
    assert_eq!(p.specification, spec.specification);
    let body = p.body.as_ref().unwrap();
    assert_eq!(body.status, Invalid);
    assert_eq!(&*body.source, bad);
    let d = body.diagnostic.unwrap();
    assert_eq!(
        (d.error.code(), d.line, d.column),
        ("DIRECTION_MISMATCH", 3, 38)
    );
    assert_eq!(
        s.prepare_output(CALL).unwrap_err().code(),
        "INVALID_PACKAGE"
    );
}

pub struct Disk {
    pub root: PathBuf,
    pub info: std::sync::Arc<PackageInfo>,
    _parent: TempDir,
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Disk {
    pub fn new(checkpoint: bool, extra: impl FnOnce(&mut Session)) -> Self {
        let path = env::temp_dir().join(format!("ac025-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&path).unwrap();
        let parent = TempDir(path);
        let root = parent.0.join("db");
        let db = Instance::new(Database::create_with_packages(&root).unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        setup(&mut s);
        extra(&mut s);
        let old = s
            .execute_package_ddl(&BODY.replace(":= 0", ":= 100"))
            .unwrap()
            .body
            .clone()
            .unwrap();
        assert_eq!(old.status, Valid);
        if checkpoint {
            db.checkpoint().unwrap();
            assert_eq!(
                &fs::read(root.join("altora.ckp")).unwrap()[8..12],
                &[3, 0, 3, 0]
            );
        }
        let info = s.execute_package_ddl(BODY).unwrap();
        let body = info.body.as_ref().unwrap();
        assert_eq!(body.status, Valid);
        assert!(body.generation > old.generation);
        assert_eq!(body.dependencies.len(), 1);
        assert_eq!(body.dependencies, old.dependencies);
        assert_eq!(&*body.source, BODY);
        assert_eq!(&*info.specification.source, SPEC);
        assert_eq!(
            body.specification_generation,
            Some(info.specification.generation)
        );
        s.dbms_output().enable();
        let plan = s.prepare_output(CALL).unwrap();
        let binds = [In(Number(1)), Out(8), Out(16)];
        for n in 1..=2 {
            assert_eq!(
                s.execute_output(&plan, &binds).unwrap(),
                [Number(n), Text("ёж".into())]
            );
        }
        // Очередь и счётчик остаются в закрываемой сессии.
        drop(s);
        drop(db);
        assert_eq!(&fs::read(root.join("altora.db")).unwrap()[8..10], &[2, 0]);
        assert_eq!(&fs::read(root.join("altora.wal")).unwrap()[8..10], &[3, 0]);
        Self {
            root,
            info,
            _parent: parent,
        }
    }
}
