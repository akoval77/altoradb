//! Проверяем граф после регистрации ожидания настоящим оператором Session.
use crate::{Checkpoint, Database, Error, Execution, Instance, Outcome, Session, Value::Number};
use std::cell::Cell;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::thread;
use std::time::{Duration, Instant};

mod package_update;

const LIMIT: Duration = Duration::from_secs(5);
const CREATE: &str = "create table t (id number primary key, v number)";
const ONE: &str = "update t set v=11 where id=1";
const TWO: &str = "update t set v=22 where id=2";
const THREE: &str = "update t set v=33 where id=3";

fn fixture() -> [Session; 4] {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut auto = db.open_session().unwrap();
    auto.execute_ddl(CREATE).unwrap();
    for n in 1..=3 {
        auto.execute_insert("insert into t values (:i,:v)", &[Number(n), Number(10 * n)])
            .unwrap();
    }
    let [a, b, c] = std::array::from_fn(|_| {
        let mut s = db.open_session().unwrap();
        s.enable_transactions();
        s
    });
    [a, b, c, auto]
}

fn counts(s: &Session, owners: usize, waiters: usize) {
    let catalog = s.tables().0.read().unwrap();
    assert_eq!(catalog.locks.owners.len(), owners);
    assert_eq!(catalog.locks.waiters.len(), waiters);
}

fn value(s: &Session, id: i64) -> Option<i64> {
    let t = s.table("t").unwrap();
    s.row_by_key(&t, &Number(id)).unwrap().map(|(_, row)| {
        let Number(v) = row[1] else { panic!() };
        v
    })
}

// Оператор должен завершиться сразу. Ошибочное ожидание прерываем.
fn run(s: &mut Session, sql: &str) -> Result<Outcome, Error> {
    let (p, _) = s.prepare_statement(sql).unwrap();
    s.execute_prepared_with(
        p,
        &[],
        &Execution::new(&|p| p == Checkpoint::Wait, &|| false),
    )
}

fn write(s: &mut Session, sql: &str) {
    assert_eq!(run(s, sql), Ok(Outcome::Affected(1)));
}

struct Pending {
    worker: thread::JoinHandle<()>,
    result: mpsc::Receiver<(Session, Result<Outcome, Error>)>,
    cancel: Arc<AtomicBool>,
}

impl Pending {
    fn start(mut s: Session, sql: &'static str) -> Self {
        let (registered, event) = mpsc::channel();
        let (send, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let worker = thread::spawn(move || {
            let (p, _) = s.prepare_statement(sql).unwrap();
            let deadline = Instant::now() + LIMIT;
            let seen = Cell::new(false);
            let stop = |point| {
                if point == Checkpoint::Wait && !seen.replace(true) {
                    registered.send(()).unwrap();
                }
                flag.load(Ordering::Acquire) || Instant::now() >= deadline
            };
            let outcome = s.execute_prepared_with(p, &[], &Execution::new(&stop, &|| false));
            send.send((s, outcome)).unwrap();
        });
        event.recv_timeout(LIMIT).unwrap();
        Self {
            worker,
            result,
            cancel,
        }
    }

    fn finish(self, expected: Result<Outcome, Error>) -> Session {
        let (s, outcome) = self.result.recv_timeout(LIMIT).unwrap();
        self.worker.join().unwrap();
        assert_eq!(outcome, expected);
        s
    }
}

#[test]
fn retry_rechecks_predicate_and_does_not_block_other_rows() {
    for sql in ["update t set v=12 where v=10", "delete from t where v=10"] {
        for commit in [true, false] {
            for manual in [true, false] {
                let [mut a, b, mut c, auto] = fixture();
                write(&mut a, ONE);
                let waiter = Pending::start(if manual { b } else { auto }, sql);
                counts(&a, 2, 1);
                write(&mut c, TWO);
                c.commit().unwrap();
                if commit {
                    a.commit().unwrap()
                } else {
                    a.rollback().unwrap()
                }
                let mut b = waiter.finish(Ok(Outcome::Affected(u64::from(!commit))));
                assert_eq!(value(&b, 2), Some(22));
                let expected = if commit {
                    Some(11)
                } else if sql.starts_with("update") {
                    Some(12)
                } else {
                    None
                };
                assert_eq!(value(&b, 1), expected);
                if manual {
                    assert_eq!(b.has_pending_writes().unwrap(), !commit);
                    b.commit().unwrap();
                }
                assert_eq!(value(&a, 1), expected);
                counts(&a, 0, 0);
            }
        }
    }
}

#[test]
fn retry_checks_old_and_new_keys_and_uses_fresh_row_id() {
    for (owner, insert, duplicate_on_commit) in [
        (
            "insert into t values (4,40)",
            "insert into t values (4,42)",
            true,
        ),
        (
            "delete from t where id=1",
            "insert into t values (1,42)",
            false,
        ),
        (
            "update t set id=4 where id=1",
            "insert into t values (1,42)",
            false,
        ),
        (
            "update t set id=4 where id=1",
            "insert into t values (4,42)",
            true,
        ),
    ] {
        for commit in [true, false] {
            let [mut a, b, _, mut auto] = fixture();
            write(&mut a, owner);
            let waiter = Pending::start(b, insert);
            write(&mut auto, "insert into t values (5,50)");
            if commit {
                a.commit().unwrap()
            } else {
                a.rollback().unwrap()
            }
            let duplicate = commit == duplicate_on_commit;
            let mut b = waiter.finish(if duplicate {
                Err(Error("DUPLICATE_KEY"))
            } else {
                Ok(Outcome::Affected(1))
            });
            assert_eq!(b.has_pending_writes().unwrap(), !duplicate);
            b.commit().unwrap();
            assert_eq!(value(&auto, 5), Some(50));
            if !duplicate {
                assert_eq!(
                    value(&auto, if duplicate_on_commit { 4 } else { 1 }),
                    Some(42)
                );
            }
            counts(&a, 0, 0);
        }
    }
}

#[test]
fn multiple_matches_wait_before_duplicate_and_never_take_partial_locks() {
    for commit in [true, false] {
        let [mut a, b, mut c, auto] = fixture();
        write(&mut a, "delete from t where id=2");
        let waiter = Pending::start(b, "update t set id=4 where id<=2");
        counts(&a, 2, 1);
        write(&mut c, ONE);
        c.commit().unwrap();
        if commit {
            a.commit().unwrap()
        } else {
            a.rollback().unwrap()
        }
        let mut b = waiter.finish(if commit {
            Ok(Outcome::Affected(1))
        } else {
            Err(Error("DUPLICATE_KEY"))
        });
        if !commit {
            counts(&a, 0, 0);
            assert!(!b.tables().has_transaction(b.id()));
        }
        b.commit().unwrap();
        assert_eq!(value(&auto, if commit { 4 } else { 1 }), Some(11));
        counts(&a, 0, 0);
    }
}

#[test]
fn rollback_to_keeps_reacquired_row_and_wakes_only_released_row() {
    let [mut a, b, c, auto] = fixture();
    write(&mut a, ONE);
    a.savepoint("keep").unwrap();
    write(&mut a, "update t set id=4 where id=1");
    write(&mut a, TWO);
    let first = Pending::start(b, ONE);
    let second = Pending::start(c, TWO);
    counts(&a, 5, 2);
    a.rollback_to("keep").unwrap();
    let mut c = second.finish(Ok(Outcome::Affected(1)));
    c.commit().unwrap();
    counts(&a, 2, 1);
    write(&mut c, "insert into t values (4,40)");
    c.commit().unwrap();
    drop(a);
    first.finish(Ok(Outcome::Affected(1))).commit().unwrap();
    counts(&auto, 0, 0);
}

#[test]
fn only_statement_closing_the_cycle_fails() {
    for three in [true, false] {
        let [mut a, mut b, mut c, auto] = fixture();
        write(&mut a, ONE);
        write(&mut b, TWO);
        if three {
            write(&mut c, THREE);
        }
        let first = Pending::start(a, TWO);
        let (second, mut last, id) = if three {
            (Some(Pending::start(b, THREE)), c, 3)
        } else {
            (None, b, 2)
        };
        assert_eq!(run(&mut last, ONE), Err(Error("DEADLOCK")));
        counts(&last, 2 * id, id - 1);
        assert_eq!(value(&last, id as i64), Some(11 * id as i64));
        last.rollback().unwrap();
        if let Some(second) = second {
            second.finish(Ok(Outcome::Affected(1))).commit().unwrap();
        }
        first.finish(Ok(Outcome::Affected(1))).commit().unwrap();
        counts(&auto, 0, 0);
    }
}

#[test]
fn cancellation_removes_only_wait_and_keeps_prior_work() {
    let [mut a, mut b, c, auto] = fixture();
    write(&mut a, ONE);
    write(&mut b, THREE);
    b.savepoint("keep").unwrap();
    let manual = Pending::start(b, "delete from t where id=1");
    let automatic = Pending::start(auto, ONE);
    counts(&a, 4, 2);
    for pending in [&manual, &automatic] {
        pending.cancel.store(true, Ordering::Release);
        pending.worker.thread().unpark();
    }
    let mut b = manual.finish(Err(Error("CANCELLED")));
    let auto = automatic.finish(Err(Error("CANCELLED")));
    assert!(!auto.tables().has_transaction(auto.id()));
    counts(&a, 4, 0);
    b.rollback_to("keep").unwrap();
    let query = b.prepare("select v from t where id=3").unwrap();
    let cursor = b.execute(query, &[]).unwrap();
    assert_eq!(b.fetch(cursor, 1).unwrap(), [[Number(33)]]);
    a.commit().unwrap();
    b.commit().unwrap();
    assert_eq!(value(&c, 1), Some(11));
    counts(&a, 0, 0);
}

#[test]
fn retry_by_name_does_not_target_a_recreated_table() {
    use crate::table_catalog::Target;
    use std::cell::RefCell;
    let [mut a, b, _, _] = fixture();
    write(&mut a, "delete from t where id=1");
    let a = RefCell::new(a);
    // Контрольная точка вне каталога, перед повторным входом.
    let recreate = || {
        let mut a = a.borrow_mut();
        a.execute_ddl("drop table t").unwrap();
        a.execute_ddl(CREATE).unwrap();
        false
    };
    let name = crate::parser::ddl::name("t").unwrap().resolve(&b);
    let result = b.write_rows(
        Target::Name(&name),
        crate::Privilege::Insert,
        &Execution::new(&|_| false, &recreate),
        |t, rows, _, next| rows.insert(t, &[Number(1), Number(12)], next),
    );
    assert_eq!(result, Err(Error("STALE_TABLE")));
    assert_eq!(value(&b, 1), None);
    counts(&b, 0, 0);
}

#[test]
fn without_primary_key_only_existing_rows_conflict() {
    let [mut a, b, _, mut auto] = fixture();
    a.execute_ddl("create table u (v number)").unwrap();
    write(&mut auto, "insert into u values (1)");
    write(&mut a, "update u set v=2 where v=1");
    let waiter = Pending::start(b, "delete from u where v=1");
    counts(&a, 1, 1);
    write(&mut auto, "insert into u values (1)");
    a.rollback().unwrap();
    waiter.finish(Ok(Outcome::Affected(2))).commit().unwrap();
    assert_eq!(
        auto.row_snapshot(&auto.table("u").unwrap())
            .unwrap()
            .scan()
            .len(),
        0
    );
    counts(&auto, 0, 0);
}

#[test]
fn revoke_while_waiting_prevents_retry_and_releases_the_waiter() {
    use crate::Privilege::Update;
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("beta").unwrap();
    let mut admin = db.open_session().unwrap();
    let mut holder = db.open_session().unwrap();
    let mut beta = db.open_session_as("beta").unwrap();
    admin.execute_ddl(CREATE).unwrap();
    beta.execute_ddl(CREATE).unwrap();
    write(&mut admin, "insert into t values (1,10)");
    let t = admin.table("t").unwrap();
    admin.grant(&t, "beta", &[Update]).unwrap();
    holder.enable_transactions();
    beta.enable_transactions();
    beta.savepoint("keep").unwrap();
    write(&mut holder, ONE);
    let pending = Pending::start(beta, "update altora.t set v=99 where id=1");
    counts(&admin, 2, 1);
    admin.revoke(&t, "beta", &[Update]).unwrap();
    holder.commit().unwrap();
    let mut beta = pending.finish(Err(Error("ACCESS_DENIED")));
    counts(&admin, 0, 0);
    assert_eq!(value(&admin, 1), Some(11));
    assert!(!beta.has_pending_writes().unwrap());
    beta.rollback_to("keep").unwrap();
    write(&mut beta, "insert into t values (1,22)");
    assert_eq!(value(&beta, 1), Some(22));
}

#[test]
fn failed_call_wakes_only_waiters_for_its_own_new_locks() {
    let [mut a, b, c, auto] = fixture();
    write(&mut a, ONE);
    let first = Pending::start(b, ONE);
    let mut second = None;
    let result = a.with_call_rollback(std::convert::identity, |s| {
        write(s, TWO);
        second = Some(Pending::start(c, TWO));
        counts(s, 4, 2);
        Err::<(), _>(Error("CANCELLED"))
    });
    assert_eq!(result, Err(Error("CANCELLED")));
    second
        .unwrap()
        .finish(Ok(Outcome::Affected(1)))
        .commit()
        .unwrap();
    counts(&a, 2, 1);
    assert_eq!(value(&a, 1), Some(11));
    assert_eq!(value(&auto, 1), Some(10));
    assert_eq!(value(&auto, 2), Some(22));
    a.rollback().unwrap();
    first.finish(Ok(Outcome::Affected(1))).commit().unwrap();
    counts(&auto, 0, 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestDecision {
    CommitA,
    RollbackA,
    CancelB,
}

// Wait возможен и у занятого писателя. Проверяем ребро, ключ и обе транзакции.
#[track_caller]
fn request_edge(
    observer: &Session,
    waiter: crate::SessionId,
    active: Option<u64>,
    key: i64,
    owner: super::Owner,
) {
    let target = super::Resource::Key(observer.table("t").unwrap().id, Number(key));
    let catalog = observer.tables().0.read().unwrap();
    let locks = &catalog.locks;
    let edge = locks
        .waiters
        .get(&waiter)
        .expect("нет ребра ожидания ключа");
    assert_eq!(edge.active, active);
    assert_eq!(edge.resource, target);
    assert_eq!(edge.owner, owner);
    assert_eq!(locks.owners.get(&target), Some(&owner));
}

#[test]
fn package_insert_rechecks_the_winning_key_after_commit() {
    request_conflict(RequestDecision::CommitA);
}

#[test]
fn package_insert_retries_with_a_fresh_row_after_rollback() {
    request_conflict(RequestDecision::RollbackA);
}

#[test]
fn cancelling_package_insert_removes_the_edge_before_the_holder_finishes() {
    request_conflict(RequestDecision::CancelB);
}

fn request_conflict(decision: RequestDecision) {
    for database in [Database::new(), Database::new_typed()] {
        check_request_conflict(database.unwrap(), decision);
    }
}

fn check_request_conflict(database: Database, decision: RequestDecision) {
    use crate::{
        OutputBind::{In, Out},
        PackageStatus::Valid,
        Value::Null,
    };
    use RequestDecision::*;

    let db = Instance::new(database).unwrap();
    let [mut a, mut b, mut c, mut observer] = std::array::from_fn(|_| db.open_session().unwrap());
    observer.execute_ddl(CREATE).unwrap();
    let signature = "procedure submit(first_id in number, shared_id in number,
                      amount in number, answer out number)";
    for ddl in [
        format!("create package altora.pick_api as {signature}; end;"),
        format!(
            "create package body altora.pick_api as {signature} as
             begin
               if first_id is not null then
                 insert into altora.t values (first_id, amount);
               end if;
               insert into altora.t values (shared_id, amount);
               answer := amount;
             end submit; end pick_api;"
        ),
    ] {
        let status = observer.execute_package_ddl_status(&ddl).unwrap();
        assert_eq!(status.status, Valid, "{:?}", status.diagnostic);
    }
    for s in [&mut a, &mut b] {
        s.enable_transactions();
        s.enable_package_insert();
    }
    c.enable_transactions();
    let call = "begin altora.pick_api.submit(:first_id,:shared_id,:amount,:answer); end;";
    let plan = a.prepare_output(call).unwrap();
    let args = [In(Null), In(Number(101)), In(Number(11)), Out(8)];
    assert_eq!(a.execute_output(&plan, &args).unwrap(), [Number(11)]);
    // Точка разделяет две записи, сделанные до вызова. Обе должны пережить отказ.
    write(&mut b, "insert into t values (90,900)");
    b.savepoint("keep").unwrap();
    write(&mut b, "insert into t values (91,910)");
    let table = observer.table("t").unwrap();
    let owner_of = |observer: &Session, id| {
        let key = super::Resource::Key(table.id, Number(id));
        let catalog = observer.tables().0.read().unwrap();
        catalog.locks.owners.get(&key).copied()
    };
    let owner_a = owner_of(&observer, 101).unwrap();
    let owner_b = owner_of(&observer, 90).unwrap();
    assert_eq!(owner_a.0, a.id());
    assert_eq!(owner_b.0, b.id());
    assert_eq!(owner_of(&observer, 91), Some(owner_b));
    counts(&observer, 3, 0);

    let (plan, _) = b.prepare_with_output(call).unwrap();
    let (registered, event) = mpsc::channel();
    let (send, result) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let worker = thread::spawn(move || {
        let args = [In(Number(102)), In(Number(101)), In(Number(22)), Out(8)];
        let seen = Cell::new(false);
        let expired = Cell::new(false);
        let deadline = Instant::now() + LIMIT;
        let stop = |point| {
            if point == Checkpoint::Wait {
                if !seen.replace(true) {
                    registered.send(()).unwrap();
                }
                if Instant::now() >= deadline {
                    expired.set(true);
                    return true;
                }
            }
            flag.load(Ordering::Acquire)
        };
        let out = b.execute_output_prepared_with(plan, &args, &Execution::new(&stop, &|| false));
        send.send((b, out, expired.get())).unwrap();
    });
    event.recv_timeout(LIMIT).unwrap();
    counts(&observer, 4, 1);
    request_edge(&observer, owner_b.0, Some(owner_b.1), 101, owner_a);
    assert_eq!(owner_of(&observer, 102), Some(owner_b));
    assert_eq!(value(&observer, 101), None);
    assert_eq!(value(&observer, 102), None);

    // C должна проснуться при снятии первого захвата B, даже если B оставляет
    // свою прежнюю транзакцию открытой. До решения A наблюдаем цепочку C → B → A.
    let c_id = c.id();
    let pending_c = Pending::start(c, "insert into t values (102,33)");
    counts(&observer, 4, 2);
    request_edge(&observer, c_id, None, 102, owner_b);
    request_edge(&observer, owner_b.0, Some(owner_b.1), 101, owner_a);

    // Занимаем следующий номер строки в той же таблице до повторной попытки B.
    // run внутри write отменяет ошибочное ожидание писателя или чужого ключа.
    write(&mut observer, "insert into t values (103,44)");
    let other = observer.row_by_key(&table, &Number(103)).unwrap().unwrap();
    match decision {
        CommitA => a.commit().unwrap(),
        RollbackA => a.rollback().unwrap(),
        CancelB => {
            cancel.store(true, Ordering::Release);
            worker.thread().unpark();
        }
    }
    let (mut b, out, expired) = result.recv_timeout(LIMIT).unwrap();
    worker.join().unwrap();
    assert!(!expired, "тайм-аут не должен подменять явную отмену");
    assert_eq!(b.id(), owner_b.0);
    assert_eq!(owner_of(&observer, 90), Some(owner_b));
    assert_eq!(owner_of(&observer, 91), Some(owner_b));
    assert_eq!(value(&b, 90), Some(900));
    assert_eq!(value(&b, 91), Some(910));
    assert_eq!(value(&observer, 90), None);
    assert_eq!(value(&observer, 91), None);
    {
        let catalog = observer.tables().0.read().unwrap();
        assert!(!catalog.locks.waiters.contains_key(&b.id()));
    }

    if decision == RollbackA {
        assert_eq!(out, Ok(vec![Number(22)]));
        assert_eq!(owner_of(&observer, 101), Some(owner_b));
        assert_eq!(owner_of(&observer, 102), Some(owner_b));
        counts(&observer, 4, 1);
        request_edge(&observer, c_id, None, 102, owner_b);
        assert_eq!(value(&b, 101), Some(22));
        assert_eq!(value(&b, 102), Some(22));
        assert_eq!(value(&observer, 101), None);
        assert_eq!(value(&observer, 102), None);
        let retried = b.row_by_key(&table, &Number(101)).unwrap().unwrap();
        assert_ne!(retried.0, other.0);
        b.commit().unwrap();
        let c = pending_c.finish(Err(Error("DUPLICATE_KEY")));
        assert!(!c.has_pending_writes().unwrap());
        assert_eq!(value(&observer, 101), Some(22));
        assert_eq!(value(&observer, 102), Some(22));
        assert_eq!(value(&observer, 91), Some(910));
    } else {
        let cancelled = decision == CancelB;
        let expected = if cancelled {
            "CANCELLED"
        } else {
            "DUPLICATE_KEY"
        };
        assert_eq!(out, Err(Error(expected)));
        // Никаких клиентских откатов в B до проверки освобождения 102.
        let mut c = pending_c.finish(Ok(Outcome::Affected(1)));
        counts(&observer, if cancelled { 4 } else { 3 }, 0);
        assert_eq!(owner_of(&observer, 102).unwrap().0, c_id);
        assert_eq!(value(&c, 102), Some(33));
        assert_eq!(value(&b, 102), None);
        assert_eq!(value(&observer, 102), None);
        assert_eq!(value(&b, 101), (!cancelled).then_some(11));
        assert_eq!(
            run(&mut c, "insert into t values (90,99)"),
            Err(Error("CANCELLED"))
        );
        assert_eq!(owner_of(&observer, 90), Some(owner_b));
        if cancelled {
            // A не принимала решения и всё ещё удерживает 101.
            assert_eq!(owner_of(&observer, 101), Some(owner_a));
            assert_eq!(value(&a, 101), Some(11));
            assert_eq!(value(&observer, 101), None);
            counts(&observer, 4, 0);
            a.rollback().unwrap();
        }
        b.rollback_to("keep").unwrap();
        assert_eq!(value(&b, 90), Some(900));
        assert_eq!(value(&b, 91), None);
        assert_eq!(owner_of(&observer, 90), Some(owner_b));
        assert_eq!(owner_of(&observer, 91), None);
        // План B пригоден и после отмены ожидания, и после конфликта ключа.
        let retry = [In(Null), In(Number(104)), In(Number(24)), Out(8)];
        assert_eq!(
            b.execute_output_prepared_with(
                plan,
                &retry,
                &Execution::new(&|p| p == Checkpoint::Wait, &|| false)
            ),
            Ok(vec![Number(24)])
        );
        assert_eq!(value(&b, 104), Some(24));
        assert_eq!(value(&observer, 104), None);
        b.commit().unwrap();
        c.commit().unwrap();
        assert_eq!(value(&observer, 104), Some(24));
        assert_eq!(value(&observer, 91), None);
        assert_eq!(value(&observer, 101), (!cancelled).then_some(11));
        assert_eq!(value(&observer, 102), Some(33));
    }
    counts(&observer, 0, 0);
    assert_eq!(value(&observer, 90), Some(900));
    assert_eq!(
        observer.row_by_key(&table, &Number(103)).unwrap(),
        Some(other)
    );
    assert_eq!(value(&observer, 103), Some(44));
}
