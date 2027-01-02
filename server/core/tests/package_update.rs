//! Условное изменение остатка, SQL%ROWCOUNT и вставка резерва в одном вызове.
use altora_core::{
    Checkpoint, Database, Execution, Instance, Outcome,
    OutputBind::{self, In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Null, Number, Text},
};
use std::cell::Cell;

const BALANCE: &str = concat!(
    "create table altora.stock_balance(id number primary key, ",
    "qty number, held number, zone varchar2(16))"
);
const HOLD: &str = concat!(
    "create table altora.stock_hold(request_id number primary key, ",
    "stock_id number not null, need number not null, zone varchar2(16) not null)"
);
const HEADER: &str = concat!(
    "procedure place(p_request in number, p_id in number, p_need in number, ",
    "p_changed out number, p_free out number, p_status out varchar2(16))"
);
const CALL: &str =
    "begin\r\n/*ёж*/ altora.reserve_api.place(:req,:id,:need,:changed,:free,:status); end;";
const UPDATE: &str = "
    update altora.stock_balance set held = v_new
      where id = p_id and qty = v_qty and held = v_old and zone = v_zone;
    v_count := sql%rowcount;";
const BODY: &str = "
    create package body altora.reserve_api as
      calls number := 0;
      @header@ as
        v_bin altora.stock_balance%rowtype;
        v_qty number; v_old number; v_new number;
        v_zone altora.stock_hold.zone%type;
        v_count number;
        @helper@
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
            calls := calls + 1;
            dbms_output.put_line('place');
            @change@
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
      procedure read_calls(n out number) as begin n := calls; end;
    end reserve_api;";

fn each_case(check: impl Fn(Database, bool)) {
    for local in [false, true] {
        for db in [Database::new(), Database::new_typed()] {
            check(db.unwrap(), local);
        }
    }
}

#[track_caller]
fn install(s: &mut Session, sql: &str) {
    let result = s.execute_package_ddl_status(sql).unwrap();
    assert_eq!(
        result.status,
        PackageStatus::Valid,
        "{:?}",
        result.diagnostic
    );
}

fn enable(s: &mut Session) {
    s.enable_transactions();
    s.enable_package_update();
    s.enable_package_insert();
}

fn tables(database: Database) -> (Session, Session) {
    let db = Instance::new(database).unwrap();
    let mut a = db.open_session().unwrap();
    a.execute_ddl(BALANCE).unwrap();
    a.execute_ddl(HOLD).unwrap();
    for row in ["1,7,0,'юг'", "2,5,5,'юг'", "3,null,0,'юг'", "4,7,0,null"] {
        a.execute_insert(
            &format!("insert into altora.stock_balance values ({row})"),
            &[],
        )
        .unwrap();
    }
    (a, db.open_session().unwrap())
}

fn reserve_api(s: &mut Session, local: bool, change: &str) -> OutputPlan {
    install(
        s,
        &format!(
            "create package altora.reserve_api as {HEADER}; procedure read_calls(n out number); end;"
        ),
    );
    let mut source = BODY.replace("@header@", HEADER);
    if local {
        let helper = format!(
            "procedure adjust(p_id in number, v_qty in number, v_old in number,
              v_zone in varchar2(16), v_new in number, v_count out number) is
             begin {change} end adjust;"
        );
        source = source.replace("@helper@", &helper).replace(
            "@change@",
            "adjust(p_id, v_qty, v_old, v_zone, v_new, v_count);",
        );
    } else {
        source = source.replace("@helper@", "").replace("@change@", change);
    }
    install(s, &source);
    s.prepare_output(CALL).unwrap()
}

fn args(input: [Value; 3]) -> [OutputBind; 6] {
    let [req, id, need] = input;
    [In(req), In(id), In(need), Out(8), Out(8), Out(16)]
}

#[track_caller]
fn place(s: &mut Session, p: &OutputPlan, input: [i64; 3], free: Option<i64>, status: &str) {
    assert_eq!(
        s.execute_output(p, &args(input.map(Number))).unwrap(),
        [
            Number(i64::from(free.is_some())),
            free.map_or(Null, Number),
            Text(status.into()),
        ],
        "{input:?}"
    );
}

#[track_caller]
fn balance(s: &Session, id: i64, held: i64) {
    let table = s.table("altora.stock_balance").unwrap();
    let (_, row) = s.row_by_key(&table, &Number(id)).unwrap().unwrap();
    assert_eq!(
        row,
        [Number(id), Number(7), Number(held), Text("юг".into())]
    );
}

#[track_caller]
fn holds(s: &Session, expected: &[[i64; 3]]) {
    let t = s.table("altora.stock_hold").unwrap();
    assert_eq!(s.row_snapshot(&t).unwrap().scan().len(), expected.len());
    for &[req, id, need] in expected {
        let (_, row) = s.row_by_key(&t, &Number(req)).unwrap().unwrap();
        assert_eq!(
            row,
            [Number(req), Number(id), Number(need), Text("юг".into())]
        );
    }
}

#[track_caller]
fn calls(s: &mut Session, expected: i64) {
    let read = s
        .prepare_output("begin altora.reserve_api.read_calls(:n); end;")
        .unwrap();
    assert_eq!(
        s.execute_output(&read, &[Out(8)]).unwrap(),
        [Number(expected)]
    );
}

#[track_caller]
fn lines(s: &mut Session, expected: &[&str]) {
    assert_eq!(s.dbms_output().get_lines(100), expected);
    assert_eq!(s.dbms_output().get_line(), (None, 1));
}

// В отличие от submit_once, place уже изменил остаток к моменту
// конфликта. Ошибка INSERT должна выйти из вызова и отменить UPDATE.
fn duplicate_after_update(s: &mut Session, plan: &OutputPlan) {
    let applied = Cell::new(0);
    let observe = |point| {
        if point == Checkpoint::Apply {
            applied.set(applied.get() + 1);
        }
        false
    };
    let duplicate = args([201, 1, 1].map(Number));
    let error = s
        .execute_output_with_diagnostics(plan, &duplicate, &Execution::new(&observe, &|| false))
        .unwrap_err();
    assert_eq!(error.error.code(), "DUPLICATE_KEY");
    assert_eq!(applied.get(), 1);
    balance(s, 1, 3);
    holds(s, &[[201, 1, 3]]);
}

#[test]
fn reservation_is_visible_as_a_pair_and_client_rollback_keeps_published_state() {
    each_case(|db, local| {
        let (mut a, mut b) = tables(db);
        let p = reserve_api(&mut a, local, UPDATE);
        enable(&mut a);
        enable(&mut b);
        a.dbms_output().enable();
        b.dbms_output().enable();
        place(&mut a, &p, [201, 1, 3], Some(4), "резерв");
        a.savepoint("keep").unwrap();
        duplicate_after_update(&mut a, &p);
        balance(&b, 1, 0);
        holds(&b, &[]);
        calls(&mut a, 1);
        place(&mut a, &p, [202, 1, 4], Some(0), "резерв");
        balance(&a, 1, 7);
        holds(&a, &[[201, 1, 3], [202, 1, 4]]);
        a.rollback_to("keep").unwrap();
        balance(&a, 1, 3);
        holds(&a, &[[201, 1, 3]]);
        calls(&mut a, 2);
        lines(&mut a, &["place", "place"]);
        a.commit().unwrap();
        balance(&b, 1, 3);
        holds(&b, &[[201, 1, 3]]);
        let plan_b = b.prepare_output(CALL).unwrap();
        duplicate_after_update(&mut b, &plan_b);
        assert!(!b.has_pending_writes().unwrap());
        calls(&mut b, 0);
        lines(&mut b, &[]);
        place(&mut b, &plan_b, [202, 1, 5], None, "мало");
        place(&mut b, &plan_b, [202, 1, 4], Some(0), "резерв");
        balance(&b, 1, 7);
        holds(&b, &[[201, 1, 3], [202, 1, 4]]);
        balance(&a, 1, 3);
        holds(&a, &[[201, 1, 3]]);
        b.rollback().unwrap();
        balance(&b, 1, 3);
        holds(&b, &[[201, 1, 3]]);
        calls(&mut b, 1);
        lines(&mut b, &["place"]);
        calls(&mut a, 2);
    });
}

#[test]
fn validation_precedes_lookup_and_safe_arithmetic_includes_i64_boundaries() {
    each_case(|db, local| {
        let (mut s, _) = tables(db);
        let p = reserve_api(&mut s, local, UPDATE);
        enable(&mut s);
        for invalid in [Null, Number(0), Number(-1), Number(i64::MIN)] {
            for index in 0..3 {
                let mut input = [Number(201), Number(1), Number(3)];
                input[index] = invalid.clone();
                if index != 1 {
                    input[1] = Number(5); // Преждевременный SELECT вернул бы «пропуск».
                }
                assert_eq!(
                    s.execute_output(&p, &args(input)).unwrap(),
                    [Number(0), Null, Text("ввод".into())]
                );
            }
        }
        for (id, qty, held) in [
            (6, Number(7), Null),
            (7, Number(i64::MIN), Number(0)),
            (8, Number(7), Number(i64::MIN)),
            (9, Number(7), Number(8)),
            (10, Number(i64::MAX), Number(i64::MAX - 1)),
            (11, Number(i64::MAX), Number(0)),
        ] {
            s.execute_insert(
                "insert into altora.stock_balance values (:id,:qty,:held,'юг')",
                &[Number(id), qty, held],
            )
            .unwrap();
        }
        let stock = s.table("altora.stock_balance").unwrap();
        let before = s.row_snapshot(&stock).unwrap();
        for (id, need, status) in [
            (1, 8, "мало"),
            (2, 1, "мало"),
            (3, 1, "сверка"),
            (4, 1, "без зоны"),
            (4, 8, "мало"),
            (5, 1, "пропуск"),
            (6, 1, "сверка"),
            (7, 1, "сверка"),
            (8, 1, "сверка"),
            (9, 1, "сверка"),
            (10, i64::MAX, "мало"),
        ] {
            place(&mut s, &p, [201, id, need], None, status);
        }
        assert!(before.scan().eq(s.row_snapshot(&stock).unwrap().scan()));
        holds(&s, &[]);
        calls(&mut s, 0);
        place(&mut s, &p, [201, 10, 1], Some(0), "резерв");
        let (_, row) = s.row_by_key(&stock, &Number(10)).unwrap().unwrap();
        assert_eq!(row[2], Number(i64::MAX));
        s.savepoint("large").unwrap();
        place(&mut s, &p, [202, 11, 1], Some(i64::MAX - 1), "резерв");
        s.rollback_to("large").unwrap();
        let last = [i64::MAX, 11, i64::MAX];
        place(&mut s, &p, last, Some(0), "резерв");
        holds(&s, &[[201, 10, 1], last]);
        s.rollback().unwrap();
    });
}

#[test]
fn stale_quantity_returns_retry_without_an_insert() {
    each_case(|db, local| {
        let (mut a, _) = tables(db);
        // Детерминированно передаём устаревшее значение сравнения без второго писателя.
        let stale = UPDATE.replace("qty = v_qty", "qty = v_old");
        let p = reserve_api(&mut a, local, &stale);
        enable(&mut a);
        place(&mut a, &p, [202, 1, 5], None, "повтор");
        balance(&a, 1, 0);
        holds(&a, &[]);
        assert!(!a.has_pending_writes().unwrap());
    });
}

// Локальное объявление выбирает исполнитель со стеком, не добавляя шага вызова.
fn helper(local: bool) -> &'static str {
    if local {
        "procedure unused is begin return; end;"
    } else {
        ""
    }
}

fn update_api(s: &mut Session, local: bool) -> OutputPlan {
    let header = "procedure change_n(p_id in number, v_qty in number, v_old in number,
                  v_zone in varchar2(16), v_new in number, v_count out number)";
    install(
        s,
        &format!("create package altora.probe as {header}; procedure note; end;"),
    );
    install(
        s,
        &format!(
            "create package body altora.probe as
               {header} as {} begin {UPDATE} end;
               procedure note as begin
                 insert into altora.stock_hold values (301,1,1,'юг');
               end;
             end;",
            helper(local)
        ),
    );
    s.prepare_output("begin altora.probe.change_n(:k,:q,:old_n,:z,:new_n,:n); end;")
        .unwrap()
}

fn change_args() -> [OutputBind; 6] {
    [
        In(Number(1)),
        In(Number(7)),
        In(Number(0)),
        In(Text("юг".into())),
        In(Number(3)),
        Out(8),
    ]
}

#[test]
fn separating_update_from_insert_never_enables_automatic_writes() {
    each_case(|db, local| {
        let (mut a, mut b) = tables(db);
        let change = update_api(&mut a, local);
        let reserve = reserve_api(&mut b, local, UPDATE);
        let note = a.prepare_output("begin altora.probe.note(); end;").unwrap();
        let inputs = change_args();
        a.enable_package_insert();
        assert_eq!(
            a.execute_output(&change, &inputs).unwrap_err().code(),
            "PACKAGE_UPDATE_DISABLED"
        );
        a.enable_package_update();
        assert_eq!(
            a.execute_output(&change, &inputs).unwrap_err().code(),
            "TX_DISABLED"
        );
        balance(&a, 1, 0);
        balance(&b, 1, 0);
        assert!(!a.has_pending_writes().unwrap());

        b.enable_transactions();
        b.enable_package_insert();
        let other = b.prepare_output("begin altora.probe.note(); end;").unwrap();
        b.execute_output(&other, &[]).unwrap();
        holds(&b, &[[301, 1, 1]]);
        let attempt = args([201, 1, 3].map(Number));
        assert_eq!(
            b.execute_output(&reserve, &attempt).unwrap_err().code(),
            "PACKAGE_UPDATE_DISABLED"
        );
        calls(&mut b, 0);
        balance(&b, 1, 0);
        holds(&b, &[[301, 1, 1]]);
        b.rollback().unwrap();

        a.enable_transactions();
        a.execute_output(&note, &[]).unwrap();
        assert_eq!(a.execute_output(&change, &inputs).unwrap(), [Number(1)]);
        balance(&a, 1, 3);
        balance(&b, 1, 0);
        a.rollback().unwrap();
    });
}

#[test]
fn update_permission_alone_does_not_grant_insert_or_leave_a_partial_reservation() {
    each_case(|db, local| {
        let (mut a, b) = tables(db);
        let change = update_api(&mut a, local);
        let reserve = reserve_api(&mut a, local, UPDATE);
        a.enable_transactions();
        a.enable_package_update();
        a.dbms_output().enable();
        assert_eq!(
            a.execute_output(&change, &change_args()).unwrap(),
            [Number(1)]
        );
        balance(&a, 1, 3);
        a.savepoint("keep").unwrap();
        let applied = Cell::new(0);
        let observe = |point| {
            if point == Checkpoint::Apply {
                applied.set(applied.get() + 1);
            }
            false
        };
        let err = a
            .execute_output_with_diagnostics(
                &reserve,
                &args([201, 1, 1].map(Number)),
                &Execution::new(&observe, &|| false),
            )
            .unwrap_err();
        assert_eq!(err.error.code(), "PACKAGE_INSERT_DISABLED");
        assert_eq!(
            applied.get(),
            1,
            "UPDATE должен предшествовать отказу INSERT"
        );
        balance(&a, 1, 3);
        balance(&b, 1, 0);
        holds(&a, &[]);
        calls(&mut a, 0);
        lines(&mut a, &[]);
        a.rollback_to("keep").unwrap();
        a.enable_package_insert();
        place(&mut a, &reserve, [201, 1, 1], Some(3), "резерв");
        balance(&a, 1, 4);
        a.rollback().unwrap();
    });
}

#[test]
fn rowcount_uses_every_equality_and_counts_an_unchanged_assignment() {
    each_case(|db, local| {
        let (mut s, _) = tables(db);
        let p = update_api(&mut s, local);
        s.enable_transactions();
        s.enable_package_update();
        for (index, value) in [
            (0, Null),
            (0, Number(5)),
            (1, Null),
            (1, Number(8)),
            (2, Null),
            (2, Number(1)),
            (3, Null),
            (3, Text(String::new())),
            (3, Text("юГ".into())),
        ] {
            let mut input = change_args();
            input[index] = In(value);
            assert_eq!(s.execute_output(&p, &input).unwrap(), [Number(0)]);
            assert!(!s.has_pending_writes().unwrap());
        }
        let mut input = change_args();
        input[0] = In(Number(4));
        input[3] = In(Null);
        assert_eq!(s.execute_output(&p, &input).unwrap(), [Number(0)]);
        input[3] = In(Text(String::new()));
        assert_eq!(s.execute_output(&p, &input).unwrap(), [Number(0)]);
        let mut input = change_args();
        input[0] = In(Number(3));
        input[1] = In(Null);
        assert_eq!(s.execute_output(&p, &input).unwrap(), [Number(0)]);
        assert!(!s.has_pending_writes().unwrap());
        let mut same = change_args();
        same[4] = In(Number(0));
        assert_eq!(s.execute_output(&p, &same).unwrap(), [Number(1)]);
        balance(&s, 1, 0);
        assert_eq!(s.execute_output(&p, &change_args()).unwrap(), [Number(1)]);
        assert_eq!(s.execute_output(&p, &change_args()).unwrap(), [Number(0)]);
        balance(&s, 1, 3);
        s.rollback().unwrap();
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Duplicate,
    BeforeCount,
    SmallOut,
    Publish,
    Disconnect,
    FinalApply,
}

fn failed(s: &mut Session, p: &OutputPlan, failure: Failure) {
    let key = if failure == Failure::Duplicate {
        201
    } else {
        202
    };
    let mut input = args([key, 6, 1].map(Number));
    if failure == Failure::SmallOut {
        input[5] = Out("резерв".len() - 1);
    }
    let applied = Cell::new(0);
    let publishing = Cell::new(false);
    let cancel = |point| {
        match point {
            Checkpoint::Apply if publishing.get() => return failure == Failure::FinalApply,
            Checkpoint::Apply => applied.set(applied.get() + 1),
            Checkpoint::Output if applied.get() == 1 => return failure == Failure::BeforeCount,
            Checkpoint::Publish => {
                publishing.set(true);
                return failure == Failure::Publish;
            }
            _ => {}
        }
        false
    };
    let disconnected = || failure == Failure::Disconnect && publishing.get();
    let err = s
        .execute_output_with_diagnostics(p, &input, &Execution::new(&cancel, &disconnected))
        .unwrap_err();
    let (code, target, writes, publish) = match failure {
        Failure::Duplicate => ("DUPLICATE_KEY", "altora", 1, false),
        Failure::BeforeCount => ("CANCELLED", "altora", 1, false),
        Failure::SmallOut => ("OUT_CAPACITY", ":status", 2, false),
        _ => ("CANCELLED", "altora", 2, true),
    };
    let prefix = CALL.split_once(target).unwrap().0;
    let column = prefix.lines().last().unwrap().chars().count() + 1;
    assert_eq!((err.error.code(), err.line, err.column), (code, 2, column));
    assert_eq!(
        (applied.get(), publishing.get()),
        (writes, publish),
        "{failure:?}"
    );
}

// B прерывает ожидание немедленно. Сохранённые захваты A должны мешать B,
// а оба ресурса неудачного вызова должны быть доступны до клиентского отката.
fn probe(s: &mut Session, sql: &str, blocked: bool) {
    let (id, _) = s.prepare_statement(sql).unwrap();
    let stop = |point| point == Checkpoint::Wait;
    let result = s.execute_prepared_with(id, &[], &Execution::new(&stop, &|| false));
    assert!(s.release_stmt(id));
    if blocked {
        assert_eq!(result.unwrap_err().code(), "CANCELLED", "{sql}");
    } else {
        assert_eq!(result.unwrap(), Outcome::Affected(1), "{sql}");
    }
}

#[test]
fn failed_reservation_restores_both_tables_locks_state_queue_and_client_savepoint() {
    each_case(|db, local| {
        let (mut a, mut b) = tables(db);
        a.execute_insert("insert into altora.stock_balance values (6,7,0,'юг')", &[])
            .unwrap();
        let p = reserve_api(&mut a, local, UPDATE);
        enable(&mut a);
        b.enable_transactions();
        a.dbms_output().enable();
        place(&mut a, &p, [201, 1, 3], Some(4), "резерв");
        lines(&mut a, &["place"]);
        a.savepoint("keep").unwrap();
        let mut count = 1;
        for failure in [
            Failure::Duplicate,
            Failure::BeforeCount,
            Failure::SmallOut,
            Failure::Publish,
            Failure::Disconnect,
            Failure::FinalApply,
        ] {
            a.execute_insert("insert into altora.stock_hold values (91,1,1,'юг')", &[])
                .unwrap();
            a.dbms_output().put_line("old").unwrap();
            a.dbms_output().put("part").unwrap();
            failed(&mut a, &p, failure);
            balance(&a, 1, 3);
            balance(&a, 6, 0);
            holds(&a, &[[201, 1, 3], [91, 1, 1]]);
            balance(&b, 1, 0);
            holds(&b, &[]);
            calls(&mut a, count);
            a.dbms_output().put_line("ial").unwrap();
            lines(&mut a, &["old", "partial"]);
            probe(
                &mut b,
                "update altora.stock_balance set held=2 where id=1",
                true,
            );
            probe(
                &mut b,
                "insert into altora.stock_hold values (201,1,1,'юг')",
                true,
            );
            probe(
                &mut b,
                "insert into altora.stock_hold values (91,1,1,'юг')",
                true,
            );
            probe(
                &mut b,
                "update altora.stock_balance set held=2 where id=6",
                false,
            );
            probe(
                &mut b,
                "insert into altora.stock_hold values (202,6,2,'юг')",
                false,
            );
            b.rollback().unwrap();
            a.rollback_to("keep").unwrap();
            holds(&a, &[[201, 1, 3]]);
            place(&mut a, &p, [202, 6, 1], Some(6), "резерв");
            balance(&a, 6, 1);
            holds(&a, &[[201, 1, 3], [202, 6, 1]]);
            a.rollback_to("keep").unwrap();
            count += 1;
            calls(&mut a, count);
            lines(&mut a, &["place"]);
        }
        a.rollback().unwrap();
        balance(&a, 1, 0);
        holds(&a, &[]);
        calls(&mut a, count);
    });
}

#[test]
fn step_limit_between_update_and_rowcount_undoes_the_update() {
    each_case(|db, local| {
        let (mut a, mut b) = tables(db);
        let header = "procedure run(k in number, old_n in number, new_n in number,
                      repeats in number, changed out number, serial_n out number)";
        install(
            &mut a,
            &format!("create package altora.steps as {header}; end;"),
        );
        install(
            &mut a,
            &format!(
                "create package body altora.steps as calls number := 0;
                 {header} as tmp number; {}
                 begin
                   calls := calls + 1;
                   serial_n := calls;
                   dbms_output.put_line('step');
                   for i in 1..repeats loop tmp := i; end loop;
                   update altora.stock_balance set held = new_n where id = k and held = old_n;
                   changed := sql%rowcount;
                 end; end;",
                helper(local)
            ),
        );
        a.enable_transactions();
        a.enable_package_update();
        a.dbms_output().enable();
        b.enable_transactions();
        probe(
            &mut a,
            "update altora.stock_balance set held=1 where id=1",
            false,
        );
        a.savepoint("keep").unwrap();
        let p = a
            .prepare_output("begin altora.steps.run(:k,:prev,:next_n,:n,:changed,:serial_n); end;")
            .unwrap();
        let inputs = |n| {
            [
                In(Number(1)),
                In(Number(1)),
                In(Number(3)),
                In(Number(n)),
                Out(8),
                Out(8),
            ]
        };
        // Три команды и вход в FOR, затем n присваиваний, UPDATE и SQL%ROWCOUNT.
        for (n, writes) in [(4092, 0), (4091, 1)] {
            let applied = Cell::new(0);
            let observe = |point| {
                if point == Checkpoint::Apply {
                    applied.set(applied.get() + 1);
                }
                false
            };
            a.dbms_output().put("before").unwrap();
            let err = a
                .execute_output_with_diagnostics(
                    &p,
                    &inputs(n),
                    &Execution::new(&observe, &|| false),
                )
                .unwrap_err();
            assert_eq!(err.error.code(), "STEP_LIMIT");
            assert_eq!(applied.get(), writes);
            balance(&a, 1, 1);
            balance(&b, 1, 0);
            probe(
                &mut b,
                "update altora.stock_balance set held=2 where id=1",
                true,
            );
            a.dbms_output().put_line("!").unwrap();
            lines(&mut a, &["before!"]);
            a.rollback_to("keep").unwrap();
        }
        assert_eq!(
            a.execute_output(&p, &inputs(4090)).unwrap(),
            [Number(1), Number(1)]
        );
        balance(&a, 1, 3);
        a.rollback().unwrap();
        balance(&a, 1, 0);
        lines(&mut a, &["step"]);
    });
}

#[test]
fn update_predicate_charges_its_utf8_value_exactly_once() {
    each_case(|db, local| {
        let (mut a, _) = tables(db);
        let header = "procedure run(k in number, prev in number, new_n in number,
                      z in varchar2(16), extra in number, changed out number)";
        install(
            &mut a,
            &format!("create package altora.bytes_pkg as {header}; end;"),
        );
        // 64 × 32767 байт, ещё 56 в tmp и по 4 в аргументе IN и сравнении зоны.
        let chunk = "x".repeat(32767);
        let tail = "x".repeat(56);
        let body = format!(
            "create package body altora.bytes_pkg as
             {header} as tmp varchar2(32767); {}
             begin
               for i in 1..64 loop tmp := '{chunk}'; end loop;
               tmp := '{tail}';
               if extra = 1 then tmp := 'x'; end if;
               update altora.stock_balance set held = new_n
                 where id = k and held = prev and zone = z;
               changed := sql%rowcount;
             end; end;",
            helper(local)
        );
        install(&mut a, &body);
        a.enable_transactions();
        a.enable_package_update();
        let p = a
            .prepare_output("begin altora.bytes_pkg.run(:k,:prev,:new_n,:z,:extra,:changed); end;")
            .unwrap();
        let inputs = |extra| {
            [
                In(Number(1)),
                In(Number(0)),
                In(Number(3)),
                In(Text("юг".into())),
                In(Number(extra)),
                Out(8),
            ]
        };
        assert_eq!(
            a.execute_output(&p, &inputs(1)).unwrap_err().code(),
            "OUTPUT_LIMIT"
        );
        balance(&a, 1, 0);
        assert!(!a.has_pending_writes().unwrap());
        assert_eq!(a.execute_output(&p, &inputs(0)).unwrap(), [Number(1)]);
        balance(&a, 1, 3);
        a.rollback().unwrap();
    });
}

#[test]
fn each_rowcount_belongs_to_the_immediately_preceding_update() {
    each_case(|db, local| {
        let (mut s, _) = tables(db);
        let header = "procedure run(k in number, prev in number, new_n in number,
                      first_n out number, second_n out number)";
        install(
            &mut s,
            &format!("create package altora.pair as {header}; end;"),
        );
        let update = "update altora.stock_balance set held = new_n where id = k and held = prev;";
        install(
            &mut s,
            &format!(
                "create package body altora.pair as
                   {header} as {}
                   begin
                     {update} first_n := sql%rowcount;
                     {update} second_n := sql%rowcount;
                   end;
                 end;",
                helper(local)
            ),
        );
        s.enable_transactions();
        s.enable_package_update();
        let p = s
            .prepare_output("begin altora.pair.run(:k,:prev,:new_n,:a,:b); end;")
            .unwrap();
        let inputs = [In(Number(1)), In(Number(0)), In(Number(3)), Out(8), Out(8)];
        assert_eq!(
            s.execute_output(&p, &inputs).unwrap(),
            [Number(1), Number(0)]
        );
        balance(&s, 1, 3);
        assert_eq!(
            s.execute_output(&p, &inputs).unwrap(),
            [Number(0), Number(0)]
        );
        s.rollback().unwrap();
        balance(&s, 1, 0);
    });
}

#[test]
fn raise_after_update_rolls_back_only_unhandled_calls_and_preserves_client_locks() {
    each_case(|db, local| {
        let (mut a, mut b) = tables(db);
        a.execute_insert("insert into altora.stock_balance values (6,7,0,'юг')", &[])
            .unwrap();
        let header = "procedure change_n(k in number, old_n in number, new_n in number,
                      catch_it in number, n out number, serial_n out number)";
        install(&mut a, &format!(
            "create package altora.reserve_api as {header}; procedure read_calls(n out number); end;"
        ));
        install(
            &mut a,
            &format!(
                "create package body altora.reserve_api as calls number := 0;
             {header} as {}
             begin
               calls := calls + 1;
               serial_n := calls;
               dbms_output.put_line('change');
               update altora.stock_balance set held = new_n where id = k and held = old_n;
               n := sql%rowcount;
               begin
                 raise no_data_found;
               exception when no_data_found then
                 if catch_it = 0 then raise no_data_found; end if;
               end;
             end;
             procedure read_calls(n out number) as begin n := calls; end;
             end;",
                helper(local)
            ),
        );
        a.enable_transactions();
        a.enable_package_update();
        b.enable_transactions();
        a.dbms_output().enable();
        let plan = a
            .prepare_output(
                "begin altora.reserve_api.change_n(:k,:prev,:next_n,:catch_it,:n,:serial_n); end;",
            )
            .unwrap();
        let change = |id, old, new, catch| {
            [
                In(Number(id)),
                In(Number(old)),
                In(Number(new)),
                In(Number(catch)),
                Out(8),
                Out(8),
            ]
        };
        assert_eq!(
            a.execute_output(&plan, &change(1, 0, 3, 1)).unwrap(),
            [Number(1), Number(1)]
        );
        calls(&mut a, 1);
        lines(&mut a, &["change"]);
        balance(&a, 1, 3);
        balance(&b, 1, 0);
        a.savepoint("keep").unwrap();
        a.execute_insert("insert into altora.stock_hold values (91,1,1,'юг')", &[])
            .unwrap();
        for (id, old) in [(1, 3), (6, 0)] {
            a.dbms_output().put_line("old").unwrap();
            a.dbms_output().put("part").unwrap();
            let applied = Cell::new(0);
            let observe = |point| {
                if point == Checkpoint::Apply {
                    applied.set(applied.get() + 1);
                }
                false
            };
            let err = a
                .execute_output_with_diagnostics(
                    &plan,
                    &change(id, old, 4, 0),
                    &Execution::new(&observe, &|| false),
                )
                .unwrap_err();
            assert_eq!(err.error.code(), "NO_DATA_FOUND");
            assert_eq!(applied.get(), 1);
            balance(&a, 1, 3);
            balance(&a, 6, 0);
            holds(&a, &[[91, 1, 1]]);
            calls(&mut a, 1);
            a.dbms_output().put_line("ial").unwrap();
            lines(&mut a, &["old", "partial"]);
            probe(
                &mut b,
                "update altora.stock_balance set held=2 where id=1",
                true,
            );
            probe(
                &mut b,
                "update altora.stock_balance set held=2 where id=6",
                false,
            );
            b.rollback().unwrap();
        }
        a.rollback_to("keep").unwrap();
        holds(&a, &[]);
        assert_eq!(
            a.execute_output(&plan, &change(6, 0, 4, 1)).unwrap(),
            [Number(1), Number(2)]
        );
        balance(&a, 6, 4);
        probe(
            &mut b,
            "update altora.stock_balance set held=2 where id=6",
            true,
        );
        a.rollback_to("keep").unwrap();
        balance(&a, 1, 3);
        balance(&a, 6, 0);
        calls(&mut a, 2);
        lines(&mut a, &["change"]);
        a.commit().unwrap();
        balance(&b, 1, 3);
        balance(&b, 6, 0);
    });
}
