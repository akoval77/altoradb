//! Одна существующая строка задаёт границу повтора. Сервер не повторяет DML за клиента.
#[path = "common/submit_sql.rs"]
pub mod submit_sql;

use altora_core::{
    Checkpoint, Database, Execution, Instance, Outcome,
    OutputBind::{self, In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Null, Number, Text},
};
use std::cell::Cell;
use submit_sql::{package, ONCE, QUEUE, SEED, STOCK, SUBMIT};

fn cases(test: impl Fn(Database, bool)) {
    for local in [false, true] {
        for db in [Database::new(), Database::new_typed()] {
            test(db.unwrap(), local);
        }
    }
}

#[track_caller]
fn install(s: &mut Session, source: &str) {
    let result = s.execute_package_ddl_status(source).unwrap();
    assert_eq!(
        result.status,
        PackageStatus::Valid,
        "{:?}",
        result.diagnostic
    );
}

fn sessions(database: Database, local: bool) -> (Session, Session) {
    let db = Instance::new(database).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(STOCK).unwrap();
    a.execute_ddl(QUEUE).unwrap();
    for sql in SEED {
        a.execute_insert(sql, &[]).unwrap();
    }
    let (spec, body) = package(local);
    install(&mut a, &spec);
    install(&mut a, &body);
    for s in [&mut a, &mut b] {
        s.enable_transactions();
        s.enable_package_insert();
    }
    (a, b)
}

#[track_caller]
fn requests(s: &Session, ids: &[i64]) {
    let t = s.table("altora.pick_request").unwrap();
    assert_eq!(s.row_snapshot(&t).unwrap().scan().len(), ids.len());
    for &id in ids {
        assert_eq!(
            s.row_by_key(&t, &Number(id)).unwrap().unwrap().1,
            [Number(id), Number(1), Number(5), Text("юг".into())]
        );
    }
}

fn stock(s: &Session) -> Vec<Vec<Value>> {
    let table = s.table("altora.stock").unwrap();
    let view = s.row_snapshot(&table).unwrap();
    view.scan().map(|row| row.to_vec()).collect()
}

fn args([req, id, need]: [i64; 3]) -> [OutputBind; 4] {
    [In(Number(req)), In(Number(id)), In(Number(need)), Out(16)]
}

#[track_caller]
fn call(s: &mut Session, p: &OutputPlan, input: [i64; 3], status: &str) {
    assert_eq!(
        s.execute_output(p, &args(input)).unwrap(),
        [Text(status.into())],
        "{input:?}"
    );
}

const FIRST: [i64; 3] = [101, 1, 5];

#[track_caller]
fn repeat_and_conflict(s: &mut Session, plan: &OutputPlan) {
    call(s, plan, FIRST, "повтор");
    for conflict in [[101, 1, 4], [101, 2, 5], [101, 99, 5], [101, 1, 8]] {
        assert_eq!(
            s.execute_output(plan, &args(conflict)).unwrap_err().code(),
            "DUPLICATE_KEY",
            "{conflict:?}"
        );
        requests(s, &[101]);
        call(s, plan, FIRST, "повтор");
    }
}

#[test]
fn submit_once_preserves_the_first_zone_and_rejects_changed_inputs_without_rechecking_stock() {
    cases(|db, local| {
        let (mut a, mut b) = sessions(db, local);
        let original = stock(&a);
        let plan = a.prepare_output(ONCE).unwrap();
        let old = a.prepare_output(SUBMIT).unwrap();
        let other = b.prepare_output(ONCE).unwrap();
        call(&mut a, &plan, FIRST, "очередь");
        a.savepoint("keep").unwrap();
        repeat_and_conflict(&mut a, &plan);
        assert_eq!(
            a.execute_output(&old, &args(FIRST)).unwrap_err().code(),
            "DUPLICATE_KEY"
        );
        call(&mut a, &plan, [102, 1, 5], "очередь");
        requests(&a, &[101, 102]);
        requests(&b, &[]);
        a.rollback_to("keep").unwrap();
        requests(&a, &[101]);
        assert_eq!(stock(&a), original);
        a.commit().unwrap();
        requests(&b, &[101]);
        assert_eq!(stock(&b), original);
        repeat_and_conflict(&mut b, &other);
        assert!(!b.has_pending_writes().unwrap());
        assert_eq!(
            a.execute_output(&old, &args(FIRST)).unwrap_err().code(),
            "DUPLICATE_KEY"
        );

        // У новой заявки зона уже другая. Первая сохраняет исходную зону.
        let move_stock = a
            .prepare_dml("update altora.stock set zone='запад' where id=1")
            .unwrap();
        assert_eq!(a.execute_dml(&move_stock, &[]).unwrap(), 1);
        a.commit().unwrap();
        repeat_and_conflict(&mut b, &other);
        call(&mut b, &other, [102, 1, 5], "очередь");
        let table = b.table("altora.pick_request").unwrap();
        assert_eq!(
            b.row_by_key(&table, &Number(102)).unwrap().unwrap().1,
            [Number(102), Number(1), Number(5), Text("запад".into())]
        );
        b.rollback().unwrap();
        requests(&b, &[101]);

        // Ни исчерпание остатка, ни отсутствие складской строки не отменяют заявку.
        for (change, fresh) in [
            ("update altora.stock set held=7 where id=1", "мало"),
            ("delete from altora.stock where id=1", "пропуск"),
        ] {
            let change = a.prepare_dml(change).unwrap();
            assert_eq!(a.execute_dml(&change, &[]).unwrap(), 1);
            a.commit().unwrap();
            let before = stock(&b);
            repeat_and_conflict(&mut b, &other);
            call(&mut b, &other, [102, 1, 5], fresh);
            requests(&b, &[101]);
            assert_eq!(stock(&b), before);
            assert!(!b.has_pending_writes().unwrap());
        }
        requests(&a, &[101]);
    });
}

#[test]
fn submit_once_validates_all_inputs_before_lookup_and_keeps_new_request_statuses() {
    cases(|db, local| {
        let (mut a, b) = sessions(db, local);
        for row in [
            "3,null,0,'юг'",
            "4,7,0,null",
            "6,2,0,'юг'",
            "6,3,0,'север'",
            "7,2,null,'юг'",
            "8,-1,0,'юг'",
            "9,2,-1,'юг'",
            "10,2,3,'юг'",
        ] {
            a.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
                .unwrap();
        }
        let plan = a.prepare_output(ONCE).unwrap();
        call(&mut a, &plan, FIRST, "очередь");
        a.commit().unwrap();
        let original = stock(&b);
        for invalid in [Null, Number(0), Number(-1), Number(i64::MIN)] {
            for slot in 0..3 {
                let mut input = args(if slot == 0 { [101, 6, 1] } else { FIRST });
                input[slot] = In(invalid.clone());
                assert_eq!(
                    a.execute_output(&plan, &input).unwrap(),
                    [Text("ввод".into())]
                );
            }
        }
        for (id, need, expected) in [
            (1, 6, "мало"),
            (3, 1, "сверка"),
            (4, 1, "без зоны"),
            (4, 8, "мало"),
            (5, 1, "пропуск"),
            (6, 1, "дубль"),
            (7, 1, "сверка"),
            (8, 1, "сверка"),
            (9, 1, "сверка"),
            (10, 1, "сверка"),
        ] {
            call(&mut a, &plan, [102, id, need], expected);
            requests(&a, &[101]);
        }
        assert!(!a.has_pending_writes().unwrap());
        // Прежний submit по-прежнему создаёт строку, новый путь её распознаёт.
        let old = a.prepare_output(SUBMIT).unwrap();
        call(&mut a, &old, [102, 2, 8], "очередь");
        call(&mut a, &plan, [102, 2, 8], "повтор");
        let table = a.table("altora.pick_request").unwrap();
        assert_eq!(
            a.row_by_key(&table, &Number(102)).unwrap().unwrap().1,
            [Number(102), Number(2), Number(8), Text("север".into())]
        );
        requests(&b, &[101]);
        assert_eq!(stock(&a), original);
        a.rollback().unwrap();
        requests(&a, &[101]);
    });
}

const PAIR: &str = "begin\r\n/*ёж*/ altora.pair_api.try_pair(:mode_n,:n,:status); end;";
const FIRST_WRITE: &str = "insert into altora.pick_request values (109,1,5,'юг')";
const OLD: &str = "insert into altora.pick_request values (90,1,5,'юг')";
const RECENT: &str = "insert into altora.pick_request values (91,1,5,'юг')";

fn pair_plan(a: &mut Session, local: bool) -> OutputPlan {
    let header = "procedure try_pair(p_fail in number, n out number, status out varchar2(16))";
    let inspect = "procedure read_calls(n out number)";
    let spec = format!("create package altora.pair_api as {header}; {inspect}; end;");
    let steps = format!(
        "{FIRST_WRITE};
         dbms_output.put_line('first');
         insert into altora.pick_request values (101,2,1,'север');"
    );
    let (helper, invoke) = if local {
        (
            format!("procedure write_pair is begin {steps} end write_pair;"),
            "write_pair();".to_owned(),
        )
    } else {
        (String::new(), steps)
    };
    let body = format!(
        "create package body altora.pair_api as
           calls number := 0;
           {header} as {helper}
           begin
             calls := calls + 1; n := calls;
             begin
               {invoke}
               status := 'ошибка';
             exception when dup_val_on_index then
               dbms_output.put_line('caught');
               status := 'повтор';
               if p_fail = 1 then raise; end if;
             end;
           end try_pair;
           {inspect} as begin n := calls; end read_calls;
         end pair_api;"
    );
    install(a, &spec);
    install(a, &body);
    a.prepare_output(PAIR).unwrap()
}

fn calls(s: &mut Session, count: i64) {
    let plan = s
        .prepare_output("begin altora.pair_api.read_calls(:n); end;")
        .unwrap();
    assert_eq!(s.execute_output(&plan, &[Out(8)]).unwrap(), [Number(count)]);
}

fn lines(s: &mut Session, expected: &[&str]) {
    assert_eq!(s.dbms_output().get_lines(100), expected);
    assert_eq!(s.dbms_output().get_line(), (None, 1));
}

// Вместо ожидания тайм-аута конкурента отменяем только реальную попытку ждать.
#[track_caller]
fn probe(b: &mut Session, sql: &str, blocked: bool) {
    let (stmt, _) = b.prepare_statement(sql).unwrap();
    let result = b.execute_prepared_with(
        stmt,
        &[],
        &Execution::new(&|point| point == Checkpoint::Wait, &|| false),
    );
    assert!(b.release_stmt(stmt));
    if blocked {
        assert_eq!(result.unwrap_err().code(), "CANCELLED", "{sql}");
    } else {
        assert_eq!(result.unwrap(), Outcome::Affected(1), "{sql}");
    }
}

fn locks(b: &mut Session, has_109: bool) {
    requests(b, &[101]);
    probe(b, OLD, true);
    probe(b, RECENT, true);
    probe(b, FIRST_WRITE, has_109);
    // Сбой второй вставки не должен захватить ключ 101.
    probe(
        b,
        "update altora.pick_request set need=4 where request_id=101",
        false,
    );
    b.rollback().unwrap();
    requests(b, &[101]);
}

fn full_points(s: &mut Session) {
    assert_eq!(s.savepoint("extra").unwrap_err().code(), "SAVEPOINT_LIMIT");
}

fn start_pair(db: Database, local: bool) -> (Session, Session, OutputPlan) {
    let (mut a, b) = sessions(db, local);
    let p = pair_plan(&mut a, local);
    let once = a.prepare_output(ONCE).unwrap();
    call(&mut a, &once, FIRST, "очередь");
    a.commit().unwrap();
    a.dbms_output().enable();
    a.execute_insert(OLD, &[]).unwrap();
    for i in 0..256 {
        a.savepoint(&format!("pt{i}")).unwrap();
    }
    full_points(&mut a);
    a.execute_insert(RECENT, &[]).unwrap();
    (a, b, p)
}

fn handled(a: &mut Session, p: &OutputPlan, count: i64) {
    assert_eq!(
        a.execute_output(p, &[In(Number(0)), Out(8), Out(16)])
            .unwrap(),
        [Number(count), Text("повтор".into())]
    );
    requests(a, &[90, 91, 101, 109]);
}

#[test]
fn handled_duplicate_retains_the_first_insert_in_the_same_block_and_only_its_lock() {
    cases(|db, local| {
        let (mut a, mut b, p) = start_pair(db, local);
        handled(&mut a, &p, 1);
        locks(&mut b, true);
        full_points(&mut a);
        a.rollback_to("pt255").unwrap();
        requests(&a, &[90, 101]);
        // Пользовательский откат не отменяет опубликованные переменные и строки.
        calls(&mut a, 1);
        calls(&mut b, 0);
        lines(&mut a, &["first", "caught"]);
        probe(&mut b, OLD, true);
        probe(&mut b, RECENT, false);
        probe(&mut b, FIRST_WRITE, false);
        b.rollback().unwrap();
        a.execute_insert(RECENT, &[]).unwrap();
        handled(&mut a, &p, 2);
        a.commit().unwrap();
        requests(&b, &[90, 91, 101, 109]);
        lines(&mut a, &["first", "caught"]);
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    Reraise,
    SmallOut,
    Publish,
    FinalApply,
}

fn fail(a: &mut Session, p: &OutputPlan, failure: Failure) {
    use Failure::*;
    let capacity = if failure == SmallOut {
        "повтор".len() - 1
    } else {
        16
    };
    let args = [
        In(Number(i64::from(failure == Reraise))),
        Out(8),
        Out(capacity),
    ];
    let inserts = Cell::new(0);
    let publishing = Cell::new(false);
    let final_apply = Cell::new(false);
    let stop = |point| {
        match point {
            Checkpoint::Apply if publishing.get() => {
                final_apply.set(true);
                return failure == FinalApply;
            }
            Checkpoint::Apply => inserts.set(inserts.get() + 1),
            Checkpoint::Publish => {
                publishing.set(true);
                return failure == Publish;
            }
            _ => {}
        }
        false
    };
    let err = a
        .execute_output_with_diagnostics(p, &args, &Execution::new(&stop, &|| false))
        .unwrap_err();
    let (code, at) = match failure {
        Reraise => ("DUPLICATE_KEY", "altora"),
        SmallOut => ("OUT_CAPACITY", ":status"),
        Publish | FinalApply => ("CANCELLED", "altora"),
    };
    let prefix = PAIR.split_once(at).unwrap().0;
    let column = prefix.lines().last().unwrap().chars().count() + 1;
    assert_eq!((err.error.code(), err.line, err.column), (code, 2, column));
    // Из двух INSERT только 109 достигает Apply. Дубликат не получает Grant.
    assert_eq!(inserts.get(), 1, "{failure:?}");
    assert_eq!(publishing.get(), matches!(failure, Publish | FinalApply));
    assert_eq!(final_apply.get(), failure == FinalApply);
}

#[test]
fn duplicate_reraise_or_failed_publication_undoes_only_the_call_with_all_savepoints_busy() {
    cases(|db, local| {
        let (mut a, mut b, p) = start_pair(db, local);
        let mut count = 0;
        for failure in [
            Failure::Reraise,
            Failure::SmallOut,
            Failure::Publish,
            Failure::FinalApply,
        ] {
            a.dbms_output().put_line("old").unwrap();
            a.dbms_output().put("part").unwrap();
            fail(&mut a, &p, failure);
            // Ещё не выполняли ни клиентский откат, ни повтор вызова.
            requests(&a, &[90, 91, 101]);
            locks(&mut b, false);
            full_points(&mut a);
            calls(&mut a, count);
            a.dbms_output().put_line("ial").unwrap();
            lines(&mut a, &["old", "partial"]);
            count += 1;
            handled(&mut a, &p, count);
            locks(&mut b, true);
            lines(&mut a, &["first", "caught"]);
            a.rollback_to("pt255").unwrap();
            requests(&a, &[90, 101]);
            a.execute_insert(RECENT, &[]).unwrap();
        }
        a.rollback_to("pt0").unwrap();
        requests(&a, &[90, 101]);
        calls(&mut a, count);
        a.commit().unwrap();
        requests(&b, &[90, 101]);
    });
}
