use altora_core::{Database, Error, Instance, Outcome, RowId, Session, Value::*};
use std::sync::mpsc;
use std::time::Duration;

fn sessions() -> (Session, Session, Session) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.enable_transactions();
    b.enable_transactions();
    a.execute_ddl("create table t (id number primary key, label varchar2(8), grp number not null)")
        .unwrap();
    (a, b, db.open_session().unwrap())
}

fn error<T>(result: Result<T, Error>, code: &str) {
    assert_eq!(result.err().unwrap().code(), code);
}

fn insert(s: &mut Session, id: i64) -> Result<RowId, Error> {
    s.execute_insert("insert into t values (:id, null, 7)", &[Number(id)])
}

fn check(s: &Session, expected: &[(i64, RowId, &str)]) {
    let t = s.table("t").unwrap();
    let snapshot = s.row_snapshot(&t).unwrap();
    assert_eq!(snapshot.scan().len(), expected.len());
    assert_eq!(
        s.explain("select id from t").unwrap()[0].estimated_rows,
        expected.len()
    );
    for &(key, id, label) in expected {
        let row = vec![
            Number(key),
            if label.is_empty() {
                Null
            } else {
                Text(label.into())
            },
            Number(if key == 3 { 8 } else { 7 }),
        ];
        assert!(snapshot.scan().any(|r| r == row));
        assert_eq!(s.row_by_key(&t, &Number(key)).unwrap(), Some((id, row)));
    }
}

#[test]
fn names_limits_and_complete_parse() {
    let (mut a, mut b, mut auto) = sessions();
    error(auto.commit(), "TX_DISABLED");
    error(auto.rollback(), "TX_DISABLED");
    error(auto.savepoint("a"), "TX_DISABLED");
    error(auto.rollback_to("a"), "TX_DISABLED");
    error(auto.execute_tx("commit"), "TX_DISABLED");
    a.commit().unwrap();
    a.rollback().unwrap();
    a.execute_tx("/* start */ SaVePoInT savepoint; -- end")
        .unwrap();
    a.execute_tx("savepoint s_1$").unwrap();
    a.execute_tx("rollback to SAVEPOINT S_1$").unwrap();
    a.execute_tx("rollback to savepoint;").unwrap();
    error(a.rollback_to("s_1$"), "NO_SAVEPOINT");
    error(b.rollback_to("savepoint"), "NO_SAVEPOINT");
    for sql in [
        "",
        "commit; rollback",
        "commit; ;",
        "commit /*",
        "rollback to",
        "rollback to a.b",
        "commit --\0",
        "insert",
        "savepoint select",
    ] {
        error(a.execute_tx(sql), "SYNTAX");
    }
    for bad in [" a", "a ", "a.b", "a;", "a--", "a\0", "1", ""] {
        error(a.savepoint(bad), "SYNTAX");
        error(a.rollback_to(bad), "SYNTAX");
    }
    error(a.execute_tx(&" ".repeat(65537)), "SQL_LENGTH");
    error(a.savepoint(&"a".repeat(31)), "NAME_LENGTH");
    a.rollback_to("savepoint").unwrap();
    for i in 1..256 {
        a.savepoint(&format!("pt{i}")).unwrap();
    }
    error(a.savepoint("overflow"), "SAVEPOINT_LIMIT");
    a.savepoint("PT1").unwrap();
    a.rollback_to("pt255").unwrap();
    error(a.rollback_to("pt1"), "NO_SAVEPOINT");
    a.rollback_to("PT2").unwrap();
    a.commit().unwrap();
    error(a.rollback_to("pt2"), "NO_SAVEPOINT");
}

#[test]
fn row_versions_undo_keys_and_open_cursors() {
    let (mut a, mut b, _) = sessions();
    let t = a.table("t").unwrap();
    let first = a
        .execute_insert("insert into t values (1, 'ёж', 7)", &[])
        .unwrap();
    let second = insert(&mut a, 2).unwrap();
    let (ins, _) = a
        .prepare_statement("insert into t values (3, 'x', 8)")
        .unwrap();
    assert_eq!(a.execute_prepared(ins, &[]).unwrap(), Outcome::Affected(1));
    let third = a.row_by_key(&t, &Number(3)).unwrap().unwrap().0;
    let initial = [(1, first, "ёж"), (2, second, ""), (3, third, "x")];
    let updated = [(1, first, "y"), (2, second, "y"), (3, third, "x")];
    let deleted = [(1, first, "y"), (3, third, "x")];
    check(&a, &initial);
    check(&b, &[]);
    a.enable_transactions();
    check(&b, &[]);
    a.execute_tx("COMMIT;").unwrap();
    check(&b, &initial);
    let query = "select label from t order by id";
    let reader = b.prepare(query).unwrap();
    let old = b.execute(reader, &[]).unwrap();
    assert_eq!(b.fetch(old, 1).unwrap(), [[Text("ёж".into())]]);
    let update = a
        .prepare_dml("update t set label='y' where grp=:g")
        .unwrap();
    assert_eq!(a.execute_dml(&update, &[Number(9)]).unwrap(), 0);
    assert_eq!(a.execute_dml(&update, &[Number(7)]).unwrap(), 2);
    let (conflict, _) = a
        .prepare_statement("update t set id=9 where grp=7")
        .unwrap();
    a.savepoint("keep").unwrap();
    error(insert(&mut a, 1), "DUPLICATE_KEY");
    check(&a, &updated);
    error(a.execute_prepared(conflict, &[]), "DUPLICATE_KEY");
    assert!(a.row_by_key(&t, &Number(9)).unwrap().is_none());
    check(&a, &updated);
    check(&b, &initial);
    let (del, _) = a.prepare_statement("delete from t where id=2").unwrap();
    assert_eq!(a.execute_prepared(del, &[]).unwrap(), Outcome::Affected(1));
    assert_eq!(a.execute_prepared(del, &[]).unwrap(), Outcome::Affected(0));
    check(&a, &deleted);
    let snapshot = a.row_snapshot(&t).unwrap();
    let plan = a.prepare_additional(query).unwrap();
    let (own, report) = a.analyze(plan, &[]).unwrap();
    assert_eq!(report[0].actual.unwrap().rows, 2);
    a.savepoint("later").unwrap();
    let cancelled = insert(&mut a, 2).unwrap();
    assert_ne!(cancelled, second);
    a.execute_tx("rollback to keep").unwrap();
    check(&a, &updated);
    error(a.rollback_to("later"), "NO_SAVEPOINT");
    a.rollback_to("keep").unwrap();
    a.commit().unwrap();
    check(&b, &updated);
    assert_eq!(
        a.fetch(own, 8).unwrap(),
        [[Text("y".into())], [Text("x".into())]]
    );
    assert_eq!(b.fetch(old, 8).unwrap(), [[Null], [Text("x".into())]]);
    assert_eq!(snapshot.scan().len(), 2);
    a.execute_prepared(del, &[]).unwrap();
    a.rollback().unwrap();
    check(&a, &updated);
    a.execute_prepared(del, &[]).unwrap();
    a.commit().unwrap();
    check(&b, &deleted);
    assert_ne!(insert(&mut a, 2).unwrap(), cancelled);
    drop(a);
    check(&b, &deleted);
    insert(&mut b, 2).unwrap();
}

#[test]
fn writer_lifetime_and_interleaved_tables() {
    let (mut a, mut b, mut auto) = sessions();
    a.execute_ddl("create table u (n number)").unwrap();
    let u = a.table("u").unwrap();
    let empty = a.prepare_dml("delete from t where id=99").unwrap();
    a.savepoint("root").unwrap();
    assert_eq!(a.execute_dml(&empty, &[]).unwrap(), 0);
    error(
        a.execute_insert("insert into t values (1,null,null)", &[]),
        "NOT_NULL",
    );
    let original = insert(&mut auto, 1).unwrap();
    let changed = a.prepare_dml("update t set id=5 where id=1").unwrap();
    a.execute_dml(&changed, &[]).unwrap();
    a.savepoint("mid").unwrap();
    a.execute_insert("insert into u values (1)", &[]).unwrap();
    insert(&mut a, 1).unwrap();
    b.savepoint("b").unwrap();
    error(b.execute_ddl("drop table u"), "WRITE_BUSY");
    error(b.rollback_to("b"), "NO_SAVEPOINT");
    b.execute_insert("insert into u values (2)", &[]).unwrap();
    error(auto.execute_ddl("drop table t"), "WRITE_BUSY");
    assert_eq!(auto.execute_dml(&empty, &[]), Ok(0));
    b.rollback().unwrap();
    check(&auto, &[(1, original, "")]);
    a.rollback_to("mid").unwrap();
    check(&a, &[(5, original, "")]);
    assert_eq!(a.row_snapshot(&u).unwrap().scan().len(), 0);
    insert(&mut b, 6).unwrap();
    b.rollback().unwrap();
    a.rollback_to("root").unwrap();
    let extra = insert(&mut b, 2).unwrap();
    b.commit().unwrap();
    check(&a, &[(1, original, ""), (2, extra, "")]);
    a.execute_dml(&changed, &[]).unwrap();
    a.execute_insert("insert into u values (3)", &[]).unwrap();
    a.commit().unwrap();
    check(&auto, &[(5, original, ""), (2, extra, "")]);
    assert_eq!(auto.row_snapshot(&u).unwrap().scan().len(), 1);
}

#[test]
fn concurrent_writers_are_scoped_to_one_database() {
    let (a, b, reader) = sessions();
    let limit = Duration::from_secs(5);
    let (done, results) = mpsc::channel();
    let workers = [a, b].map(|mut s| {
        let done = done.clone();
        std::thread::spawn(move || {
            let row = insert(&mut s, 1).unwrap();
            done.send((s, row)).unwrap();
        })
    });
    let (winner, first) = results.recv_timeout(limit).unwrap();
    check(&reader, &[]);
    let (mut independent, _, _) = sessions();
    insert(&mut independent, 1).unwrap();
    drop(winner);
    let (mut other, second) = results.recv_timeout(limit).unwrap();
    assert_ne!(first, second);
    other.commit().unwrap();
    check(&reader, &[(1, second, "")]);
    for worker in workers {
        worker.join().unwrap();
    }
}

#[test]
fn ddl_commits_first_and_protects_pending_inserts_without_primary_key() {
    let (mut a, mut b, mut auto) = sessions();
    a.execute_ddl("create table u (n number)").unwrap();
    let u = a.table("u").unwrap();
    a.savepoint("before_insert").unwrap();
    a.execute_insert("insert into u values (1)", &[]).unwrap();
    b.execute_insert("insert into u values (2)", &[]).unwrap();
    error(b.execute_ddl("drop table u"), "WRITE_BUSY");
    assert_eq!(
        auto.row_snapshot(&u).unwrap().scan().collect::<Vec<_>>(),
        [[Number(2)]]
    );
    assert_eq!(a.row_snapshot(&u).unwrap().scan().len(), 2);
    a.rollback_to("before_insert").unwrap();
    auto.execute_ddl("drop table u").unwrap();
    a.rollback_to("before_insert").unwrap();
}

#[test]
fn ddl_boundaries_and_stale_plans() {
    let (mut a, mut b, _) = sessions();
    let t = a.table("t").unwrap();
    let first = insert(&mut a, 1).unwrap();
    a.savepoint("first").unwrap();
    for sql in ["create table bad (", "drop table t; rollback", "drop table"] {
        error(a.execute_ddl(sql), "SYNTAX");
        check(&b, &[]);
        a.rollback_to("first").unwrap();
    }
    error(a.execute_ddl("create table t (a number)"), "TABLE_EXISTS");
    error(a.rollback_to("first"), "NO_SAVEPOINT");
    check(&b, &[(1, first, "")]);
    let second = insert(&mut a, 2).unwrap();
    a.savepoint("second").unwrap();
    error(a.execute_ddl("drop table missing"), "NO_TABLE");
    error(a.rollback_to("second"), "NO_SAVEPOINT");
    check(&b, &[(1, first, ""), (2, second, "")]);
    let old = b.prepare("select id from t order by id").unwrap();
    let cursor = b.execute(old, &[]).unwrap();
    let plans = [
        "select id from t",
        "insert into t values (9,null,7)",
        "update t set id=9 where id=1",
        "delete from t where id=1",
    ]
    .map(|sql| b.prepare_statement(sql).unwrap().0);
    a.execute_ddl("create table u (id number)").unwrap();
    a.execute_insert("insert into u values (1)", &[]).unwrap();
    a.savepoint("third").unwrap();
    a.execute_ddl("drop table t").unwrap();
    error(a.rollback_to("third"), "NO_SAVEPOINT");
    a.rollback().unwrap();
    assert_eq!(
        b.row_snapshot(&b.table("u").unwrap()).unwrap().scan().len(),
        1
    );
    error(b.table("t"), "NO_TABLE");
    a.execute_ddl(
        "create table t (id number primary key, label varchar2(16), grp number not null)",
    )
    .unwrap();
    error(a.row_snapshot(&t), "STALE_TABLE");
    for plan in plans {
        error(b.execute_prepared(plan, &[]), "STALE_TABLE");
    }
    assert_eq!(b.fetch(cursor, 8).unwrap(), [[Number(1)], [Number(2)]]);
    check(&a, &[]);
}

#[test]
fn errors_and_rollback_preserve_prior_work_and_pinned_values() {
    let (mut a, b, _) = sessions();
    let t = a.table("t").unwrap();
    let id = insert(&mut a, 1).unwrap();
    a.savepoint("keep").unwrap();
    let (plan, _) = a
        .prepare_statement("update t set label=:v where id=1")
        .unwrap();
    for (args, code) in [
        (vec![], "BIND_COUNT"),
        (vec![Number(2)], "TYPE_MISMATCH"),
        (vec![Text("123456789".into())], "STRING_LENGTH"),
    ] {
        error(a.execute_prepared(plan, &args), code);
        check(&a, &[(1, id, "")]);
        check(&b, &[]);
    }
    error(a.execute_tx("commit; rollback"), "SYNTAX");
    error(
        a.execute_insert("insert into t values (2, null, null)", &[]),
        "NOT_NULL",
    );
    a.execute_prepared(plan, &[Text("temp".into())]).unwrap();
    let snapshot = a.row_snapshot(&t).unwrap();
    let query = a.prepare_additional("select label from t").unwrap();
    let cursor = a.execute(query, &[]).unwrap();
    a.rollback_to("keep").unwrap();
    check(&a, &[(1, id, "")]);
    a.rollback().unwrap();
    check(&a, &[]);
    check(&b, &[]);
    assert_eq!(a.fetch(cursor, 1).unwrap(), [[Text("temp".into())]]);
    assert_eq!(snapshot.scan().next().unwrap()[1], Text("temp".into()));
}
