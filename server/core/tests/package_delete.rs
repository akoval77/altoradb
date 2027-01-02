//! ALT-372. Парная отмена резерва, изоляция вызова и границы SQL%ROWCOUNT.
use altora_core::{
    Checkpoint, Database, Execution, Instance, Outcome,
    OutputBind::{self, In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{Null, Number, Text},
};
use std::cell::Cell;

const BALANCE: &str = "altora.stock_balance";
const HOLD: &str = "altora.stock_hold";
const FIRST: [i64; 2] = [201, 3];
const SECOND: [i64; 2] = [202, 2];
const PLACE: &str = "begin altora.reserve_api.place(:req,:id,:need,:changed,:free,:status); end;";
const RELEASE: &str =
    "begin\r\n/*ёж*/ altora.reserve_api.release_hold(:req,:id,:changed,:free,:status); end;";
const PLACE_HEADER: &str = "procedure place(p_request in number, p_id in number, p_need in number,
    p_changed out number, p_free out number, p_status out varchar2(16))";
const RELEASE_HEADER: &str = "procedure release_hold(p_request in number, p_id in number,
    p_changed out number, p_free out number, p_status out varchar2(16))";
const DELETE: &str = "
    delete from altora.stock_hold
      where request_id = p_request and stock_id = p_id and need = v_need and zone = v_zone;
    v_deleted := sql%rowcount;";
const BODY: &str = "
    create package body altora.reserve_api as
      calls number := 0;
      miss number := 0;
      @place@ as
        v_bin altora.stock_balance%rowtype;
        v_qty number; v_old number; v_new number; v_zone varchar2(16); n number;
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
            v_qty := v_bin.qty; v_old := v_bin.held; v_zone := v_bin.zone;
            v_new := v_old + p_need;
            update altora.stock_balance set held = v_new
              where id = p_id and qty = v_qty and held = v_old and zone = v_zone;
            n := sql%rowcount;
            p_changed := n;
            if n = 0 then p_status := 'повтор';
            else
              insert into altora.stock_hold values (p_request, p_id, p_need, v_zone);
              p_free := v_qty - v_new;
              p_status := 'резерв';
            end if;
          end if;
        end if;
      exception when no_data_found then p_status := 'пропуск';
      end place;
      @release@ as
        v_bin altora.stock_balance%rowtype;
        v_hold altora.stock_hold%rowtype;
        v_qty number; v_old number; v_new number;
        v_need number; v_zone varchar2(16);
        v_updated number; v_deleted number; ready number := 1;
        @helper@
      begin
        p_changed := 0;
        p_free := null;
        if p_request is null or p_request <= 0 or p_id is null or p_id <= 0 then
          p_status := 'ввод';
        else
          begin
            select * into v_bin from altora.stock_balance where id = p_id;
          exception when no_data_found then ready := 0; p_status := 'сверка';
          end;
          if ready = 1 then
            begin
              select * into v_hold from altora.stock_hold where request_id = p_request;
            exception when no_data_found then ready := 0; p_status := 'нет';
            end;
          end if;
          if ready = 1 then
            if v_hold.stock_id <> p_id or v_hold.need <= 0 or v_bin.held is null
               or v_bin.qty is null or v_hold.need > v_bin.held or v_bin.held > v_bin.qty then
              p_status := 'сверка';
            else
              v_need := v_hold.need; v_zone := v_hold.zone;
              v_qty := v_bin.qty; v_old := v_bin.held;
              v_new := v_old - v_need;
              calls := calls + 1;
              dbms_output.put_line('release');
              update altora.stock_balance set held = v_new
                where id = p_id and held = v_old and qty = v_qty and zone = v_zone;
              v_updated := sql%rowcount;
              if v_updated = 0 then
                p_status := 'повтор';
              else
                if miss = 1 then v_need := v_need + 1; end if;
                @delete@
                if v_deleted = 0 then raise no_data_found; end if;
                p_changed := v_deleted;
                p_free := v_qty - v_new;
                p_status := 'снято';
              end if;
            end if;
          end if;
        end if;
      end release_hold;
      procedure set_miss(n in number) as begin miss := n; end;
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

// В локальном варианте именно DELETE со счётчиком выполняется в помощнике.
fn deletion(local: bool, sql: &str) -> (String, String) {
    if !local {
        return (String::new(), sql.into());
    }
    let helper = format!(
        "procedure remove_n(p_request in number, p_id in number, v_need in number,
                            v_zone in varchar2(16), v_deleted out number) is
         begin {sql} end remove_n;"
    );
    (
        helper,
        "remove_n(p_request,p_id,v_need,v_zone,v_deleted);".into(),
    )
}

fn setup(db: Database, local: bool) -> (Session, Session) {
    let db = Instance::new(db).unwrap();
    let mut s = db.open_session().unwrap();
    for sql in [
        "create table altora.stock_balance(id number primary key, qty number,
                                           held number, zone varchar2(16))",
        "create table altora.stock_hold(request_id number primary key, stock_id number not null,
                                        need number not null, zone varchar2(16) not null)",
        "create table altora.prior_work(id number primary key)",
    ] {
        s.execute_ddl(sql).unwrap();
    }
    s.execute_insert("insert into altora.stock_balance values (1,7,0,'юг')", &[])
        .unwrap();
    let (helper, delete) = deletion(local, DELETE);
    let spec = format!(
        "create package altora.reserve_api as {PLACE_HEADER}; {RELEASE_HEADER};
         procedure set_miss(n in number); procedure read_calls(n out number); end;"
    );
    let body = BODY
        .replace("@place@", PLACE_HEADER)
        .replace("@release@", RELEASE_HEADER)
        .replace("@helper@", &helper)
        .replace("@delete@", &delete);
    install(&mut s, &spec);
    install(&mut s, &body);

    // Старый place остаётся доступен без разрешения на удаление.
    s.enable_transactions();
    s.enable_package_update();
    s.enable_package_insert();
    let plan = s.prepare_output(PLACE).unwrap();
    for (request, need, free) in [(201, 3, 4), (202, 2, 2)] {
        let args = [
            In(Number(request)),
            In(Number(1)),
            In(Number(need)),
            Out(8),
            Out(8),
            Out(16),
        ];
        assert_eq!(
            s.execute_output(&plan, &args).unwrap(),
            [Number(1), Number(free), Text("резерв".into())]
        );
    }
    s.commit().unwrap();
    let a = db.open_session().unwrap();
    state(&a, 5, &[FIRST, SECOND]);
    (a, db.open_session().unwrap())
}

fn enable(s: &mut Session) {
    s.enable_transactions();
    s.enable_package_update();
    s.enable_package_delete();
}

fn args(req: i64) -> [OutputBind; 5] {
    [In(Number(req)), In(Number(1)), Out(8), Out(8), Out(16)]
}

#[track_caller]
fn release(s: &mut Session, plan: &OutputPlan, req: i64, free: Option<i64>, status: &str) {
    assert_eq!(
        s.execute_output(plan, &args(req)).unwrap(),
        [
            Number(i64::from(free.is_some())),
            free.map_or(Null, Number),
            Text(status.into()),
        ],
        "release_hold({req},1)"
    );
}

#[track_caller]
fn state(s: &Session, held: i64, expected: &[[i64; 2]]) {
    let balance = s.table(BALANCE).unwrap();
    let holds = s.table(HOLD).unwrap();
    let (_, row) = s.row_by_key(&balance, &Number(1)).unwrap().unwrap();
    assert_eq!(row, [Number(1), Number(7), Number(held), Text("юг".into())]);
    assert_eq!(s.row_snapshot(&holds).unwrap().scan().len(), expected.len());
    for &[req, need] in expected {
        let (_, row) = s.row_by_key(&holds, &Number(req)).unwrap().unwrap();
        assert_eq!(
            row,
            [Number(req), Number(1), Number(need), Text("юг".into())]
        );
    }
}

fn calls(s: &mut Session, count: i64) {
    let plan = s
        .prepare_output("begin altora.reserve_api.read_calls(:n); end;")
        .unwrap();
    assert_eq!(s.execute_output(&plan, &[Out(8)]).unwrap(), [Number(count)]);
}

fn lines(s: &mut Session, expected: &[&str]) {
    assert_eq!(s.dbms_output().get_lines(100), expected);
    assert_eq!(s.dbms_output().get_line(), (None, 1));
}

#[test]
fn release_is_atomic_and_a_client_rollback_preserves_published_session_state() {
    each_case(|db, local| {
        let (mut a, mut b) = setup(db, local);
        enable(&mut a);
        enable(&mut b);
        a.dbms_output().enable();
        let plan = a.prepare_output(RELEASE).unwrap();
        a.savepoint("keep").unwrap();
        release(&mut a, &plan, 201, Some(5), "снято");
        state(&a, 2, &[SECOND]);
        state(&b, 5, &[FIRST, SECOND]);
        a.rollback_to("keep").unwrap();
        state(&a, 5, &[FIRST, SECOND]);
        calls(&mut a, 1);
        lines(&mut a, &["release"]);
        release(&mut a, &plan, 201, Some(5), "снято");
        state(&b, 5, &[FIRST, SECOND]);
        a.commit().unwrap();
        state(&b, 2, &[SECOND]);
        calls(&mut a, 2);
        calls(&mut b, 0);

        let other = b.prepare_output(RELEASE).unwrap();
        release(&mut b, &other, 201, None, "нет");
        assert!(!b.has_pending_writes().unwrap());
        state(&b, 2, &[SECOND]);
        release(&mut b, &other, 202, Some(7), "снято");
        state(&b, 0, &[]);
        state(&a, 2, &[SECOND]);
        b.rollback().unwrap();
        state(&b, 2, &[SECOND]);
        calls(&mut b, 1);
        release(&mut b, &other, 202, Some(7), "снято");
        b.commit().unwrap();
        state(&a, 0, &[]);
        release(&mut a, &plan, 202, None, "нет");
        assert!(!a.has_pending_writes().unwrap());
    });
}

// Прерываем ошибочное ожидание B немедленно. Успешный оператор изменяет ровно строку.
#[track_caller]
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
fn release_checks_inputs_before_lookup_and_validates_both_records_before_arithmetic() {
    each_case(|db, local| {
        let (mut a, b) = setup(db, local);
        enable(&mut a);
        let plan = a.prepare_output(RELEASE).unwrap();
        for invalid in [Null, Number(0), Number(-1), Number(i64::MIN)] {
            for index in [0, 1] {
                // Оба ключа отсутствуют. Преждевременное чтение дало бы «сверка» или «нет».
                let mut input = args(999);
                input[1] = In(Number(9));
                input[index] = In(invalid.clone());
                assert_eq!(
                    a.execute_output(&plan, &input).unwrap(),
                    [Number(0), Null, Text("ввод".into())]
                );
            }
        }
        release(&mut a, &plan, 999, None, "нет");
        let mut missing = args(999);
        missing[1] = In(Number(9));
        assert_eq!(
            a.execute_output(&plan, &missing).unwrap(),
            [Number(0), Null, Text("сверка".into())]
        );
        assert!(!a.has_pending_writes().unwrap());
        let balance = a.table(BALANCE).unwrap();
        let hold = a.table(HOLD).unwrap();
        for (sql, status) in [
            ("delete from altora.stock_balance where id=1", "сверка"),
            (
                "update altora.stock_balance set qty=null where id=1",
                "сверка",
            ),
            (
                "update altora.stock_balance set held=null where id=1",
                "сверка",
            ),
            ("update altora.stock_balance set qty=4 where id=1", "сверка"),
            (
                "update altora.stock_balance set held=2 where id=1",
                "сверка",
            ),
            (
                "update altora.stock_balance set held=-1 where id=1",
                "сверка",
            ),
            (
                "update altora.stock_hold set stock_id=9 where request_id=201",
                "сверка",
            ),
            (
                "update altora.stock_hold set need=0 where request_id=201",
                "сверка",
            ),
            (
                "update altora.stock_hold set need=-1 where request_id=201",
                "сверка",
            ),
            (
                "update altora.stock_hold set need=6 where request_id=201",
                "сверка",
            ),
            (
                "update altora.stock_balance set zone=null where id=1",
                "повтор",
            ),
            (
                "update altora.stock_hold set zone='север' where request_id=201",
                "повтор",
            ),
        ] {
            probe(&mut a, sql, false);
            let bins = a.row_snapshot(&balance).unwrap();
            let reservations = a.row_snapshot(&hold).unwrap();
            let applied = Cell::new(0);
            let observe = |point| {
                if point == Checkpoint::Apply {
                    applied.set(applied.get() + 1);
                }
                false
            };
            assert_eq!(
                a.execute_output_with_diagnostics(
                    &plan,
                    &args(201),
                    &Execution::new(&observe, &|| false),
                )
                .unwrap(),
                [Number(0), Null, Text(status.into())],
                "{sql}"
            );
            // Один Apply публикует вызов, ещё один даёт UPDATE без совпадений.
            assert_eq!(
                applied.get(),
                if status == "повтор" { 2 } else { 1 },
                "{sql}"
            );
            assert!(a.row_snapshot(&balance).unwrap().scan().eq(bins.scan()));
            assert!(a
                .row_snapshot(&hold)
                .unwrap()
                .scan()
                .eq(reservations.scan()));
            a.rollback().unwrap();
            state(&a, 5, &[FIRST, SECOND]);
        }
        // Невалидный need должен быть отсеян до переполняющегося вычитания.
        for (sql, n) in [
            (
                "update altora.stock_hold set need=:n where request_id=201",
                i64::MIN,
            ),
            (
                "update altora.stock_balance set held=:n where id=1",
                i64::MIN,
            ),
        ] {
            let (id, _) = a.prepare_statement(sql).unwrap();
            assert_eq!(
                a.execute_prepared(id, &[Number(n)]).unwrap(),
                Outcome::Affected(1)
            );
            assert!(a.release_stmt(id));
            release(&mut a, &plan, 201, None, "сверка");
            a.rollback().unwrap();
        }
        state(&b, 5, &[FIRST, SECOND]);
    });
}

#[test]
fn delete_compares_every_operand_and_only_a_matching_row_counts() {
    each_case(|db, local| {
        let instance = Instance::new(db).unwrap();
        let mut a = instance.open_session().unwrap();
        let b = instance.open_session().unwrap();
        // Допускаем NULL в самих строках, чтобы проверить и NULL = NULL.
        a.execute_ddl(
            "create table altora.stock_hold(request_id number primary key, stock_id number,
                                             need number, zone varchar2(16))",
        )
        .unwrap();
        for values in ["201,1,3,'юг'", "202,1,3,null", "203,1,null,'юг'"] {
            a.execute_insert(
                &format!("insert into altora.stock_hold values ({values})"),
                &[],
            )
            .unwrap();
        }
        let header = "procedure del(p_request in number, p_id in number, v_need in number,
                      v_zone in varchar2(16), v_deleted out number)";
        let (helper, delete) = deletion(local, DELETE);
        install(
            &mut a,
            &format!("create package altora.p as {header}; end;"),
        );
        install(
            &mut a,
            &format!(
                "create package body altora.p as {header} as {helper}
                      begin {delete} end del; end p;"
            ),
        );
        let plan = a
            .prepare_output("begin altora.p.del(:k,:id,:need,:z,:n); end;")
            .unwrap();
        let inputs = || {
            [
                In(Number(201)),
                In(Number(1)),
                In(Number(3)),
                In(Text("юг".into())),
                Out(8),
            ]
        };
        assert_eq!(
            a.execute_output(&plan, &inputs()).unwrap_err().code(),
            "PACKAGE_DELETE_DISABLED"
        );
        a.enable_package_delete();
        assert_eq!(
            a.execute_output(&plan, &inputs()).unwrap_err().code(),
            "TX_DISABLED"
        );
        a.enable_transactions();
        let t = a.table(HOLD).unwrap();
        let before = a.row_snapshot(&t).unwrap();
        for (req, index, value) in [
            (201, 0, Null),
            (201, 0, Number(999)),
            (201, 1, Null),
            (201, 1, Number(2)),
            (201, 2, Null),
            (201, 2, Number(4)),
            (201, 3, Text("юГ".into())),
            (202, 3, Null),
            (202, 3, Text(String::new())),
            (203, 2, Null),
        ] {
            let mut input = inputs();
            input[0] = In(Number(req));
            input[index] = In(value);
            assert_eq!(a.execute_output(&plan, &input).unwrap(), [Number(0)]);
            assert!(!a.has_pending_writes().unwrap());
            assert!(a.row_snapshot(&t).unwrap().scan().eq(before.scan()));
        }
        assert_eq!(a.execute_output(&plan, &inputs()).unwrap(), [Number(1)]);
        assert_eq!(a.execute_output(&plan, &inputs()).unwrap(), [Number(0)]);
        assert_eq!(a.row_snapshot(&t).unwrap().scan().len(), 2);
        assert_eq!(a.row_by_key(&t, &Number(201)).unwrap(), None);
        assert!(b.row_snapshot(&t).unwrap().scan().eq(before.scan()));
        // В этой изолированной таблице проверяем именно доступность удалённого ключа.
        a.execute_insert("insert into altora.stock_hold values (201,1,4,'юг')", &[])
            .unwrap();
        assert_eq!(
            a.row_by_key(&t, &Number(201)).unwrap().unwrap().1[2],
            Number(4)
        );
        a.rollback().unwrap();
        assert!(a.row_snapshot(&t).unwrap().scan().eq(before.scan()));
    });
}

#[test]
fn delete_neither_grants_update_or_insert_nor_needs_insert() {
    each_case(|db, local| {
        let (mut a, mut b) = setup(db, local);
        a.enable_transactions();
        a.enable_package_delete();
        let plan = a.prepare_output(RELEASE).unwrap();
        assert_eq!(
            a.execute_output(&plan, &args(201)).unwrap_err().code(),
            "PACKAGE_UPDATE_DISABLED"
        );
        a.enable_package_update();
        let p = a.prepare_output(PLACE).unwrap();
        let input = [
            In(Number(203)),
            In(Number(1)),
            In(Number(1)),
            Out(8),
            Out(8),
            Out(16),
        ];
        assert_eq!(
            a.execute_output(&p, &input).unwrap_err().code(),
            "PACKAGE_INSERT_DISABLED"
        );
        state(&a, 5, &[FIRST, SECOND]);
        assert!(!a.has_pending_writes().unwrap());
        release(&mut a, &plan, 201, Some(5), "снято");
        state(&a, 2, &[SECOND]);
        a.rollback().unwrap();

        // Оба прежних флага разрешают place, но не удаление в release_hold.
        b.enable_transactions();
        b.enable_package_insert();
        b.enable_package_update();
        let pending = b.prepare_output(RELEASE).unwrap();
        release(&mut b, &pending, 999, None, "нет");
        let applied = Cell::new(0);
        let observe = |point| {
            if point == Checkpoint::Apply {
                applied.set(applied.get() + 1);
            }
            false
        };
        let error = b
            .execute_output_with_diagnostics(
                &pending,
                &args(201),
                &Execution::new(&observe, &|| false),
            )
            .unwrap_err();
        assert_eq!(error.error.code(), "PACKAGE_DELETE_DISABLED");
        assert_eq!(
            applied.get(),
            1,
            "Отказ на DELETE должен следовать за UPDATE"
        );
        state(&b, 5, &[FIRST, SECOND]);
        calls(&mut b, 0);
        assert!(!b.has_pending_writes().unwrap());
        b.enable_package_delete();
        release(&mut b, &pending, 201, Some(5), "снято");
        b.rollback().unwrap();
    });
}

const OLD: &str = "insert into altora.prior_work values (90)";
const RECENT: &str = "insert into altora.prior_work values (91)";
const BIN_WRITE: &str = "update altora.stock_balance set held=4 where id=1";
const HOLD_WRITE: &str = "update altora.stock_hold set need=4 where request_id=201";

fn prior(s: &Session, expected: &[i64]) {
    let table = s.table("altora.prior_work").unwrap();
    assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), expected.len());
    for &id in expected {
        assert!(s.row_by_key(&table, &Number(id)).unwrap().is_some());
    }
}

fn after_failure(a: &mut Session, b: &mut Session) {
    // Клиент A ещё не выполнил ROLLBACK TO. Записи с обеих сторон точки целы.
    state(a, 5, &[FIRST, SECOND]);
    prior(a, &[90, 91]);
    state(b, 5, &[FIRST, SECOND]);
    prior(b, &[]);
    probe(b, OLD, true);
    probe(b, RECENT, true);
    probe(b, BIN_WRITE, false);
    probe(b, HOLD_WRITE, false);
    b.rollback().unwrap();
    a.dbms_output().put_line("ial").unwrap();
    lines(a, &["old", "partial"]);
    a.rollback_to("keep").unwrap();
    prior(a, &[90]);
    probe(b, OLD, true);
    probe(b, RECENT, false);
    b.rollback().unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Mismatch,
    BeforeCount,
    SmallOut,
    Publish,
    Disconnect,
    FinalApply,
}

fn fail(s: &mut Session, plan: &OutputPlan, failure: Failure) {
    use Failure::*;
    let mut input = args(201);
    if failure == SmallOut {
        input[4] = Out("снято".len() - 1);
    }
    let applied = Cell::new(0);
    let publishing = Cell::new(false);
    let final_apply = Cell::new(false);
    let cancel = |point| {
        match point {
            Checkpoint::Apply if publishing.get() => {
                final_apply.set(true);
                return failure == FinalApply;
            }
            Checkpoint::Apply => applied.set(applied.get() + 1),
            Checkpoint::Output if applied.get() == 2 => return failure == BeforeCount,
            Checkpoint::Publish => {
                publishing.set(true);
                return failure == Publish;
            }
            _ => {}
        }
        false
    };
    let disconnect = || failure == Disconnect && publishing.get();
    let err = s
        .execute_output_with_diagnostics(plan, &input, &Execution::new(&cancel, &disconnect))
        .unwrap_err();
    let (code, target, publish) = match failure {
        Mismatch => ("NO_DATA_FOUND", "altora", false),
        BeforeCount => ("CANCELLED", "altora", false),
        SmallOut => ("OUT_CAPACITY", ":status", false),
        _ => ("CANCELLED", "altora", true),
    };
    let prefix = RELEASE.split_once(target).unwrap().0;
    let column = prefix.lines().last().unwrap().chars().count() + 1;
    assert_eq!((err.error.code(), err.line, err.column), (code, 2, column));
    // Для DELETE без совпадения try_apply тоже проверяет Apply.
    assert_eq!(
        (applied.get(), publishing.get()),
        (2, publish),
        "{failure:?}"
    );
    assert_eq!(final_apply.get(), failure == FinalApply);
}

#[test]
fn failed_release_preserves_prior_work_locks_output_and_package_state_until_retry() {
    each_case(|db, local| {
        let (mut a, mut b) = setup(db, local);
        enable(&mut a);
        b.enable_transactions();
        a.dbms_output().enable();
        let p = a.prepare_output(RELEASE).unwrap();
        let control = a
            .prepare_output("begin altora.reserve_api.set_miss(:n); end;")
            .unwrap();
        probe(&mut a, OLD, false);
        a.savepoint("keep").unwrap();
        let mut count = 0;
        for failure in [
            Failure::Mismatch,
            Failure::BeforeCount,
            Failure::SmallOut,
            Failure::Publish,
            Failure::Disconnect,
            Failure::FinalApply,
        ] {
            probe(&mut a, RECENT, false);
            if failure == Failure::Mismatch {
                // Сдвиг need только после UPDATE. Первое чтение нашло обе строки.
                assert!(a
                    .execute_output(&control, &[In(Number(1))])
                    .unwrap()
                    .is_empty());
            }
            a.dbms_output().put_line("old").unwrap();
            a.dbms_output().put("part").unwrap();
            fail(&mut a, &p, failure);
            state(&a, 5, &[FIRST, SECOND]);
            calls(&mut a, count);
            after_failure(&mut a, &mut b);
            if failure == Failure::Mismatch {
                assert!(a
                    .execute_output(&control, &[In(Number(0))])
                    .unwrap()
                    .is_empty());
            }
            release(&mut a, &p, 201, Some(5), "снято");
            state(&a, 2, &[SECOND]);
            state(&b, 5, &[FIRST, SECOND]);
            probe(&mut b, BIN_WRITE, true);
            probe(&mut b, HOLD_WRITE, true);
            a.rollback_to("keep").unwrap();
            state(&a, 5, &[FIRST, SECOND]);
            count += 1;
            calls(&mut a, count);
            lines(&mut a, &["release"]);
        }
        a.rollback().unwrap();
        prior(&a, &[]);
        calls(&mut a, count);
        state(&a, 5, &[FIRST, SECOND]);
    });
}

#[test]
fn failed_release_keeps_reacquired_rows_and_their_previous_uncommitted_values() {
    each_case(|db, local| {
        let (mut a, mut b) = setup(db, local);
        enable(&mut a);
        b.enable_transactions();
        let plan = a.prepare_output(RELEASE).unwrap();
        probe(
            &mut a,
            "update altora.stock_balance set held=6 where id=1",
            false,
        );
        probe(&mut a, HOLD_WRITE, false);
        a.savepoint("keep").unwrap();
        fail(&mut a, &plan, Failure::FinalApply);
        state(&a, 6, &[[201, 4], SECOND]);
        state(&b, 5, &[FIRST, SECOND]);
        calls(&mut a, 0);
        probe(&mut b, BIN_WRITE, true);
        probe(&mut b, HOLD_WRITE, true);
        probe(
            &mut b,
            "insert into altora.stock_hold values (201,1,3,'юг')",
            true,
        );
        release(&mut a, &plan, 201, Some(5), "снято");
        state(&a, 2, &[SECOND]);
        a.rollback_to("keep").unwrap();
        state(&a, 6, &[[201, 4], SECOND]);
        calls(&mut a, 1);
        probe(&mut b, BIN_WRITE, true);
        probe(&mut b, HOLD_WRITE, true);
        a.rollback().unwrap();
        state(&a, 5, &[FIRST, SECOND]);
        probe(&mut b, BIN_WRITE, false);
        probe(&mut b, HOLD_WRITE, false);
        b.rollback().unwrap();
    });
}

// Неиспользуемое объявление выбирает второй исполнитель без шага вызова помощника.
fn executor(local: bool) -> &'static str {
    if local {
        "procedure unused is begin return; end;"
    } else {
        ""
    }
}

#[test]
fn step_limit_between_delete_and_rowcount_restores_update_and_delete() {
    each_case(|db, local| {
        let (mut a, mut b) = setup(db, local);
        let header = "procedure run(k in number, item in number, old_n in number, new_n in number,
                      repeats in number, changed out number, removed out number,
                      serial_n out number)";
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
                   update altora.stock_balance set held = new_n where id = item and held = old_n;
                   changed := sql%rowcount;
                   delete from altora.stock_hold where request_id = k and stock_id = item;
                   removed := sql%rowcount;
                 end; end;",
                executor(local)
            ),
        );
        enable(&mut a);
        b.enable_transactions();
        a.dbms_output().enable();
        let p = a.prepare_output(
            "begin altora.steps.run(:req,:id,:prev,:next_n,:n,:changed,:removed,:serial_n); end;",
        ).unwrap();
        let inputs = |n| {
            [
                In(Number(201)),
                In(Number(1)),
                In(Number(5)),
                In(Number(2)),
                In(Number(n)),
                Out(8),
                Out(8),
                Out(8),
            ]
        };
        probe(&mut a, OLD, false);
        a.savepoint("keep").unwrap();
        // 3 команды, вход в FOR, n присваиваний, UPDATE и DELETE по два шага.
        // Граница в 4096 шагов перед DELETE, затем перед чтением его результата.
        for (n, expected) in [(4090, 1), (4089, 2)] {
            probe(&mut a, RECENT, false);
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
                    &p,
                    &inputs(n),
                    &Execution::new(&observe, &|| false),
                )
                .unwrap_err();
            assert_eq!(err.error.code(), "STEP_LIMIT");
            assert_eq!(applied.get(), expected);
            after_failure(&mut a, &mut b);
        }
        assert_eq!(
            a.execute_output(&p, &inputs(4088)).unwrap(),
            [Number(1), Number(1), Number(1)]
        );
        state(&a, 2, &[SECOND]);
        a.rollback_to("keep").unwrap();
        state(&a, 5, &[FIRST, SECOND]);
        lines(&mut a, &["step"]);
        assert_eq!(
            a.execute_output(&p, &inputs(4088)).unwrap(),
            [Number(1), Number(1), Number(2)]
        );
        a.rollback().unwrap();
        state(&a, 5, &[FIRST, SECOND]);
    });
}

#[test]
fn delete_predicate_charges_utf8_bytes_exactly_once() {
    each_case(|db, local| {
        let (mut a, _) = setup(db, local);
        let header = "procedure run(k in number, z in varchar2(16), extra in number,
                      removed out number)";
        install(
            &mut a,
            &format!("create package altora.bytes_pkg as {header}; end;"),
        );
        // 64 × 32767 + 56 + 4 (вход) + 4 (сравнение зоны) = 2 МиБ.
        let chunk = "x".repeat(32767);
        let tail = "x".repeat(56);
        let body = format!(
            "create package body altora.bytes_pkg as
               {header} as tmp varchar2(32767); {}
               begin
                 for i in 1..64 loop tmp := '{chunk}'; end loop;
                 tmp := '{tail}';
                 if extra = 1 then tmp := 'x'; end if;
                 delete from altora.stock_hold where request_id = k and zone = z;
                 removed := sql%rowcount;
               end; end;",
            executor(local)
        );
        install(&mut a, &body);
        a.enable_transactions();
        a.enable_package_delete();
        let p = a
            .prepare_output("begin altora.bytes_pkg.run(:k,:z,:extra,:removed); end;")
            .unwrap();
        let inputs = |n| {
            [
                In(Number(201)),
                In(Text("юг".into())),
                In(Number(n)),
                Out(8),
            ]
        };
        assert_eq!(
            a.execute_output(&p, &inputs(1)).unwrap_err().code(),
            "OUTPUT_LIMIT"
        );
        state(&a, 5, &[FIRST, SECOND]);
        assert!(!a.has_pending_writes().unwrap());
        assert_eq!(a.execute_output(&p, &inputs(0)).unwrap(), [Number(1)]);
        state(&a, 5, &[SECOND]);
        a.rollback().unwrap();
        state(&a, 5, &[FIRST, SECOND]);
    });
}

#[test]
fn insert_and_delete_without_update_share_one_call_boundary() {
    each_case(|db, local| {
        let (mut a, mut b) = setup(db, local);
        let header =
            "procedure run(k in number, item in number, first_n in number, removed out number)";
        install(
            &mut a,
            &format!("create package altora.move_hold as {header}; end;"),
        );
        install(
            &mut a,
            &format!(
                "create package body altora.move_hold as
            {header} as {}
            begin
              if first_n = 1 then insert into altora.prior_work values (k); end if;
              delete from altora.stock_hold where request_id = k and stock_id = item;
              removed := sql%rowcount;
              if first_n = 0 then insert into altora.prior_work values (k); end if;
            end; end;",
                executor(local)
            ),
        );
        let call = "begin altora.move_hold.run(:k,:item,:first_n,:removed); end;";
        let inputs = |n| [In(Number(201)), In(Number(1)), In(Number(n)), Out(8)];
        a.enable_transactions();
        a.enable_package_insert();
        let plan = a.prepare_output(call).unwrap();
        assert_eq!(
            a.execute_output(&plan, &inputs(1)).unwrap_err().code(),
            "PACKAGE_DELETE_DISABLED"
        );
        prior(&a, &[]);
        assert!(!a.has_pending_writes().unwrap());
        b.enable_transactions();
        b.enable_package_delete();
        let other = b.prepare_output(call).unwrap();
        assert_eq!(
            b.execute_output(&other, &inputs(0)).unwrap_err().code(),
            "PACKAGE_INSERT_DISABLED"
        );
        state(&b, 5, &[FIRST, SECOND]);
        assert!(!b.has_pending_writes().unwrap());
        a.enable_package_delete();
        probe(&mut a, "insert into altora.prior_work values (201)", false);
        assert_eq!(
            a.execute_output(&plan, &inputs(0)).unwrap_err().code(),
            "DUPLICATE_KEY"
        );
        state(&a, 5, &[FIRST, SECOND]);
        prior(&a, &[201]);
        a.rollback().unwrap();
        assert_eq!(a.execute_output(&plan, &inputs(0)).unwrap(), [Number(1)]);
        state(&a, 5, &[SECOND]);
        prior(&a, &[201]);
        prior(&b, &[]);
        state(&b, 5, &[FIRST, SECOND]);
        a.rollback().unwrap();
    });
}
