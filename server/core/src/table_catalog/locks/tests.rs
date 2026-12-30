use super::*;
use crate::{Database, Instance, Table};
use std::sync::{mpsc, RwLock};
use std::time::Instant;

type Shared = Arc<RwLock<Locks>>;
const LIMIT: Duration = Duration::from_secs(5);

fn sessions<const N: usize>() -> [SessionId; N] {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    std::array::from_fn(|_| db.open_session().unwrap().id())
}

fn key(n: i64) -> Resource {
    Resource::Key(TableId(1), Value::Number(n))
}

fn row(n: usize) -> Resource {
    let table = Table {
        id: TableId(1),
        version: 1,
        schema: String::new(),
        name: "T".into(),
        columns: vec![],
    };
    Resource::Row(
        crate::rows::Rows::default()
            .insert(&table, vec![], n)
            .unwrap()
            .0,
    )
}

fn acquire(locks: &mut Locks, session: SessionId, tx: u64, set: Vec<Resource>) -> Vec<Resource> {
    let Decision::Ready(grant) = locks.request(session, Some(tx), set).unwrap() else {
        panic!("unexpected conflict");
    };
    grant.acquire(tx).unwrap()
}

fn blocked(locks: &mut Locks, session: SessionId, tx: Option<u64>, set: Vec<Resource>) -> Wait {
    let Decision::Wait(wait) = locks.request(session, tx, set).unwrap() else {
        panic!("expected conflict");
    };
    wait
}

fn empty(locks: &Locks) {
    assert!(locks.owners.is_empty());
    assert!(locks.waiters.is_empty());
}

#[test]
fn independent_databases_tables_rows_and_keys_and_no_partial_grant() {
    let [a, b, c] = sessions();
    let mut locks = Locks::default();
    let mut other = Locks::default();
    let mut set = vec![key(1), row(1), key(1)];
    set.push(Resource::Key(TableId(1), Value::Text("1".into())));
    assert_eq!(acquire(&mut locks, a, 1, set).len(), 3);
    acquire(&mut other, b, 2, vec![key(1), row(1)]);
    acquire(
        &mut locks,
        b,
        2,
        vec![key(2), row(2), Resource::Key(TableId(2), Value::Number(1))],
    );
    let wait = blocked(&mut locks, c, None, vec![key(3), row(1)]);
    assert_eq!(locks.waiters.len(), 1);
    acquire(&mut locks, b, 2, vec![key(3)]);
    locks.cancel(&wait);
    assert!(locks.request(a, Some(5), vec![key(1)]).is_err());
    locks.finish(a, Some(5));
    assert!(locks.owners.contains_key(&key(1)));
    locks.finish(a, Some(1));
    locks.finish(b, Some(2));
    other.finish(b, Some(2));
    empty(&locks);
    empty(&other);
}

#[test]
fn rollback_to_releases_only_new_resources_and_keeps_old_key() {
    let [a, b, c] = sessions();
    let mut locks = Locks::default();
    acquire(&mut locks, a, 1, vec![row(1), key(1)]);
    let undo = acquire(&mut locks, a, 1, vec![row(1), key(1), key(4), key(4)]);
    assert_eq!(undo, vec![key(4)]);
    let _old = blocked(&mut locks, b, None, vec![key(1)]);
    let new = blocked(&mut locks, c, None, vec![key(4)]);
    locks.release(a, 1, &undo);
    assert!(locks.waiters.contains_key(&b));
    assert!(!locks.waiters.contains_key(&c));
    wait_ready(new);
    acquire(&mut locks, c, 3, vec![key(4)]);
    // Повторный откат не может освободить ресурс следующего владельца.
    locks.release(a, 1, &undo);
    assert_eq!(locks.owners.len(), 3);
    locks.finish(a, Some(1));
    locks.finish(c, Some(3));
    empty(&locks);
}

fn wait_ready(wait: Wait) {
    let deadline = Instant::now() + LIMIT;
    wait.wait(
        || {
            assert!(Instant::now() < deadline);
            Ok(())
        },
        |_| panic!("unexpected cancellation"),
    )
    .unwrap();
}

#[test]
fn only_closing_statement_fails_in_two_and_three_session_cycles() {
    for count in [2, 3] {
        let ids: [SessionId; 3] = sessions();
        let mut locks = Locks::default();
        for (i, &id) in ids[..count].iter().enumerate() {
            acquire(&mut locks, id, i as u64 + 1, vec![row(i)]);
        }
        let mut chain = Vec::new();
        for (i, &id) in ids[..count - 1].iter().enumerate() {
            chain.push(blocked(
                &mut locks,
                id,
                Some(i as u64 + 1),
                vec![row(i + 1)],
            ));
        }
        let victim = ids[count - 1];
        let tx = count as u64;
        assert!(matches!(
            locks.request(victim, Some(tx), vec![key(9), row(0)]),
            Err(Error("DEADLOCK"))
        ));
        assert_eq!(locks.waiters.len(), count - 1);
        assert!(!locks.waiters.contains_key(&victim));
        assert!(!locks.owners.contains_key(&key(9)));
        assert!(acquire(&mut locks, victim, tx, vec![row(count - 1)]).is_empty());
        locks.finish(victim, Some(tx));
        for (i, wait) in chain.into_iter().enumerate().rev() {
            wait_ready(wait);
            assert_eq!(
                acquire(&mut locks, ids[i], i as u64 + 1, vec![row(i + 1)]).len(),
                1
            );
            locks.finish(ids[i], Some(i as u64 + 1));
        }
        empty(&locks);
    }
}

#[test]
fn reissue_removes_old_edge_before_retry_and_late_cleanup_is_harmless() {
    let [a, b, c] = sessions();
    let mut locks = Locks::default();
    acquire(&mut locks, a, 1, vec![key(1)]);
    acquire(&mut locks, b, 2, vec![key(2)]);
    let first = blocked(&mut locks, b, Some(2), vec![key(1)]);
    locks.finish(a, Some(1));
    acquire(&mut locks, c, 3, vec![key(1)]);
    let _chain = blocked(&mut locks, a, Some(4), vec![key(2)]);
    let second = blocked(&mut locks, b, Some(2), vec![key(1)]);
    locks.cancel(&first);
    assert_eq!(locks.waiters.len(), 2);
    locks.finish(c, Some(3));
    wait_ready(second);
    locks.finish(b, Some(2));
    empty(&locks);
}

#[test]
fn cancellation_and_disconnect_do_not_steal_or_resume_a_statement() {
    let [a, b, c] = sessions();
    let locks = RwLock::new(Locks::default());
    let mut guard = locks.write().unwrap();
    acquire(&mut guard, a, 1, vec![key(1)]);
    acquire(&mut guard, b, 2, vec![key(3)]);
    let wait = blocked(&mut guard, b, Some(2), vec![key(1)]);
    drop(guard);
    let mut checks = 0;
    thread::current().unpark();
    let result = wait.wait(
        || {
            checks += 1;
            assert_eq!(locks.try_read().unwrap().waiters.len(), 1);
            if checks == 3 {
                Err(Error("CANCELLED"))
            } else {
                Ok(())
            }
        },
        |attempt| {
            locks.try_write().unwrap().cancel(attempt);
            Ok(())
        },
    );
    assert_eq!(result, Err(Error("CANCELLED")));
    let mut guard = locks.write().unwrap();
    assert!(guard.waiters.is_empty());
    assert!(acquire(&mut guard, b, 2, vec![key(3)]).is_empty());
    let third = blocked(&mut guard, c, None, vec![key(3)]);
    let again = blocked(&mut guard, b, Some(2), vec![key(1)]);
    guard.finish(b, Some(2));
    drop(guard);
    wait_ready(third);
    let deadline = Instant::now() + LIMIT;
    assert_eq!(
        again.wait(
            || {
                assert!(Instant::now() < deadline);
                Ok(())
            },
            |_| Ok(())
        ),
        Err(Error("CANCELLED"))
    );
    let mut guard = locks.write().unwrap();
    acquire(&mut guard, c, 3, vec![key(3)]);
    guard.finish(a, Some(1));
    guard.finish(c, Some(3));
    empty(&guard);
}

#[test]
fn commit_rollback_or_session_exit_wakes_all_contenders_for_recheck() {
    let [owner, a, b, c] = sessions();
    let locks = Shared::default();
    acquire(&mut locks.write().unwrap(), owner, 1, vec![key(1)]);
    let (registered, events) = mpsc::channel();
    let (complete, results) = mpsc::channel();
    let mut workers = vec![];
    for (tx, id) in [(2, a), (3, b), (4, c)] {
        let locks = locks.clone();
        let registered = registered.clone();
        let complete = complete.clone();
        workers.push(thread::spawn(move || {
            let deadline = Instant::now() + LIMIT;
            loop {
                let mut guard = locks.write().unwrap();
                let wait = match guard.request(id, None, vec![key(1)]).unwrap() {
                    Decision::Ready(grant) => {
                        assert_eq!(grant.acquire(tx).unwrap(), vec![key(1)]);
                        break;
                    }
                    Decision::Wait(wait) => wait,
                };
                drop(guard);
                registered.send(id).unwrap();
                wait.wait(
                    || {
                        if Instant::now() >= deadline {
                            Err(Error("TIMEOUT"))
                        } else {
                            Ok(())
                        }
                    },
                    |w| {
                        locks.write().unwrap().cancel(w);
                        Ok(())
                    },
                )
                .unwrap();
            }
            let mut guard = locks.write().unwrap();
            assert_eq!(guard.owners[&key(1)], (id, tx));
            guard.finish(id, Some(tx));
            drop(guard);
            complete.send(id).unwrap();
        }));
    }
    for _ in 0..3 {
        events.recv_timeout(LIMIT).unwrap();
    }
    assert_eq!(locks.read().unwrap().waiters.len(), 3);
    locks.write().unwrap().finish(owner, Some(1));
    for _ in 0..3 {
        results.recv_timeout(LIMIT).unwrap();
    }
    for worker in workers {
        worker.join().unwrap();
    }
    empty(&locks.read().unwrap());
}

#[test]
fn failed_validation_or_different_transaction_never_takes_a_grant() {
    let [a, b] = sessions();
    let mut locks = Locks::default();
    assert!(matches!(
        locks.request(a, None, vec![key(1)]),
        Ok(Decision::Ready(_))
    ));
    empty(&locks);
    let Decision::Ready(grant) = locks.request(a, Some(1), vec![key(1)]).unwrap() else {
        panic!("unexpected conflict");
    };
    assert_eq!(grant.acquire(2), Err(UNAVAILABLE));
    empty(&locks);
    acquire(&mut locks, b, 2, vec![key(1)]);
    let wait = blocked(&mut locks, a, None, vec![key(1)]);
    assert!(matches!(
        locks.request(a, None, vec![key(2)]),
        Err(UNAVAILABLE)
    ));
    locks.finish(a, None);
    assert!(locks.waiters.is_empty());
    locks.cancel(&wait);
    locks.finish(b, Some(2));
    empty(&locks);
}

#[test]
fn cancellation_after_release_before_retry_wins_without_removing_new_wait() {
    let [a, b] = sessions();
    let mut locks = Locks::default();
    acquire(&mut locks, a, 1, vec![key(1)]);
    let first = blocked(&mut locks, b, None, vec![key(1)]);
    locks.finish(a, Some(1));
    acquire(&mut locks, a, 2, vec![key(1)]);
    let next = blocked(&mut locks, b, None, vec![key(1)]);
    assert_eq!(
        first.wait(
            || Err(Error("CANCELLED")),
            |w| {
                locks.cancel(w);
                Ok(())
            }
        ),
        Err(Error("CANCELLED"))
    );
    assert_eq!(locks.waiters.len(), 1);
    locks.finish(a, Some(2));
    wait_ready(next);
    empty(&locks);
}
