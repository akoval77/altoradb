//! Проверяем ребро ожидания строки остатка или ключа резерва до решения
//! владельца. Сторонняя сессия наблюдает только зафиксированные изменения.
use super::super::{Owner, Resource};
use super::*;
use crate::{
    OutputBind::{self, In, Out},
    PackageStatus::Valid,
    SessionId, StatementId,
    Value::{self, Null, Text},
};

mod package_delete;
mod package_submit_once;

const BALANCE: &str = "altora.stock_balance";
const HOLD: &str = "altora.stock_hold";
const CALL: &str = "begin altora.reserve_api.place(:req,:id,:need,:changed,:free,:status); end;";

fn setup(database: Database) -> [Session; 4] {
    let db = Instance::new(database).unwrap();
    let [mut a, mut b, mut c, mut observer] = std::array::from_fn(|_| db.open_session().unwrap());
    for sql in [
        CREATE,
        "create table altora.stock_balance(id number primary key, qty number,
                                           held number, zone varchar2(16))",
        "create table altora.stock_hold(request_id number primary key, stock_id number not null,
                                        need number not null, zone varchar2(16) not null)",
    ] {
        observer.execute_ddl(sql).unwrap();
    }
    for row in [
        "1,7,0,'юг'",
        "2,5,5,'юг'",
        "3,null,0,'юг'",
        "4,7,0,null",
        "6,9,1,'север'",
    ] {
        observer
            .execute_insert(
                &format!("insert into altora.stock_balance values ({row})"),
                &[],
            )
            .unwrap();
    }
    let signature = "procedure place(p_request in number, p_id in number, p_need in number,
                     p_changed out number, p_free out number, p_status out varchar2(16))";
    for sql in [
        format!("create package altora.reserve_api as {signature}; end;"),
        format!(
            "create package body altora.reserve_api as
             {signature} as
               v_bin altora.stock_balance%rowtype;
               v_qty number; v_old number; v_new number; v_count number;
               v_zone varchar2(16);
             begin
               p_changed := 0;
               p_free := null;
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
                   v_qty := v_bin.qty;
                   v_old := v_bin.held;
                   v_zone := v_bin.zone;
                   v_new := v_old + p_need;
                   update altora.stock_balance set held = v_new
                    where id = p_id and qty = v_qty and held = v_old and zone = v_zone;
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
             end place;
             end reserve_api;"
        ),
    ] {
        let result = observer.execute_package_ddl_status(&sql).unwrap();
        assert_eq!(result.status, Valid, "{:?}", result.diagnostic);
    }
    for s in [&mut a, &mut b] {
        s.enable_transactions();
        s.enable_package_insert();
        s.enable_package_update();
    }
    c.enable_transactions();
    // До вызова B владеет ключами по обе стороны клиентской точки.
    write(&mut b, "insert into t values (90,900)");
    b.savepoint("keep").unwrap();
    write(&mut b, "insert into t values (91,910)");
    [a, b, c, observer]
}

fn key(s: &Session, name: &str, id: i64) -> Resource {
    Resource::Key(s.table(name).unwrap().id, Number(id))
}

fn row(s: &Session, id: i64) -> Resource {
    let table = s.table(BALANCE).unwrap();
    Resource::Row(s.row_by_key(&table, &Number(id)).unwrap().unwrap().0)
}

fn owner(s: &Session, target: &Resource) -> Option<Owner> {
    s.tables()
        .0
        .read()
        .unwrap()
        .locks
        .owners
        .get(target)
        .copied()
}

#[track_caller]
fn edge(s: &Session, waiter: SessionId, active: Option<u64>, target: &Resource, holder: Owner) {
    let catalog = s.tables().0.read().unwrap();
    let locks = &catalog.locks;
    let waiting = locks.waiters.get(&waiter).expect("нет ожидающей сессии");
    assert_eq!(waiting.active, active);
    assert_eq!(&waiting.resource, target);
    assert_eq!(waiting.owner, holder);
    assert_eq!(locks.owners.get(target), Some(&holder));
}

#[track_caller]
fn balance(s: &Session, id: i64, expected: Option<(i64, i64, &str)>) {
    let table = s.table(BALANCE).unwrap();
    let actual = s.row_by_key(&table, &Number(id)).unwrap().map(|(_, r)| r);
    assert_eq!(
        actual,
        expected.map(|(qty, held, zone)| {
            vec![Number(id), Number(qty), Number(held), Text(zone.into())]
        })
    );
}

#[track_caller]
fn holds(s: &Session, expected: &[(i64, i64, i64, &str)]) {
    let table = s.table(HOLD).unwrap();
    assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), expected.len());
    for &(request, id, need, zone) in expected {
        let (_, actual) = s.row_by_key(&table, &Number(request)).unwrap().unwrap();
        assert_eq!(
            actual,
            [Number(request), Number(id), Number(need), Text(zone.into())]
        );
    }
}

fn args([request, id, need]: [i64; 3]) -> [OutputBind; 6] {
    [
        In(Number(request)),
        In(Number(id)),
        In(Number(need)),
        Out(8),
        Out(8),
        Out(16),
    ]
}

fn reserved(free: i64) -> Result<Vec<Value>, Error> {
    Ok(vec![Number(1), Number(free), Text("резерв".into())])
}

fn unchanged(status: &str) -> Result<Vec<Value>, Error> {
    Ok(vec![Number(0), Null, Text(status.into())])
}

#[track_caller]
fn immediate(
    s: &mut Session,
    plan: StatementId,
    input: [i64; 3],
    expected: Result<Vec<Value>, Error>,
) {
    assert_eq!(
        s.execute_output_prepared_with(
            plan,
            &args(input),
            &Execution::new(&|p| p == Checkpoint::Wait, &|| false)
        ),
        expected
    );
}

fn reserve_first(a: &mut Session) {
    let (plan, _) = a.prepare_with_output(CALL).unwrap();
    immediate(a, plan, [201, 1, 3], reserved(4));
    balance(a, 1, Some((7, 3, "юг")));
    holds(a, &[(201, 1, 3, "юг")]);
}

struct Waiting {
    plan: StatementId,
    worker: thread::JoinHandle<()>,
    result: mpsc::Receiver<(Session, Result<Vec<Value>, Error>, bool)>,
    cancel: Arc<AtomicBool>,
}

impl Waiting {
    fn start(b: Session, input: [i64; 3]) -> Self {
        Self::start_call(b, CALL, args(input))
    }

    fn start_call<const N: usize>(mut b: Session, sql: &str, binds: [OutputBind; N]) -> Self {
        let (plan, _) = b.prepare_with_output(sql).unwrap();
        let (registered, event) = mpsc::channel();
        let (send, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let worker = thread::spawn(move || {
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
            let out =
                b.execute_output_prepared_with(plan, &binds, &Execution::new(&stop, &|| false));
            send.send((b, out, expired.get())).unwrap();
        });
        event
            .recv_timeout(LIMIT)
            .expect("B не дошла до ожидания блокировки");
        Self {
            plan,
            worker,
            result,
            cancel,
        }
    }

    fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.worker.thread().unpark();
    }

    #[track_caller]
    fn finish(self, expected: Result<Vec<Value>, Error>) -> (Session, StatementId) {
        let (b, out, expired) = self.result.recv_timeout(LIMIT).unwrap();
        self.worker.join().unwrap();
        assert!(!expired, "тайм-аут не должен подменять явную отмену");
        assert_eq!(out, expected);
        (b, self.plan)
    }
}

fn earlier_work(b: &Session, observer: &Session, previous: Owner) {
    assert_eq!(b.id(), previous.0);
    for (id, before) in [(90, 900), (91, 910)] {
        assert_eq!(owner(observer, &key(observer, "t", id)), Some(previous));
        assert_eq!(value(b, id), Some(before));
        assert_eq!(value(observer, id), None);
    }
}

fn restore_point(b: &mut Session, observer: &Session, previous: Owner) {
    b.rollback_to("keep").unwrap();
    assert_eq!(value(b, 90), Some(900));
    assert_eq!(value(b, 91), None);
    assert_eq!(owner(observer, &key(observer, "t", 90)), Some(previous));
    assert_eq!(owner(observer, &key(observer, "t", 91)), None);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum First {
    Commit,
    Rollback,
    CancelB,
    Quantity,
    Zone,
    Delete,
    RestoreQuantity,
}

#[test]
fn committed_reservation_requires_explicit_retry() {
    same_stock(First::Commit);
}

#[test]
fn rollback_allows_waiting_reservation() {
    same_stock(First::Rollback);
}

#[test]
fn cancel_removes_wait_before_holder_finishes() {
    same_stock(First::CancelB);
}

#[test]
fn rechecks_quantity_after_wait() {
    same_stock(First::Quantity);
}

#[test]
fn rechecks_zone_after_wait() {
    same_stock(First::Zone);
}

#[test]
fn deletion_after_read_is_retry_then_missing() {
    same_stock(First::Delete);
}

#[test]
fn compares_current_values_even_if_quantity_changed_twice() {
    same_stock(First::RestoreQuantity);
}

fn same_stock(first: First) {
    use First::*;

    for database in [Database::new(), Database::new_typed()] {
        let [mut a, b, mut c, observer] = setup(database.unwrap());
        let target = row(&observer, 1);
        let previous = owner(&observer, &key(&observer, "t", 90)).unwrap();
        earlier_work(&b, &observer, previous);
        let a_locks = match first {
            Commit | Rollback | CancelB => {
                reserve_first(&mut a);
                3
            }
            Quantity | RestoreQuantity => {
                write(&mut a, "update altora.stock_balance set qty=8 where id=1");
                balance(&a, 1, Some((8, 0, "юг")));
                2
            }
            Zone => {
                write(
                    &mut a,
                    "update altora.stock_balance set zone='север' where id=1",
                );
                balance(&a, 1, Some((7, 0, "север")));
                2
            }
            Delete => {
                write(&mut a, "delete from altora.stock_balance where id=1");
                balance(&a, 1, None);
                2
            }
        };
        let holder = owner(&observer, &target).unwrap();
        assert_eq!(holder.0, a.id());
        assert_eq!(owner(&observer, &key(&observer, BALANCE, 1)), Some(holder));
        balance(&b, 1, Some((7, 0, "юг")));
        holds(&b, &[]);
        let waiting = Waiting::start(b, [202, 1, 5]);
        // Один Wait ещё не доказывает, что B дошла до нужной строки.
        counts(&observer, 2 + a_locks, 1);
        edge(&observer, previous.0, Some(previous.1), &target, holder);
        balance(&observer, 1, Some((7, 0, "юг")));
        holds(&observer, &[]);
        let expected = match first {
            Rollback => {
                a.rollback().unwrap();
                reserved(2)
            }
            CancelB => {
                waiting.cancel();
                Err(Error("CANCELLED"))
            }
            RestoreQuantity => {
                write(&mut a, "update altora.stock_balance set qty=7 where id=1");
                edge(&observer, previous.0, Some(previous.1), &target, holder);
                a.commit().unwrap();
                reserved(2)
            }
            _ => {
                a.commit().unwrap();
                unchanged("повтор")
            }
        };
        let (mut b, plan) = waiting.finish(expected);
        earlier_work(&b, &observer, previous);
        if first == CancelB {
            // До любого решения A ребро B исчезло, собственные записи и точка B живы.
            counts(&observer, 5, 0);
            assert_eq!(owner(&observer, &target), Some(holder));
            balance(&a, 1, Some((7, 3, "юг")));
            holds(&a, &[(201, 1, 3, "юг")]);
            balance(&b, 1, Some((7, 0, "юг")));
            holds(&b, &[]);
            assert_eq!(
                run(&mut c, "insert into t values (90,99)"),
                Err(Error("CANCELLED"))
            );
            counts(&observer, 5, 0);
            restore_point(&mut b, &observer, previous);
            a.rollback().unwrap();
            counts(&observer, 1, 0);
            immediate(&mut b, plan, [202, 1, 5], reserved(2));
        }

        let committed = match first {
            Commit => Some((7, 3, "юг")),
            Quantity => Some((8, 0, "юг")),
            Zone => Some((7, 0, "север")),
            Delete => None,
            _ => Some((7, 0, "юг")),
        };
        let before: &[_] = if first == Commit {
            &[(201, 1, 3, "юг")]
        } else {
            &[]
        };
        if matches!(first, Commit | Quantity | Zone | Delete) {
            // Проверяем до клиентского повтора на том же плане.
            counts(&observer, 2, 0);
            balance(&b, 1, committed);
            holds(&b, before);
            let retry = match first {
                Commit => unchanged("мало"),
                Delete => unchanged("пропуск"),
                Quantity => reserved(3),
                Zone => reserved(2),
                _ => unreachable!(),
            };
            immediate(&mut b, plan, [202, 1, 5], retry);
        }
        balance(&observer, 1, committed);
        holds(&observer, before);
        let (after, reservations) = if matches!(first, Commit | Delete) {
            counts(&observer, 2, 0);
            (committed, before.to_vec())
        } else {
            let (qty, _, zone) = committed.unwrap();
            counts(&observer, if first == CancelB { 4 } else { 5 }, 0);
            assert_eq!(owner(&observer, &target), Some(previous));
            assert_eq!(
                owner(&observer, &key(&observer, BALANCE, 1)),
                Some(previous)
            );
            assert_eq!(owner(&observer, &key(&observer, HOLD, 202)), Some(previous));
            (Some((qty, 5, zone)), vec![(202, 1, 5, zone)])
        };
        balance(&b, 1, after);
        holds(&b, &reservations);
        b.commit().unwrap();
        counts(&observer, 0, 0);
        balance(&observer, 1, after);
        holds(&observer, &reservations);
        assert_eq!(value(&observer, 90), Some(900));
        assert_eq!(value(&observer, 91), (first != CancelB).then_some(910));
    }
}

#[test]
fn duplicate_request_unwinds_other_stock_and_wakes_its_waiter() {
    for database in [Database::new(), Database::new_typed()] {
        let [mut a, b, c, observer] = setup(database.unwrap());
        reserve_first(&mut a);
        let previous = owner(&observer, &key(&observer, "t", 90)).unwrap();
        earlier_work(&b, &observer, previous);
        let request = key(&observer, HOLD, 201);
        let holder = owner(&observer, &request).unwrap();
        assert_eq!(holder.0, a.id());
        let second = row(&observer, 6);
        balance(&b, 6, Some((9, 1, "север")));
        holds(&b, &[]);
        let waiting = Waiting::start(b, [201, 6, 5]);
        // A удерживает три ресурса, B — два старых ключа и строку с ключом остатка 6.
        counts(&observer, 7, 1);
        edge(&observer, previous.0, Some(previous.1), &request, holder);
        assert_eq!(owner(&observer, &second), Some(previous));
        assert_eq!(
            owner(&observer, &key(&observer, BALANCE, 6)),
            Some(previous)
        );

        let c_id = c.id();
        let pending_c = Pending::start(c, "update altora.stock_balance set held=2 where id=6");
        counts(&observer, 7, 2);
        edge(&observer, c_id, None, &second, previous);
        edge(&observer, previous.0, Some(previous.1), &request, holder);
        balance(&observer, 6, Some((9, 1, "север")));
        holds(&observer, &[]);

        a.commit().unwrap();
        let (mut b, plan) = waiting.finish(Err(Error("DUPLICATE_KEY")));
        // C обязана получить строку до ROLLBACK TO или COMMIT в B.
        let mut c = pending_c.finish(Ok(Outcome::Affected(1)));
        counts(&observer, 4, 0);
        let owner_c = owner(&observer, &second).unwrap();
        assert_eq!(owner_c.0, c_id);
        assert_eq!(owner(&observer, &key(&observer, BALANCE, 6)), Some(owner_c));
        earlier_work(&b, &observer, previous);
        balance(&c, 6, Some((9, 2, "север")));
        for s in [&b, &observer] {
            balance(s, 1, Some((7, 3, "юг")));
            balance(s, 6, Some((9, 1, "север")));
            holds(s, &[(201, 1, 3, "юг")]);
        }
        c.rollback().unwrap();
        counts(&observer, 2, 0);
        assert_eq!(owner(&observer, &second), None);
        assert_eq!(owner(&observer, &key(&observer, BALANCE, 6)), None);
        restore_point(&mut b, &observer, previous);
        immediate(&mut b, plan, [203, 6, 5], reserved(3));
        balance(&b, 6, Some((9, 6, "север")));
        holds(&b, &[(201, 1, 3, "юг"), (203, 6, 5, "север")]);
        balance(&observer, 6, Some((9, 1, "север")));
        holds(&observer, &[(201, 1, 3, "юг")]);
        b.commit().unwrap();
        counts(&observer, 0, 0);
        balance(&observer, 6, Some((9, 6, "север")));
        holds(&observer, &[(201, 1, 3, "юг"), (203, 6, 5, "север")]);
        assert_eq!(value(&observer, 90), Some(900));
        assert_eq!(value(&observer, 91), None);
    }
}
