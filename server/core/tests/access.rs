use altora_core::{
    Checkpoint, Database, Error, Execution, Instance, Outcome,
    Privilege::{self, *},
    Session, Table,
    Value::Number,
};
use std::cell::RefCell;
use std::sync::Arc;

const CREATE: &str = "create table t (id number primary key, v number)";
const SQL: [&str; 4] = [
    "select * from t",
    "insert into t values (2,12)",
    "update t set v=99 where id=1",
    "delete from t where id=1",
];
const RIGHTS: [Privilege; 5] = [Select, Insert, Update, Delete, Metadata];

fn fixture() -> (Arc<Instance>, Session, Session, Arc<Table>) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let owner = |name, marker| {
        db.create_principal(name).unwrap();
        let mut session = db.open_session_as(name).unwrap();
        session.execute_ddl(CREATE).unwrap();
        session
            .execute_insert("insert into t values (1,:v)", &[Number(marker)])
            .unwrap();
        session
    };
    let alpha = owner("alpha", 11);
    let beta = owner("beta", 22);
    let table = alpha.table("t").unwrap();
    (db, alpha, beta, table)
}

#[track_caller]
fn denied<T>(result: Result<T, Error>, code: &str) {
    assert_eq!(result.err().map(|e| e.code()), Some(code));
}

#[test]
fn hidden_names_match_missing_names_before_column_and_constraint_checks() {
    let (db, mut alpha, mut beta, t) = fixture();
    let peer = db.open_session_as("beta").unwrap();
    let own = beta.prepare(SQL[0]).unwrap();
    beta.set_current_schema("alpha").unwrap();
    alpha.execute_ddl("create table other (n number)").unwrap();
    for metadata in [false, true] {
        if metadata {
            alpha.grant(&t, "beta", &[Metadata]).unwrap();
            assert_eq!(beta.table("t").unwrap(), t);
            assert_eq!(peer.table("alpha.t").unwrap(), t);
        } else {
            denied(beta.table("t"), "NO_TABLE");
        }
        denied(beta.table("other"), "NO_TABLE");
        for name in ["t", "alpha.t", "alpha.missing"] {
            for sql in [
                format!("select missing from {name}"),
                format!("insert into {name} values (1)"),
                format!("update {name} set missing=2 where id=1"),
                format!("delete from {name} where missing=1"),
            ] {
                denied(beta.prepare_with_output(&sql), "NO_TABLE");
                denied(beta.explain(&sql), "NO_TABLE");
            }
            denied(
                beta.execute_insert(&format!("insert into {name} values (1,2)"), &[]),
                "NO_TABLE",
            );
        }
        denied(beta.prepare_additional(SQL[0]), "NO_TABLE");
        denied(beta.row_by_key(&t, &Number(1)), "ACCESS_DENIED");
        denied(beta.row_snapshot(&t), "ACCESS_DENIED");
        let cursor = beta.execute(own, &[]).unwrap();
        assert_eq!(beta.fetch(cursor, 1).unwrap(), [[Number(1), Number(22)]]);
        assert_eq!(peer.table("t").unwrap(), beta.table("beta.t").unwrap());
    }
}

#[test]
fn all_grant_combinations_apply_to_new_lookups_old_plans_and_borrowed_dml() {
    let (db, mut alpha, mut beta, t) = fixture();
    alpha.grant(&t, "beta", &RIGHTS).unwrap();
    beta.set_current_schema("alpha").unwrap();
    let plans = SQL.map(|sql| beta.prepare_statement(sql).unwrap().0);
    let borrowed = [SQL[2], SQL[3]].map(|sql| alpha.prepare_dml(sql).unwrap());
    beta.enable_transactions();
    beta.savepoint("keep").unwrap();
    for mask in 0u8..32 {
        let allowed = |p: Privilege| mask & p as u8 != 0;
        for p in RIGHTS {
            if allowed(p) {
                alpha.grant(&t, "beta", &[p]).unwrap();
            } else {
                alpha.revoke(&t, "beta", &[p]).unwrap();
            }
        }
        let mut peer = db.open_session_as("beta").unwrap();
        peer.set_current_schema("alpha").unwrap();
        for s in [&mut beta, &mut peer] {
            assert_eq!(s.table("t").is_ok(), allowed(Metadata));
            assert_eq!(s.check_table(t.id, t.version).is_ok(), allowed(Metadata));
            assert_eq!(s.row_snapshot(&t).is_ok(), allowed(Select));
            assert_eq!(s.row_by_key(&t, &Number(1)).is_ok(), allowed(Select));
            assert_eq!(s.explain(SQL[0]).is_ok(), allowed(Select));
            assert_eq!(s.explain(SQL[1]).is_ok(), allowed(Insert));
            for (sql, action) in SQL.into_iter().zip(RIGHTS) {
                let result = s.prepare_statement(sql);
                if allowed(action) {
                    let (id, _) = result.unwrap();
                    assert!(s.describe(id).is_ok());
                    assert!(s.release_stmt(id));
                } else {
                    denied(result, "NO_TABLE");
                }
            }
        }
        if allowed(Insert) {
            beta.execute_insert(SQL[1], &[]).unwrap();
            beta.rollback_to("keep").unwrap();
        } else {
            denied(beta.execute_insert(SQL[1], &[]), "NO_TABLE");
        }
        for (id, action) in plans.into_iter().zip(RIGHTS) {
            if !allowed(action) {
                denied(beta.describe(id), "ACCESS_DENIED");
                denied(beta.execute_prepared(id, &[]), "ACCESS_DENIED");
            } else if action == Select {
                assert_eq!(beta.describe(id).unwrap().columns, ["ID", "V"]);
                let (cursor, report) = beta.analyze(id, &[]).unwrap();
                assert_eq!(report[0].estimated_rows, 1);
                assert_eq!(beta.fetch(cursor, 1).unwrap(), [[Number(1), Number(11)]]);
            } else {
                assert!(beta.describe(id).unwrap().columns.is_empty());
                assert_eq!(beta.execute_prepared(id, &[]), Ok(Outcome::Affected(1)));
                beta.rollback_to("keep").unwrap();
            }
        }
        for (plan, action) in borrowed.iter().zip([Update, Delete]) {
            let result = beta.execute_dml(plan, &[]);
            if allowed(action) {
                assert_eq!(result, Ok(1));
                beta.rollback_to("keep").unwrap();
            } else {
                denied(result, "ACCESS_DENIED");
            }
        }
        assert!(!beta.has_pending_writes().unwrap());
        assert_eq!(
            alpha.row_by_key(&t, &Number(1)).unwrap().unwrap().1[1],
            Number(11)
        );
        assert_eq!(alpha.row_by_key(&t, &Number(2)).unwrap(), None);
    }
}

#[test]
fn revocation_after_pinning_preserves_the_read_but_blocks_new_calls() {
    let (_, mut alpha, mut beta, t) = fixture();
    alpha.grant(&t, "beta", &[Select]).unwrap();
    beta.set_current_schema("alpha").unwrap();
    let read = beta.prepare(SQL[0]).unwrap();
    let other = beta.prepare_additional(SQL[0]).unwrap();
    beta.set_current_schema("beta").unwrap();
    let snapshot = beta.row_snapshot(&t).unwrap();
    let old = beta.execute(read, &[]).unwrap();
    let owner = RefCell::new(alpha);
    let revoke = |point| {
        if point == Checkpoint::Publish {
            owner.borrow_mut().revoke(&t, "beta", &[Select]).unwrap();
        }
        false
    };
    let live = beta
        .execute_with(other, &[], &Execution::new(&revoke, &|| false))
        .unwrap();
    denied(beta.describe(read), "ACCESS_DENIED");
    denied(beta.execute(read, &[]), "ACCESS_DENIED");
    denied(beta.fetch(old, 1), "NO_CURSOR");
    denied(beta.analyze(read, &[]), "ACCESS_DENIED");
    assert_eq!(snapshot.scan().next().unwrap(), [Number(1), Number(11)]);
    assert_eq!(beta.fetch(live, 1).unwrap(), [[Number(1), Number(11)]]);
    let mut alpha = owner.into_inner();
    alpha.grant(&t, "beta", &[Select]).unwrap();
    let cursor = beta.execute(read, &[]).unwrap();
    assert_eq!(beta.fetch(cursor, 1).unwrap(), [[Number(1), Number(11)]]);
    alpha.execute_ddl("drop table t").unwrap();
    alpha.execute_ddl(CREATE).unwrap();
    denied(beta.prepare_additional("select * from alpha.t"), "NO_TABLE");
    let new = alpha.table("t").unwrap();
    alpha.grant(&new, "beta", &[Select]).unwrap();
    denied(beta.describe(read), "STALE_TABLE");
    denied(beta.execute(read, &[]), "STALE_TABLE");
}

#[test]
fn a_table_or_plan_from_another_database_does_not_confer_access() {
    let (_, alpha, beta, t) = fixture();
    let (_, mut other, mut guest, foreign) = fixture();
    other.grant(&foreign, "beta", &RIGHTS).unwrap();
    denied(guest.row_snapshot(&t), "STALE_TABLE");
    denied(
        guest.execute_dml(&alpha.prepare_dml(SQL[2]).unwrap(), &[]),
        "STALE_TABLE",
    );
    let mut spoof = Table {
        id: t.id,
        version: t.version,
        name: t.name.clone(),
        schema: "BETA".into(),
        columns: vec![],
    };
    denied(beta.row_by_key(&spoof, &Number(1)), "STALE_TABLE");
    spoof.schema = t.schema.clone();
    denied(beta.row_by_key(&spoof, &Number(1)), "ACCESS_DENIED");
}

#[test]
fn revoke_does_not_undo_a_completed_statement_or_prevent_transaction_control() {
    for commit in [true, false] {
        let (_, mut alpha, mut beta, t) = fixture();
        alpha.grant(&t, "beta", &[Update]).unwrap();
        let update = alpha.prepare_dml(SQL[2]).unwrap();
        beta.enable_transactions();
        assert_eq!(beta.execute_dml(&update, &[]), Ok(1));
        alpha.revoke(&t, "beta", &[Update]).unwrap();
        denied(beta.execute_dml(&update, &[]), "ACCESS_DENIED");
        if commit {
            beta.commit().unwrap();
        } else {
            beta.rollback().unwrap();
        }
        let row = alpha.row_by_key(&t, &Number(1)).unwrap().unwrap().1;
        assert_eq!(row[1], Number(if commit { 99 } else { 11 }));
    }
}

#[test]
fn dml_debug_hides_definition_without_metadata() {
    let (_db, mut owner, mut peer, _) = fixture();
    owner
        .execute_ddl("create table r (id number primary key, hidden_marker varchar2(20))")
        .unwrap();
    let table = owner.table("r").unwrap();
    peer.set_current_schema("alpha").unwrap();
    for (right, sql) in [
        (Delete, "delete from r where id=:n"),
        (Update, "update r set id=2 where id=:n"),
    ] {
        owner.grant(&table, "beta", &[right]).unwrap();
        denied(peer.table("r"), "NO_TABLE");
        let plan = peer.prepare_dml(sql).unwrap();
        owner.revoke(&table, "beta", &[right]).unwrap();
        for text in [format!("{plan:?}"), format!("{plan:#?}")] {
            assert!(text.contains("DmlPlan"));
            for hidden in [
                "HIDDEN_MARKER",
                "ALPHA",
                "Table",
                "primary_key",
                "nullable",
                "Varchar",
            ] {
                assert!(
                    !text.contains(hidden),
                    "unexpected metadata in DmlPlan debug"
                );
            }
        }
    }
}
