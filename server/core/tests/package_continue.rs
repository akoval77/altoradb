//! CONTINUE в процедуре и в явно выбранном расширенном анонимном блоке.
use altora_core::{
    BindDirection, Database, Instance,
    OutputBind::{In, InOut, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Null, Number},
};

fn session() -> Session {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table altora.stock(id number, qty number)")
        .unwrap();
    s
}

fn install(s: &mut Session, statement: &str) {
    let info = s.execute_package_ddl_status(statement).unwrap();
    assert_eq!(info.status, PackageStatus::Valid, "{:?}", info.diagnostic);
}

const SPEC: &str = "create package app.p as procedure run(n in number, z out number); end;";

fn body(locals: &str, actions: &str) -> String {
    format!(
        "create package body app.p as procedure run(n in number, z out number) as
            {locals} begin {actions} end; end;"
    )
}

fn anonymous(locals: &str, actions: &str) -> String {
    format!("declare n number := :n; z number; {locals} begin {actions} :z := z; end;")
}

fn both(locals: &str, actions: &str, cases: &[(Value, Value)]) {
    let mut s = session();
    install(&mut s, SPEC);
    install(&mut s, &body(locals, actions));
    let call = s.prepare_output("begin app.p.run(:n, :z); end;").unwrap();
    let sql = anonymous(locals, actions);
    assert!(s.prepare_output(&sql).is_err());
    let block = s.prepare_extended_output(&sql).unwrap();
    for plan in [block, call] {
        for (n, expected) in cases {
            assert_eq!(
                s.execute_output(&plan, &[In(n.clone()), Out(8)]).unwrap(),
                std::slice::from_ref(expected)
            );
        }
    }
}

#[test]
fn only_nearest_loop_advances_in_reverse_from_if_block_and_handler() {
    both(
        "visits number := 0;",
        "z := 0;
         for j in 1..2 loop
             for i in reverse 1..3 loop
                 declare x number;
                 begin
                     if x is not null then z := 1/0; end if;
                     x := i;
                     visits := visits + 1;
                     z := z * 10 + x;
                     if i <> 2 then begin continue; end; end if;
                     select qty into x from altora.stock where id = i;
                 exception when no_data_found then
                     if x = 2 then continue; end if;
                 end;
                 z := 1/0;
             end loop;
             z := z * 10 + j;
         end loop;
         z := z * 10 + visits;",
        &[(Null, Number(321132126))],
    );
}

#[test]
fn while_rechecks_after_continue_and_skips_recheck_on_exit_when() {
    let mut s = session();
    install(&mut s, SPEC);
    install(
        &mut s,
        &body(
            "i number := 0;",
            "z := 0;
         while i < n loop
             i := i + 1;
             begin
                 select qty into z from altora.stock where id = i;
             exception when no_data_found then
                 z := z + i;
                 continue;
             end;
             z := 1/0;
         end loop;
         while 2/(i-n-2) < 2 loop
             i := i + 1;
             begin
                 if i = n+1 then continue; end if;
                 exit when i = n+2;
             end;
             z := 1/0;
         end loop;",
        ),
    );
    let call = s.prepare_output("begin app.p.run(:n,:z); end;").unwrap();
    assert_eq!(
        s.execute_output(&call, &[In(Number(3)), Out(8)]).unwrap(),
        [Number(6)]
    );
}

#[test]
fn extended_conditions_preserve_unknown_precedence_and_short_circuiting() {
    both(
        "v varchar2(8) := '';",
        "if not (n = null or 1 = 0) then z := 1/0;
         elsif n = null and 1 = 0 and 1/0 = 0 then z := 1/0;
         elsif v is null and (n is null or n = 0 or 20/n > 1) then z := 1;
         elsif 'x' is not null and n < 0 then z := 2;
         else z := 3; end if;",
        &[
            (Null, Number(1)),
            (Number(0), Number(1)),
            (Number(1), Number(1)),
            (Number(-2), Number(2)),
            (Number(20), Number(3)),
        ],
    );
}

#[test]
fn continue_remains_a_name_and_an_assignment_target() {
    both(
        "continue number := n;",
        "continue /* target */ := continue + 1;
         for i in 1..2 loop
             continue -- target
                := continue + i;
             continue;
             continue := 1/0;
         end loop;
         z := continue;",
        &[(Number(3), Number(7))],
    );
    both(
        "",
        "z := 0;
         for continue in 1..3 loop
             if continue = 2 then continue; end if;
             z := z + continue;
         end loop;",
        &[(Null, Number(4))],
    );
    session()
        .prepare_output("declare continue number; begin continue /* ok */ := 2; end;")
        .unwrap();
}

#[test]
fn continue_needs_a_lexical_loop_and_has_no_label_or_when() {
    let mut s = session();
    install(&mut s, SPEC);
    let spec = s.compile_package_specification(SPEC).unwrap();
    for actions in [
        "continue;",
        "if 1 = 0 then continue; end if;",
        "begin continue; end;",
        "begin for i in 1..1 loop z := i; end loop;
         exception when no_data_found then continue; end;",
        "for i in 1..1 loop continue when i = 1; end loop;",
        "for i in 1..1 loop continue label; end loop;",
        "for i in 1..1 loop continue end loop;",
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
    for sql in [
        "begin while 1=1 loop continue; end loop; end;",
        "begin for i in 1..1 loop exit when i=1; end loop; end;",
        "declare a dbms_output.chararr; begin for i in 1..2 loop continue; end loop; end;",
        "begin for i in 1..1 loop select qty into :v from altora.stock where id is null; end loop; end;",
    ] {
        assert!(s.prepare_extended_output(sql).is_err());
    }
}

#[test]
fn anonymous_indices_are_local_and_read_only_even_in_skipped_code() {
    let s = session();
    for (actions, code) in [
        ("for i in 2..1 loop i := 1; end loop;", "WRITE_TO_INDEX"),
        (
            "for i in 2..1 loop select qty into i from altora.stock; end loop;",
            "WRITE_TO_INDEX",
        ),
        (
            "for i in 1..1 loop continue; z := unknown_name; end loop;",
            "UNKNOWN_NAME",
        ),
        (
            "for i in 1..1 loop z := i; end loop; z := i;",
            "UNKNOWN_NAME",
        ),
        ("for n in 1..1 loop z := n; end loop;", "DUPLICATE_NAME"),
    ] {
        assert_eq!(
            s.prepare_extended_output(&anonymous("", actions))
                .unwrap_err()
                .error
                .code(),
            code
        );
    }
}

#[test]
fn empty_ranges_and_continue_before_write_need_the_input_after_the_loop() {
    let mut s = session();
    for (sql, skip, run) in [
        (
            "begin for i in 1..:n loop :x := 5; end loop; :x := :x + 1; end;",
            0,
            1,
        ),
        (
            "begin for i in 1..1 loop
             if :n = 1 then continue; end if;
             :x := 5;
          end loop; :x := :x + 1; end;",
            1,
            0,
        ),
        (
            "declare v number; begin for i in 1..1 loop
              begin select qty into v from altora.stock where id = i;
              exception when no_data_found then if :n = 1 then continue; end if;
              end;
              :x := 5;
          end loop; :x := :x + 1; end;",
            1,
            0,
        ),
    ] {
        let plan = s.prepare_extended_output(sql).unwrap();
        assert_eq!(plan.params()[1].direction, BindDirection::InOut);
        for (n, expected) in [(skip, 41), (run, 6)] {
            assert_eq!(
                s.execute_output(&plan, &[In(Number(n)), InOut(Number(40), 8)])
                    .unwrap(),
                [Number(expected)]
            );
        }
    }
}

#[test]
fn only_paths_reaching_a_read_affect_its_direction() {
    let mut s = session();
    let plan = s
        .prepare_extended_output(
            "begin for i in 1..1 loop
             if :n = 0 then continue;
             elsif :n = 1 then :x := 10;
             else :x := 20; end if;
             :x := :x + 1;
         end loop; end;",
        )
        .unwrap();
    assert_eq!(plan.params()[1].direction, BindDirection::Out);
    for (n, expected) in [(0, Null), (1, Number(11)), (2, Number(21))] {
        assert_eq!(
            s.execute_output(&plan, &[In(Number(n)), Out(8)]).unwrap(),
            [expected]
        );
    }
    let plan = s
        .prepare_extended_output(
            "begin for i in 1..1 loop
             for j in 1..1 loop continue; end loop;
             :x := 7; continue;
         end loop; :x := :x + 1; end;",
        )
        .unwrap();
    assert_eq!(plan.params()[0].direction, BindDirection::Out);
    assert_eq!(s.execute_output(&plan, &[Out(8)]).unwrap(), [Number(8)]);

    let plan = s
        .prepare_extended_output(
            "begin if :k = 1 then :x := 1;
         elsif :k = 2 then :x := :x + 1;
         else :x := 3; end if; end;",
        )
        .unwrap();
    assert_eq!(plan.params()[1].direction, BindDirection::InOut);
    assert_eq!(
        s.execute_output(&plan, &[In(Number(2)), InOut(Number(8), 8)])
            .unwrap(),
        [Number(9)]
    );
}

const AUDIT: &str = "
    p_total := 0;
    p_gaps := 0;
    for i in 1..p_last loop
        declare v_qty number;
        begin
            select qty into v_qty from altora.stock where id = i;
            if v_qty is null or v_qty <= 0 then continue; end if;
            p_total := p_total + v_qty;
        exception when no_data_found then
            p_gaps := p_gaps + 1;
        end;
    end loop;";

fn stock_plans(s: &mut Session) -> [OutputPlan; 2] {
    let signature =
        "procedure audit_stock(p_last in number, p_total out number, p_gaps out number)";
    install(
        s,
        &format!("create package altora.inventory as {signature}; end;"),
    );
    install(
        s,
        &format!(
            "create package body altora.inventory as
        {signature} as begin {AUDIT}
        exception when too_many_rows then p_total := null; p_gaps := null;
        end; end;"
        ),
    );
    let call = s
        .prepare_output("begin altora.inventory.audit_stock(:last, :total, :gaps); end;")
        .unwrap();
    let block = s
        .prepare_extended_output(&format!(
            "declare p_last number := :last; p_total number; p_gaps number;
        begin {AUDIT}
            :total := p_total; :gaps := p_gaps;
        exception when too_many_rows then :total := null; :gaps := null;
        end;"
        ))
        .unwrap();
    [call, block]
}

#[test]
fn audit_stock_counts_missing_keys_and_skips_null_and_nonpositive_quantities() {
    let mut s = session();
    let plans = stock_plans(&mut s);
    s.enable_transactions();
    let audit = |s: &mut Session, last, expected| {
        for plan in &plans {
            assert_eq!(
                s.execute_output(plan, &[In(Number(last)), Out(8), Out(8)])
                    .unwrap(),
                expected
            );
        }
    };
    for row in ["1,3", "3,null", "4,7"] {
        s.execute_insert(&format!("insert into altora.stock values({row})"), &[])
            .unwrap();
    }
    s.commit().unwrap();
    audit(&mut s, 4, [Number(10), Number(1)]);
    audit(&mut s, 0, [Number(0), Number(0)]);
    for row in ["5,0", "6,-8"] {
        s.execute_insert(&format!("insert into altora.stock values({row})"), &[])
            .unwrap();
    }
    audit(&mut s, 6, [Number(10), Number(1)]);
    s.savepoint("before_duplicate").unwrap();
    s.execute_insert("insert into altora.stock values(4,1)", &[])
        .unwrap();
    audit(&mut s, 4, [Null, Null]);
    s.rollback_to("before_duplicate").unwrap();
    audit(&mut s, 4, [Number(10), Number(1)]);
}

#[test]
fn statically_empty_range_neither_reads_nor_writes_binds() {
    let mut s = session();
    let plan = s
        .prepare_extended_output(
            "begin
            for i in reverse 2..1 loop :x := :x + 1; :y := 10; end loop;
            :x := 5;
            :y := :y + 1;
         end;",
        )
        .unwrap();
    assert_eq!(plan.params()[0].direction, BindDirection::Out);
    assert_eq!(plan.params()[1].direction, BindDirection::InOut);
    assert_eq!(
        s.execute_output(&plan, &[Out(8), InOut(Number(9), 8)])
            .unwrap(),
        [Number(5), Number(10)]
    );
}

#[test]
fn null_tests_defer_bind_types_until_string_constraints_are_known() {
    use altora_core::ColumnType::{Number as Numeric, Varchar2};
    let mut s = session();
    s.dbms_output().enable();
    let printer = s
        .prepare_extended_output(
            "begin for i in 1..1 loop if :x is null then continue; end if;
         dbms_output.put_line(:x); end loop; end;",
        )
        .unwrap();
    assert_eq!(printer.params()[0].direction, BindDirection::In);
    assert!(matches!(printer.params()[0].column_type, Varchar2(_)));
    s.execute_output(&printer, &[In(Null)]).unwrap();
    s.execute_output(&printer, &[In(Value::Text("ok".into()))])
        .unwrap();
    assert_eq!(s.dbms_output().get_line().0.as_deref(), Some("ok"));
    assert!(s.dbms_output().get_line().0.is_none());
    let replace = s
        .prepare_extended_output("begin if :x is not null then :x := 'new'; end if; end;")
        .unwrap();
    assert_eq!(replace.params()[0].direction, BindDirection::InOut);
    assert_eq!(
        s.execute_output(&replace, &[InOut(Value::Text("old".into()), 32767)])
            .unwrap(),
        [Value::Text("new".into())]
    );
    let linked = s
        .prepare_extended_output(
            "begin if :x is null then :y := :x; end if; dbms_output.put_line(:y); end;",
        )
        .unwrap();
    assert!(linked
        .params()
        .iter()
        .all(|p| matches!(p.column_type, Varchar2(_))));
    let fallback = s
        .prepare_extended_output("begin if :x is null then :z := :x; end if; end;")
        .unwrap();
    assert!(fallback.params().iter().all(|p| p.column_type == Numeric));
    assert!(s
        .prepare_extended_output(
            "begin if :x is null then :x := 1; dbms_output.put_line(:x); end if; end;"
        )
        .is_err());
}
