//! После UPDATE остатка вызов уже держит две блокировки. Проверяем, что
//! отказ DELETE откатывает именно вызов, не транзакцию в целом.
use super::*;

mod sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/common/release_sql.rs"
    ));
}

const STOCK: &str = "update altora.stock_balance set held=6 where id=1";
const NEED: &str = "update altora.stock_hold set need=4 where request_id=201";
type Hold = (i64, i64, i64, &'static str);
const FIRST: Hold = (201, 1, 3, "юг");
const SECOND: Hold = (202, 1, 2, "юг");
const THIRD: Hold = (203, 1, 1, "юг");

fn stock(database: Database) -> (Session, Session, Session, Owner) {
    let db = Instance::new(database).unwrap();
    let [mut a, mut b, mut observer] = std::array::from_fn(|_| db.open_session().unwrap());
    for ddl in [
        CREATE,
        "create table altora.stock_balance(id number primary key, qty number,
                                           held number, zone varchar2(16))",
        "create table altora.stock_hold(request_id number primary key, stock_id number not null,
                                        need number not null, zone varchar2(16) not null)",
    ] {
        observer.execute_ddl(ddl).unwrap();
    }
    observer
        .execute_insert("insert into altora.stock_balance values (1,7,0,'юг')", &[])
        .unwrap();
    let spec = format!(
        "create package altora.reserve_api as {}; {};
         procedure set_miss(n in number); procedure read_calls(n out number); end;",
        sql::PLACE_HEADER,
        sql::RELEASE_HEADER
    );
    let body = sql::BODY
        .replace("@place@", sql::PLACE_HEADER)
        .replace("@release@", sql::RELEASE_HEADER)
        .replace("@helper@", "")
        .replace("@delete@", sql::DELETE);
    for sql in [spec, body] {
        let result = observer.execute_package_ddl_status(&sql).unwrap();
        assert_eq!(result.status, Valid, "{:?}", result.diagnostic);
    }
    for session in [&mut a, &mut b] {
        session.enable_transactions();
        session.enable_package_update();
        session.enable_package_insert();
        session.enable_package_delete();
    }
    let (place, _) = a.prepare_with_output(CALL).unwrap();
    immediate(&mut a, place, [201, 1, 3], reserved(4));
    immediate(&mut a, place, [202, 1, 2], reserved(2));
    a.commit().unwrap();
    check(&observer, 5, &[FIRST, SECOND]);
    write(&mut b, "insert into t values (90,900)");
    b.savepoint("keep").unwrap();
    write(&mut b, "insert into t values (91,910)");
    let previous = owner(&observer, &key(&observer, "t", 90)).unwrap();
    earlier_work(&b, &observer, previous);
    (a, b, observer, previous)
}

#[track_caller]
fn check(s: &Session, held: i64, expected: &[Hold]) {
    balance(s, 1, Some((7, held, "юг")));
    holds(s, expected);
}

fn target(s: &Session, name: &str, id: i64) -> Resource {
    let table = s.table(name).unwrap();
    Resource::Row(s.row_by_key(&table, &Number(id)).unwrap().unwrap().0)
}

#[track_caller]
fn locked(s: &Session, name: &str, id: i64, expected: Option<Owner>) {
    let resource = target(s, name, id);
    assert_eq!(owner(s, &resource), expected);
    assert_eq!(owner(s, &key(s, name, id)), expected);
}

fn release_inputs() -> [OutputBind; 5] {
    [In(Number(201)), In(Number(1)), Out(8), Out(8), Out(16)]
}

fn removed(free: i64) -> Result<Vec<Value>, Error> {
    Ok(vec![Number(1), Number(free), Text("снято".into())])
}

#[track_caller]
fn release(s: &mut Session, plan: StatementId, expected: Result<Vec<Value>, Error>) {
    assert_eq!(
        s.execute_output_prepared_with(
            plan,
            &release_inputs(),
            &Execution::new(&|p| p == Checkpoint::Wait, &|| false)
        ),
        expected
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Race {
    BothCommit,
    FirstRollsBack,
    PlaceFirst,
    ReleaseFirst,
}

#[test]
fn second_release_must_recheck_the_balance_then_observe_the_missing_request() {
    balance_race(Race::BothCommit);
}

#[test]
fn rolling_back_first_release_allows_the_second_to_finish() {
    balance_race(Race::FirstRollsBack);
}

#[test]
fn place_and_release_require_explicit_retry_in_both_orders() {
    balance_race(Race::PlaceFirst);
    balance_race(Race::ReleaseFirst);
}

fn balance_race(race: Race) {
    use Race::*;
    for database in [Database::new(), Database::new_typed()] {
        let (mut a, b, observer, previous) = stock(database.unwrap());
        let place = [203, 1, 1];
        if race == PlaceFirst {
            let (plan, _) = a.prepare_with_output(CALL).unwrap();
            immediate(&mut a, plan, place, reserved(1));
            check(&a, 6, &[FIRST, SECOND, THIRD]);
        } else {
            let (plan, _) = a.prepare_with_output(sql::RELEASE).unwrap();
            release(&mut a, plan, removed(5));
            check(&a, 2, &[SECOND]);
        }
        let target = row(&observer, 1);
        let holder = owner(&observer, &target).unwrap();
        assert_eq!(holder.0, a.id());
        let waiting = if race == ReleaseFirst {
            Waiting::start(b, place)
        } else {
            Waiting::start_call(b, sql::RELEASE, release_inputs())
        };
        counts(&observer, if race == PlaceFirst { 5 } else { 6 }, 1);
        edge(&observer, previous.0, Some(previous.1), &target, holder);
        check(&observer, 5, &[FIRST, SECOND]);
        let expected = if race == FirstRollsBack {
            a.rollback().unwrap();
            removed(5)
        } else {
            a.commit().unwrap();
            unchanged("повтор")
        };
        let (mut b, plan) = waiting.finish(expected);
        earlier_work(&b, &observer, previous);
        if race != FirstRollsBack {
            counts(&observer, 2, 0);
        }
        match race {
            FirstRollsBack => check(&observer, 5, &[FIRST, SECOND]),
            BothCommit => {
                check(&b, 2, &[SECOND]);
                release(&mut b, plan, unchanged("нет"));
                counts(&observer, 2, 0);
            }
            PlaceFirst => {
                check(&b, 6, &[FIRST, SECOND, THIRD]);
                release(&mut b, plan, removed(4));
                check(&observer, 6, &[FIRST, SECOND, THIRD]);
            }
            ReleaseFirst => {
                check(&b, 2, &[SECOND]);
                immediate(&mut b, plan, place, reserved(4));
                check(&observer, 2, &[SECOND]);
            }
        }
        let (held, rows): (_, &[_]) = match race {
            BothCommit | FirstRollsBack => (2, &[SECOND]),
            PlaceFirst | ReleaseFirst => (3, &[SECOND, THIRD]),
        };
        check(&b, held, rows);
        b.commit().unwrap();
        counts(&observer, 0, 0);
        check(&observer, held, rows);
        assert_eq!(value(&observer, 90), Some(900));
        assert_eq!(value(&observer, 91), Some(910));
    }
}

// До решения A проверяем не только факт Wait, но ресурс DELETE и уже
// полученные B права на остаток. Наблюдатель видит старую пару строк.
fn wait_delete(b: Session, observer: &Session, holder: Owner, previous: Owner) -> Waiting {
    let waiting = Waiting::start_call(b, sql::RELEASE, release_inputs());
    counts(observer, 6, 1);
    edge(
        observer,
        previous.0,
        Some(previous.1),
        &target(observer, HOLD, 201),
        holder,
    );
    locked(observer, HOLD, 201, Some(holder));
    locked(observer, BALANCE, 1, Some(previous));
    check(observer, 5, &[FIRST, SECOND]);
    waiting
}

#[test]
fn delete_rechecks_each_guard_and_restores_balance_on_miss() {
    for (sql, changed) in [
        (NEED, Some((201, 1, 4, "юг"))),
        (
            "update altora.stock_hold set stock_id=2 where request_id=201",
            Some((201, 2, 3, "юг")),
        ),
        (
            "update altora.stock_hold set zone='запад' where request_id=201",
            Some((201, 1, 3, "запад")),
        ),
        ("delete from altora.stock_hold where request_id=201", None),
    ] {
        for commit in [true, false] {
            let mut modified = vec![SECOND];
            modified.extend(changed);
            for database in [Database::new(), Database::new_typed()] {
                let (mut a, b, observer, previous) = stock(database.unwrap());
                write(&mut a, sql);
                check(&a, 5, &modified);
                let holder = owner(&observer, &target(&observer, HOLD, 201)).unwrap();
                assert_eq!(holder.0, a.id());
                let waiting = wait_delete(b, &observer, holder, previous);
                if commit {
                    a.commit().unwrap();
                    let (mut b, _) = waiting.finish(Err(Error("NO_DATA_FOUND")));
                    counts(&observer, 2, 0);
                    locked(&observer, BALANCE, 1, None);
                    check(&b, 5, &modified);
                    earlier_work(&b, &observer, previous);
                    restore_point(&mut b, &observer, previous);
                    b.commit().unwrap();
                    check(&observer, 5, &modified);
                } else {
                    a.rollback().unwrap();
                    let (mut b, _) = waiting.finish(removed(5));
                    counts(&observer, 6, 0);
                    earlier_work(&b, &observer, previous);
                    check(&b, 2, &[SECOND]);
                    check(&observer, 5, &[FIRST, SECOND]);
                    b.commit().unwrap();
                    check(&observer, 2, &[SECOND]);
                }
                counts(&observer, 0, 0);
            }
        }
    }
}

#[test]
fn cancelled_delete_frees_the_balance_before_the_hold_changes() {
    for database in [Database::new(), Database::new_typed()] {
        let (mut a, b, observer, previous) = stock(database.unwrap());
        write(&mut a, NEED);
        let holder = owner(&observer, &target(&observer, HOLD, 201)).unwrap();
        assert_eq!(holder.0, a.id());
        let waiting = wait_delete(b, &observer, holder, previous);
        waiting.cancel();
        let (mut b, plan) = waiting.finish(Err(Error("CANCELLED")));
        counts(&observer, 4, 0);
        locked(&observer, BALANCE, 1, None);
        locked(&observer, HOLD, 201, Some(holder));
        earlier_work(&b, &observer, previous);
        check(&b, 5, &[FIRST, SECOND]);
        check(&a, 5, &[(201, 1, 4, "юг"), SECOND]);
        restore_point(&mut b, &observer, previous);
        write(&mut a, STOCK);
        a.rollback().unwrap();
        release(&mut b, plan, removed(5));
        b.commit().unwrap();
        counts(&observer, 0, 0);
        check(&observer, 2, &[SECOND]);
    }
}

#[test]
fn balance_writer_closes_cycle_and_must_release_its_earlier_hold() {
    for database in [Database::new(), Database::new_typed()] {
        let (mut a, b, observer, previous) = stock(database.unwrap());
        write(&mut a, NEED);
        let holder = owner(&observer, &target(&observer, HOLD, 201)).unwrap();
        assert_eq!(holder.0, a.id());
        let waiting = wait_delete(b, &observer, holder, previous);
        assert_eq!(run(&mut a, STOCK), Err(Error("DEADLOCK")));
        counts(&observer, 6, 1);
        edge(
            &observer,
            previous.0,
            Some(previous.1),
            &target(&observer, HOLD, 201),
            holder,
        );
        locked(&observer, BALANCE, 1, Some(previous));
        locked(&observer, HOLD, 201, Some(holder));
        check(&a, 5, &[(201, 1, 4, "юг"), SECOND]);
        a.rollback().unwrap();
        let (mut b, _) = waiting.finish(removed(5));
        counts(&observer, 6, 0);
        earlier_work(&b, &observer, previous);
        check(&b, 2, &[SECOND]);
        check(&observer, 5, &[FIRST, SECOND]);
        b.commit().unwrap();
        counts(&observer, 0, 0);
        check(&observer, 2, &[SECOND]);
    }
}

#[test]
fn delete_closes_cycle_and_call_rollback_wakes_the_balance_writer() {
    for database in [Database::new(), Database::new_typed()] {
        let (mut a, mut b, observer, previous) = stock(database.unwrap());
        write(&mut a, NEED);
        let holder = owner(&observer, &target(&observer, HOLD, 201)).unwrap();
        assert_eq!(holder.0, a.id());
        let (plan, _) = b.prepare_with_output(sql::RELEASE).unwrap();
        let writer = Cell::new(Some(a));
        let pending = Cell::new(None);
        let applied = Cell::new(false);
        let stop = |point| {
            match point {
                // Apply под блокировкой каталога. Только помечаем изменение.
                Checkpoint::Apply => applied.set(true),
                // На следующем шаге PL/SQL каталог уже свободен, а B ещё
                // не начала DELETE. Дождаться настоящего ребра A -> B.
                Checkpoint::Output if applied.replace(false) => {
                    let Some(a) = writer.take() else {
                        panic!("повтор DML после цикла")
                    };
                    counts(&observer, 6, 0);
                    locked(&observer, BALANCE, 1, Some(previous));
                    locked(&observer, HOLD, 201, Some(holder));
                    pending.set(Some(Pending::start(a, STOCK)));
                    counts(&observer, 6, 1);
                    edge(
                        &observer,
                        holder.0,
                        Some(holder.1),
                        &row(&observer, 1),
                        previous,
                    );
                }
                Checkpoint::Wait => return true,
                _ => {}
            }
            false
        };
        let result = b.execute_output_prepared_with(
            plan,
            &release_inputs(),
            &Execution::new(&stop, &|| false),
        );
        assert_eq!(result, Err(Error("DEADLOCK")));
        assert!(writer.take().is_none());
        // До ROLLBACK TO, COMMIT или ROLLBACK в B. Запись A обязана
        // завершиться за счёт автоматического отката самого вызова.
        let mut a = pending.take().unwrap().finish(Ok(Outcome::Affected(1)));
        counts(&observer, 6, 0);
        locked(&observer, BALANCE, 1, Some(holder));
        locked(&observer, HOLD, 201, Some(holder));
        check(&a, 6, &[(201, 1, 4, "юг"), SECOND]);
        earlier_work(&b, &observer, previous);
        check(&b, 5, &[FIRST, SECOND]);
        restore_point(&mut b, &observer, previous);
        a.rollback().unwrap();
        b.commit().unwrap();
        counts(&observer, 0, 0);
        check(&observer, 5, &[FIRST, SECOND]);
        assert_eq!(value(&observer, 90), Some(900));
        assert_eq!(value(&observer, 91), None);
    }
}
