use super::*;
use crate::{
    table_catalog::DictionarySnapshot,
    Checkpoint, Execution,
    PackageStatus::{Invalid, Valid},
    Privilege::Metadata,
};

fn pin(s: &Session, owned_only: bool) -> DictionarySnapshot {
    s.tables()
        .dictionary_snapshot(s.principal_id(), owned_only, true, &Execution::default())
        .unwrap()
}

#[test]
fn dictionary_owner_is_independent_of_current_schema_and_table_grants() {
    let (mut owner, mut a, _) = setup();
    owner.execute_package_ddl(SPEC).unwrap();
    owner.set_current_schema("app").unwrap();
    owner.execute_package_ddl(SPEC).unwrap();
    let table = owner.table("t").unwrap();
    a.set_current_schema("app").unwrap();
    owner.set_current_schema("ada").unwrap();
    for (grant, rights, shared) in [
        (false, Select, false),
        (true, Metadata, true),
        (true, Select, true),
        (false, Metadata, false),
    ] {
        if grant {
            owner.grant(&table, "ada", &[rights]).unwrap();
        } else {
            owner.revoke(&table, "ada", &[rights]).unwrap();
        }
        for (user, sql) in [
            (true, "select * from user_objects"),
            (false, "select * from all_objects"),
        ] {
            let own = pin(&owner, user);
            let mut schemas: Vec<_> = own
                .packages
                .iter()
                .map(|(p, _)| p.schema.as_str())
                .collect();
            schemas.sort_unstable();
            assert_eq!(schemas, ["ALTORA", "APP"]);
            let other = pin(&a, user);
            let visible = 1 + usize::from(shared && !user);
            assert_eq!(other.tables.len(), visible);
            // Обычные OBJECTS должны учитывать только видимые таблицы.
            let plan = a.prepare(sql).unwrap();
            assert_eq!(a.explain(sql).unwrap()[0].estimated_rows, visible);
            let (cursor, report) = a.analyze(plan, &[]).unwrap();
            let scan = report[0].actual.unwrap();
            assert_eq!((scan.reads, scan.rows), (visible, visible));
            assert_eq!(a.fetch(cursor, 1024).unwrap().len(), visible);
            assert_eq!(other.packages.len(), 1);
            assert!(Arc::ptr_eq(
                &other.packages[0].0,
                &a.package_info("ada.p").unwrap()
            ));
            assert_eq!(a.package_info("p").unwrap_err(), NO_PACKAGE);
            assert_eq!(owner.package_info("p").unwrap_err(), NO_PACKAGE);
        }
    }
}

#[test]
fn dictionary_pins_info_and_interface_without_code_or_lock() {
    let (mut owner, a, mut b) = setup();
    let t = owner.table("app.t").unwrap();
    owner.grant(&t, "ada", &[Metadata]).unwrap();
    let old = definition(&a);
    let code = old.code.as_ref().unwrap();
    let before = Arc::strong_count(code);
    let definitions = Arc::strong_count(&old);
    let (pinned, wait_pinned) = sync_channel(0);
    let (resume, wait_resume) = sync_channel(0);
    let reader = thread::spawn(move || {
        let check = |point| {
            assert_eq!(point, Checkpoint::Pin);
            assert!(a.tables().0.try_write().is_ok());
            pinned.send(()).unwrap();
            wait_resume.recv().unwrap();
            false
        };
        let execution = Execution::new(&check, &|| false);
        let snapshot = a
            .tables()
            .dictionary_snapshot(a.principal_id(), false, true, &execution)
            .unwrap();
        (a, snapshot)
    });
    wait_pinned.recv().unwrap();
    assert_eq!(Arc::strong_count(code), before);
    assert_eq!(Arc::strong_count(&old), definitions);
    owner.revoke(&t, "ada", &[Select, Metadata]).unwrap();
    resume.send(()).unwrap();
    let (a, first) = reader.join().unwrap();
    let (info, spec) = &first.packages[0];
    assert!(Arc::ptr_eq(info, &old.info));
    assert!(Arc::ptr_eq(
        spec.as_ref().unwrap(),
        old.interface.as_ref().unwrap()
    ));
    let revoked = pin(&a, false);
    assert_eq!(first.tables.len(), 2);
    assert_eq!(revoked.tables.len(), 1);
    let body = revoked.packages[0].0.body.as_ref().unwrap();
    assert_eq!(body.invalidation, Some(PackageInvalidation::SelectRevoked));
    assert_eq!(body.generation, info.body.as_ref().unwrap().generation);
    assert_eq!(body.status, Invalid);
    owner.grant(&t, "ada", &[Select]).unwrap();
    let updated = b.execute_package_ddl(LOCAL).unwrap();
    let second = pin(&a, true);
    assert!(Arc::ptr_eq(&second.packages[0].0, &updated));
    assert_ne!(updated.body.as_ref().unwrap().generation, body.generation);
    let replacement = SPEC
        .replace("create", "create or replace")
        .replace("read_n", "other_n");
    b.execute_package_ddl(&replacement).unwrap();
    let third = pin(&a, true);
    let (new, interface) = &third.packages[0];
    assert_eq!(
        new.body.as_ref().unwrap().invalidation,
        Some(PackageInvalidation::SpecificationChanged)
    );
    assert_eq!(interface.as_ref().unwrap().procedures()[0].name, "OTHER_N");
    b.execute_package_ddl(&replacement.replace("end p;", "procedure other_n; end p;"))
        .unwrap();
    let invalid = pin(&a, true);
    assert_eq!(invalid.packages[0].0.specification.status, Invalid);
    assert!(invalid.packages[0].1.is_none());
    assert_eq!(info.body.as_ref().unwrap().status, Valid);
    assert_eq!(spec.as_ref().unwrap().procedures()[0].name, "READ_N");
    assert_eq!(updated.body.as_ref().unwrap().status, Valid);
}

#[test]
fn dictionary_pin_cancellation_releases_the_catalog_and_hides_package_count() {
    let (mut owner, a, _) = setup();
    let info = a.package_info("p").unwrap();
    let before = Arc::strong_count(&info);
    for i in 0..4 * crate::execution::BATCH {
        owner
            .execute_package_ddl(
                &SPEC
                    .replace(" p ", &format!(" p{i} "))
                    .replace("end p;", &format!("end p{i};")),
            )
            .unwrap();
    }
    for packages in [true, false] {
        for cancel in [false, true] {
            let count = std::cell::Cell::new(0);
            let check = |point| {
                assert_eq!(point, Checkpoint::Pin);
                assert!(a.tables().0.try_write().is_ok());
                count.set(count.get() + 1);
                cancel
            };
            let execution = Execution::new(&check, &|| false);
            let result =
                a.tables()
                    .dictionary_snapshot(a.principal_id(), false, packages, &execution);
            assert_eq!(count.get(), 1);
            if cancel {
                assert_eq!(result.err(), Some(Error("CANCELLED")));
            } else {
                assert_eq!(result.unwrap().packages.len(), usize::from(packages));
            }
            assert_eq!(Arc::strong_count(&info), before);
        }
    }
}
