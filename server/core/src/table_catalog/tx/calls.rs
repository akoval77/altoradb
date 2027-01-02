//! Внутренняя граница вызова на обычных операторах ручной транзакции.
use super::*;
use crate::{Database, Instance, Outcome, RowId, Value::Number};
use std::convert::identity;

fn sessions() -> (Session, Session) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl("create table t(id number primary key)")
        .unwrap();
    a.execute_ddl("create table u(id number primary key)")
        .unwrap();
    a.enable_transactions();
    b.enable_transactions();
    (a, b)
}

fn insert(s: &mut Session, key: i64) -> Result<RowId, Error> {
    s.execute_insert("insert into t values (:id)", &[Number(key)])
}

fn rows(s: &Session, name: &str) -> usize {
    let table = s.table(name).unwrap();
    s.row_snapshot(&table).unwrap().scan().len()
}

fn fill_points(s: &mut Session) {
    for i in 0..256 {
        s.savepoint(&format!("pt{i}")).unwrap();
    }
    assert_eq!(s.savepoint("extra"), Err(Error("SAVEPOINT_LIMIT")));
}

#[test]
fn failed_call_keeps_existing_points_even_when_the_transaction_was_empty() {
    for with_points in [false, true] {
        let (mut a, mut b) = sessions();
        if with_points {
            fill_points(&mut a);
        }
        let before = a.call_mark().unwrap();
        assert_eq!(before.is_some(), with_points);
        let last_tx = a.tables().0.read().unwrap().last_tx;
        let mut ids = Vec::new();
        let result = a.with_call_rollback(identity, |s| {
            assert_eq!(s.call_mark()?, before);
            assert!(s.writer_lock().try_lock().is_ok());
            ids.push(insert(s, 1)?);
            assert!(s.writer_lock().try_lock().is_ok());
            ids.push(insert(s, 2)?);
            assert_eq!(rows(s, "t"), 2);
            assert_eq!(rows(&b, "t"), 0);
            insert(s, 1)
        });
        assert_eq!(result, Err(Error("DUPLICATE_KEY")));
        assert_eq!(a.call_mark().unwrap(), before);
        assert_eq!(rows(&a, "t"), 0);
        assert!(!a.has_pending_writes().unwrap());
        {
            let catalog = a.tables().0.read().unwrap();
            assert_eq!(catalog.last_tx, last_tx + u64::from(!with_points));
            if with_points {
                let tx = &catalog.active[&a.id()];
                assert!(tx.deltas.is_empty());
                assert_eq!(tx.change, 2);
                assert_eq!(tx.points.len(), 256);
            }
        }
        if with_points {
            a.rollback_to("pt255").unwrap();
            a.rollback_to("pt0").unwrap();
        }
        // Номера отменённых строк не выдаются повторно.
        for key in [1, 2] {
            let fresh = insert(&mut b, key).unwrap();
            assert!(!ids.contains(&fresh));
        }
    }
}

#[test]
fn failed_call_retains_client_edits_and_reacquired_key_until_named_rollback() {
    let (mut a, mut b) = sessions();
    insert(&mut a, 1).unwrap();
    a.commit().unwrap();
    a.savepoint("before").unwrap();
    insert(&mut a, 8).unwrap();
    let delete = a.prepare_dml("delete from t where id=1").unwrap();
    assert_eq!(a.execute_dml(&delete, &[]), Ok(1));
    for i in 1..256 {
        a.savepoint(&format!("pt{i}")).unwrap();
    }
    let before = a.call_mark().unwrap();
    let result = a.with_call_rollback(identity, |s| {
        // Ключ 1 уже принадлежит этой транзакции после DELETE.
        insert(s, 1)?;
        s.execute_insert("insert into u values (2)", &[])?;
        insert(s, 8)
    });
    assert_eq!(result, Err(Error("DUPLICATE_KEY")));
    assert_eq!(a.call_mark().unwrap(), before);
    let t = a.table("t").unwrap();
    assert!(a.row_by_key(&t, &Number(8)).unwrap().is_some());
    assert!(a.row_by_key(&t, &Number(1)).unwrap().is_none());
    assert_eq!(rows(&a, "u"), 0);
    {
        let catalog = a.tables().0.read().unwrap();
        let tx = &catalog.active[&a.id()];
        assert_eq!(tx.points.len(), 256);
        assert_eq!(tx.change, 4);
        assert_eq!(tx.deltas.len(), 1);
        assert!(tx.deltas.contains_key(&t.id));
    }

    // Соседняя сессия не должна зависнуть даже при ошибке снятия блокировки.
    let attempt = |s: &mut Session, sql| {
        let (p, _) = s.prepare_statement(sql).unwrap();
        s.execute_prepared_with(
            p,
            &[],
            &Execution::new(&|p| p == Checkpoint::Wait, &|| false),
        )
    };
    let old = "insert into t values (8)";
    assert_eq!(attempt(&mut b, old), Err(Error("CANCELLED")));
    assert_eq!(
        attempt(&mut b, "insert into t values (1)"),
        Err(Error("CANCELLED"))
    );
    assert_eq!(
        attempt(&mut b, "insert into u values (2)"),
        Ok(Outcome::Affected(1))
    );
    a.rollback_to("pt255").unwrap();
    a.rollback_to("before").unwrap();
    assert!(a.row_by_key(&t, &Number(1)).unwrap().is_some());
    assert_eq!(attempt(&mut b, old), Ok(Outcome::Affected(1)));
}

#[test]
fn successful_call_leaves_both_rows_to_the_client() {
    for commit in [false, true] {
        let (mut a, b) = sessions();
        fill_points(&mut a);
        let result = a.with_call_rollback(identity, |s| {
            insert(s, 1)?;
            insert(s, 2)?;
            Ok(42)
        });
        assert_eq!(result, Ok(42));
        assert_eq!(rows(&a, "t"), 2);
        assert_eq!(rows(&b, "t"), 0);
        if commit {
            a.commit().unwrap();
        } else {
            a.rollback_to("pt255").unwrap();
            a.commit().unwrap();
        }
        assert_eq!(rows(&b, "t"), if commit { 2 } else { 0 });
    }
}

#[test]
fn invalid_call_marks_never_truncate_unrelated_work() {
    let (mut a, _) = sessions();
    insert(&mut a, 1).unwrap();
    let earlier = a.call_mark().unwrap();
    a.rollback().unwrap();
    assert_eq!(a.rollback_call(earlier), Err(UNAVAILABLE));
    a.savepoint("empty").unwrap();
    insert(&mut a, 2).unwrap();
    insert(&mut a, 3).unwrap();
    assert_eq!(a.rollback_call(earlier), Err(UNAVAILABLE));
    assert_eq!(rows(&a, "t"), 2);
    let later = a.call_mark().unwrap();
    a.rollback_to("empty").unwrap();
    assert_eq!(a.rollback_call(later), Err(UNAVAILABLE));
    a.rollback_to("empty").unwrap();
}
