use super::*;
use crate::{
    journal::codec::{decode_group, encode_group},
    parser::ddl,
    Database, Instance,
    Privilege::{Metadata, Select},
    Value::Number,
};
use Change::{Delete, Put, TableState};

const CREATE: &str = "create table t (n number primary key)";

fn position(s: &Session) -> Position {
    s.tables().0.read().unwrap().position
}

fn ddl(s: &Session, sql: &str) -> Publication {
    s.tables()
        .0
        .write()
        .unwrap()
        .prepare_ddl(s, ddl::parse(sql, false).unwrap())
        .unwrap()
}

fn verify(p: &Publication) -> &Group {
    let Body::Logged(group, _) = &p.body else {
        panic!("expected a v1 group")
    };
    let mut bytes = Vec::new();
    assert_eq!(
        encode_group(WalVersion::V1, p.start, group, &mut bytes),
        Ok(p.end)
    );
    assert_eq!(bytes.len() as u64, p.end.lsn - p.start.lsn);
    let (decoded, end) = decode_group(WalVersion::V1, p.start, &bytes).unwrap();
    assert_eq!(&decoded, group);
    assert_eq!(end, p.end);
    group
}

fn publish(s: &Session, p: Publication) {
    assert_eq!(position(s), p.start);
    let end = p.end;
    s.tables().0.write().unwrap().publish(p);
    assert_eq!(position(s), end);
}

fn change(s: &mut Session, sql: &str) {
    let plan = s.prepare_dml(sql).unwrap();
    assert_eq!(s.execute_dml(&plan, &[]), Ok(1));
}

#[test]
fn create_and_auto_insert_match_reference_positions_only_on_publish() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    let create = ddl(&a, CREATE);
    assert_eq!(create.start, Position::START);
    assert_eq!(
        create.end,
        Position {
            lsn: 164,
            seq: 1,
            last_tx: 1,
            schema_version: 1
        }
    );
    assert_eq!(verify(&create).tx, 1);
    assert_eq!(b.table("t"), Err(NO_TABLE));
    drop(create);
    let create = ddl(&a, CREATE);
    publish(&a, create);
    let table = b.table("t").unwrap();
    assert_eq!(table.version, 1);
    let insert = || {
        let catalog = a.tables().0.read().unwrap();
        let stored = &catalog.rows[&table.id];
        assert_eq!((stored.next, catalog.last_tx), (0, 1));
        let (id, changes) = stored
            .committed
            .insert(&table, &[Number(42)], stored.next)
            .unwrap();
        let next = changes.next.unwrap();
        (id, catalog.prepare_auto(&table, changes, next).unwrap())
    };
    let (id, discarded) = insert();
    drop(discarded);
    let (retry, prepared) = insert();
    assert_eq!(id, retry);
    assert_eq!(
        prepared.end,
        Position {
            lsn: 354,
            seq: 2,
            last_tx: 2,
            schema_version: 1
        }
    );
    assert_eq!(
        verify(&prepared),
        &Group {
            tx: 2,
            last_tx: 2,
            changes: vec![
                TableState {
                    object_id: 1,
                    next_row: 1
                },
                Put {
                    object_id: 1,
                    row_no: 0,
                    change: 1,
                    values: vec![Number(42)]
                }
            ]
        }
    );
    assert_eq!(b.row_by_key(&table, &Number(42)).unwrap(), None);
    publish(&a, prepared);
    assert_eq!(b.row_by_key(&table, &Number(42)).unwrap().unwrap().0, id);
    let before = position(&b);
    let delete = b.prepare_dml("delete from t where n=7").unwrap();
    assert_eq!(b.execute_dml(&delete, &[]), Ok(0));
    assert_eq!(
        b.execute_insert("insert into t values (42)", &[]),
        Err(Error("DUPLICATE_KEY"))
    );
    assert_eq!(position(&b), before);
    assert_eq!(b.tables().0.read().unwrap().last_tx, 2);
    change(&mut b, "delete from t where n=42");
    assert_eq!(position(&b).lsn, before.lsn + 48 + 56 + 76);
    assert_eq!(b.row_by_key(&table, &Number(42)).unwrap(), None);
}

#[test]
fn manual_keeps_final_changes_in_object_and_row_order() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    a.execute_ddl("create table u (n number)").unwrap();
    let t = a.table("t").unwrap();
    let u = a.table("u").unwrap();
    let one = a.execute_insert("insert into t values (1)", &[]).unwrap();
    let two = a.execute_insert("insert into t values (2)", &[]).unwrap();
    let three = a.execute_insert("insert into t values (3)", &[]).unwrap();
    let before = position(&a);
    a.enable_transactions();
    b.enable_transactions();
    a.execute_insert("insert into u values (7)", &[]).unwrap();
    change(&mut a, "delete from u where n=7");
    change(&mut a, "update t set n=9 where n=1");
    a.savepoint("keep").unwrap();
    a.execute_insert("insert into t values (4)", &[]).unwrap();
    change(&mut a, "update t set n=8 where n=9");
    let old = a.row_snapshot(&t).unwrap();
    a.rollback_to("keep").unwrap();
    change(&mut a, "update t set n=1 where n=2");
    change(&mut a, "update t set n=2 where n=9");
    change(&mut a, "update t set n=2 where n=2");
    change(&mut a, "delete from t where n=3");
    let new = a.execute_insert("insert into t values (3)", &[]).unwrap();
    b.savepoint("later").unwrap();
    let p = a
        .tables()
        .0
        .read()
        .unwrap()
        .prepare_commit(a.id())
        .unwrap()
        .unwrap();
    assert_eq!(p.start, before);
    assert_eq!(
        p.end,
        Position {
            lsn: before.lsn + 426,
            seq: 6,
            last_tx: 7,
            schema_version: 2
        }
    );
    assert_eq!(
        verify(&p),
        &Group {
            tx: 6,
            last_tx: 7,
            changes: vec![
                TableState {
                    object_id: 1,
                    next_row: 5
                },
                Put {
                    object_id: 1,
                    row_no: 0,
                    change: 8,
                    values: vec![Number(2)]
                },
                Put {
                    object_id: 1,
                    row_no: 1,
                    change: 6,
                    values: vec![Number(1)]
                },
                Delete {
                    object_id: 1,
                    row_no: 2,
                    change: 9
                },
                Put {
                    object_id: 1,
                    row_no: 4,
                    change: 10,
                    values: vec![Number(3)]
                },
                TableState {
                    object_id: 2,
                    next_row: 1
                },
            ]
        }
    );
    let keys = || [1, 2, 3].map(|n| b.row_by_key(&t, &Number(n)).unwrap().unwrap().0);
    assert_eq!(keys(), [one, two, three]);
    assert!(a.has_pending_writes().unwrap());
    publish(&a, p);
    assert_eq!(keys(), [two, one, new]);
    assert_eq!(b.row_snapshot(&u).unwrap().scan().len(), 0);
    assert_eq!(
        old.scan().collect::<Vec<_>>(),
        [[Number(8)], [Number(2)], [Number(3)], [Number(4)]]
    );
    assert!(!a.tables().has_transaction(a.id()));
    let after = position(&a);
    b.commit().unwrap();
    assert_eq!(position(&a), after);
}

#[test]
fn overflow_preserves_private_rows_savepoint_and_locks() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    a.enable_transactions();
    a.savepoint("empty").unwrap();
    a.execute_insert("insert into t values (1)", &[]).unwrap();
    a.tables().0.write().unwrap().position.lsn = u64::MAX - 1;
    let before = position(&b);
    assert_eq!(a.commit(), Err(Error("JOURNAL_OVERFLOW")));
    assert_eq!(position(&b), before);
    assert!(a.has_pending_writes().unwrap());
    let t = a.table("t").unwrap();
    assert!(a.row_by_key(&t, &Number(1)).unwrap().is_some());
    assert!(b.row_by_key(&t, &Number(1)).unwrap().is_none());
    let (plan, _) = b.prepare_statement("insert into t values (1)").unwrap();
    let execution = crate::Execution::new(&|p| p == crate::Checkpoint::Wait, &|| false);
    assert_eq!(
        b.execute_prepared_with(plan, &[], &execution),
        Err(Error("CANCELLED"))
    );
    a.rollback_to("empty").unwrap();
    a.commit().unwrap();
    assert_eq!(position(&b), before);
    assert_eq!(
        b.execute_prepared(plan, &[]),
        Err(Error("JOURNAL_OVERFLOW"))
    );
}

#[test]
fn metadata_and_drop_only_take_effect_at_publication() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut owner = db.open_session().unwrap();
    owner.tables().0.write().unwrap().position.seq = u64::MAX;
    assert_eq!(db.create_principal("reader"), Err(Error("ID_EXHAUSTED")));
    assert_eq!(
        db.create_schema("extra", "altora"),
        Err(Error("ID_EXHAUSTED"))
    );
    assert!(matches!(
        db.open_session_as("reader"),
        Err(Error("NO_PRINCIPAL"))
    ));
    owner.tables().0.write().unwrap().position.seq = 0;
    db.create_principal("reader").unwrap();
    db.create_schema("extra", "altora").unwrap();
    let reader = db.open_session_as("reader").unwrap();
    assert_eq!(
        position(&reader),
        Position {
            seq: 2,
            last_tx: 2,
            ..Position::START
        }
    );
    owner.execute_ddl(CREATE).unwrap();
    let t = owner.table("t").unwrap();
    owner.grant(&t, "reader", &[Select, Metadata]).unwrap();
    let before = position(&owner);
    let drop_table = ddl(&owner, "drop table t");
    assert_eq!(verify(&drop_table).changes, [Change::Drop { object_id: 1 }]);
    assert_eq!(
        drop_table.end,
        Position {
            lsn: before.lsn + 116,
            seq: 5,
            last_tx: 5,
            schema_version: 2
        }
    );
    drop(drop_table);
    assert_eq!(position(&reader), before);
    assert_eq!(reader.has_privilege(&t, Select), Ok(true));
    assert!(Arc::ptr_eq(&reader.table("altora.t").unwrap(), &t));
    publish(&owner, ddl(&owner, "drop table t"));
    assert_eq!(reader.has_privilege(&t, Select), Err(Error("STALE_TABLE")));
    owner.execute_ddl(CREATE).unwrap();
    assert!(matches!(reader.table("altora.t"), Err(Error("NO_TABLE"))));
    let fresh = owner.table("altora.t").unwrap();
    assert_eq!(fresh.version, 3);
    assert_ne!(fresh.id, t.id);
    assert_eq!(reader.has_privilege(&fresh, Select), Ok(false));
    assert_eq!(reader.has_privilege(&fresh, Metadata), Ok(false));
}

#[test]
fn ddl_overflow_after_precommit_keeps_data_and_definition() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let b = db.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    let t = b.table("t").unwrap();
    a.enable_transactions();
    let row = a.execute_insert("insert into t values (1)", &[]).unwrap();
    // Свободного места хватает ровно на TABLE_STATE, PUT и COMMIT.
    a.tables().0.write().unwrap().position.lsn = u64::MAX - (48 + 66 + 76);
    assert_eq!(
        a.execute_ddl("drop table t"),
        Err(Error("JOURNAL_OVERFLOW"))
    );
    assert_eq!(
        position(&b),
        Position {
            lsn: u64::MAX,
            seq: 2,
            last_tx: 2,
            schema_version: 1
        }
    );
    assert!(!a.tables().has_transaction(a.id()));
    assert_eq!(b.row_by_key(&t, &Number(1)).unwrap().unwrap().0, row);
}

#[test]
fn auto_insert_does_not_clone_existing_rows_during_preparation() {
    for sql in [CREATE, "create table t (n number)"] {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl(sql).unwrap();
        let table = s.table("t").unwrap();
        for n in 0..32 {
            s.execute_insert("insert into t values (:n)", &[Number(n)])
                .unwrap();
        }
        let snapshot = s.row_snapshot(&table).unwrap();
        let before = position(&s);
        let prepared = {
            let catalog = s.tables().0.read().unwrap();
            let stored = &catalog.rows[&table.id];
            let (_, changes) = stored
                .committed
                .insert(&table, &[Number(32)], stored.next)
                .unwrap();
            let next = changes.next.unwrap();
            catalog.prepare_auto(&table, changes, next).unwrap()
        };
        // По одной ссылке у опубликованной таблицы и снимка. Копия карты
        // в живом пакете удерживала бы каждую старую строку ещё раз.
        for row in &snapshot.rows {
            assert_eq!(row.value_references(), 2);
        }
        assert_eq!(position(&s), before);
        assert_eq!(s.tables().0.read().unwrap().rows[&table.id].next, 32);
        assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), 32);
        assert_eq!(
            verify(&prepared).changes,
            [
                TableState {
                    object_id: 1,
                    next_row: 33
                },
                Put {
                    object_id: 1,
                    row_no: 32,
                    change: 1,
                    values: vec![Number(32)]
                },
            ]
        );
        publish(&s, prepared);
        assert_eq!(s.tables().0.read().unwrap().rows[&table.id].next, 33);
        assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), 33);
    }
}

#[test]
fn mismatched_position_before_or_after_append_disables_the_writer() {
    use crate::journal::file::RECOVERY;
    use crate::table_catalog::coordinator::{Access, Boundary};

    for after_append in [false, true] {
        crate::storage::with_test_disk(|disk| {
            let probe = disk.journal_probe().unwrap();
            let db = Instance::new(disk).unwrap();
            let mut s = db.open_session().unwrap();
            {
                let mut writer = s.writer(Access::Write).unwrap();
                let mut catalog = writer.catalog().unwrap();
                let mut p = catalog
                    .prepare_ddl(&s, ddl::parse(CREATE, false).unwrap())
                    .unwrap();
                if after_append {
                    p.end.lsn += 1;
                } else {
                    p.start.lsn += 1;
                }
                assert_eq!(writer.install(catalog, p, Boundary::Final), Err(RECOVERY));
            }
            assert_eq!(probe.events().len(), if after_append { 2 } else { 0 });
            assert_eq!(position(&s), Position::START);
            assert_eq!(s.table("t"), Err(NO_TABLE));
            assert_eq!(s.execute_ddl(CREATE), Err(RECOVERY));
            assert_eq!(
                db.open_session().unwrap().execute_ddl(CREATE),
                Err(RECOVERY)
            );
        });
    }
}
