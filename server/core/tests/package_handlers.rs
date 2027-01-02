//! Обработчики внешних и вложенных блоков.
use altora_core::{
    BindDirection, Database, Execution, Instance,
    OutputBind::{In, InOut, Out},
    PackageStatus, Session,
    Value::{Null, Number, Text},
};

fn session() -> Session {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.stock(id number, qty number)")
        .unwrap();
    for row in ["1,7", "2,0", "3,null", "4,2", "4,3"] {
        s.execute_insert(&format!("insert into app.stock values ({row})"), &[])
            .unwrap();
    }
    s
}

const SPEC: &str = "create package app.stock_status as
    procedure lookup(k in number, amount out number, status out varchar2(16));
    procedure plain(k in number, amount out number);
end;";

const BODY: &str = "create package body app.stock_status as
    procedure lookup(k in number, amount out number, status out varchar2(16)) as
    begin
        select qty into amount from app.stock where id = k;
        status := 'found';
    exception
        when too_many_rows then amount := null; status := 'many';
        when no_data_found then amount := null; status := 'missing';
    end;
    procedure plain(k in number, amount out number) as
    begin
        select qty into amount from app.stock where id = k;
    end;
end;";

#[test]
fn lookup_distinguishes_success_null_missing_and_duplicates() {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    let pkg = s.execute_package_ddl(BODY).unwrap();
    assert_eq!(pkg.body.as_ref().unwrap().status, PackageStatus::Valid);
    let lookup = s
        .prepare_output("begin app.stock_status.lookup(:k,:qty,:status); end;")
        .unwrap();
    let plain = s
        .prepare_output("begin app.stock_status.plain(:k,:qty); end;")
        .unwrap();
    for (k, qty, status) in [
        (9, Null, "missing"),
        (1, Number(7), "found"),
        (4, Null, "many"),
        (2, Number(0), "found"),
        (3, Null, "found"),
        (1, Number(7), "found"),
    ] {
        assert_eq!(
            s.execute_output(&lookup, &[In(Number(k)), Out(8), Out(16)])
                .unwrap(),
            [qty, Text(status.into())]
        );
    }
    for (k, code) in [(9, "NO_DATA_FOUND"), (4, "TOO_MANY_ROWS")] {
        assert_eq!(
            s.execute_output(&plain, &[In(Number(k)), Out(8)])
                .unwrap_err()
                .code(),
            code
        );
    }
}

fn with_handler(locals: &str, actions: &str, handler: &str) -> String {
    format!(
        "create package body app.p as
    procedure run(k in number, v out number) as {locals}
    begin {actions} exception when no_data_found then {handler} end;
    end;"
    )
}
const RUN: &str = "create package app.p as procedure run(k in number, v out number); end;";

#[test]
fn compiler_checks_skipped_handlers_and_for_index_scope() {
    let s = session();
    let spec = s.compile_package_specification(RUN).unwrap();
    for (handler, code) in [
        ("v := i;", "UNKNOWN_NAME"),
        ("v := 'bad';", "TYPE_MISMATCH"),
        ("k := 0;", "WRITE_TO_IN"),
        ("select qty into k from app.stock;", "WRITE_TO_IN"),
    ] {
        let sql = with_handler("", "for i in 1..2 loop v := i; end loop;", handler);
        assert_eq!(
            s.compile_package_body(&sql, &spec)
                .unwrap_err()
                .error
                .code(),
            code
        );
    }
}

#[test]
fn handler_uses_its_own_index_slots_and_the_same_static_limits() {
    let mut s = session();
    let spec = s.compile_package_specification(RUN).unwrap();
    let locals = (0..63).map(|i| format!("v{i} number;")).collect::<String>();
    let action = "select qty into v from app.stock where id = k;";
    let branch = "for i in 1..2 loop v := i; end loop;";
    let many = "v:=0;".repeat(1021);
    let sql = with_handler(&locals, action, &format!("{many}{branch}"));
    s.execute_package_ddl(RUN).unwrap();
    let info = s.execute_package_ddl(&sql).unwrap();
    assert_eq!(info.body.as_ref().unwrap().status, PackageStatus::Valid);
    let plan = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
    assert_eq!(
        s.execute_output(&plan, &[In(Number(9)), Out(8)]).unwrap(),
        [Number(2)]
    );
    for (source, code) in [
        (
            with_handler(&locals, action, &format!("{many}{branch}v:=1;")),
            "ACTION_LIMIT",
        ),
        (
            with_handler(&format!("{locals} extra number;"), action, branch),
            "LOCAL_LIMIT",
        ),
    ] {
        assert_eq!(
            s.compile_package_body(&source, &spec)
                .unwrap_err()
                .error
                .code(),
            code
        );
    }
    let nested = |n| {
        with_handler(
            "",
            action,
            &format!(
                "{}{}{}",
                "if k > 0 then ".repeat(n),
                branch,
                "end if;".repeat(n)
            ),
        )
    };
    s.compile_package_body(&nested(31), &spec).unwrap();
    assert_eq!(
        s.compile_package_body(&nested(32), &spec)
            .unwrap_err()
            .error
            .code(),
        "NESTING_LIMIT"
    );
}

fn nested_body(actions: &str) -> String {
    format!(
        "create package body app.p as
        procedure run(k in number, v out number) as
        begin {} end; end;",
        actions.replace("result", "v")
    )
}

fn nested_block(actions: &str) -> String {
    format!(
        "declare k number := :k; begin {} end;",
        actions.replace("result", ":v")
    )
}

fn check_nested(actions: &str, cases: &[(i64, i64)]) {
    let mut s = session();
    s.execute_package_ddl(RUN).unwrap();
    let body = s.execute_package_ddl(&nested_body(actions)).unwrap();
    assert_eq!(body.body.as_ref().unwrap().status, PackageStatus::Valid);
    let call = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
    let block = s.prepare_extended_output(&nested_block(actions)).unwrap();
    for plan in [call, block] {
        for &(key, expected) in cases {
            assert_eq!(
                s.execute_output(&plan, &[In(Number(key)), Out(8)]).unwrap(),
                [Number(expected)]
            );
        }
    }
}

#[test]
fn inner_handler_keeps_locals_and_failed_into_targets_then_resumes_after_end() {
    let missing = "when no_data_found then result := x + y;";
    let many = "when too_many_rows then result := x * 10 + y;";
    for (first, second) in [(missing, many), (many, missing)] {
        let actions = format!(
            "declare x number := 101; y number := 202;
            begin
                select id, qty into x, y from app.stock where id = k;
                result := x + y;
            exception {first} {second}
            end;
            result := result + 1;
            exception when no_data_found then result := -1;
                      when too_many_rows then result := -2;"
        );
        check_nested(&actions, &[(1, 9), (9, 304), (4, 1213)]);
    }
}

#[test]
fn nonmatching_handler_defers_to_nearest_enclosing_block() {
    check_nested(
        "begin
            begin
                select qty into result from app.stock where id = k;
            exception when no_data_found then result := 10;
            end;
            result := result + 100;
         exception when too_many_rows then result := 20;
         end;
         result := result + 1;
         exception when too_many_rows then result := -1;",
        &[(1, 108), (4, 21), (9, 111)],
    );
}

#[test]
fn error_in_handler_skips_its_sibling_even_if_it_matches() {
    check_nested(
        "result := 0;
         begin
             select qty into result from app.stock where id = k;
         exception
             when no_data_found then
                 result := 50;
                 select qty into result from app.stock where id = 4;
                 result := 1 / 0;
             when too_many_rows then result := 100;
         end;
         result := result + 1;
         exception when too_many_rows then result := result + 10;",
        &[(9, 60), (4, 101), (1, 8)],
    );
}

#[test]
fn errors_point_to_original_statement_or_call_even_during_unwinding() {
    for (actions, key, code, line) in [
        ("begin\r\n/* ё */ select qty into result from app.stock where id = k;\r\n
          exception when no_data_found then result := 0; end;",
          4, "TOO_MANY_ROWS", 2),
        ("begin select qty into result from app.stock where id = k;\r\n\
          exception when too_many_rows then\r\n/* ё */ select qty into result from app.stock where id = 9;
          when no_data_found then result := 1; end;",
          4, "NO_DATA_FOUND", 3),
        ("declare\r\n/* ё */ x number := 1/0;
          begin result := x;
          exception when no_data_found then result := 1;
                    when too_many_rows then result := 2; end;",
          1, "DIVISION_BY_ZERO", 2),
    ] {
        let mut s = session();
        s.execute_package_ddl(RUN).unwrap();
        s.execute_package_ddl(&nested_body(actions)).unwrap();
        let call = s.prepare_output("begin\r\n  /*ё*/ app.p.run(:k,:v); end;").unwrap();
        let block = s.prepare_extended_output(&nested_block(actions)).unwrap();
        for (plan, expected) in [(block, line), (call, 2)] {
            let e = s.execute_output_with_diagnostics(
                &plan, &[In(Number(key)), Out(8)], &Execution::default()
            ).unwrap_err();
            assert_eq!((e.error.code(), e.line, e.column), (code, expected, 9));
        }
    }
}

#[test]
fn nested_handlers_must_be_nonempty_unique_and_known_in_both_passes() {
    let mut s = session();
    s.execute_package_ddl(RUN).unwrap();
    let spec = s.compile_package_specification(RUN).unwrap();
    for handlers in [
        "",
        "when no_data_found then",
        "when too_many_rows then when no_data_found then result := 1;",
        "when no_data_found then result := 1; when too_many_rows then",
        "when too_many_rows then result := 1; when TOO_MANY_ROWS then result := 2;",
        "when no_data_found then result := 1; when NO_DATA_FOUND then result := 2;",
        "when dup_val_on_index then result := 1; when Dup_Val_On_Index then result := 2;",
        "when duplicate_key then result := 1;",
        "when dup_val_on_index or no_data_found then result := 1;",
        "when others then result := 1;",
        "when no_data_found or too_many_rows then result := 1;",
    ] {
        let actions = format!("begin result := 7; exception {handlers} end;");
        let sql = nested_body(&actions);
        assert_eq!(s.execute_package_ddl(&sql).unwrap_err().code(), "SYNTAX");
        assert_eq!(
            s.compile_package_body(&sql, &spec)
                .unwrap_err()
                .error
                .code(),
            "SYNTAX"
        );
        assert_eq!(
            s.prepare_extended_output(&nested_block(&actions))
                .unwrap_err()
                .error
                .code(),
            "SYNTAX"
        );
    }
    let bad = "begin result := 7; exception when no_data_found then result := missing; end;";
    assert_eq!(
        s.compile_package_body(&nested_body(bad), &spec)
            .unwrap_err()
            .error
            .code(),
        "UNKNOWN_NAME"
    );
    assert_eq!(
        s.prepare_extended_output(&nested_block(bad))
            .unwrap_err()
            .error
            .code(),
        "UNKNOWN_NAME"
    );
    let valid = "begin result := 7; exception when no_data_found then result := 1; end;";
    assert!(s.prepare_output(&nested_block(valid)).is_err());
    s.prepare_extended_output(&nested_block(valid)).unwrap();
}

#[test]
fn after_end_only_writes_on_every_successful_path_are_guaranteed() {
    let mut s = session();
    for (handler, direction, missing) in [
        (":x := 30;", BindDirection::Out, 31),
        ("v := 30;", BindDirection::InOut, 41),
    ] {
        let sql = format!(
            "declare v number; begin
            begin select qty into :x from app.stock where id = :k;
            exception when no_data_found then {handler}
            end;
            :x := :x + 1;
            end;"
        );
        let plan = s.prepare_extended_output(&sql).unwrap();
        assert_eq!(plan.params()[0].direction, direction);
        for (key, expected) in [(9, missing), (1, 8)] {
            let bind = if direction == BindDirection::Out {
                Out(8)
            } else {
                InOut(Number(40), 8)
            };
            assert_eq!(
                s.execute_output(&plan, &[bind, In(Number(key))]).unwrap(),
                [Number(expected)]
            );
        }
    }
}

#[test]
fn every_select_contributes_the_writes_before_its_own_into() {
    let mut s = session();
    for (prefix, direction, bind, expected) in [
        ("", BindDirection::InOut, InOut(Number(40), 8), 41),
        (":x := 20;", BindDirection::Out, Out(8), 21),
    ] {
        let sql = format!(
            "declare v number; begin
            {prefix}
            begin
                select qty into :x from app.stock where id = 9;
                :x := 10;
                select qty into v from app.stock where id = 9;
            exception when no_data_found then :x := :x + 1;
            end;
            end;"
        );
        let plan = s.prepare_extended_output(&sql).unwrap();
        assert_eq!(plan.params()[0].direction, direction);
        assert_eq!(
            s.execute_output(&plan, &[bind]).unwrap(),
            [Number(expected)]
        );
    }
}

#[test]
fn propagation_tracks_each_exception_separately_including_select_in_handler() {
    let mut s = session();
    // NO_DATA_FOUND из первого SELECT всегда перехватывается.
    // До внешнего WHEN это исключение доходит только после записи 20.
    // TOO_MANY_ROWS может возникнуть и до записи, и после неё.
    for (code, direction, key, bind, expected) in [
        ("no_data_found", BindDirection::Out, 9, Out(8), 21),
        (
            "too_many_rows",
            BindDirection::InOut,
            4,
            InOut(Number(40), 8),
            41,
        ),
    ] {
        let sql = format!(
            "begin
             begin
                 select qty into :x from app.stock where id = :k;
             exception when no_data_found then
                 :x := 20;
                 select qty into :x from app.stock where id = :k;
             end;
             exception when {code} then :x := :x + 1;
             end;"
        );
        let plan = s.prepare_extended_output(&sql).unwrap();
        assert_eq!(plan.params()[0].direction, direction);
        assert_eq!(
            s.execute_output(&plan, &[bind, In(Number(key))]).unwrap(),
            [Number(expected)]
        );
    }
}

#[test]
fn unreachable_handler_does_not_create_a_path_to_a_read_or_outer_handler() {
    let mut s = session();
    let sql = "declare v number; begin
         begin
             begin select qty into :x from app.stock where id = 1;
             exception when no_data_found then :x := 10;
             end;
         exception when no_data_found then
             select qty into v from app.stock where id = :x;
         end;
         :x := :x + 1;
         exception when no_data_found then :x := :x + 10;
         end;";
    let plan = s.prepare_extended_output(sql).unwrap();
    assert_eq!(plan.params()[0].direction, BindDirection::Out);
    assert_eq!(s.execute_output(&plan, &[Out(8)]).unwrap(), [Number(8)]);
}

#[test]
fn legacy_preparation_keeps_its_conservative_directions() {
    let s = session();
    for sql in [
        "begin :x := 1; exception when no_data_found then :x := :x + 1; end;",
        "begin dbms_output.get_line(:text, :x); :x := :x + 1; end;",
    ] {
        let legacy = s.prepare_output(sql).unwrap();
        let extended = s.prepare_extended_output(sql).unwrap();
        let direction = |plan: &altora_core::OutputPlan| {
            plan.params()
                .iter()
                .find(|p| p.name == "X")
                .unwrap()
                .direction
        };
        assert_eq!(direction(&legacy), BindDirection::InOut);
        assert_eq!(direction(&extended), BindDirection::Out);
    }
}

#[test]
fn nested_handlers_share_the_depth_limit_with_their_bodies() {
    let nested = |count| {
        format!(
            "{} result := 7; {}",
            "begin select qty into result from app.stock where id = k;
         exception when no_data_found then "
                .repeat(count),
            " end;".repeat(count)
        )
    };
    check_nested(&nested(32), &[(9, 7)]);
    let mut s = session();
    s.execute_package_ddl(RUN).unwrap();
    let spec = s.compile_package_specification(RUN).unwrap();
    let source = nested_body(&nested(33));
    assert_eq!(
        s.execute_package_ddl(&source).unwrap_err().code(),
        "NESTING_LIMIT"
    );
    assert_eq!(
        s.compile_package_body(&source, &spec)
            .unwrap_err()
            .error
            .code(),
        "NESTING_LIMIT"
    );
    assert_eq!(
        s.prepare_extended_output(&nested_block(&nested(33)))
            .unwrap_err()
            .error
            .code(),
        "NESTING_LIMIT"
    );
}

#[test]
fn raise_uses_the_nearest_handler_and_leaves_a_failing_handler_for_both_executors() {
    for locals in ["", "procedure unused is begin return; end;"] {
        let mut s = session();
        s.execute_package_ddl(RUN).unwrap();
        let body = with_handler(
            locals,
            "v := 10;
             begin
               if k = 1 then
                 declare x number := 2; begin
                   RaIsE /* ёж */ no_data_found;
                   v := -1;
                 exception when no_data_found then v := v + x; end;
               elsif k = 2 then
                 raise no_data_found;
               elsif k = 3 then
                 select qty into v from app.stock where id = 4;
               end if;
               v := v + 1;
             exception
               when too_many_rows then v := 30; raise no_data_found;
               when no_data_found then v := 20; raise no_data_found;
             end;
             v := v + 100;",
            "v := v + 1000;",
        );
        let status = s.execute_package_ddl_status(&body).unwrap();
        assert_eq!(
            status.status,
            PackageStatus::Valid,
            "{:?}",
            status.diagnostic
        );
        let call = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
        for (k, expected) in [(1, 113), (2, 1020), (3, 1030), (4, 111)] {
            assert_eq!(
                s.execute_output(&call, &[In(Number(k)), Out(8)]).unwrap(),
                [Number(expected)]
            );
        }
    }
}

#[test]
fn raise_unwinds_a_helper_without_copying_out_and_preserves_its_identifier() {
    let mut s = session();
    s.execute_package_ddl(RUN).unwrap();
    let body = with_handler(
        "procedure raise(x out number) is begin x := 500; raise no_data_found; end raise;",
        "v := k; raise /* no_data_found */ (v); v := -1;",
        "v := v + 1;",
    );
    s.execute_package_ddl(&body).unwrap();
    let plan = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
    assert_eq!(
        s.execute_output(&plan, &[In(Number(6)), Out(8)]).unwrap(),
        [Number(7)]
    );
}

#[test]
fn raise_is_one_step_in_both_executors() {
    for locals in ["", "procedure unused is begin return; end;"] {
        let mut s = session();
        s.execute_package_ddl(RUN).unwrap();
        let body = with_handler(
            locals,
            "for i in 1..k loop v := i; end loop; raise no_data_found;",
            "v := v + 1;",
        );
        s.execute_package_ddl(&body).unwrap();
        let plan = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
        // Вход в FOR, k присваиваний, RAISE и команда обработчика.
        assert_eq!(
            s.execute_output(&plan, &[In(Number(4094)), Out(8)])
                .unwrap_err()
                .code(),
            "STEP_LIMIT"
        );
        assert_eq!(
            s.execute_output(&plan, &[In(Number(4093)), Out(8)])
                .unwrap(),
            [Number(4094)]
        );
    }
}

#[test]
fn raise_rejects_other_exceptions_functions_and_anonymous_blocks() {
    let mut s = session();
    let spec = s.compile_package_specification(RUN).unwrap();
    let initial = s.execute_package_ddl(RUN).unwrap();
    for (locals, action) in [
        ("", "raise;"),
        ("", "raise other;"),
        ("", "raise too_many_rows;"),
        ("", "raise duplicate_key;"),
        ("", "raise dup_val_on_index(1);"),
        ("function f return number is begin raise dup_val_on_index; return 1; end;", "v := f();"),
        ("function f return number is begin return 1; exception when dup_val_on_index then return 2; end;", "v := f();"),
        ("", "raise no_data_found(1);"),
        ("", "raise no_data_found + 1;"),
        (
            "function f return number is begin begin raise no_data_found; end; return 1; end;",
            "v := f();",
        ),
    ] {
        let body = with_handler(locals, action, "v := 1;");
        assert_eq!(
            s.compile_package_body(&body, &spec)
                .unwrap_err()
                .error
                .code(),
            "SYNTAX",
            "{body}"
        );
        assert_eq!(
            s.execute_package_ddl(&body).unwrap_err().code(),
            "SYNTAX",
            "{body}"
        );
        assert_eq!(s.package_info("app.p").unwrap(), initial);
    }
    for sql in [
        "begin raise no_data_found; end;",
        "begin raise dup_val_on_index; end;",
        "begin :v := 1; exception when dup_val_on_index then :v := 0; end;",
        "declare raise number; begin raise no_data_found; exception when no_data_found then raise := 1; end;",
    ] {
        assert!(s.prepare_output(sql).is_err());
        assert!(s.prepare_extended_output(sql).is_err());
    }
    let body = with_handler("", "raise no_data_found; v := missing;", "v := 1;");
    assert_eq!(
        s.compile_package_body(&body, &spec)
            .unwrap_err()
            .error
            .code(),
        "UNKNOWN_NAME"
    );
}

#[test]
fn duplicate_handler_distinguishes_insert_from_select_and_skips_siblings_on_error() {
    for locals in ["", "procedure unused is begin return; end;"] {
        let mut s = session();
        s.execute_ddl("create table app.requests(id number primary key, qty number not null)")
            .unwrap();
        s.execute_insert("insert into app.requests values (1, 7)", &[])
            .unwrap();
        s.execute_package_ddl(RUN).unwrap();
        let body = format!(
            "create package body app.p as
          procedure run(k in number, v out number) as {locals}
          begin
            v := 0;
            begin
              if k = 2 then insert into app.requests values (1, 8);
              elsif k = 5 then raise DuP_VaL_On_InDeX;
              elsif k = 6 then raise no_data_found;
              elsif k = 7 then insert into app.requests values (1, 9);
              elsif k = 8 then insert into app.requests values (2, null);
              elsif k = 10 then for i in 1..4096 loop v := i; end loop;
              elsif k = 11 then insert into app.requests values (2, 7);
              else select qty into v from app.stock where id = k;
              end if;
            exception
              when DuP_Val_On_Index then
                if k = 7 then raise no_data_found; end if;
                v := 10;
              when no_data_found then
                if k = 6 then raise dup_val_on_index; end if;
                v := 20;
              when too_many_rows then v := 30;
            end;
            v := v + 1;
          exception
            when no_data_found then v := 40;
            when dup_val_on_index then v := 50;
          end; end;"
        );
        let installed = s.execute_package_ddl_status(&body).unwrap();
        assert_eq!(
            installed.status,
            PackageStatus::Valid,
            "{:?}",
            installed.diagnostic
        );
        let plan = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
        let args = |k| [In(Number(k)), Out(8)];
        s.enable_transactions();
        assert_eq!(
            s.execute_output(&plan, &args(2)).unwrap_err().code(),
            "PACKAGE_INSERT_DISABLED"
        );
        s.enable_package_insert();
        for (k, result) in [(1, 8), (2, 11), (4, 31), (5, 11), (6, 50), (7, 40), (9, 21)] {
            assert_eq!(
                s.execute_output(&plan, &args(k)).unwrap(),
                [Number(result)],
                "k={k}"
            );
        }
        for (k, code) in [(8, "NOT_NULL"), (10, "STEP_LIMIT")] {
            assert_eq!(s.execute_output(&plan, &args(k)).unwrap_err().code(), code);
        }
        let stop = |p| p == altora_core::Checkpoint::Apply;
        let err = s
            .execute_output_with_diagnostics(&plan, &args(11), &Execution::new(&stop, &|| false))
            .unwrap_err();
        assert_eq!(err.error.code(), "CANCELLED");
        assert!(!s.has_pending_writes().unwrap());
        let table = s.table("app.requests").unwrap();
        assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), 1);
        assert_eq!(
            s.row_by_key(&table, &Number(1)).unwrap().unwrap().1,
            [Number(1), Number(7)]
        );
    }
}

#[test]
fn duplicate_escapes_a_local_procedure_without_copying_out() {
    let mut s = session();
    s.execute_ddl("create table app.requests(id number primary key)")
        .unwrap();
    s.execute_insert("insert into app.requests values (1)", &[])
        .unwrap();
    s.execute_package_ddl(RUN).unwrap();
    s.execute_package_ddl(
        "create package body app.p as
      procedure run(k in number, v out number) as
        procedure dup_val_on_index(n in number, x out number) is
        begin
          x := 500;
          if n = 1 then insert into app.requests values (1);
          else raise dup_val_on_index; end if;
        exception when dup_val_on_index then
          if n = 3 then x := 80; else raise dup_val_on_index; end if;
        end dup_val_on_index;
      begin
        v := k;
        begin
          dup_val_on_index(k,v);
        exception when dup_val_on_index then
          if k = 2 then raise dup_val_on_index; end if;
          v := v + 1;
        end;
      end; end;",
    )
    .unwrap();
    let plan = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
    s.enable_package_insert();
    s.enable_transactions();
    for (k, expected) in [(1, 2), (3, 80)] {
        assert_eq!(
            s.execute_output(&plan, &[In(Number(k)), Out(8)]).unwrap(),
            [Number(expected)]
        );
    }
    assert_eq!(
        s.execute_output(&plan, &[In(Number(2)), Out(8)])
            .unwrap_err()
            .code(),
        "DUPLICATE_KEY"
    );
    assert!(!s.has_pending_writes().unwrap());
}

#[test]
fn reraise_restores_the_outer_exception_after_nested_handlers_and_loop_jumps() {
    for locals in ["", "procedure unused is begin return; end;"] {
        let mut s = session();
        s.execute_package_ddl(RUN).unwrap();
        let source = format!(
            "create package body app.p as
         procedure run(k in number, v out number) as {locals}
         begin
           v := 0;
           begin
             if k = 1 then select qty into v from app.stock where id = 4;
             elsif k = 2 then raise no_data_found;
             else raise dup_val_on_index; end if;
           exception
             when too_many_rows then v := 10; raise;
             when no_data_found then v := 20; raise;
             when dup_val_on_index then
               begin
                 select qty into v from app.stock where id = 9;
               exception when no_data_found then v := 30;
               end;
               for i in 1..3 loop
                 begin
                   raise no_data_found;
                 exception when no_data_found then
                   v := v + 1;
                   if i = 1 then continue; end if;
                   exit when i = 2;
                 end;
                 v := -100;
               end loop;
               if k = 3 then
                 declare t number := 1; begin v := v + t; RaIsE /* ёж */ ; end;
               end if;
               raise no_data_found;
           end;
           v := -1;
         exception
           when dup_val_on_index then v := v + 300;
           when no_data_found then v := v + 200;
           when too_many_rows then v := v + 100;
         end; end;"
        );
        s.execute_package_ddl(&source).unwrap();
        let plan = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
        for (k, expected) in [(1, 110), (2, 220), (3, 333), (4, 232), (3, 333)] {
            assert_eq!(
                s.execute_output(&plan, &[In(Number(k)), Out(8)]).unwrap(),
                [Number(expected)]
            );
        }
    }
}

#[test]
fn helper_return_and_reraise_restore_the_caller_without_copying_failed_out() {
    let mut s = session();
    s.execute_package_ddl(RUN).unwrap();
    s.execute_package_ddl(
        "create package body app.p as
        procedure run(k in number, v out number) as
          procedure raise(n in number, x out number) is
          begin
            x := 500;
            raise no_data_found;
          exception when no_data_found then
            if n = 1 then return; end if;
            raise;
          end raise;
        begin
          v := k;
          begin
            raise dup_val_on_index;
          exception when dup_val_on_index then
            raise /* helper */ (k,v);
            raise;
          when no_data_found then v := -1;
          end;
        exception
          when dup_val_on_index then v := v + 1;
          when no_data_found then v := v + 2;
        end; end;",
    )
    .unwrap();
    let plan = s.prepare_output("begin app.p.run(:k,:v); end;").unwrap();
    for (k, expected) in [(1, 501), (2, 4), (1, 501)] {
        assert_eq!(
            s.execute_output(&plan, &[In(Number(k)), Out(8)]).unwrap(),
            [Number(expected)]
        );
    }
}

#[test]
fn reraise_costs_one_step_and_preserves_call_diagnostics_unless_interrupted() {
    for locals in ["", "procedure unused is begin return; end;"] {
        let mut s = session();
        s.execute_package_ddl(RUN).unwrap();
        let body = with_handler(
            locals,
            "for i in 1..k loop v := i; end loop; raise no_data_found;",
            "raise;",
        );
        s.execute_package_ddl(&body).unwrap();
        let plan = s
            .prepare_output("begin\r\n  /*ё*/ app.p.run(:k,:v); end;")
            .unwrap();
        for (k, cancel, code) in [
            (4093, false, "NO_DATA_FOUND"),
            (4094, false, "STEP_LIMIT"),
            (1, true, "CANCELLED"),
            (1, false, "NO_DATA_FOUND"),
        ] {
            let steps = std::cell::Cell::new(0);
            let stop = |point| {
                if point != altora_core::Checkpoint::Output {
                    return false;
                }
                steps.set(steps.get() + 1);
                cancel && steps.get() == 4
            };
            let err = s
                .execute_output_with_diagnostics(
                    &plan,
                    &[In(Number(k)), Out(8)],
                    &Execution::new(&stop, &|| false),
                )
                .unwrap_err();
            assert_eq!((err.error.code(), err.line, err.column), (code, 2, 9));
        }
    }
}

#[test]
fn bare_raise_is_scoped_to_the_handler_in_both_parser_passes() {
    let mut s = session();
    let spec = s.compile_package_specification(RUN).unwrap();
    let previous = s.execute_package_ddl(RUN).unwrap();
    for sql in [
        with_handler("", "if 1 = 0 then raise; end if;", "v := 1;"),
        with_handler("", "begin raise no_data_found; exception when no_data_found then v := 1; end; raise;", "v := 1;"),
        with_handler("procedure retry is begin raise; end;", "raise no_data_found;", "retry();"),
        with_handler("procedure a is begin raise no_data_found; exception when no_data_found then raise; end; procedure b is begin raise; end;", "v := 0;", "v := 1;"),
        with_handler("function f return number is begin return 1; exception when no_data_found then raise; end;", "v := f();", "v := 1;"),
    ] {
        assert_eq!(s.compile_package_body(&sql, &spec).unwrap_err().error.code(), "SYNTAX");
        assert_eq!(s.execute_package_ddl(&sql).unwrap_err().code(), "SYNTAX");
        assert_eq!(s.package_info("app.p").unwrap(), previous);
    }
    let spec = s
        .compile_package_specification("create package app.q as procedure a; procedure b; end;")
        .unwrap();
    let sql = "create package body app.q as
               procedure a as begin raise no_data_found; exception when no_data_found then raise; end;
               procedure b as begin if 0 = 1 then raise; end if; end; end;";
    assert_eq!(
        s.compile_package_body(sql, &spec).unwrap_err().error.code(),
        "SYNTAX"
    );
    assert_eq!(s.execute_package_ddl(sql).unwrap_err().code(), "SYNTAX");
    let anon = "begin :v := 0; exception when no_data_found then raise; end;";
    assert!(s.prepare_output(anon).is_err());
    assert!(s.prepare_extended_output(anon).is_err());
}
