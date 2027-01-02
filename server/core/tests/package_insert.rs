//! Пакетная вставка остаётся в транзакции клиента. Изменения экземпляра пакета
//! и DBMS_OUTPUT становятся видимыми при успешном завершении вызова.
use altora_core::{
    Checkpoint, Database, Execution, Instance,
    OutputBind::{self, In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Null, Number, Text},
};
use std::cell::Cell;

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
    s.enable_package_insert();
}

#[track_caller]
fn lines(s: &mut Session, expected: &[&str]) {
    assert_eq!(s.dbms_output().get_lines(100), expected);
    assert_eq!(s.dbms_output().get_line(), (None, 1));
}

const STOCK: &str =
    "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))";
const QUEUE: &str = concat!(
    "create table altora.pick_request(request_id number primary key, ",
    "stock_id number not null, need number not null, zone varchar2(16) not null)"
);
const SUBMIT: &str = concat!(
    "procedure submit(p_request in number, p_id in number, ",
    "p_need in number, p_status out varchar2(16))"
);
const PICK: &str = "begin altora.pick_api.submit(:request, :id, :need, :status); end;";
const PICK_BODY: &str = "
    create package body altora.pick_api as
    @signature@ as
      v_bin altora.stock%rowtype;
      v_zone altora.pick_request.zone%type;
      @helper@
    begin
      if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
         or p_need is null or p_need <= 0 then
        p_status := 'ввод';
      else
        select * into v_bin from altora.stock where id = p_id;
        if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
           or v_bin.held < 0 or v_bin.held > v_bin.qty then
          p_status := 'сверка';
        elsif v_bin.qty - v_bin.held < p_need then
          p_status := 'мало';
        elsif v_bin.zone is null then
          p_status := 'без зоны';
        else
          v_zone := v_bin.zone;
          insert into altora.pick_request values (p_request, p_id, p_need, v_zone);
          p_status := 'очередь';
        end if;
      end if;
    exception
      when no_data_found then p_status := 'пропуск';
      when too_many_rows then p_status := 'дубль';
    end submit;
    end pick_api;";

// Наличие локальной подпрограммы выбирает исполнитель со стеком вызовов.
const UNUSED: &str = "procedure unused is begin return; end;";

#[track_caller]
fn queue(s: &Session, ids: &[i64]) {
    let table = s.table("altora.pick_request").unwrap();
    assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), ids.len());
    for &id in ids {
        let (_, row) = s.row_by_key(&table, &Number(id)).unwrap().unwrap();
        assert_eq!(row, [Number(id), Number(1), Number(5), Text("юг".into())]);
    }
}

fn stock(s: &Session) -> Vec<Vec<Value>> {
    let table = s.table("altora.stock").unwrap();
    let snapshot = s.row_snapshot(&table).unwrap();
    snapshot.scan().map(|row| row.to_vec()).collect()
}

#[track_caller]
fn submit(s: &mut Session, p: &OutputPlan, key: Value, id: Value, need: Value, status: &str) {
    let args = [In(key), In(id), In(need), Out(16)];
    assert_eq!(
        s.execute_output(p, &args).unwrap(),
        [Text(status.into())],
        "{args:?}"
    );
}

#[test]
fn pick_request_uses_the_visible_stock_and_waits_for_client_commit() {
    for helper in ["", UNUSED] {
        for database in [Database::new(), Database::new_typed()] {
            check_stock(database.unwrap(), helper);
        }
    }
}

fn check_stock(database: Database, helper: &str) {
    let db = Instance::new(database).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(STOCK).unwrap();
    a.execute_ddl(QUEUE).unwrap();
    for row in [
        "1,7,2,'юг'",
        "2,5,5,'юг'",
        "3,null,0,'юг'",
        "4,7,0,null",
        "6,2,0,'юг'",
        "6,3,0,'север'",
    ] {
        a.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
            .unwrap();
    }
    let original = stock(&b);
    assert_eq!(original.len(), 6);
    assert!(original.contains(&vec![Number(1), Number(7), Number(2), Text("юг".into())]));
    install(
        &mut a,
        &format!("create package altora.pick_api as {SUBMIT}; end;"),
    );
    let source = PICK_BODY
        .replace("@signature@", SUBMIT)
        .replace("@helper@", helper);
    install(&mut a, &source);
    enable(&mut a);
    enable(&mut b);
    let p = a.prepare_output(PICK).unwrap();
    queue(&a, &[]);
    submit(&mut a, &p, Number(101), Number(1), Number(5), "очередь");
    queue(&a, &[101]);
    queue(&b, &[]);
    a.savepoint("keep").unwrap();
    submit(&mut a, &p, Number(108), Number(1), Number(5), "очередь");
    queue(&a, &[101, 108]);
    a.rollback_to("keep").unwrap();
    queue(&a, &[101]);

    for (key, id, need, status) in [
        (102, 1, 6, "мало"),
        (103, 2, 1, "мало"),
        (104, 3, 1, "сверка"),
        (105, 4, 1, "без зоны"),
        (106, 5, 1, "пропуск"),
        (107, 6, 1, "дубль"),
        (110, 4, 8, "мало"),
    ] {
        submit(&mut a, &p, Number(key), Number(id), Number(need), status);
        queue(&a, &[101]);
    }
    for invalid in [Null, Number(0), Number(-1)] {
        submit(&mut a, &p, invalid.clone(), Number(1), Number(1), "ввод");
        submit(&mut a, &p, Number(111), invalid.clone(), Number(1), "ввод");
        submit(&mut a, &p, Number(112), Number(1), invalid.clone(), "ввод");
        // При преждевременном SELECT сработали бы обработчики обеих ошибок поиска.
        submit(&mut a, &p, invalid.clone(), Number(5), Number(1), "ввод");
        submit(&mut a, &p, Number(113), Number(6), invalid, "ввод");
    }
    queue(&a, &[101]);
    for row in ["7,2,null,'юг'", "8,-1,0,'юг'", "9,2,-1,'юг'", "10,2,3,'юг'"] {
        a.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
            .unwrap();
    }
    for id in 7..=10 {
        submit(
            &mut a,
            &p,
            Number(110 + id),
            Number(id),
            Number(1),
            "сверка",
        );
    }
    queue(&a, &[101]);
    a.rollback_to("keep").unwrap();
    let duplicate = [In(Number(101)), In(Number(1)), In(Number(5)), Out(16)];
    assert_eq!(
        a.execute_output(&p, &duplicate).unwrap_err().code(),
        "DUPLICATE_KEY"
    );
    queue(&a, &[101]);
    queue(&b, &[]);
    assert_eq!(stock(&a), original);
    a.rollback_to("keep").unwrap();
    a.commit().unwrap();
    queue(&b, &[101]);
    assert_eq!(stock(&b), original);
    let pb = b.prepare_output(PICK).unwrap();
    submit(&mut b, &pb, Number(109), Number(1), Number(5), "очередь");
    queue(&b, &[101, 109]);
    queue(&a, &[101]);
    b.rollback().unwrap();
    queue(&b, &[101]);
}

const TABLE: &str = "create table app.t(id number primary key, zone varchar2(4) not null)";
const HEADER: &str =
    "procedure add_one(k in number, m in number, n out number, txt out varchar2(16))";
const CALL: &str = "begin\r\n/*ёж*/ app.p.add_one(:k, :m, :n, :txt); end;";
const BODY: &str = "
    create package body app.p as
      calls number := 0;
      padding varchar2(64);
      @header@ as
        z varchar2(16);
        huge varchar2(32767);
        @helper@
      begin
        calls := calls + 1;
        n := calls;
        txt := 'юг';
        dbms_output.put_line('ok');
        begin @insert@ end;
        if m = 1 then
          insert into app.t values (90,'юг');
        elsif m = 2 then
          insert into app.t values (102,null);
        elsif m = 3 then
          insert into app.t values (102,'');
        elsif m = 4 then
          z := 'север';
          insert into app.t values (102,z);
        elsif m = 5 then
          select id into n from app.t where id = 404;
        elsif m = 6 then
          for i in 1..4096 loop n := i; end loop;
        elsif m = 7 then
          begin
            select id into n from app.t where id = 404;
          exception when no_data_found then
            insert into app.t values (102,'юг');
            dbms_output.put_line('handled');
          end;
        elsif m = 8 then
          begin
            select id into n from app.t where id = 404;
          exception when no_data_found then
            insert into app.t values (102,'юг');
            insert into app.t values (90,'юг');
          end;
        elsif m = 9 then
          padding := '@padding@';
        elsif m = 10 then
          z := '';
          insert into app.t values (102,z);
        elsif m = 11 or m = 12 then
          for i in 1..64 loop huge := '@chunk@'; end loop;
          huge := '@tail@';
          if m = 11 then huge := 'x'; end if;
          insert into app.t values (102,'юг');
        elsif m = 13 then
          dbms_output.put_line('x');
        end if;
      end add_one;
    end p;";

fn fixture(local: bool) -> (Session, Session, OutputPlan) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let b = db.open_session().unwrap();
    a.execute_ddl(TABLE).unwrap();
    install(&mut a, &format!("create package app.p as {HEADER}; end;"));
    let (helper, insert) = if local {
        (
            "procedure save_one(x in number) is begin insert into app.t values (x,'юг'); end;",
            "save_one(k);",
        )
    } else {
        ("", "insert into app.t values (k,'юг');")
    };
    let source = BODY
        .replace("@header@", HEADER)
        .replace("@helper@", helper)
        .replace("@insert@", insert)
        .replace("@padding@", &"x".repeat(57))
        .replace("@chunk@", &"x".repeat(32767))
        // Из 64 оставшихся байтов два INSERT и TXT берут по четыре, PUT_LINE ещё два.
        .replace("@tail@", &"x".repeat(50));
    install(&mut a, &source);
    a.dbms_output().enable();
    let plan = a.prepare_output(CALL).unwrap();
    (a, b, plan)
}

fn binds(k: i64, mode: i64) -> [OutputBind; 4] {
    [In(Number(k)), In(Number(mode)), Out(8), Out(16)]
}

#[track_caller]
fn success(s: &mut Session, p: &OutputPlan, k: i64, mode: i64, n: i64) {
    assert_eq!(
        s.execute_output(p, &binds(k, mode)).unwrap(),
        [Number(n), Text("юг".into())]
    );
}

#[track_caller]
fn check_rows(s: &Session, ids: &[i64]) {
    let table = s.table("app.t").unwrap();
    assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), ids.len());
    for &id in ids {
        let (_, row) = s.row_by_key(&table, &Number(id)).unwrap().unwrap();
        assert_eq!(row, [Number(id), Text("юг".into())]);
    }
}

#[test]
fn writing_requires_both_manual_transactions_and_explicit_permission() {
    for local in [false, true] {
        for (manual, allowed) in [(false, false), (true, false), (false, true)] {
            let (mut a, b, p) = fixture(local);
            if manual {
                a.enable_transactions();
                a.savepoint("keep").unwrap();
            }
            if allowed {
                a.enable_package_insert();
            }
            a.dbms_output().put("old").unwrap();
            let applied = Cell::new(false);
            let observe = |point| {
                if point == Checkpoint::Apply {
                    applied.set(true);
                }
                false
            };
            let err = a
                .execute_output_with_diagnostics(
                    &p,
                    &binds(101, 0),
                    &Execution::new(&observe, &|| false),
                )
                .unwrap_err();
            assert_eq!(
                err.error.code(),
                if allowed {
                    "TX_DISABLED"
                } else {
                    "PACKAGE_INSERT_DISABLED"
                }
            );
            assert!(!applied.get());
            assert!(!a.has_pending_writes().unwrap());
            check_rows(&a, &[]);
            check_rows(&b, &[]);
            if manual {
                a.rollback_to("keep").unwrap();
            }
            enable(&mut a);
            success(&mut a, &p, 101, 0, 1);
            check_rows(&a, &[101]);
            check_rows(&b, &[]);
            lines(&mut a, &["oldok"]);
            a.rollback().unwrap();
        }
    }
}

// 2 МиБ минус 64 строки по 32767 байт оставляют 64 байта. Счётчик занимает
// восемь, поэтому установка padding из 57 байт отклоняется только при публикации.
fn fill_private_values(s: &mut Session) {
    let vars = (0..32)
        .map(|i| format!("v{i} varchar2(32767);"))
        .collect::<String>();
    let assignments = (0..32).map(|i| format!("v{i}:=x;")).collect::<String>();
    for name in ["fill_a", "fill_b"] {
        let header = "procedure fill(x in varchar2(32767))";
        install(s, &format!("create package app.{name} as {header}; end;"));
        install(
            s,
            &format!(
                "create package body app.{name} as {vars}
                 {header} as begin {assignments} end; end;"
            ),
        );
        let plan = s
            .prepare_output(&format!("begin app.{name}.fill(:x); end;"))
            .unwrap();
        s.execute_output(&plan, &[In(Text("a".repeat(32767)))])
            .unwrap();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    None,
    AfterInsert,
    Publish,
    Disconnect,
    FinalApply,
}

#[track_caller]
fn failed_call(s: &mut Session, p: &OutputPlan, mode: i64, stop: Stop, code: &str) {
    let mut args = binds(101, mode);
    if code == "OUT_CAPACITY" {
        args[3] = Out(3);
    }
    let inserted = Cell::new(false);
    let publishing = Cell::new(false);
    let cancel = |point| {
        match point {
            Checkpoint::Apply if publishing.get() => return stop == Stop::FinalApply,
            Checkpoint::Apply => inserted.set(true),
            Checkpoint::Output if inserted.get() => return stop == Stop::AfterInsert,
            Checkpoint::Publish => {
                publishing.set(true);
                return stop == Stop::Publish;
            }
            _ => {}
        }
        false
    };
    let disconnected = || stop == Stop::Disconnect && publishing.get();
    let err = s
        .execute_output_with_diagnostics(p, &args, &Execution::new(&cancel, &disconnected))
        .unwrap_err();
    assert!(inserted.get(), "{mode} {stop:?} {err:?}");
    let position = if code == "OUT_CAPACITY" {
        ":txt"
    } else {
        "app.p"
    };
    let (prefix, _) = CALL.split_once(position).unwrap();
    let column = prefix.lines().last().unwrap().chars().count() + 1;
    assert_eq!(
        (err.error.code(), err.line, err.column),
        (code, 2, column),
        "{mode} {stop:?}"
    );
    if matches!(stop, Stop::Publish | Stop::Disconnect | Stop::FinalApply) {
        assert!(publishing.get());
    }
}

#[test]
fn failure_through_final_publication_undoes_only_this_call_and_allows_retry() {
    for local in [false, true] {
        let (mut a, b, p) = fixture(local);
        fill_private_values(&mut a);
        enable(&mut a);
        let mut calls = 1;
        success(&mut a, &p, 90, 0, calls);
        lines(&mut a, &["ok"]);
        a.savepoint("keep").unwrap();
        for (mode, stop, code) in [
            (1, Stop::None, "DUPLICATE_KEY"),
            (2, Stop::None, "NOT_NULL"),
            (3, Stop::None, "NOT_NULL"),
            (10, Stop::None, "NOT_NULL"),
            (4, Stop::None, "STRING_LENGTH"),
            (5, Stop::None, "NO_DATA_FOUND"),
            (6, Stop::None, "STEP_LIMIT"),
            (8, Stop::None, "DUPLICATE_KEY"),
            (9, Stop::None, "PACKAGE_STATE_LIMIT"),
            (11, Stop::None, "OUTPUT_LIMIT"),
            (0, Stop::None, "OUT_CAPACITY"),
            (0, Stop::AfterInsert, "CANCELLED"),
            (0, Stop::Publish, "CANCELLED"),
            (0, Stop::Disconnect, "CANCELLED"),
            (0, Stop::FinalApply, "CANCELLED"),
        ] {
            a.execute_insert("insert into app.t values (91,'юг')", &[])
                .unwrap();
            a.dbms_output().put_line("old").unwrap();
            a.dbms_output().put("part").unwrap();
            failed_call(&mut a, &p, mode, stop, code);
            // Проверка до ROLLBACK TO отличает откат вызова от отката всей транзакции
            // и от преждевременного отката к именованной точке клиента.
            check_rows(&a, &[90, 91]);
            check_rows(&b, &[]);
            a.dbms_output().put_line("ial").unwrap();
            lines(&mut a, &["old", "partial"]);
            a.rollback_to("keep").unwrap();
            check_rows(&a, &[90]);
            calls += 1;
            success(&mut a, &p, 101, 0, calls);
            check_rows(&a, &[90, 101]);
            lines(&mut a, &["ok"]);
            a.rollback_to("keep").unwrap();
        }
        // Ровно 2 МиБ текста. В режиме 11 выше один лишний байт мешал второй вставке.
        success(&mut a, &p, 101, 12, calls + 1);
        check_rows(&a, &[90, 101, 102]);
        check_rows(&b, &[]);
        a.rollback().unwrap();
        check_rows(&a, &[]);
    }
}

#[test]
fn handled_no_data_found_publishes_state_and_output_across_both_client_rollbacks() {
    for local in [false, true] {
        let (mut a, b, p) = fixture(local);
        enable(&mut a);
        a.savepoint("before_call").unwrap();
        success(&mut a, &p, 101, 7, 1);
        check_rows(&a, &[101, 102]);
        check_rows(&b, &[]);
        a.rollback_to("before_call").unwrap();
        check_rows(&a, &[]);
        lines(&mut a, &["ok", "handled"]);
        success(&mut a, &p, 101, 7, 2);
        check_rows(&a, &[101, 102]);
        a.rollback().unwrap();
        check_rows(&a, &[]);
        lines(&mut a, &["ok", "handled"]);
        success(&mut a, &p, 101, 0, 3);
        a.commit().unwrap();
        check_rows(&b, &[101]);
    }
}

#[test]
fn two_inserts_cost_two_steps_even_at_the_end_of_the_budget() {
    for helper in ["", UNUSED] {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        install(
            &mut s,
            "create package app.p as procedure run(n in number); end;",
        );
        install(
            &mut s,
            &format!(
                "create package body app.p as procedure run(n in number) as
                   v number; {helper}
                 begin
                   for i in 1..n loop v := i; end loop;
                   insert into app.t values (1,'юг');
                   insert into app.t values (2,'юг');
                 end; end;"
            ),
        );
        enable(&mut s);
        let plan = s.prepare_output("begin app.p.run(:n); end;").unwrap();
        // FOR, 4093 присваивания и две вставки исчерпывают 4096 шагов.
        assert_eq!(
            s.execute_output(&plan, &[In(Number(4094))])
                .unwrap_err()
                .code(),
            "STEP_LIMIT"
        );
        check_rows(&s, &[]);
        assert!(!s.has_pending_writes().unwrap());
        s.execute_output(&plan, &[In(Number(4093))]).unwrap();
        check_rows(&s, &[1, 2]);
        s.rollback().unwrap();
    }
}

#[test]
fn full_output_buffer_after_insert_restores_the_partial_line() {
    for local in [false, true] {
        let (mut a, b, p) = fixture(local);
        enable(&mut a);
        a.dbms_output().enable_with_size(Some(2000));
        a.dbms_output().put_line("old").unwrap();
        let partial = "a".repeat(1992);
        a.dbms_output().put(&partial).unwrap();
        // 4 + 1992 + 3 = 1999. После INSERT для строки 'x' требуется ещё два байта.
        failed_call(&mut a, &p, 13, Stop::None, "ORU-10027");
        check_rows(&a, &[]);
        check_rows(&b, &[]);
        assert!(!a.has_pending_writes().unwrap());
        a.dbms_output().new_line().unwrap();
        lines(&mut a, &["old", &partial]);
        success(&mut a, &p, 101, 13, 1);
        lines(&mut a, &["ok", "x"]);
        a.rollback().unwrap();
    }
}

#[test]
fn anonymous_blocks_and_functions_cannot_insert_even_with_permission() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    enable(&mut s);
    s.savepoint("keep").unwrap();
    let insert = "insert into app.t values (1,'юг');";
    let block = format!("begin {insert} end;");
    assert!(s.prepare_output(&block).is_err());
    assert!(s.prepare_extended_output(&block).is_err());
    let spec = s
        .compile_package_specification("create package app.p as procedure run(v out number); end;")
        .unwrap();
    for action in [insert, "save_one();", "relay();"] {
        let body = format!(
            "create package body app.p as procedure run(v out number) as
               procedure save_one is begin {insert} end;
               procedure relay is begin save_one(); end;
               function f return number is begin
                 if 0 = 1 then {action} end if;
                 return 1;
               end;
             begin v := f(); end run; end p;"
        );
        let err = s.compile_package_body(&body, &spec).unwrap_err();
        assert_eq!(err.error.code(), "SYNTAX", "{action}");
    }
    check_rows(&s, &[]);
    s.rollback_to("keep").unwrap();
}

#[test]
fn only_the_procedure_that_can_reach_insert_requires_permission() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(TABLE).unwrap();
    install(
        &mut a,
        "create package app.p as procedure read_n(v out number); procedure save; end;",
    );
    let sql = "create or replace package body app.p as n number := 0;
        procedure save as
          procedure store is begin insert into app.t values (101,'юг'); end;
          procedure relay is begin store(); end;
        begin
          n := n + 1;
          begin select id into n from app.t where id = 404;
          exception when no_data_found then relay(); end;
        end;
        procedure read_n(v out number) as begin v := n; end;
      end;";
    let bad = a
        .execute_package_ddl_status(&sql.replace("101,", "v_zon,"))
        .unwrap();
    assert_eq!(bad.status, PackageStatus::Invalid);
    assert_eq!(bad.diagnostic.unwrap().error.code(), "UNKNOWN_NAME");
    install(&mut a, sql);
    enable(&mut a);
    b.enable_transactions();
    let save = b.prepare_output("begin app.p.save(); end;").unwrap();
    let read = b.prepare_output("begin app.p.read_n(:n); end;").unwrap();
    assert_eq!(
        b.execute_output(&save, &[]).unwrap_err().code(),
        "PACKAGE_INSERT_DISABLED"
    );
    assert_eq!(b.execute_output(&read, &[Out(8)]).unwrap(), [Number(0)]);
    check_rows(&b, &[]);
    b.enable_package_insert();
    b.execute_output(&save, &[]).unwrap();
    check_rows(&b, &[101]);
    check_rows(&a, &[]);
    b.rollback().unwrap();
    check_rows(&b, &[]);
    assert_eq!(b.execute_output(&read, &[Out(8)]).unwrap(), [Number(1)]);
}
