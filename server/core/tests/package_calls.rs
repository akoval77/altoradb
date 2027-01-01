//! Вызовы через публичные методы ядра. Состояние экземпляра пакета и
//! DBMS_OUTPUT публикуются вместе, отдельно от транзакции таблиц.
use altora_core::{
    BindDirection, Checkpoint, ColumnType, Database, Error, Execution, Instance,
    OutputBind::{self, In, Out},
    OutputPlan,
    PackageStatus::{Invalid, Valid},
    Privilege::{Metadata, Select},
    Session, StatementKind,
    Value::{self, Null, Number, Text},
};
use std::{cell::Cell, sync::Arc};

const TABLE: &str = "create table app.t(id number, label varchar2(16))";
const SPEC: &str = "create or replace package app.counter_pkg as
    procedure take(p_id in number, p_n out number, p_text out varchar2(16));
    end counter_pkg;";
const BODY: &str = "create or replace package body app.counter_pkg as
    calls number := 0;
    procedure take(p_id in number, p_n out number, p_text out varchar2(16)) as
    begin
        calls := calls + 1;
        select label into p_text from app.t where id = p_id;
        p_n := calls;
        dbms_output.put_line(p_text);
    end take;
    end counter_pkg;";
const CALL: &str = "BEGIN app.counter_pkg.take(:id, :n, :txt); END;";
const COMPILE: &str = "alter package app.counter_pkg compile body";

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert_eq!(result.err().map(|e| e.code()), Some(code));
}

fn insert(s: &mut Session, id: i64, label: &str) {
    s.execute_insert(
        "insert into app.t values (:id,:txt)",
        &[Number(id), Text(label.into())],
    )
    .unwrap();
}

fn setup() -> (Arc<Instance>, Session, Session) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(TABLE).unwrap();
    insert(&mut a, 1, "ёж");
    a.execute_package_ddl(SPEC).unwrap();
    let p = a.execute_package_ddl(BODY).unwrap();
    assert_eq!(p.body.as_ref().unwrap().status, Valid);
    a.dbms_output().enable();
    b.dbms_output().enable();
    (db, a, b)
}

fn binds(id: i64) -> [OutputBind; 3] {
    [In(Number(id)), Out(8), Out(16)]
}

fn result(n: i64, label: &str) -> [Value; 2] {
    [Number(n), Text(label.into())]
}

#[track_caller]
fn take(s: &mut Session, call: &OutputPlan, id: i64, n: i64, label: &str) {
    assert_eq!(
        s.execute_output(call, &binds(id)).unwrap(),
        result(n, label)
    );
}

#[track_caller]
fn lines(s: &mut Session, expected: &[&str]) {
    assert_eq!(s.dbms_output().get_lines(100), expected);
    assert_eq!(s.dbms_output().get_line(), (None, 1));
}

#[test]
fn per_session_state_follows_successful_calls_across_rollback_and_release() {
    let (db, mut a, mut b) = setup();
    let before = a.package_info("app.counter_pkg").unwrap();
    #[cfg(feature = "journal-test")]
    let position = a.journal_position().unwrap();
    let (stmt, kind) = a.prepare_with_output(CALL).unwrap();
    assert_eq!(kind, StatementKind::Output);
    let desc = a.describe(stmt).unwrap();
    assert!(desc.columns.is_empty());
    assert_eq!(desc.params, ["ID", "N", "TXT"]);
    let params = a.output_params(stmt).unwrap().unwrap();
    assert_eq!(params[0].direction, BindDirection::In);
    assert_eq!(params[1].direction, BindDirection::Out);
    assert_eq!(params[2].column_type, ColumnType::Varchar2(32767));
    assert!(a.prepare_statement(CALL).is_err());
    rejected(a.execute_prepared(stmt, &[]), "NOT_SQL");
    rejected(b.execute_output_prepared(stmt, &binds(1)), "NO_STATEMENT");
    let pb = b.prepare_output(CALL).unwrap();
    for n in [1, 2] {
        assert_eq!(
            a.execute_output_prepared(stmt, &binds(1)).unwrap(),
            result(n, "ёж")
        );
    }
    take(&mut b, &pb, 1, 1, "ёж");
    lines(&mut a, &["ёж", "ёж"]);
    lines(&mut b, &["ёж"]);
    assert!(a.release_stmt(stmt));
    let pa = a.prepare_output(CALL).unwrap();
    {
        let mut c = db.open_session().unwrap();
        let pc = c.prepare_output(CALL).unwrap();
        take(&mut c, &pc, 1, 1, "ёж");
        lines(&mut c, &[]);
    }
    assert_eq!(a.package_info("app.counter_pkg").unwrap(), before);
    #[cfg(feature = "journal-test")]
    assert_eq!(a.journal_position().unwrap(), position);
    let select = a.prepare_additional("select id from app.t").unwrap();
    let cursor = a.execute(select, &[]).unwrap();
    a.enable_transactions();
    insert(&mut a, 2, "два");
    a.savepoint("S").unwrap();
    insert(&mut a, 3, "три");
    take(&mut a, &pa, 3, 3, "три");
    rejected(b.execute_output(&pb, &binds(3)), "NO_DATA_FOUND");
    a.rollback_to("S").unwrap();
    rejected(a.execute_output(&pa, &binds(3)), "NO_DATA_FOUND");
    take(&mut a, &pa, 2, 4, "два");
    a.rollback().unwrap();
    rejected(a.execute_output(&pa, &binds(2)), "NO_DATA_FOUND");
    lines(&mut a, &["три", "два"]);
    lines(&mut b, &[]);
    assert_eq!(a.fetch(cursor, 1).unwrap(), [[Number(1)]]);
    let mut args = binds(1);
    args[2] = Out(3);
    rejected(a.execute_output(&pa, &args), "OUT_CAPACITY");
    lines(&mut a, &[]);
    args[2] = Out(4);
    assert_eq!(a.execute_output(&pa, &args).unwrap(), result(5, "ёж"));
    take(&mut b, &pb, 1, 2, "ёж");
    a.commit().unwrap();
    take(&mut a, &pa, 1, 6, "ёж");
    lines(&mut a, &["ёж", "ёж"]);
    lines(&mut b, &["ёж"]);
}

#[test]
fn failed_calls_preserve_old_lines_and_partial_text() {
    let (_, mut a, _) = setup();
    let body = BODY.replace("end take;", "p_n := calls / p_id; end take;");
    a.execute_package_ddl(&body).unwrap();
    insert(&mut a, 0, "ноль");
    insert(&mut a, 2, "a");
    insert(&mut a, 2, "b");
    let p = a.prepare_output(CALL).unwrap();
    take(&mut a, &p, 1, 1, "ёж");
    a.dbms_output().put("abc").unwrap();
    for (id, code) in [
        (0, "DIVISION_BY_ZERO"),
        (2, "TOO_MANY_ROWS"),
        (3, "NO_DATA_FOUND"),
    ] {
        rejected(a.execute_output(&p, &binds(id)), code);
    }
    a.dbms_output().put_line("def").unwrap();
    lines(&mut a, &["ёж", "abcdef"]);
    a.dbms_output().enable_with_size(Some(2000));
    let old = "a".repeat(1995);
    a.dbms_output().put_line(&old).unwrap();
    rejected(a.execute_output(&p, &binds(1)), "ORU-10027");
    lines(&mut a, &[&old]);
    take(&mut a, &p, 1, 2, "ёж");
    insert(&mut a, 3, "три");
    // При исправлении данных тот же план находит ранее отсутствовавшую строку.
    take(&mut a, &p, 3, 1, "три");
    lines(&mut a, &["ёж", "три"]);
}

#[test]
fn syntax_slots_argument_types_and_diagnostic_positions() {
    let (_, mut a, _) = setup();
    a.set_current_schema("APP").unwrap();
    for (args, code) in [
        (":id,:ID,:t", "BIND_DIRECTION"),
        (":id+1,:n,:Id", "BIND_DIRECTION"),
        ("1,:n,:N", "BIND_DIRECTION"),
        ("1,:n", "PARAM_COUNT"),
        ("1,:n,:t,:x", "PARAM_COUNT"),
        ("'x',:n,:t", "TYPE_MISMATCH"),
        ("1,5,:t", "SYNTAX"),
        ("1,:n+1,:t", "SYNTAX"),
    ] {
        rejected(
            a.prepare_output(&format!("begin counter_pkg.take({args}); end;")),
            code,
        );
    }
    for sql in [
        "declare x number; begin counter_pkg.take(1,:n,:t); end;",
        "begin counter_pkg.take(1,:n,:t); :other:=1; end;",
        "begin counter_pkg.take(1,:n,:t); exception when no_data_found then :n:=1; end;",
        "begin counter_pkg.take(counter_pkg.take(),:n,:t); end;",
        "begin counter_pkg.take(p_id=>1,:n,:t); end;",
        "begin counter_pkg.take(1,:n,:t); end; select 1 from dual",
    ] {
        assert!(a.prepare_with_output(sql).is_err());
    }
    let sql = "BEGIN\r\n/*ёж*/ Counter_Pkg /*x*/ . take(:i+:I-1, :n, :t); END;";
    let p = a.prepare_output(sql).unwrap();
    assert_eq!(p.params().len(), 3);
    rejected(a.execute_output(&p, &[]), "BIND_COUNT");
    rejected(
        a.execute_output(&p, &[Out(8), Out(8), Out(8)]),
        "BIND_DIRECTION",
    );
    rejected(
        a.execute_output(&p, &[In(Text("a".into())), Out(8), Out(8)]),
        "TYPE_MISMATCH",
    );
    let e = a
        .execute_output_with_diagnostics(&p, &binds(2), &Execution::default())
        .unwrap_err();
    assert_eq!((e.error.code(), e.line, e.column), ("NO_DATA_FOUND", 2, 8));
    let e = a
        .execute_output_with_diagnostics(
            &p,
            &[In(Number(1)), Out(8), Out(3)],
            &Execution::default(),
        )
        .unwrap_err();
    assert_eq!(
        (e.error.code(), e.line, e.column),
        (
            "OUT_CAPACITY",
            2,
            sql.lines()
                .nth(1)
                .unwrap()
                .split(":t")
                .next()
                .unwrap()
                .chars()
                .count()
                + 1
        )
    );
    take(&mut a, &p, 1, 1, "ёж");
    for _ in 0..15 {
        a.prepare_with_output(CALL).unwrap();
    }
    let (last, _) = a.prepare_with_output(CALL).unwrap();
    rejected(a.prepare_with_output(CALL), "STATEMENT_LIMIT");
    assert!(a.release_stmt(last));
    a.prepare_with_output(CALL).unwrap();
}

#[test]
fn formal_slots_and_locals_are_fresh_and_only_private_values_are_shared() {
    let (_, mut a, _) = setup();
    a.execute_package_ddl("create package p as
        procedure bump();
        procedure sample(v out number,x in number,y in number,t in varchar2(16),o out varchar2(16),n out number);
        end;").unwrap();
    a.execute_package_ddl("create package body p as
        counter number:=0;
        procedure sample(v out number,x in number,y in number,t in varchar2(16),o out varchar2(16),n out number) as
        tmp number:=counter+1;
        begin
            counter:=tmp;
            n:=counter;
            if x>0 then v:=2147483648; v:=x+y; o:=t; end if;
        end;
        procedure bump() as begin counter:=counter+1; end;
        end;").unwrap();
    let bump = a.prepare_output("begin p.bump(); end;").unwrap();
    assert!(a.execute_output(&bump, &[]).unwrap().is_empty());
    rejected(
        a.prepare_output("begin p.sample(:v,1+:V,:x,:t,:o,:n); end;"),
        "BIND_DIRECTION",
    );
    let p = a
        .prepare_output("begin p.sample(:v,:x,:X,:t,:o,:n); end;")
        .unwrap();
    let utf8 = "ёж".repeat(4);
    let mut args = [
        Out(4),
        In(Number(1)),
        In(Text(utf8.clone())),
        Out(16),
        Out(4),
    ];
    assert_eq!(
        a.execute_output(&p, &args).unwrap(),
        [Number(2), Text(utf8.clone()), Number(2)]
    );
    args[2] = In(Text(format!("{utf8}a")));
    rejected(a.execute_output(&p, &args), "STRING_LENGTH");
    args[2] = In(Null);
    args[1] = In(Number(1 << 30));
    rejected(a.execute_output(&p, &args), "OUT_CAPACITY");
    args[0] = Out(8);
    assert_eq!(
        a.execute_output(&p, &args).unwrap(),
        [Number(1 << 31), Null, Number(3)]
    );
    args[1] = In(Null);
    assert_eq!(
        a.execute_output(&p, &args).unwrap(),
        [Null, Null, Number(4)]
    );
    let p = a
        .prepare_output("begin p.sample(:v,1,NULL+1,NULL,:o,:n); end;")
        .unwrap();
    assert_eq!(
        a.execute_output(&p, &[Out(4), Out(0), Out(4)]).unwrap(),
        [Null, Null, Number(5)]
    );
}

#[test]
fn name_resolution_owner_and_generation_checks() {
    let (db, mut a, mut b) = setup();
    db.create_principal("ada").unwrap();
    let mut ada = db.open_session_as("ada").unwrap();
    ada.set_current_schema("APP").unwrap();
    let short = "begin counter_pkg.take(:id,:n,:txt); end;";
    for sql in [
        CALL,
        short,
        "begin counter_pkg.missing(); end;",
        "begin missing.p(); end;",
    ] {
        rejected(ada.prepare_output(sql), "NO_PACKAGE");
    }
    rejected(
        a.prepare_output("begin app.counter_pkg.missing(); end;"),
        "UNKNOWN_NAME",
    );
    rejected(
        a.prepare_output("begin missing.counter_pkg.take(); end;"),
        "NO_PACKAGE",
    );
    a.set_current_schema("app").unwrap();
    let pa = a.prepare_output(short).unwrap();
    let pb = b.prepare_output(CALL).unwrap();
    rejected(ada.execute_output(&pa, &binds(1)), "NO_STATEMENT");
    take(&mut a, &pa, 1, 1, "ёж");
    take(&mut b, &pb, 1, 1, "ёж");
    a.set_current_schema("ALTORA").unwrap();
    a.execute_package_ddl(&SPEC.replace("app.", "")).unwrap();
    rejected(a.prepare_output(short), "INVALID_PACKAGE");
    a.execute_package_ddl(
        &BODY
            .replace("app.counter_pkg", "counter_pkg")
            .replace(":= 0", ":= 10"),
    )
    .unwrap();
    let other = a.prepare_output(short).unwrap();
    take(&mut a, &other, 1, 11, "ёж");
    take(&mut a, &pa, 1, 2, "ёж");
    let bad = BODY.replace("p_n out", "p_n in");
    let p = b.execute_package_ddl(&bad).unwrap();
    assert_eq!(p.body.as_ref().unwrap().status, Invalid);
    rejected(a.prepare_output(CALL), "INVALID_PACKAGE");
    rejected(ada.prepare_output(CALL), "NO_PACKAGE");
    rejected(b.execute_output(&pb, &binds(1)), "STALE_PACKAGE");
    b.execute_package_ddl(BODY).unwrap();
    rejected(a.execute_output(&pa, &binds(1)), "STALE_PACKAGE");
    lines(&mut a, &["ёж", "ёж", "ёж"]);
    lines(&mut b, &["ёж"]);
    for ddl in [
        BODY,
        COMPILE,
        "alter package app.counter_pkg compile specification",
        SPEC,
    ] {
        let pa = a.prepare_output(CALL).unwrap();
        let pb = b.prepare_output(CALL).unwrap();
        take(&mut a, &pa, 1, 1, "ёж");
        take(&mut b, &pb, 1, 1, "ёж");
        b.execute_package_ddl(ddl).unwrap();
        rejected(a.execute_output(&pa, &binds(1)), "STALE_PACKAGE");
        if ddl == SPEC || ddl.ends_with("specification") {
            rejected(a.prepare_output(CALL), "INVALID_PACKAGE");
            b.execute_package_ddl(COMPILE).unwrap();
        }
        rejected(b.execute_output(&pb, &binds(1)), "STALE_PACKAGE");
    }
    let new = a.prepare_output(CALL).unwrap();
    take(&mut a, &new, 1, 1, "ёж");
    rejected(a.execute_output(&pa, &binds(1)), "STALE_PACKAGE");
    take(&mut a, &new, 1, 2, "ёж");
    take(&mut a, &other, 1, 12, "ёж");
}

#[test]
fn dependencies_even_in_skipped_branches_require_explicit_recompile() {
    let (db, mut admin, _) = setup();
    db.create_principal("ada").unwrap();
    let mut ada = db.open_session_as("ada").unwrap();
    let table = admin.table("app.t").unwrap();
    admin.grant(&table, "ada", &[Metadata]).unwrap();
    ada.execute_package_ddl(&SPEC.replace("app.", "")).unwrap();
    let body = BODY
        .replace("app.counter_pkg", "counter_pkg")
        .replace("select label", "if 1=0 then select label")
        .replace("p_n :=", "else p_text:='ёж'; end if; p_n :=");
    let call = CALL.replace("app.", "");
    let compile = COMPILE.replace("app.", "");
    ada.execute_package_ddl(&body).unwrap();
    rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
    admin.grant(&table, "ada", &[Select]).unwrap();
    ada.execute_package_ddl(&compile).unwrap();
    let p = ada.prepare_output(&call).unwrap();
    take(&mut ada, &p, 1, 1, "ёж");
    admin.revoke(&table, "ada", &[Metadata]).unwrap();
    admin.execute_ddl("create table u(n number)").unwrap();
    insert(&mut admin, 2, "abc");
    take(&mut ada, &p, 1, 2, "ёж");
    admin.revoke(&table, "ada", &[Select]).unwrap();
    rejected(ada.execute_output(&p, &binds(1)), "STALE_PACKAGE");
    admin.grant(&table, "ada", &[Select]).unwrap();
    rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
    rejected(
        admin.prepare_output("begin ada.counter_pkg.take(:id,:n,:txt); end;"),
        "NO_PACKAGE",
    );
    let report = ada.execute_package_ddl_status(&compile).unwrap();
    assert_eq!(report.part, altora_core::PackagePart::Body);
    assert_eq!(report.status, Valid);
    assert_eq!(report.diagnostic, None);
    rejected(ada.execute_output(&p, &binds(1)), "STALE_PACKAGE");
    let p = ada.prepare_output(&call).unwrap();
    take(&mut ada, &p, 1, 1, "ёж");
    admin.execute_ddl("drop table app.t").unwrap();
    admin.execute_ddl(TABLE).unwrap();
    let current = admin.table("app.t").unwrap();
    assert_ne!(current.version, table.version);
    admin.grant(&current, "ada", &[Select]).unwrap();
    rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
    ada.execute_package_ddl(&compile).unwrap();
    rejected(ada.execute_output(&p, &binds(1)), "STALE_PACKAGE");
    let p = ada.prepare_output(&call).unwrap();
    take(&mut ada, &p, 1, 1, "ёж");
}

#[test]
fn cancellation_including_last_flag_and_disconnect_preserves_session_resources() {
    let (_, mut a, _) = setup();
    // Неравенство исключает точечный поиск по индексу. При p_id=2
    // после полного просмотра остаётся одна строка с id=1.
    a.execute_package_ddl(&BODY.replace("id = p_id", "id <> p_id"))
        .unwrap();
    a.enable_transactions();
    for _ in 0..300 {
        insert(&mut a, 2, "row");
    }
    a.savepoint("S").unwrap();
    let select = a.prepare_additional("select 123 from dual").unwrap();
    let cursor = a.execute(select, &[]).unwrap();
    let (p, _) = a.prepare_with_output(CALL).unwrap();
    assert_eq!(
        a.execute_output_prepared(p, &binds(2)).unwrap(),
        result(1, "ёж")
    );
    for target in [
        Checkpoint::Begin,
        Checkpoint::Output,
        Checkpoint::Scan,
        Checkpoint::Publish,
        Checkpoint::Apply,
    ] {
        let seen = Cell::new(false);
        let cancel = |point| point == target && (point != Checkpoint::Output || seen.replace(true));
        let execution = Execution::new(&cancel, &|| false);
        rejected(
            a.execute_output_prepared_with(p, &binds(2), &execution),
            "CANCELLED",
        );
        a.rollback_to("S").unwrap();
    }
    let publish = Cell::new(false);
    let observe = |point| {
        publish.set(point == Checkpoint::Publish);
        false
    };
    let disconnected = || publish.get();
    let execution = Execution::new(&observe, &disconnected);
    rejected(
        a.execute_output_prepared_with(p, &binds(2), &execution),
        "CANCELLED",
    );
    lines(&mut a, &["ёж"]);
    assert_eq!(a.fetch(cursor, 1).unwrap(), [[Number(123)]]);
    assert_eq!(
        a.execute_output_prepared(p, &binds(2)).unwrap(),
        result(2, "ёж")
    );
    a.rollback().unwrap();
}

#[test]
fn ddl_before_publication_rejects_staged_results() {
    use std::sync::mpsc::sync_channel;
    for (action, pause_at) in [
        ("replace", Checkpoint::Publish),
        ("drop", Checkpoint::Publish),
        ("revoke", Checkpoint::Publish),
        ("drop", Checkpoint::Output),
        ("revoke", Checkpoint::Output),
    ] {
        let (db, mut admin, _) = setup();
        db.create_principal("ada").unwrap();
        let table = admin.table("app.t").unwrap();
        admin.grant(&table, "ada", &[Select]).unwrap();
        let mut a = db.open_session_as("ada").unwrap();
        let mut b = db.open_session_as("ada").unwrap();
        let body = BODY.replace("app.counter_pkg", "counter_pkg");
        b.execute_package_ddl(&SPEC.replace("app.", "")).unwrap();
        b.execute_package_ddl(&body).unwrap();
        let sql = CALL.replace("app.", "");
        let p = a.prepare_output(&sql).unwrap();
        a.dbms_output().enable();
        take(&mut a, &p, 1, 1, "ёж");
        a.dbms_output().put("start").unwrap();
        let (pause, paused) = sync_channel(0);
        let (resume, resumed) = sync_channel(0);
        std::thread::scope(|scope| {
            let join = scope.spawn(move || {
                paused.recv().unwrap();
                match action {
                    "replace" => {
                        b.execute_package_ddl(&body).unwrap();
                    }
                    "drop" => admin.execute_ddl("drop table app.t").unwrap(),
                    _ => admin.revoke(&table, "ada", &[Select]).unwrap(),
                }
                resume.send(()).unwrap();
            });
            let seen = Cell::new(false);
            let observe = move |point| {
                // Вторая граница Output непосредственно перед SELECT INTO.
                if point == pause_at && (point != Checkpoint::Output || seen.replace(true)) {
                    pause.send(()).unwrap();
                    resumed.recv().unwrap();
                }
                false
            };
            let execution = Execution::new(&observe, &|| false);
            let error = a
                .execute_output_with_diagnostics(&p, &binds(1), &execution)
                .unwrap_err();
            assert_eq!(error.error.code(), "STALE_PACKAGE");
            join.join().unwrap();
        });
        a.dbms_output().put_line("end").unwrap();
        lines(&mut a, &["ёж", "startend"]);
        if action == "replace" {
            let new = a.prepare_output(&sql).unwrap();
            take(&mut a, &new, 1, 1, "ёж");
        } else {
            rejected(a.prepare_output(&sql), "INVALID_PACKAGE");
        }
    }
}

#[test]
fn instance_limit_never_evicts_live_state() {
    let (_, mut a, mut b) = setup();
    let mut plans = Vec::new();
    for i in 0..65 {
        let name = format!("pkg{i}");
        b.execute_package_ddl(&SPEC.replace("counter_pkg", &name))
            .unwrap();
        b.execute_package_ddl(&BODY.replace("counter_pkg", &name))
            .unwrap();
        plans.push(
            a.prepare_output(&CALL.replace("counter_pkg", &name))
                .unwrap(),
        );
    }
    rejected(a.execute_output(&plans[64], &binds(42)), "NO_DATA_FOUND");
    for p in &plans[..64] {
        take(&mut a, p, 1, 1, "ёж");
    }
    rejected(
        a.execute_output(&plans[64], &binds(1)),
        "PACKAGE_STATE_LIMIT",
    );
    for p in &plans[..64] {
        take(&mut a, p, 1, 2, "ёж");
    }
    assert_eq!(a.dbms_output().get_lines(256).len(), 128);
    b.execute_package_ddl("alter package app.pkg0 compile body")
        .unwrap();
    take(&mut a, &plans[64], 1, 1, "ёж");
    rejected(a.execute_output(&plans[0], &binds(1)), "STALE_PACKAGE");
    take(&mut a, &plans[1], 1, 3, "ёж");
}

#[test]
fn byte_limit_counts_utf8_numbers_and_only_the_replacement_value() {
    let (_, mut a, mut b) = setup();
    let vars = (0..32)
        .map(|i| format!("v{i} varchar2(32767);"))
        .collect::<String>();
    let assignments = (0..32).map(|i| format!("v{i}:=x;")).collect::<String>();
    for pkg in ["p", "q"] {
        b.execute_package_ddl(&format!(
            "create package {pkg} as procedure fill(x in varchar2(32767)); end;"
        ))
        .unwrap();
        b.execute_package_ddl(&format!(
            "create package body {pkg} as {vars}
            procedure fill(x in varchar2(32767)) as begin {assignments} end; end;"
        ))
        .unwrap();
        let p = a
            .prepare_output(&format!("begin {pkg}.fill(:x); end;"))
            .unwrap();
        a.execute_output(&p, &[In(Text("a".repeat(32767)))])
            .unwrap();
    }
    // 2 МиБ − 64 × 32 767 = 64 байта. Счётчик занимает восемь.
    b.execute_package_ddl(
        "create package r as procedure keep(x in varchar2(100), k out number); end;",
    )
    .unwrap();
    b.execute_package_ddl(
        "create package body r as n number:=0; v varchar2(100); z number;
        procedure keep(x in varchar2(100), k out number) as
        begin v:=x; n:=n+1; k:=n; dbms_output.put_line('ok'); end; end;",
    )
    .unwrap();
    let p = a.prepare_output("begin r.keep(:x,:k); end;").unwrap();
    let exact = "ёж".repeat(14);
    let set =
        |s: &mut Session, value: &str| s.execute_output(&p, &[In(Text(value.into())), Out(8)]);
    assert_eq!(set(&mut a, &exact).unwrap(), [Number(1)]);
    let over = format!("{exact}x");
    rejected(set(&mut a, &over), "PACKAGE_STATE_LIMIT");
    assert_eq!(set(&mut a, &exact).unwrap(), [Number(2)]);
    lines(&mut a, &["ok", "ok"]);
    b.execute_package_ddl("alter package q compile body")
        .unwrap();
    assert_eq!(set(&mut a, &over).unwrap(), [Number(3)]);
}

#[test]
fn explicit_schemas_do_not_hide_packages_or_builtin_calls() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    for schema in ["IF", "DBMS_OUTPUT"] {
        db.create_schema(schema, "ALTORA").unwrap();
        s.execute_package_ddl(&format!(
            "create package {schema}.p as procedure f(n out number); end;"
        ))
        .unwrap();
        s.execute_package_ddl(&format!("create package body {schema}.p as procedure f(n out number) as begin n := 42; end; end;")).unwrap();
        let call = s
            .prepare_output(&format!("begin {schema} /* schema */ . p . f(:n); end;"))
            .unwrap();
        assert_eq!(s.execute_output(&call, &[Out(8)]).unwrap(), [Number(42)]);
    }
    let builtins = s
        .prepare_output("begin dbms_output.enable(null); sys.dbms_output.put_line('ok'); end;")
        .unwrap();
    s.execute_output(&builtins, &[]).unwrap();
    lines(&mut s, &["ok"]);
}

mod inventory {
    use super::*;

    const SPEC: &str = "create package inventory as
        procedure lookup(p_id in number, p_qty out number, p_empty in varchar2(16), p_text out varchar2(16));
        end;";
    const BODY: &str = "create package body inventory as
        procedure lookup(p_id in number, p_qty out number, p_empty in varchar2(16), p_text out varchar2(16)) as
        v_qty number;
        v_label varchar2(16);
        begin
            select qty, label into v_qty, v_label from altora.stock where id = p_id;
            p_qty := v_qty;
            if v_qty = 0 then p_text := p_empty; else p_text := v_label; end if;
        end;
        end;";
    const CALL: &str = "begin inventory.lookup(:p1,:p2,:p3,:p4); end;";
    const COMPILE: &str = "alter package inventory compile body";

    fn stock() -> (Arc<Instance>, Session) {
        let db = Instance::new(Database::new_typed().unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl("create table altora.stock(id number,qty number,label varchar2(16))")
            .unwrap();
        for (id, qty, label) in [
            (1, Number(7), "чай"),
            (2, Number(0), "кофе"),
            (3, Null, "сок"),
            (4, Number(1), "вода"),
            (4, Number(2), "вода"),
        ] {
            s.execute_insert(
                "insert into altora.stock values(:id,:qty,:label)",
                &[Number(id), qty, Text(label.into())],
            )
            .unwrap();
        }
        (db, s)
    }

    fn inputs(id: Value, empty: &str) -> [OutputBind; 4] {
        [In(id), Out(8), In(Text(empty.into())), Out(16)]
    }

    #[test]
    fn lookup_reuses_mixed_slots_after_empty_ambiguous_and_invalid_keys() {
        let (_, mut s) = stock();
        s.execute_package_ddl(SPEC).unwrap();
        assert_eq!(s.execute_package_ddl_status(BODY).unwrap().status, Valid);
        let (plan, kind) = s.prepare_with_output(CALL).unwrap();
        assert_eq!(kind, StatementKind::Output);
        for (id, empty, expected) in [
            (1, "нет", result(7, "чай")),
            (2, "нет", result(0, "нет")),
            (3, "нет", [Null, Text("сок".into())]),
            (2, "", [Number(0), Null]),
        ] {
            assert_eq!(
                s.execute_output_prepared(plan, &inputs(Number(id), empty))
                    .unwrap(),
                expected
            );
        }
        for (key, code) in [
            (Number(5), "NO_DATA_FOUND"),
            (Number(4), "TOO_MANY_ROWS"),
            (Null, "TYPE_MISMATCH"),
        ] {
            rejected(s.execute_output_prepared(plan, &inputs(key, "нет")), code);
            assert_eq!(
                s.execute_output_prepared(plan, &inputs(Number(1), "нет"))
                    .unwrap(),
                result(7, "чай")
            );
        }
        assert!(s.release_stmt(plan));
    }

    #[test]
    fn inventory_lookup_requires_select_and_new_plan_after_grant() {
        let (db, mut admin) = stock();
        db.create_principal("ada").unwrap();
        let mut owner = db.open_session_as("ada").unwrap();
        let table = admin.table("altora.stock").unwrap();
        admin.grant(&table, "ada", &[Metadata]).unwrap();
        owner.execute_package_ddl(SPEC).unwrap();
        assert_eq!(
            owner.execute_package_ddl_status(BODY).unwrap().status,
            Invalid
        );
        rejected(owner.prepare_with_output(CALL), "INVALID_PACKAGE");
        admin.grant(&table, "ada", &[Select]).unwrap();
        assert_eq!(
            owner.execute_package_ddl_status(COMPILE).unwrap().status,
            Valid
        );
        rejected(
            admin.prepare_with_output(&CALL.replace("inventory.", "ada.inventory.")),
            "NO_PACKAGE",
        );
        let args = inputs(Number(2), "нет");
        let (old, _) = owner.prepare_with_output(CALL).unwrap();
        assert_eq!(
            owner.execute_output_prepared(old, &args).unwrap(),
            result(0, "нет")
        );
        admin.revoke(&table, "ada", &[Select]).unwrap();
        rejected(owner.execute_output_prepared(old, &args), "STALE_PACKAGE");
        admin.grant(&table, "ada", &[Select]).unwrap();
        rejected(owner.prepare_with_output(CALL), "INVALID_PACKAGE");
        assert_eq!(
            owner.execute_package_ddl_status(COMPILE).unwrap().status,
            Valid
        );
        rejected(owner.execute_output_prepared(old, &args), "STALE_PACKAGE");
        let (new, _) = owner.prepare_with_output(CALL).unwrap();
        assert_eq!(
            owner.execute_output_prepared(new, &args).unwrap(),
            result(0, "нет")
        );
        assert!(owner.release_stmt(old));
        assert!(owner.release_stmt(new));
    }
}

mod integer_for {
    use super::*;

    fn session() -> Session {
        Instance::new(Database::new_typed().unwrap())
            .unwrap()
            .open_session()
            .unwrap()
    }

    #[track_caller]
    fn install(s: &mut Session, spec: &str, body: &str) {
        s.execute_package_ddl(spec).unwrap();
        let status = s.execute_package_ddl_status(body).unwrap();
        assert_eq!(status.status, Valid, "{:?}", status.diagnostic);
    }

    const SPEC: &str = "create package altora.stock_report as
        procedure totals(p_last in number, p_total out number, p_empty in varchar2(16), p_first out varchar2(16));
        end;";
    const BODY: &str = "create package body altora.stock_report as
        procedure totals(p_last in number, p_total out number, p_empty in varchar2(16), p_first out varchar2(16)) as
        v_qty number;
        v_label varchar2(16);
        v_total number := 0;
        begin
            p_first := p_empty;
            for i in reverse 1..p_last loop
                select qty, label into v_qty, v_label from altora.stock where id = i;
                if v_qty > 0 then
                    v_total := v_total + v_qty;
                    p_first := v_label;
                end if;
            end loop;
            p_total := v_total;
        end;
        end;";

    fn stock() -> Session {
        let mut s = session();
        s.execute_ddl("create table altora.stock(id number,qty number,label varchar2(16))")
            .unwrap();
        for (id, qty, label) in [
            (1, Number(7), "чай"),
            (2, Number(0), "кофе"),
            (3, Null, "сок"),
            (4, Number(5), "мёд"),
        ] {
            s.execute_insert(
                "insert into altora.stock values(:id,:qty,:label)",
                &[Number(id), qty, Text(label.into())],
            )
            .unwrap();
        }
        s
    }

    #[test]
    fn totals_follow_iteration_order_and_reset_locals_on_reuse() {
        for (direction, last) in [("reverse ", "чай"), ("", "мёд")] {
            let mut s = stock();
            install(&mut s, SPEC, &BODY.replace("reverse ", direction));
            let (plan, _) = s
                .prepare_with_output(
                    "begin altora.stock_report.totals(:n,:sum,:empty,:first); end;",
                )
                .unwrap();
            for (n, total, label) in [(4, 12, last), (3, 7, "чай"), (0, 0, "нет")] {
                let args = [In(Number(n)), Out(8), In(Text("нет".into())), Out(16)];
                assert_eq!(
                    s.execute_output_prepared(plan, &args).unwrap(),
                    result(total, label)
                );
            }
        }
    }

    #[test]
    fn filter_rejects_loop_index_named_like_a_column() {
        let mut s = stock();
        s.execute_package_ddl(SPEC).unwrap();
        let body = BODY
            .replace("for i in", "for qty in")
            .replace(
                "select qty, label into v_qty, v_label",
                "select label into v_label",
            )
            .replace("id = i", "id = qty");
        let status = s.execute_package_ddl_status(&body).unwrap();
        assert_eq!(status.status, Invalid);
        assert_eq!(status.diagnostic.unwrap().error.code(), "AMBIGUOUS_NAME");
    }

    fn add_item(s: &mut Session, id: i64, label: &str) {
        s.execute_insert(
            "insert into app.items values(:label,:id)",
            &[Text(label.into()), Number(id)],
        )
        .unwrap();
    }

    #[test]
    fn failed_iterations_and_cancellations_preserve_private_values_and_queue() {
        let mut s = session();
        // Индекс построен по первому столбцу. Поиск по id читает более
        // одной порции строк и даёт одну точку Scan на каждой итерации.
        s.execute_ddl("create table app.items(label varchar2(16), id number)")
            .unwrap();
        let labels = ["чай", "кофе", "сок", "мёд"];
        for (id, label) in (1..).zip(labels) {
            add_item(&mut s, id, label);
        }
        for _ in 0..300 {
            add_item(&mut s, 0, "фон");
        }
        install(
            &mut s,
            super::SPEC,
            "create or replace package body app.counter_pkg as
                visits number := 0;
                procedure take(p_id in number, p_n out number, p_text out varchar2(16)) as
                begin
                    for i in 1..p_id loop
                        select label into p_text from app.items where id = i;
                        visits := visits + 1;
                        p_n := visits;
                        dbms_output.put_line(p_text);
                    end loop;
                end;
             end;",
        );
        s.dbms_output().enable();
        let (plan, _) = s.prepare_with_output(CALL).unwrap();
        let mut visits = 0;
        let mut run = |s: &mut Session| {
            visits += 4;
            assert_eq!(
                s.execute_output_prepared(plan, &binds(4)).unwrap(),
                result(visits, "мёд")
            );
        };
        run(&mut s);
        let mut retry = |s: &mut Session| {
            lines(s, &labels);
            run(s);
        };

        rejected(s.execute_output_prepared(plan, &binds(5)), "NO_DATA_FOUND");
        retry(&mut s);
        add_item(&mut s, 5, "а");
        add_item(&mut s, 5, "б");
        rejected(s.execute_output_prepared(plan, &binds(5)), "TOO_MANY_ROWS");
        retry(&mut s);
        let mut small = binds(4);
        small[2] = Out("мёд".len() - 1);
        rejected(s.execute_output_prepared(plan, &small), "OUT_CAPACITY");
        retry(&mut s);

        for target in [
            Checkpoint::Output,
            Checkpoint::Scan,
            Checkpoint::Publish,
            Checkpoint::Apply,
        ] {
            let scans = Cell::new(0);
            let cancel = |point| {
                if point == Checkpoint::Scan {
                    scans.set(scans.get() + 1);
                }
                point == target && scans.get() >= 3
            };
            let execution = Execution::new(&cancel, &|| false);
            rejected(
                s.execute_output_prepared_with(plan, &binds(4), &execution),
                "CANCELLED",
            );
            retry(&mut s);
        }
        lines(&mut s, &labels);
    }

    #[test]
    fn one_assignment_per_iteration_spends_one_step_after_loop_entry() {
        for reverse in [false, true] {
            let mut s = session();
            let direction = if reverse { "reverse" } else { "" };
            install(
                &mut s,
                "create package p as procedure walk(lo in number, hi in number, v out number); end;",
                &format!("create package body p as
                    procedure walk(lo in number, hi in number, v out number) as
                    begin for i in {direction} lo..hi loop v := i; end loop; end; end;"),
            );
            let plan = s.prepare_output("begin p.walk(:lo,:hi,:v); end;").unwrap();
            let mut walk =
                |lo, hi| s.execute_output(&plan, &[In(Number(lo)), In(Number(hi)), Out(8)]);
            let expected = [Number(if reverse { 1 } else { 4095 })];
            assert_eq!(walk(1, 4095).unwrap(), expected);
            rejected(walk(1, 4096), "STEP_LIMIT");
            rejected(walk(i64::MIN, i64::MAX), "STEP_LIMIT");
            assert_eq!(walk(1, 4095).unwrap(), expected);
        }
    }

    #[test]
    fn nested_loops_share_budget_and_discard_changes_on_exhaustion() {
        let mut s = session();
        install(
            &mut s,
            "create package p as procedure walk(n in number, v out number); end;",
            "create package body p as
                visits number := 0;
                procedure walk(n in number, v out number) as
                begin
                    dbms_output.put_line('старт');
                    for i in 1..3 loop
                        for j in 1..n loop visits := visits + 1; end loop;
                    end loop;
                    v := visits;
                end;
             end;",
        );
        s.dbms_output().enable();
        let plan = s.prepare_output("begin p.walk(:n,:v); end;").unwrap();
        let args = |n| [In(Number(n)), Out(8)];
        // PUT_LINE, внешний FOR, три внутренних FOR и последнее присваивание.
        assert_eq!(
            s.execute_output(&plan, &args(1363)).unwrap(),
            [Number(4089)]
        );
        rejected(s.execute_output(&plan, &args(1364)), "STEP_LIMIT");
        lines(&mut s, &["старт"]);
        assert_eq!(
            s.execute_output(&plan, &args(1363)).unwrap(),
            [Number(8178)]
        );
        lines(&mut s, &["старт"]);
    }
}

mod exception_calls {
    use super::*;

    fn add(s: &mut Session, id: i64, label: &str) {
        s.execute_insert(
            "insert into app.items values(:label,:id)",
            &[Text(label.into()), Number(id)],
        )
        .unwrap();
    }

    #[track_caller]
    fn plan(code: &str) -> (Session, OutputPlan) {
        let mut s = Instance::new(Database::new_typed().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        s.execute_ddl("create table app.items(label varchar2(16), id number)")
            .unwrap();
        add(&mut s, 1, "чай");
        add(&mut s, 2, "а");
        add(&mut s, 2, "б");
        s.execute_package_ddl(SPEC).unwrap();
        let body = format!(
            "create package body app.counter_pkg as
            calls number := 0;
            procedure take(p_id in number, p_n out number, p_text out varchar2(16)) as
            {code}
            end take;
            end counter_pkg;"
        );
        let status = s.execute_package_ddl_status(&body).unwrap();
        assert_eq!(status.status, Valid, "{:?}", status.diagnostic);
        s.dbms_output().enable();
        let p = s.prepare_output(CALL).unwrap();
        (s, p)
    }

    #[test]
    fn both_handlers_leave_nested_loops_and_keep_the_last_successful_row() {
        let (mut s, p) = plan(
            "v_id number;
             completed number := 0;
             begin
                for i in 1..3 loop
                    for j in 1..3 loop
                        if completed = 4 then
                            select id, label into v_id, p_text from app.items where id = p_id;
                        else
                            select id, label into v_id, p_text from app.items where id = 1;
                        end if;
                        completed := completed + 1;
                        calls := calls + 1;
                        dbms_output.put_line(p_text);
                    end loop;
                    dbms_output.put_line('outer');
                end loop;
                p_n := calls;
                dbms_output.put_line('done');
             exception
                when no_data_found then
                    calls := calls + 10;
                    p_n := calls + completed + v_id;
                    dbms_output.put_line('missing');
                when too_many_rows then
                    calls := calls + 20;
                    p_n := calls + completed + v_id;
                    dbms_output.put_line('many');",
        );
        // При i=j=2 обе цели сохраняют строку (1, чай). В счётчике
        // остаются четыре успешные итерации и прибавка обработчика.
        s.dbms_output().put_line("before").unwrap();
        take(&mut s, &p, 3, 14 + 4 + 1, "чай");
        take(&mut s, &p, 2, 14 + 24 + 4 + 1, "чай");
        lines(
            &mut s,
            &[
                "before", "чай", "чай", "чай", "outer", "чай", "missing", "чай", "чай", "чай",
                "outer", "чай", "many",
            ],
        );
        take(&mut s, &p, 1, 14 + 24 + 9, "чай");
        lines(
            &mut s,
            &[
                "чай", "чай", "чай", "outer", "чай", "чай", "чай", "outer", "чай", "чай", "чай",
                "outer", "done",
            ],
        );
    }

    const FALLBACK: &str = "begin
        calls := calls + 1;
        dbms_output.put_line('main');
        select label into p_text from app.items where id = p_id;
        p_n := calls;
    exception when no_data_found then
        calls := calls + 10;
        dbms_output.put_line('handler');
        if p_id < 0 then
            select label into p_text from app.items where id = 2;
        end if;
        p_text := 'нет';
        p_n := calls;";

    #[track_caller]
    fn retry(s: &mut Session, p: &OutputPlan, expected: i64) {
        s.dbms_output().put_line("end").unwrap();
        lines(s, &["main", "handler", "startend"]);
        take(s, p, 3, expected, "нет");
    }

    #[test]
    fn unhandled_lookup_null_filter_and_short_out_discard_the_call() {
        let (mut s, p) = plan(FALLBACK);
        take(&mut s, &p, 3, 11, "нет");
        let mut short = binds(3);
        short[2] = Out("нет".len() - 1);
        for (args, code, next) in [
            (binds(2), "TOO_MANY_ROWS", 22),
            ([In(Null), Out(8), Out(16)], "TYPE_MISMATCH", 33),
            (short, "OUT_CAPACITY", 44),
        ] {
            s.dbms_output().put("start").unwrap();
            rejected(s.execute_output(&p, &args), code);
            retry(&mut s, &p, next);
        }
        lines(&mut s, &["main", "handler"]);
    }

    #[test]
    fn handler_failure_escapes_even_when_a_sibling_matches() {
        let (mut s, p) = plan(&format!(
            "{FALLBACK}
             when too_many_rows then
                p_n := calls;
                p_text := 'many';"
        ));
        take(&mut s, &p, 3, 11, "нет");
        s.dbms_output().put("start").unwrap();
        rejected(s.execute_output(&p, &binds(-1)), "TOO_MANY_ROWS");
        retry(&mut s, &p, 22);
        lines(&mut s, &["main", "handler"]);
        // Та же ошибка в основной части обрабатывается соседней ветвью.
        take(&mut s, &p, 2, 23, "many");
        lines(&mut s, &["main"]);
    }

    #[test]
    fn cancellation_during_read_handler_and_publication_discards_the_call() {
        let (mut s, p) = plan(FALLBACK);
        // Поиск по второму столбцу требует Scan даже при отсутствии строки.
        for _ in 0..300 {
            add(&mut s, 0, "фон");
        }
        take(&mut s, &p, 3, 11, "нет");
        for (target, next) in [
            (Checkpoint::Scan, 22),
            (Checkpoint::Output, 33),
            (Checkpoint::Publish, 44),
            (Checkpoint::Apply, 55),
        ] {
            s.dbms_output().put("start").unwrap();
            let scanned = Cell::new(false);
            let actions = Cell::new(0);
            let cancel = |point| {
                if point == Checkpoint::Scan {
                    scanned.set(true);
                }
                // После неудачного чтения дать обработчику изменить
                // счётчик и очередь. Остановиться перед его IF.
                if scanned.get() && point == Checkpoint::Output {
                    actions.set(actions.get() + 1);
                }
                point == target && (point != Checkpoint::Output || actions.get() == 3)
            };
            let execution = Execution::new(&cancel, &|| false);
            let err = s
                .execute_output_with_diagnostics(&p, &binds(3), &execution)
                .unwrap_err();
            assert_eq!(err.error.code(), "CANCELLED", "{target:?}");
            retry(&mut s, &p, next);
        }
        lines(&mut s, &["main", "handler"]);
    }

    #[test]
    fn last_handler_action_shares_the_step_limit() {
        let (mut s, p) = plan(
            "begin
                calls := calls + 1;
                dbms_output.put_line('main');
                for i in 1..p_id loop p_n := i; end loop;
                select label into p_text from app.items where id = 3;
             exception when no_data_found then
                calls := calls + 10;
                p_n := calls;
                p_text := 'нет';
                dbms_output.put_line('handler');",
        );
        // Четыре шага вне тела цикла в основной части и четыре в обработчике.
        take(&mut s, &p, 4088, 11, "нет");
        rejected(s.execute_output(&p, &binds(4089)), "STEP_LIMIT");
        lines(&mut s, &["main", "handler"]);
        take(&mut s, &p, 4088, 22, "нет");
        lines(&mut s, &["main", "handler"]);
    }

    #[test]
    fn last_handler_action_shares_the_utf8_byte_limit() {
        // После 64 присваиваний по 32 767 байт остаются 64 байта.
        // Один расходует основная часть, два — OUT, 61 — последняя строка.
        let chunk = "x".repeat(32767);
        let tail = format!("{}!", "я".repeat(30));
        let (mut s, p) = plan(&format!(
            "tmp varchar2(32767);
             begin
                calls := calls + 1;
                dbms_output.put_line('m');
                for i in 1..64 loop tmp := '{chunk}'; end loop;
                if p_id = 4 then dbms_output.put_line('x'); end if;
                select label into p_text from app.items where id = p_id;
             exception when no_data_found then
                calls := calls + 10;
                p_n := calls;
                p_text := 'ok';
                dbms_output.put_line('{tail}');",
        ));
        take(&mut s, &p, 3, 11, "ok");
        rejected(s.execute_output(&p, &binds(4)), "OUTPUT_LIMIT");
        lines(&mut s, &["m", &tail]);
        take(&mut s, &p, 3, 22, "ok");
        lines(&mut s, &["m", &tail]);
    }
}

mod while_calls {
    use super::*;

    fn add(s: &mut Session, id: i64, qty: Value) {
        s.execute_insert(
            "insert into altora.stock values(:qty,:id)",
            &[qty, Number(id)],
        )
        .unwrap();
    }

    fn stock() -> Session {
        let mut s = Instance::new(Database::new_typed().unwrap())
            .unwrap()
            .open_session()
            .unwrap();
        s.execute_ddl("create table altora.stock(qty number,id number)")
            .unwrap();
        for (id, qty) in [
            (1, Number(0)),
            (2, Null),
            (3, Number(7)),
            (4, Number(8)),
            (4, Number(9)),
        ] {
            add(&mut s, id, qty);
        }
        s.dbms_output().enable();
        s
    }

    #[track_caller]
    fn install(s: &mut Session, spec: &str, body: &str) {
        s.execute_package_ddl(spec).unwrap();
        let status = s.execute_package_ddl_status(body).unwrap();
        assert_eq!(status.status, Valid, "{:?}", status.diagnostic);
    }

    #[test]
    fn first_available_reuses_one_plan_across_bounds_errors_and_rollback() {
        let mut s = stock();
        install(
            &mut s,
            "create package altora.stock_search as
                procedure first_available(p_last in number, p_key out number, p_state out varchar2(16));
             end;",
            "create package body altora.stock_search as
                procedure first_available(p_last in number, p_key out number, p_state out varchar2(16)) as
                k number := 1;
                v_qty number;
                begin
                    while k <= p_last loop
                        select qty into v_qty from altora.stock where id = k;
                        if v_qty > 0 then p_key := k; end if;
                        exit when v_qty > 0;
                        k := k + 1;
                    end loop;
                    if p_key = k then p_state := 'найден'; else p_state := 'нет'; end if;
                exception
                    when no_data_found then p_state := 'пропуск';
                    when too_many_rows then p_state := 'дубль';
                end;
             end;",
        );
        let (plan, _) = s
            .prepare_with_output("begin altora.stock_search.first_available(:n,:k,:state); end;")
            .unwrap();
        let search = |s: &mut Session, n, key, state: &str| {
            let args = [In(n), Out(8), Out(16)];
            assert_eq!(
                s.execute_output_prepared(plan, &args).unwrap(),
                [key, Text(state.into())]
            );
        };
        search(&mut s, Number(4), Number(3), "найден");
        for n in [Number(2), Number(0), Null] {
            search(&mut s, n, Null, "нет");
        }
        search(&mut s, Number(3), Number(3), "найден");

        s.enable_transactions();
        let delete = s
            .prepare_dml("delete from altora.stock where id=2")
            .unwrap();
        let zero = s
            .prepare_dml("update altora.stock set qty=0 where id=3")
            .unwrap();
        s.savepoint("S").unwrap();
        assert_eq!(s.execute_dml(&delete, &[]), Ok(1));
        search(&mut s, Number(4), Null, "пропуск");
        s.rollback_to("S").unwrap();
        search(&mut s, Number(4), Number(3), "найден");
        add(&mut s, 2, Number(1));
        search(&mut s, Number(4), Null, "дубль");
        s.rollback_to("S").unwrap();
        search(&mut s, Number(4), Number(3), "найден");
        assert_eq!(s.execute_dml(&zero, &[]), Ok(1));
        search(&mut s, Number(4), Null, "дубль");
        s.rollback().unwrap();
        search(&mut s, Number(4), Number(3), "найден");
    }

    fn body(code: &str) -> String {
        format!(
            "create package body app.counter_pkg as
                calls number := 0;
                procedure take(p_id in number, p_n out number, p_text out varchar2(16)) as
                {code}
                end;
             end;"
        )
    }

    #[track_caller]
    fn counter(s: &mut Session, code: &str) -> OutputPlan {
        install(s, SPEC, &body(code));
        s.prepare_output(CALL).unwrap()
    }

    const NESTED: &str = "v_qty number;
        begin
            for i in 1..2 loop
                while i <= 2 loop
                    calls := calls + 1;
                    dbms_output.put_line('read');
                    select qty into v_qty from altora.stock where id = p_id;
                    exit when v_qty > 0;
                end loop;
                dbms_output.put_line('outer');
            end loop;
            p_n := calls;
            p_text := 'done';
        exception
            when no_data_found then
                while calls > 0 loop
                    calls := calls + 10;
                    dbms_output.put_line('missing');
                    exit when calls > 10;
                    dbms_output.put_line('skipped');
                end loop;
                p_n := calls;
                p_text := 'none';
            when too_many_rows then
                calls := calls + 20;
                dbms_output.put_line('many');
                p_n := calls;
                p_text := 'many';";

    #[test]
    fn exit_continues_outer_loop_but_lookup_errors_transfer_directly_to_handlers() {
        let mut s = stock();
        let p = counter(&mut s, NESTED);
        take(&mut s, &p, 3, 2, "done");
        take(&mut s, &p, 5, 13, "none");
        take(&mut s, &p, 4, 34, "many");
        lines(
            &mut s,
            &[
                "read", "outer", "read", "outer", "read", "missing", "read", "many",
            ],
        );
        take(&mut s, &p, 3, 36, "done");
        lines(&mut s, &["read", "outer", "read", "outer"]);
    }

    #[test]
    fn handler_exit_cannot_read_the_interrupted_for_index() {
        let mut s = stock();
        s.execute_package_ddl(SPEC).unwrap();
        let source = body(&NESTED.replace("exit when calls > 10", "exit when i > 0"));
        let status = s.execute_package_ddl_status(&source).unwrap();
        assert_eq!(status.status, Invalid);
        assert_eq!(status.diagnostic.unwrap().error.code(), "UNKNOWN_NAME");
    }

    const LIMITED: &str = "k number := 1;
        begin
            calls := calls + 1;
            dbms_output.put_line('main');
            for i in 1..2 loop
                while k = 1 loop
                    select qty into p_n from altora.stock where id = 5;
                    exit when i = 1;
                end loop;
            end loop;
        exception when no_data_found then
            while k = 1 loop
                calls := calls + 10;
                dbms_output.put_line('handler');
                if p_id < 0 then
                    select qty into p_n from altora.stock where id = 4;
                end if;
                for j in 1..p_id loop p_n := j; end loop;
                p_n := calls;
                p_text := 'нет';
                exit when p_id = 0;
                k := k + 1;
            end loop;
        when too_many_rows then
            p_text := 'sibling';";

    // 6 шагов до ошибки включительно, 10 в обработчике помимо присваиваний
    // в FOR. Шаг 4096 — повторная, ложная проверка WHILE перед публикацией.
    const FULL: i64 = 4080;

    #[track_caller]
    fn retry(s: &mut Session, p: &OutputPlan, next: i64) {
        s.dbms_output().put_line("end").unwrap();
        lines(s, &["main", "handler", "startend"]);
        take(s, p, FULL, next, "нет");
    }

    #[test]
    fn handler_failure_step_limit_and_short_out_leave_no_partial_results() {
        let mut s = stock();
        let p = counter(&mut s, LIMITED);
        take(&mut s, &p, FULL, 11, "нет");
        let mut short = binds(FULL);
        short[2] = Out("нет".len() - 1);
        for (args, error, next) in [
            (binds(-1), "TOO_MANY_ROWS", 22),
            (binds(FULL + 1), "STEP_LIMIT", 33),
            (short, "OUT_CAPACITY", 44),
        ] {
            s.dbms_output().put("start").unwrap();
            rejected(s.execute_output(&p, &args), error);
            retry(&mut s, &p, next);
        }
        lines(&mut s, &["main", "handler"]);
    }

    #[test]
    fn cancel_at_scan_final_condition_or_publication_discards_both_parts() {
        let mut s = stock();
        // Поиск по второму столбцу читает больше одной порции строк.
        for _ in 0..300 {
            add(&mut s, 0, Number(0));
        }
        let p = counter(&mut s, LIMITED);
        take(&mut s, &p, FULL, 11, "нет");
        for (target, next) in [
            (Checkpoint::Scan, 22),
            (Checkpoint::Output, 33),
            (Checkpoint::Publish, 44),
            (Checkpoint::Apply, 55),
        ] {
            s.dbms_output().put("start").unwrap();
            let steps = Cell::new(0);
            let cancel = |point| {
                if point == Checkpoint::Output {
                    steps.set(steps.get() + 1);
                }
                point == target && (point != Checkpoint::Output || steps.get() == 4096)
            };
            let execution = Execution::new(&cancel, &|| false);
            let err = s
                .execute_output_with_diagnostics(&p, &binds(FULL), &execution)
                .unwrap_err();
            assert_eq!(err.error.code(), "CANCELLED", "{target:?}");
            assert_eq!(
                steps.get(),
                if target == Checkpoint::Scan { 6 } else { 4096 }
            );
            retry(&mut s, &p, next);
        }
        lines(&mut s, &["main", "handler"]);
    }

    #[test]
    fn handler_and_main_loop_share_the_exact_utf8_byte_limit() {
        // 64 присваивания оставляют 64 байта. В основной части тратим
        // один, в обработчике ещё два на OUT и 61 на строку UTF-8.
        let chunk = "x".repeat(32767);
        let tail = format!("{}!", "я".repeat(30));
        let mut s = stock();
        let p = counter(
            &mut s,
            &format!(
                "tmp varchar2(32767);
                 k number := 0;
                 begin
                    calls := calls + 1;
                    dbms_output.put_line('m');
                    while k < 64 loop
                        tmp := '{chunk}';
                        k := k + 1;
                    end loop;
                    if p_id = 6 then dbms_output.put_line('x'); end if;
                    select qty into p_n from altora.stock where id = p_id;
                 exception when no_data_found then
                    while k = 64 loop
                        calls := calls + 10;
                        p_n := calls;
                        p_text := 'ok';
                        dbms_output.put_line('{tail}');
                        exit when k = 64;
                    end loop;"
            ),
        );
        take(&mut s, &p, 5, 11, "ok");
        rejected(s.execute_output(&p, &binds(6)), "OUTPUT_LIMIT");
        lines(&mut s, &["m", &tail]);
        take(&mut s, &p, 5, 22, "ok");
        lines(&mut s, &["m", &tail]);
    }

    #[test]
    fn for_charges_only_the_reached_if_elsif_and_assignment() {
        // 1 + 1365 × (IF + ELSIF + присваивание). Нет инициализаторов.
        for extra in ["", "p_text := 'extra';"] {
            let mut s = stock();
            install(
                &mut s,
                SPEC,
                &format!(
                    "create package body app.counter_pkg as
                        procedure take(p_id in number, p_n out number, p_text out varchar2(16)) as
                        begin
                            for i in 1..p_id loop
                                if i is null then p_n := 0;
                                elsif p_text is null then p_n := i;
                                elsif i is not null then p_n := -1;
                                else p_n := -2;
                                end if;
                            end loop;
                            {extra}
                        end;
                     end;"
                ),
            );
            let p = s.prepare_output(CALL).unwrap();
            let steps = Cell::new(0);
            let observe = |point| {
                if point == Checkpoint::Output {
                    steps.set(steps.get() + 1);
                }
                false
            };
            let execution = Execution::new(&observe, &|| false);
            let outcome = s.execute_output_with_diagnostics(&p, &binds(1365), &execution);
            if extra.is_empty() {
                assert_eq!(outcome.unwrap(), [Number(1365), Null]);
                assert_eq!(steps.get(), 4096);
            } else {
                assert_eq!(outcome.unwrap_err().error.code(), "STEP_LIMIT");
                assert_eq!(steps.get(), 4097);
                take(&mut s, &p, 1364, 1364, "extra");
            }
        }
    }

    // До SELECT включительно 74 шага. Обработчик добавляет 9 + p_id,
    // последний шаг — ложная проверка WHILE после присваивания p_text.
    const FULL_CONDITIONS: i64 = 4096 - 74 - 9;

    fn condition_plan(s: &mut Session, tail: &str) -> OutputPlan {
        // 64 × 32767 + 1 байт в основной части, 2 + 61 в обработчике.
        let chunk = "x".repeat(32767);
        counter(
            s,
            &format!(
                "tmp varchar2(32767);
                 begin
                    calls := calls + 1;
                    dbms_output.put_line('m');
                    while p_n is null loop
                        exit when p_id is null;
                        if p_text is not null then p_n := 0;
                        elsif p_id + 1 is null then p_n := -1;
                        else p_n := calls;
                        end if;
                    end loop;
                    for i in 1..64 loop tmp := '{chunk}'; end loop;
                    select qty into p_n from altora.stock where id = 5;
                 exception when no_data_found then
                    while p_text is null loop
                        calls := calls + 10;
                        if tmp is null then p_text := 'empty';
                        elsif p_id < 0 then
                            select qty into p_n from altora.stock where id = 4;
                        elsif p_id = 0 then dbms_output.put_line('x');
                        end if;
                        for j in 1..p_id loop p_n := calls; end loop;
                        p_text := 'ok';
                        dbms_output.put_line('{tail}');
                    end loop;"
            ),
        )
    }

    #[track_caller]
    fn retry_conditions(s: &mut Session, p: &OutputPlan, tail: &str, next: i64) {
        s.dbms_output().put_line("end").unwrap();
        lines(s, &["m", tail, "startend"]);
        take(s, p, FULL_CONDITIONS, next, "ok");
    }

    #[test]
    fn condition_failures_discard_both_parts_and_reset_both_budgets() {
        let mut s = stock();
        let tail = format!("{}!", "я".repeat(30));
        let p = condition_plan(&mut s, &tail);
        take(&mut s, &p, FULL_CONDITIONS, 11, "ok");
        let mut short = binds(FULL_CONDITIONS);
        short[2] = Out(1);
        for (args, code, next) in [
            (binds(i64::MAX), "NUMERIC_OVERFLOW", 22),
            (binds(-1), "TOO_MANY_ROWS", 33),
            (binds(0), "OUTPUT_LIMIT", 44),
            (binds(FULL_CONDITIONS + 1), "STEP_LIMIT", 55),
            (short, "OUT_CAPACITY", 66),
        ] {
            s.dbms_output().put("start").unwrap();
            rejected(s.execute_output(&p, &args), code);
            retry_conditions(&mut s, &p, &tail, next);
        }
        lines(&mut s, &["m", &tail]);
    }

    #[test]
    fn cancellation_before_condition_evaluation_and_publication_is_atomic() {
        let mut s = stock();
        for _ in 0..300 {
            add(&mut s, 0, Number(0));
        }
        let tail = format!("{}!", "я".repeat(30));
        let p = condition_plan(&mut s, &tail);
        take(&mut s, &p, FULL_CONDITIONS, 11, "ok");
        let mut next = 11;
        for (target, step, id) in [
            (Checkpoint::Output, 3, FULL_CONDITIONS), // WHILE
            (Checkpoint::Output, 4, FULL_CONDITIONS), // EXIT WHEN
            (Checkpoint::Output, 5, FULL_CONDITIONS), // IF
            (Checkpoint::Output, 6, i64::MAX),        // ELSIF до переполнения
            (Checkpoint::Output, 8, FULL_CONDITIONS), // повторный WHILE
            (Checkpoint::Scan, 74, FULL_CONDITIONS),
            (Checkpoint::Output, 78, FULL_CONDITIONS), // первый ELSIF обработчика
            (Checkpoint::Output, 79, FULL_CONDITIONS), // второй ELSIF
            (Checkpoint::Output, 4096, FULL_CONDITIONS), // последний WHILE
            (Checkpoint::Publish, 4096, FULL_CONDITIONS),
            (Checkpoint::Apply, 4096, FULL_CONDITIONS),
        ] {
            s.dbms_output().put("start").unwrap();
            let steps = Cell::new(0);
            let cancel = |point| {
                if point == Checkpoint::Output {
                    steps.set(steps.get() + 1);
                }
                point == target && steps.get() == step
            };
            let execution = Execution::new(&cancel, &|| false);
            let err = s
                .execute_output_with_diagnostics(&p, &binds(id), &execution)
                .unwrap_err();
            assert_eq!(err.error.code(), "CANCELLED", "{target:?} {step}");
            assert_eq!(steps.get(), step);
            next += 11;
            retry_conditions(&mut s, &p, &tail, next);
        }
        lines(&mut s, &["m", &tail]);
    }

    #[test]
    fn compound_conditions_share_command_depth_and_local_limits_with_handlers() {
        let s = stock();
        let spec = s.compile_package_specification(SPEC).unwrap();
        let compile = |code: &str| s.compile_package_body(&body(code), &spec);

        // IF и 509 ELSIF с присваиваниями, ELSE и три команды обработчиков.
        let actions = format!(
            "begin
                if p_id=1 or p_id=2 then p_n:=1;
                {}
                else p_n:=2; end if;
             exception when no_data_found then
                if not (p_id=0 and p_n=0) then p_n:=3; end if;
             when too_many_rows then p_n:=4;",
            "elsif p_id=0 and not (p_id=1 or p_n>0) then p_n:=0; ".repeat(509)
        );
        compile(&actions).unwrap();
        assert_eq!(
            compile(&format!("{actions} p_n:=5;"))
                .unwrap_err()
                .error
                .code(),
            "ACTION_LIMIT"
        );

        let nested = |depth, locals| {
            let vars = (0..locals)
                .map(|i| format!("v{i} number;"))
                .collect::<String>();
            format!(
                "{vars} begin p_n:=0;
                 exception when no_data_found then
                    {} for i in 1..2 loop
                        while i>0 and not (p_id is null or p_id=0) loop
                            exit when i=1 or i=2;
                        end loop;
                    end loop; {}",
                "if p_n=0 or p_n is null then ".repeat(depth),
                "end if; ".repeat(depth)
            )
        };
        compile(&nested(30, 63)).unwrap();
        for (depth, locals, code) in [(31, 63, "NESTING_LIMIT"), (30, 64, "LOCAL_LIMIT")] {
            assert_eq!(
                compile(&nested(depth, locals)).unwrap_err().error.code(),
                code
            );
        }
    }

    fn without_initializers(s: &mut Session, actions: &str) -> OutputPlan {
        install(
            s,
            SPEC,
            &format!(
                "create package body app.counter_pkg as
                    procedure take(p_id in number, p_n out number, p_text out varchar2(16)) as
                    begin {actions} end;
                 end;"
            ),
        );
        s.prepare_output(CALL).unwrap()
    }

    #[test]
    fn compound_exit_and_if_cost_one_step_each_in_for() {
        // 1 + 1365 × (EXIT WHEN + IF + присваивание) = 4096.
        for extra in ["", "p_text:='extra';"] {
            let mut s = stock();
            let p = without_initializers(
                &mut s,
                &format!(
                    "for i in 1..p_id loop
                         exit when i<1 or not (i<=p_id and p_text is null);
                         if i>0 and (i<=p_id or 1/0=0) then p_n:=i; end if;
                     end loop; {extra}"
                ),
            );
            let result = s.execute_output(&p, &binds(1365));
            if extra.is_empty() {
                assert_eq!(result.unwrap(), [Number(1365), Null]);
            } else {
                rejected(result, "STEP_LIMIT");
                take(&mut s, &p, 1364, 1364, "extra");
            }
        }
    }

    #[test]
    fn only_exit_skips_the_final_false_or_unknown_while_test() {
        let mut s = stock();
        let p = without_initializers(
            &mut s,
            "p_n:=0;
             while p_n<1365 or p_id=1365 loop
                p_n:=p_n+1;
                exit when p_n=1365 and p_id=1365;
             end loop;",
        );
        // На шаге 4096 EXIT WHEN даёт ложь, неизвестность или истину.
        for id in [Number(0), Null] {
            rejected(
                s.execute_output(&p, &[In(id), Out(8), Out(16)]),
                "STEP_LIMIT",
            );
        }
        assert_eq!(
            s.execute_output(&p, &binds(1365)).unwrap(),
            [Number(1365), Null]
        );
    }

    // 72 шага по SELECT включительно, в обработчике 6 + p_id.
    // Предикаты ELSIF читают один и тот же длинный текст при точном
    // заполнении бюджета: 64 × 32767 + 1 + 2 + 61 байт.
    const FULL_LOGIC: i64 = 4096 - 72 - 6;
    const TEXT_TESTS: usize = 1024;

    fn logic_plan(s: &mut Session, tail: &str) -> OutputPlan {
        let chunk = "x".repeat(32767);
        let tests = "tmp is not null and ".repeat(TEXT_TESTS);
        counter(
            s,
            &format!(
                "tmp varchar2(32767);
                 begin
                    calls:=calls+1;
                    dbms_output.put_line('m');
                    while p_n is null and not (p_id is null) loop
                        exit when p_id is null or p_id+1 is null;
                        p_n:=calls;
                    end loop;
                    for i in 1..64 loop tmp:='{chunk}'; end loop;
                    select qty into p_n from altora.stock where id=5;
                 exception when no_data_found then
                    calls:=calls+10;
                    if tmp is null or p_id<0 then
                        select qty into p_n from altora.stock where id=4;
                    elsif not (tmp is null or p_id=0) and {tests} (p_id-1)/(p_id-1)=1 then
                        for j in 1..p_id loop p_n:=calls; end loop;
                    else
                        dbms_output.put_line('x');
                    end if;
                    p_text:='ok';
                    dbms_output.put_line('{tail}');"
            ),
        )
    }

    #[track_caller]
    fn retry_logic(s: &mut Session, p: &OutputPlan, tail: &str, next: i64) {
        s.dbms_output().put_line("end").unwrap();
        lines(s, &["m", tail, "startend"]);
        take(s, p, FULL_LOGIC, next, "ok");
    }

    #[test]
    fn failed_compound_conditions_restore_state_lines_and_both_budgets() {
        let mut s = stock();
        let tail = format!("{}!", "я".repeat(30));
        let p = logic_plan(&mut s, &tail);
        take(&mut s, &p, FULL_LOGIC, 11, "ok");
        let mut short = binds(FULL_LOGIC);
        short[2] = Out(1);
        let mut next = 11;
        for (args, code) in [
            (binds(i64::MAX), "NUMERIC_OVERFLOW"),
            (binds(1), "DIVISION_BY_ZERO"),
            (binds(-1), "TOO_MANY_ROWS"),
            (binds(FULL_LOGIC + 1), "STEP_LIMIT"),
            (binds(0), "OUTPUT_LIMIT"),
            (short, "OUT_CAPACITY"),
        ] {
            s.dbms_output().put("start").unwrap();
            rejected(s.execute_output(&p, &args), code);
            next += 11;
            retry_logic(&mut s, &p, &tail, next);
        }
        lines(&mut s, &["m", &tail]);
    }

    #[test]
    fn cancel_between_predicates_during_scan_or_at_publication_then_reuse_plan() {
        let mut s = stock();
        for _ in 0..300 {
            add(&mut s, 0, Number(0));
        }
        let tail = format!("{}!", "я".repeat(30));
        let p = logic_plan(&mut s, &tail);
        let mut next = 11;
        take(&mut s, &p, FULL_LOGIC, next, "ok");

        // Считаем проверки отмены Output, а не шаги. На повторном WHILE
        // после ложного первого предиката второй уже не достигается.
        let checks = 4096 + 2 + 1 + 2 + TEXT_TESTS;
        for (target, at, id) in [
            (Checkpoint::Output, 3, FULL_LOGIC), // WHILE
            (Checkpoint::Output, 5, i64::MAX),   // EXIT WHEN
            (Checkpoint::Output, 6, i64::MAX),   // до переполнения
            (Checkpoint::Output, 8, FULL_LOGIC), // повторный WHILE
            (Checkpoint::Scan, 74, FULL_LOGIC),
            (Checkpoint::Output, 76, FULL_LOGIC), // IF обработчика
            (Checkpoint::Output, 78, FULL_LOGIC), // ELSIF
            (Checkpoint::Output, 79 + TEXT_TESTS / 2, 1),
            (Checkpoint::Output, 80 + TEXT_TESTS, 1), // до деления на ноль
            (Checkpoint::Publish, checks, FULL_LOGIC),
            (Checkpoint::Apply, checks, FULL_LOGIC),
        ] {
            s.dbms_output().put("start").unwrap();
            let seen = Cell::new(0);
            let cancel = |point| {
                if point == Checkpoint::Output {
                    seen.set(seen.get() + 1);
                }
                point == target && seen.get() == at
            };
            let execution = Execution::new(&cancel, &|| false);
            let err = s
                .execute_output_with_diagnostics(&p, &binds(id), &execution)
                .unwrap_err();
            assert_eq!(err.error.code(), "CANCELLED", "{target:?} {at}");
            assert_eq!(seen.get(), at);
            next += 11;
            retry_logic(&mut s, &p, &tail, next);
        }
        lines(&mut s, &["m", &tail]);
    }
}
