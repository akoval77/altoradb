//! Одни и те же скалярные области в процедуре и расширенном анонимном блоке.
use altora_core::{
    BindDirection, Database, Instance,
    OutputBind::{In, Out},
    PackageStatus, Session, Value,
    Value::{Null, Number, Text},
};

const SPEC: &str = "create package app.p as
    procedure run(n in number, r out number, t out varchar2(8)); end;";
const CALL: &str = "begin app.p.run(:n, :r, :t); end;";

fn session() -> Session {
    let mut s = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table app.items(id number, amount number, label varchar2(8))")
        .unwrap();
    s.execute_insert("insert into app.items values (2, 2, 'ok')", &[])
        .unwrap();
    s.execute_package_ddl(SPEC).unwrap();
    s
}

fn body(locals: &str, actions: &str) -> String {
    format!(
        "create package body app.p as seed number := 7;
        procedure run(n in number, r out number, t out varchar2(8)) as
        {locals} begin {actions} end run; end p;"
    )
}

fn anonymous(locals: &str, actions: &str) -> String {
    format!(
        "declare n number := :n; r number; t varchar2(8);
        {locals} begin {actions} :r := r; :t := t; end;"
    )
}

fn compare(locals: &str, actions: &str, expected: Result<[Value; 2], &str>) {
    let mut s = session();
    let created = s.execute_package_ddl(&body(locals, actions)).unwrap();
    assert_eq!(created.body.as_ref().unwrap().status, PackageStatus::Valid);
    let call = s.prepare_output(CALL).unwrap();
    let sql = anonymous(locals, actions);
    let block = s.prepare_extended_output(&sql).unwrap();
    for plan in [call, block] {
        for _ in 0..2 {
            let result = s.execute_output(&plan, &[In(Number(7)), Out(8), Out(8)]);
            assert_eq!(
                result.as_deref().map_err(|e| e.code()),
                expected.as_ref().map(|v| v.as_slice()).map_err(|e| *e)
            );
        }
    }
}

#[test]
fn inner_names_hide_outer_variables_in_expressions_assignments_where_and_into() {
    compare(
        "x number := n; v varchar2(8) := 'outside';",
        "declare X number := 1; V varchar2(2);
         begin
             begin x := X + 1; end;
             select amount, label into x, v from app.items where id = X;
             r := x;
             t := V;
         end;
         if x = 7 then t := v; else r := 0; end if;",
        Ok([Number(2), Text("outside".into())]),
    );
    compare(
        "x number := 7; v varchar2(8) := 'outside';",
        "declare x number := 2; v varchar2(2);
         begin
             select amount, label into x, v from app.items where id = x;
             t := v;
         end;
         r := x;",
        Ok([Number(7), Text("ok".into())]),
    );
}

#[test]
fn sibling_slots_use_the_current_width_and_start_null() {
    compare(
        "",
        "declare v varchar2(1); begin v := 'a'; end;
         declare v varchar2(8); begin v := 'long'; t := v; end;
         declare v number; begin r := v; end;",
        Ok([Null, Text("long".into())]),
    );
    compare(
        "",
        "declare v varchar2(8); begin v := 'long'; t := v; end;
         declare v varchar2(1); begin v := t; end;",
        Err("STRING_LENGTH"),
    );
}

#[test]
fn each_iteration_reinitializes_locals_in_source_order_and_exit_unwinds_them() {
    let mut s = session();
    let sql = body(
        "",
        "r := 0;
         for i in 1..5 loop
             declare x number; a number := i + 1; b number := a + 1; v varchar2(4);
             begin
                 if x is not null or v is not null then r := 1/0; end if;
                 x := b;
                 v := 'test';
                 r := r * 10 + x;
                 begin exit when i = 3; end;
             end;
         end loop;
         declare i varchar2(2) := 'ok'; begin t := i; end;",
    );
    s.execute_package_ddl(&sql).unwrap();
    let call = s.prepare_output(CALL).unwrap();
    assert_eq!(
        s.execute_output(&call, &[In(Number(7)), Out(8), Out(8)])
            .unwrap(),
        [Number(345), Text("ok".into())]
    );
}

#[test]
fn only_the_resolved_in_parameter_or_index_is_read_only() {
    let mut s = session();
    let sql = body(
        "",
        "for i in 1..1 loop
            declare n number; I number; seed number;
            begin
                n := 2;
                i := n;
                select amount, id into N, i from app.items where id = i;
                seed := n + i;
                r := seed;
            end;
            r := r + i + n + seed;
         end loop;",
    );
    s.execute_package_ddl(&sql).unwrap();
    let call = s.prepare_output(CALL).unwrap();
    assert_eq!(
        s.execute_output(&call, &[In(Number(7)), Out(8), Out(8)])
            .unwrap(),
        [Number(19), Null]
    );
    let spec = s.compile_package_specification(SPEC).unwrap();
    for (command, error) in [
        ("i := 1;", "WRITE_TO_INDEX"),
        ("select amount into i from app.items;", "WRITE_TO_INDEX"),
        ("N := 1;", "WRITE_TO_IN"),
        ("select amount into n from app.items;", "WRITE_TO_IN"),
        ("for X in 1..1 loop r := x; end loop;", "DUPLICATE_NAME"),
        ("for I in 1..1 loop r := i; end loop;", "DUPLICATE_NAME"),
    ] {
        let stmt = format!(
            "for i in 1..1 loop declare x number;
            begin declare n number; i number; begin i := 1; n := 2; end;
            {command} end; end loop;"
        );
        assert_eq!(
            s.compile_package_body(&body("", &stmt), &spec)
                .unwrap_err()
                .error
                .code(),
            error
        );
    }
}

#[test]
fn nested_declarations_do_not_escape_or_accept_duplicates() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for (actions, code) in [
        (
            "declare x number; X varchar2(8); begin r := 1; end;",
            "DUPLICATE_NAME",
        ),
        (
            "declare x number; begin x := 2; end; r := x;",
            "UNKNOWN_NAME",
        ),
        (
            "declare x number; begin x := 2; end; x := 3;",
            "UNKNOWN_NAME",
        ),
        (
            "declare x number; begin x := 2; end; select id into r from app.items where id = x;",
            "UNKNOWN_NAME",
        ),
        (
            "declare x number; begin x := 2; end; select id into x from app.items;",
            "UNKNOWN_NAME",
        ),
        (
            "declare x number := y; y number; begin r := x; end;",
            "UNKNOWN_NAME",
        ),
    ] {
        let err = s
            .compile_package_body(&body("", actions), &spec)
            .unwrap_err();
        assert_eq!(err.error.code(), code);
        let err = s
            .prepare_extended_output(&anonymous("", actions))
            .unwrap_err();
        assert_eq!(err.error.code(), code);
    }
}

#[test]
fn both_ddl_passes_and_extended_parser_require_complete_nonempty_blocks() {
    let mut s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for actions in [
        "begin end;",
        "declare begin r := 1; end;",
        "declare x number; begin end;",
        "declare x number; r := 1; end;",
        "begin r := 1; end named;",
        "begin r := 1;",
        "begin r := 1; end",
    ] {
        let sql = body("", actions);
        assert_eq!(s.execute_package_ddl(&sql).unwrap_err().code(), "SYNTAX");
        assert_eq!(
            s.compile_package_body(&sql, &spec)
                .unwrap_err()
                .error
                .code(),
            "SYNTAX"
        );
        assert_eq!(
            s.prepare_extended_output(&anonymous("", actions))
                .unwrap_err()
                .error
                .code(),
            "SYNTAX"
        );
    }
}

#[test]
fn extended_preparation_is_opt_in_and_preserves_separate_forms() {
    let mut s = session();
    for sql in [
        "begin begin :z := 2; end; end;",
        "begin declare v number := 2; begin :z := v; end; end;",
    ] {
        assert!(s.prepare_output(sql).is_err());
        assert!(s.prepare_output_with_diagnostics(sql).is_err());
        assert!(s.prepare_with_output(sql).is_err());
        let plan = s.prepare_extended_output(sql).unwrap();
        assert_eq!(s.execute_output(&plan, &[Out(8)]).unwrap(), [Number(2)]);
    }
    let err = s
        .prepare_extended_output("begin\r\n  /* ё */ begin r := 0; end; end;")
        .unwrap_err();
    assert_eq!(
        (err.error.code(), err.line, err.column),
        ("UNKNOWN_NAME", 2, 17)
    );

    s.execute_package_ddl(&body("", "r := n;")).unwrap();
    s.prepare_extended_output(CALL).unwrap();
    s.prepare_extended_output("declare a dbms_output.chararr; begin :n := 1; end;")
        .unwrap();
    for sql in [
        "declare a dbms_output.chararr; begin begin :n := 1; end; end;",
        "begin declare a dbms_output.chararr; begin :n := 1; end; end;",
        "begin begin app.p.run(:n,:r,:t); end; end;",
        "begin app.p.run(:n,:r,:t); begin :n := 1; end; end;",
    ] {
        assert!(s.prepare_extended_output(sql).is_err());
    }
}

#[test]
fn bind_inference_does_not_revisit_closed_or_reused_slots() {
    let mut s = session();
    let plan = s
        .prepare_extended_output(
            "begin
           declare x number; begin x := :input; :a := x; end;
           declare x varchar2(8); begin x := :text; :b := x; end;
           :a := :a + 1;
         end;",
        )
        .unwrap();
    assert_eq!(
        plan.params()
            .iter()
            .map(|p| p.direction)
            .collect::<Vec<_>>(),
        [
            BindDirection::In,
            BindDirection::Out,
            BindDirection::In,
            BindDirection::Out
        ]
    );
    assert_eq!(
        s.execute_output(
            &plan,
            &[In(Number(2)), Out(8), In(Text("ok".into())), Out(8)]
        )
        .unwrap(),
        [Number(3), Text("ok".into())]
    );
}

#[test]
fn nesting_counts_blocks_and_if_but_not_the_outer_wrapper() {
    let mut s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let nested = |n| {
        format!(
            "{} if n = 7 then r := n; end if; {}",
            "begin ".repeat(n),
            "end; ".repeat(n)
        )
    };
    compare("", &nested(31), Ok([Number(7), Null]));
    let sql = body("", &nested(32));
    assert_eq!(
        s.execute_package_ddl(&sql).unwrap_err().code(),
        "NESTING_LIMIT"
    );
    assert_eq!(
        s.compile_package_body(&sql, &spec)
            .unwrap_err()
            .error
            .code(),
        "NESTING_LIMIT"
    );
    assert_eq!(
        s.prepare_extended_output(&anonymous("", &nested(32)))
            .unwrap_err()
            .error
            .code(),
        "NESTING_LIMIT"
    );
}

#[test]
fn siblings_release_local_capacity_and_active_indices_count_towards_it() {
    let mut s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let locals = (0..62).map(|i| format!("v{i} number;")).collect::<String>();
    let blocks = "declare y number := i; begin r := y; end;".repeat(3);
    let actions = format!("for i in 1..1 loop {blocks} end loop;");
    s.execute_package_ddl(&body(&locals, &actions)).unwrap();
    let call = s.prepare_output(CALL).unwrap();
    assert_eq!(
        s.execute_output(&call, &[In(Number(7)), Out(8), Out(8)])
            .unwrap(),
        [Number(1), Null]
    );
    let sql = body(&format!("{locals} more number;"), &actions);
    assert_eq!(
        s.compile_package_body(&sql, &spec)
            .unwrap_err()
            .error
            .code(),
        "LOCAL_LIMIT"
    );

    let anon = |extra: &str| {
        format!(
            "declare {locals} x number := 1; {extra} begin
        declare y number := x; begin :r := y; end;
        declare y number := :r + 1; begin :r := y; end;
        end;"
        )
    };
    let plan = s.prepare_extended_output(&anon("")).unwrap();
    assert_eq!(s.execute_output(&plan, &[Out(8)]).unwrap(), [Number(2)]);
    assert_eq!(
        s.prepare_extended_output(&anon("more number;"))
            .unwrap_err()
            .error
            .code(),
        "LOCAL_LIMIT"
    );
}

#[test]
fn outer_handler_reuses_slots_released_by_error() {
    let mut s = session();
    let actions = "declare x varchar2(1) := 'a';
        begin select label into x from app.items where id = n; end;
        exception when no_data_found then
            declare x varchar2(8); begin t := x; x := 'long'; r := n; end;";
    s.execute_package_ddl(&body("", actions)).unwrap();
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(
        s.execute_output(&plan, &[In(Number(7)), Out(8), Out(8)])
            .unwrap(),
        [Number(7), Null]
    );

    let plan = s
        .prepare_extended_output(
            "begin
            declare x varchar2(1) := 'a';
            begin select label into x from app.items where id = 7; end;
         exception when no_data_found then
            declare x varchar2(8); begin :before := x; x := 'long'; :after := x; end;
         end;",
        )
        .unwrap();
    assert_eq!(
        s.execute_output(&plan, &[Out(8), Out(8)]).unwrap(),
        [Null, Text("long".into())]
    );
}
