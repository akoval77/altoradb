//! Сквозная приёмка пакетов через публичный API ядра.
#[path = "ac025/fixture.rs"]
mod fixture;
use altora_core::{
    Database, Error, Instance,
    OutputBind::{In, Out},
    OutputPlan,
    PackageInvalidation::{SelectRevoked, SpecificationChanged, TableDropped},
    PackageStatus::{Invalid, Valid},
    Privilege::Select,
    Session,
    Value::{Number, Text},
};
use fixture::*;

const COMPILE: &str = "ALTER PACKAGE app.counter_pkg COMPILE BODY";

#[track_caller]
fn rejected<T>(r: Result<T, Error>, code: &str) {
    assert_eq!(r.err().map(|e| e.code()), Some(code));
}

#[track_caller]
fn take(s: &mut Session, p: &OutputPlan, id: i64, n: i64, label: &str) {
    let args = [In(Number(id)), Out(8), Out(16)];
    assert_eq!(
        s.execute_output(p, &args).unwrap(),
        [Number(n), Text(label.into())]
    );
}

#[track_caller]
fn lines(s: &mut Session, expected: &[&str]) {
    assert_eq!(s.dbms_output().get_lines(100), expected);
    assert_eq!(s.dbms_output().get_line(), (None, 1));
}

#[test]
fn ac025_in_memory() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    setup(&mut a);
    let info = a.execute_package_ddl(BODY).unwrap();
    let body = info.body.as_ref().unwrap();
    assert_eq!(body.status, Valid);
    assert_eq!(&*body.source, BODY);
    let old_version = body.dependencies[0].version;
    a.dbms_output().enable();
    b.dbms_output().enable();
    let pa = a.prepare_output(CALL).unwrap();
    let pb = b.prepare_output(CALL).unwrap();
    take(&mut a, &pa, 1, 1, "ёж");
    take(&mut a, &pa, 1, 2, "ёж");
    take(&mut b, &pb, 1, 1, "ёж");
    lines(&mut a, &["ёж", "ёж"]);
    lines(&mut b, &["ёж"]);
    let args = |id| [In(Number(id)), Out(8), Out(16)];
    a.enable_transactions();
    insert(&mut a, 2, "два");
    a.savepoint("S").unwrap();
    insert(&mut a, 3, "три");
    take(&mut a, &pa, 3, 3, "три");
    rejected(b.execute_output(&pb, &args(3)), "NO_DATA_FOUND");
    lines(&mut b, &[]);
    a.rollback_to("S").unwrap();
    rejected(a.execute_output(&pa, &args(3)), "NO_DATA_FOUND");
    take(&mut a, &pa, 2, 4, "два");
    a.rollback().unwrap();
    rejected(a.execute_output(&pa, &args(2)), "NO_DATA_FOUND");
    lines(&mut a, &["три", "два"]);
    rejected(
        a.execute_output(&pa, &[In(Number(1)), Out(8), Out(3)]),
        "OUT_CAPACITY",
    );
    lines(&mut a, &[]);
    take(&mut a, &pa, 1, 5, "ёж");
    take(&mut b, &pb, 1, 2, "ёж");
    lines(&mut a, &["ёж"]);
    lines(&mut b, &["ёж"]);
    a.commit().unwrap();

    a.execute_ddl("drop table app.t").unwrap();
    a.execute_ddl(TABLE).unwrap();
    insert(&mut a, 1, "новый");
    a.commit().unwrap();
    let dropped = b.package_info("app.counter_pkg").unwrap();
    let old = dropped.body.as_ref().unwrap();
    assert_eq!(
        (old.status, old.invalidation),
        (Invalid, Some(TableDropped))
    );
    for (s, p) in [(&mut a, &pa), (&mut b, &pb)] {
        rejected(s.execute_output(p, &args(1)), "STALE_PACKAGE");
        rejected(s.prepare_output(CALL), "INVALID_PACKAGE");
    }
    let rebuilt = a.execute_package_ddl(COMPILE).unwrap();
    let new = rebuilt.body.as_ref().unwrap();
    assert_eq!(new.status, Valid);
    assert_ne!(new.dependencies[0].version, old_version);
    for (s, p) in [(&mut a, &pa), (&mut b, &pb)] {
        rejected(s.execute_output(p, &args(1)), "STALE_PACKAGE");
        let fresh = s.prepare_output(CALL).unwrap();
        take(s, &fresh, 1, 1, "новый");
        lines(s, &["новый"]);
    }

    let stale = b.prepare_output(CALL).unwrap();
    let changed = a.execute_package_ddl(SPEC).unwrap();
    assert_eq!(
        changed.body.as_ref().unwrap().invalidation,
        Some(SpecificationChanged)
    );
    rejected(b.prepare_output(CALL), "INVALID_PACKAGE");
    b.execute_package_ddl(COMPILE).unwrap();
    rejected(b.execute_output(&stale, &args(1)), "STALE_PACKAGE");
    let independent = b.prepare_output(CALL).unwrap();
    take(&mut b, &independent, 1, 1, "новый");

    db.create_principal("ada").unwrap();
    let mut ada = db.open_session_as("ada").unwrap();
    rejected(ada.prepare_output(CALL), "NO_PACKAGE");
    let table = a.table("app.t").unwrap();
    a.grant(&table, "ada", &[Select]).unwrap();
    ada.execute_package_ddl(&SPEC.replace("app.counter_pkg", "ada.counter_pkg"))
        .unwrap();
    ada.execute_package_ddl(&BODY.replace("app.counter_pkg", "ada.counter_pkg"))
        .unwrap();
    let call = CALL.replace("app.", "ada.");
    let previous = ada.prepare_output(&call).unwrap();
    take(&mut ada, &previous, 1, 1, "новый");
    a.revoke(&table, "ada", &[Select]).unwrap();
    rejected(ada.execute_output(&previous, &args(1)), "STALE_PACKAGE");
    rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
    a.grant(&table, "ada", &[Select]).unwrap();
    let revoked = ada.package_info("ada.counter_pkg").unwrap();
    assert_eq!(
        revoked.body.as_ref().unwrap().invalidation,
        Some(SelectRevoked)
    );
    rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
    ada.execute_package_ddl(&COMPILE.replace("app.", "ada."))
        .unwrap();
    rejected(ada.execute_output(&previous, &args(1)), "STALE_PACKAGE");
    let fresh = ada.prepare_output(&call).unwrap();
    take(&mut ada, &fresh, 1, 1, "новый");
    take(&mut b, &independent, 1, 2, "новый");
    lines(&mut b, &["новый", "новый"]);
}

fn twice(checkpoint: bool) {
    let disk = Disk::new(checkpoint, |_| {});
    for round in 1..=2 {
        let db = Instance::new(Database::open_with_diagnostics(&disk.root).unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        assert_eq!(s.package_info("app.counter_pkg").unwrap(), disk.info);
        let plan = s.prepare_output(CALL).unwrap();
        take(&mut s, &plan, 1, 1, "ёж");
        lines(&mut s, &[]);
        s.dbms_output().enable();
        take(&mut s, &plan, 1, 2, "ёж");
        lines(&mut s, &["ёж"]);
        eprintln!("Открытие {round}, checkpoint={checkpoint}: каталог совпал, счётчик 1,2");
    }
}

#[test]
fn ac025_wal_twice() {
    twice(false);
}

#[cfg(unix)]
#[test]
fn ac025_checkpoint_twice() {
    twice(true);
}
