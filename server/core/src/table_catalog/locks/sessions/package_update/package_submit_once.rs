//! Конкуренты входят в INSERT по пути новой заявки. До решения A проверяем
//! точное ребро B → A, после пробуждения — содержимое строки и все блокировки.
use super::*;

mod sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/common/submit_sql.rs"
    ));
}

const REQUEST: &str = "altora.pick_request";
const WINNER: [i64; 2] = [1, 5];

fn params([id, need]: [i64; 2]) -> [OutputBind; 4] {
    [In(Number(101)), In(Number(id)), In(Number(need)), Out(16)]
}

fn status(text: &str) -> Result<Vec<Value>, Error> {
    Ok(vec![Text(text.into())])
}

#[track_caller]
fn submit(
    s: &mut Session,
    plan: StatementId,
    input: [i64; 2],
    expected: Result<Vec<Value>, Error>,
) {
    assert_eq!(
        s.execute_output_prepared_with(
            plan,
            &params(input),
            &Execution::new(&|p| p == Checkpoint::Wait, &|| false)
        ),
        expected
    );
}

#[track_caller]
fn visible(s: &Session, expected: Option<[i64; 2]>) {
    let table = s.table(REQUEST).unwrap();
    let actual = s
        .row_by_key(&table, &Number(101))
        .unwrap()
        .map(|(_, values)| values);
    assert_eq!(
        s.row_snapshot(&table).unwrap().scan().len(),
        usize::from(expected.is_some())
    );
    assert_eq!(
        actual,
        expected.map(|[id, need]| {
            let zone = if id == 1 { "юг" } else { "север" };
            vec![Number(101), Number(id), Number(need), Text(zone.into())]
        })
    );
}

struct Race {
    a: Session,
    b: Session,
    observer: Session,
    holder: Owner,
    previous: Owner,
}

fn races(test: impl Fn(Race)) {
    for local in [false, true] {
        for database in [Database::new(), Database::new_typed()] {
            let db = Instance::new(database.unwrap()).unwrap();
            let [mut a, mut b, mut observer] = std::array::from_fn(|_| db.open_session().unwrap());
            for sql in [CREATE, sql::STOCK, sql::QUEUE] {
                observer.execute_ddl(sql).unwrap();
            }
            for sql in sql::SEED {
                observer.execute_insert(sql, &[]).unwrap();
            }
            let (spec, body) = sql::package(local);
            for ddl in [spec, body] {
                let result = observer.execute_package_ddl_status(&ddl).unwrap();
                assert_eq!(result.status, Valid, "{:?}", result.diagnostic);
            }
            for s in [&mut a, &mut b, &mut observer] {
                s.enable_transactions();
                s.enable_package_insert();
            }
            write(&mut b, "insert into t values (90,900)");
            b.savepoint("keep").unwrap();
            write(&mut b, "insert into t values (91,910)");
            let previous = owner(&observer, &key(&observer, "t", 90)).unwrap();
            earlier_work(&b, &observer, previous);
            let (plan, _) = a.prepare_with_output(sql::ONCE).unwrap();
            submit(&mut a, plan, WINNER, status("очередь"));
            visible(&a, Some(WINNER));
            visible(&b, None);
            let holder = owner(&observer, &key(&observer, REQUEST, 101)).unwrap();
            assert_eq!(holder.0, a.id());
            counts(&observer, 3, 0);
            test(Race {
                a,
                b,
                observer,
                holder,
                previous,
            });
        }
    }
}

fn waiting_on_winner(observer: &Session, holder: Owner, previous: Owner) {
    let target = key(observer, REQUEST, 101);
    edge(observer, previous.0, Some(previous.1), &target, holder);
    counts(observer, 3, 1);
    visible(observer, None);
}

#[test]
fn committed_submit_once_rechecks_both_fields_and_the_old_submit_still_fails() {
    for input in [WINNER, [1, 4], [2, 5]] {
        races(
            |Race {
                 mut a,
                 b,
                 observer,
                 holder,
                 previous,
             }| {
                let waiting = Waiting::start_call(b, sql::ONCE, params(input));
                waiting_on_winner(&observer, holder, previous);
                a.commit().unwrap();
                let expected = if input == WINNER {
                    status("повтор")
                } else {
                    Err(Error("DUPLICATE_KEY"))
                };
                let (mut b, plan) = waiting.finish(expected);
                earlier_work(&b, &observer, previous);
                counts(&observer, 2, 0);
                visible(&b, Some(WINNER));
                visible(&observer, Some(WINNER));
                let (legacy, _) = b.prepare_with_output(sql::SUBMIT).unwrap();
                submit(&mut b, legacy, WINNER, Err(Error("DUPLICATE_KEY")));
                submit(&mut b, plan, WINNER, status("повтор"));
                restore_point(&mut b, &observer, previous);
                b.commit().unwrap();
                visible(&observer, Some(WINNER));
                assert_eq!(value(&observer, 90), Some(900));
                assert_eq!(value(&observer, 91), None);
                counts(&observer, 0, 0);
            },
        );
    }
}

#[test]
fn rolled_back_submit_once_allows_waiter_to_insert_its_own_item_quantity_and_zone() {
    races(
        |Race {
             mut a,
             b,
             observer,
             holder,
             previous,
         }| {
            let mine = [2, 4];
            let waiting = Waiting::start_call(b, sql::ONCE, params(mine));
            waiting_on_winner(&observer, holder, previous);
            a.rollback().unwrap();
            let (mut b, plan) = waiting.finish(status("очередь"));
            counts(&observer, 3, 0);
            earlier_work(&b, &observer, previous);
            assert_eq!(
                owner(&observer, &key(&observer, REQUEST, 101)),
                Some(previous)
            );
            visible(&b, Some(mine));
            visible(&observer, None);
            submit(&mut b, plan, mine, status("повтор"));
            b.commit().unwrap();
            visible(&observer, Some(mine));
            assert_eq!(value(&observer, 90), Some(900));
            assert_eq!(value(&observer, 91), Some(910));
            counts(&observer, 0, 0);
        },
    );
}

#[test]
fn cancelling_submit_once_preserves_previous_keys_before_the_holder_decides() {
    races(
        |Race {
             mut a,
             b,
             observer,
             holder,
             previous,
         }| {
            let waiting = Waiting::start_call(b, sql::ONCE, params(WINNER));
            waiting_on_winner(&observer, holder, previous);
            waiting.cancel();
            let (mut b, plan) = waiting.finish(Err(Error("CANCELLED")));
            counts(&observer, 3, 0);
            earlier_work(&b, &observer, previous);
            assert_eq!(
                owner(&observer, &key(&observer, REQUEST, 101)),
                Some(holder)
            );
            visible(&a, Some(WINNER));
            visible(&b, None);
            restore_point(&mut b, &observer, previous);
            counts(&observer, 2, 0);
            a.rollback().unwrap();
            submit(&mut b, plan, WINNER, status("очередь"));
            b.commit().unwrap();
            visible(&observer, Some(WINNER));
            assert_eq!(value(&observer, 90), Some(900));
            assert_eq!(value(&observer, 91), None);
            counts(&observer, 0, 0);
        },
    );
}

#[test]
fn deletion_before_the_handler_reread_reraises_the_original_duplicate() {
    races(
        |Race {
             mut a,
             mut b,
             mut observer,
             holder,
             previous,
         }| {
            let (plan, _) = b.prepare_with_output(sql::ONCE).unwrap();
            let (registered, wait) = mpsc::channel();
            let (paused, handler) = mpsc::channel();
            let (resume, deleted) = mpsc::channel();
            let (send, result) = mpsc::channel();
            let worker = thread::spawn(move || {
                let seen = Cell::new(false);
                let retry = Cell::new(false);
                let applied = Cell::new(false);
                let handler_steps = Cell::new(0);
                let deadline = Instant::now() + LIMIT;
                let stop = |point| {
                    match point {
                        Checkpoint::Wait => {
                            if !seen.replace(true) {
                                registered.send(()).unwrap();
                            }
                            return Instant::now() >= deadline;
                        }
                        // Change после получения писателя, Apply под замком каталога.
                        // Никаких ожиданий на этих двух границах.
                        Checkpoint::Change if seen.get() => retry.set(true),
                        Checkpoint::Apply => applied.set(true),
                        // Оба исполнителя вызывают begin_step перед вложенным BEGIN
                        // обработчика. INSERT уже вернул ошибку и отпустил каталог,
                        // но SELECT этого блока ещё не открыл снимок.
                        Checkpoint::Output if seen.get() => {
                            handler_steps.set(handler_steps.get() + 1);
                            if handler_steps.get() == 1 {
                                paused.send((retry.get(), applied.get())).unwrap();
                                deleted.recv_timeout(LIMIT).unwrap();
                            }
                        }
                        _ => {}
                    }
                    false
                };
                let out = b.execute_output_prepared_with(
                    plan,
                    &params(WINNER),
                    &Execution::new(&stop, &|| false),
                );
                send.send((b, out, handler_steps.get(), applied.get()))
                    .unwrap();
            });
            wait.recv_timeout(LIMIT).unwrap();
            waiting_on_winner(&observer, holder, previous);
            a.commit().unwrap();
            assert_eq!(handler.recv_timeout(LIMIT).unwrap(), (true, false));
            counts(&observer, 2, 0);
            visible(&observer, Some(WINNER));
            // Третье соединение совершает настоящий DELETE, пока B в WHEN.
            write(
                &mut observer,
                "delete from altora.pick_request where request_id=101",
            );
            visible(&observer, None);
            visible(&a, Some(WINNER));
            observer.commit().unwrap();
            visible(&a, None);
            counts(&observer, 2, 0);
            resume.send(()).unwrap();
            let (mut b, out, steps, applied) = result.recv_timeout(LIMIT).unwrap();
            worker.join().unwrap();
            assert_eq!(out, Err(Error("DUPLICATE_KEY")));
            // BEGIN, SELECT, присваивание v_missing, IF и повторный RAISE.
            // Отказ прямо из INSERT без входа в обработчик не подходит.
            assert!(steps >= 5);
            assert!(!applied);
            earlier_work(&b, &observer, previous);
            counts(&observer, 2, 0);
            visible(&b, None);
            visible(&observer, None);
            restore_point(&mut b, &observer, previous);
            submit(&mut b, plan, WINNER, status("очередь"));
            visible(&b, Some(WINNER));
            assert_eq!(
                owner(&observer, &key(&observer, REQUEST, 101)),
                Some(previous)
            );
            visible(&observer, None);
            b.commit().unwrap();
            visible(&observer, Some(WINNER));
            counts(&observer, 0, 0);
        },
    );
}
