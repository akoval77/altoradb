//! Вызовы локальных подпрограмм через публичное API ядра.
use altora_core::{
    Database, Instance,
    OutputBind::{In, Out},
    PackageStatus, Session, Value,
    Value::{Null, Number},
};

fn session() -> Session {
    Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

#[track_caller]
fn install(s: &mut Session, text: &str) {
    let result = s.execute_package_ddl_status(text).unwrap();
    assert_eq!(
        result.status,
        PackageStatus::Valid,
        "{:?}",
        result.diagnostic
    );
}

const SPEC: &str = "create package altora.pricing as
    procedure quote(p_amount in number, p_code in number, p_net out number);
    end pricing;";
const BODY: &str = "create or replace package body altora.pricing as
    procedure quote(p_amount in number, p_code in number, p_net out number) as
        function discounted(x in number, pct in number default 5) return number is
        begin
            return x - x * pct / 100;
        end discounted;
        procedure apply_rate(a in number, k in number, z out number) as
            r number;
        begin
            select pct into r from altora.rates where code = k;
            z := discounted(pct => r, x => a);
        exception
            when no_data_found then z := discounted(a);
        end apply_rate;
    begin
        apply_rate(p_amount, p_code, z => p_net);
    end quote;
    end pricing;";
const CALL: &str = "begin altora.pricing.quote(:a,:k,:net); end;";

#[test]
fn quote_distinguishes_missing_zero_and_explicit_null_and_reuses_its_plan() {
    let mut s = session();
    s.execute_ddl("create table altora.rates(code number, pct number)")
        .unwrap();
    install(&mut s, SPEC);
    install(&mut s, BODY);
    assert!(s
        .prepare_output("begin altora.pricing.apply_rate(:a,:k,:z); end;")
        .is_err());
    for (key, pct) in [(1, Number(0)), (2, Number(20)), (3, Null)] {
        s.execute_insert(
            "insert into altora.rates values (:k,:v)",
            &[Number(key), pct],
        )
        .unwrap();
    }
    let plan = s.prepare_output(CALL).unwrap();
    let quote = |s: &mut Session, a, code| {
        s.execute_output(&plan, &[In(Number(a)), In(Number(code)), Out(8)])
    };
    for (code, net) in [
        (9, Number(95)),
        (1, Number(100)),
        (2, Number(80)),
        (3, Null),
    ] {
        assert_eq!(quote(&mut s, 100, code).unwrap(), [net]);
    }
    assert_eq!(
        quote(&mut s, 99, 9).unwrap_err().code(),
        "FRACTIONAL_RESULT"
    );
    s.enable_transactions();
    s.savepoint("before_duplicate").unwrap();
    s.execute_insert("insert into altora.rates values (2,10)", &[])
        .unwrap();
    assert_eq!(quote(&mut s, 100, 2).unwrap_err().code(), "TOO_MANY_ROWS");
    s.rollback_to("before_duplicate").unwrap();
    assert_eq!(quote(&mut s, 100, 2).unwrap(), [Number(80)]);
}

fn program(
    declarations: &str,
    actions: &str,
) -> impl FnMut(i64) -> Result<Vec<Value>, altora_core::Error> {
    let mut s = session();
    s.execute_ddl("create table app.t(n number)").unwrap();
    for i in 1..=2 {
        s.execute_insert("insert into app.t values (:v)", &[Number(i)])
            .unwrap();
    }
    install(
        &mut s,
        "create package app.p as procedure q(x in number,v out number); end;",
    );
    install(
        &mut s,
        &format!(
            "create package body app.p as procedure q(x in number,v out number) as
        {declarations} begin {actions} end q; end p;"
        ),
    );
    let plan = s.prepare_output("begin app.p.q(:x,:v); end;").unwrap();
    move |x| s.execute_output(&plan, &[In(Number(x)), Out(8)])
}

#[test]
fn nested_returns_do_not_exit_the_callers_loop_or_overwrite_its_index() {
    let mut run = program(
        "function first_hit(n in number) return number is
         begin
            for i in 1..3 loop
                begin
                    if i = n then return i; end if;
                end;
            end loop;
            return null;
         end;
         procedure add_hit(n in number, value_out out number) is
         begin
            value_out := first_hit(n);
            return;
            value_out := 1/0;
         end;",
        "v := 0;
         for i in 1..x loop
            declare hit number;
            begin
               add_hit(i,hit);
               v := v + hit * i;
            end;
         end loop;
         v := v + 1;",
    );
    assert_eq!(run(3).unwrap(), [Number(15)]);
    assert_eq!(run(4).unwrap(), [Null]);
    assert_eq!(run(1).unwrap(), [Number(2)]);
}

#[test]
fn a_missing_return_differs_from_returning_null_even_in_a_condition() {
    let mut run = program(
        "function maybe(n in number) return number as
         begin if n = 1 then return null; end if; end;",
        "if x = 0 or maybe(x) is null then v := 1; else v := 0; end if;",
    );
    assert_eq!(run(0).unwrap(), [Number(1)]);
    assert_eq!(run(1).unwrap(), [Number(1)]);
    assert_eq!(run(2).unwrap_err().code(), "MISSING_RETURN");
    assert_eq!(run(0).unwrap(), [Number(1)]);
}

#[test]
fn handled_error_does_not_copy_partial_out_values_to_the_caller() {
    let mut run = program(
        "a number := 7; b number := 9;
         procedure find(k in number, u out number, w out number) as
         begin
            if u is null and w is null then u := 1; w := 2; else u := 0; w := 0; end if;
            if k = 0 then select n into w from app.t; end if;
         end;",
        "begin find(x, a, b); exception when too_many_rows then v := 0; end;
         v := a * 10 + b;",
    );
    assert_eq!(run(0).unwrap(), [Number(79)]);
    assert_eq!(run(1).unwrap(), [Number(12)]);
}

#[test]
fn out_targets_must_be_distinct_writable_variables_even_in_unreachable_code() {
    let mut s = session();
    install(
        &mut s,
        "create package app.p as procedure q(x in number, v out number); end;",
    );
    for (statement, expected) in [
        ("pair(7,v);", "DIRECTION_MISMATCH"),
        ("pair(v,w+1);", "DIRECTION_MISMATCH"),
        ("pair(v,b=>V);", "DUPLICATE_NAME"),
        ("pair(w,x);", "WRITE_TO_IN"),
        ("for i in 2..1 loop pair(i,v); end loop;", "WRITE_TO_INDEX"),
    ] {
        let sql = format!(
            "create or replace package body app.p as
             procedure q(x in number, v out number) as
               w number;
               procedure pair(a out number, b out number) is
               begin a := 1; b := 2; end;
             begin if 1=0 then {statement} end if; end;
             end;"
        );
        let status = s.execute_package_ddl_status(&sql).unwrap();
        assert_eq!(status.status, PackageStatus::Invalid, "{statement}");
        let diagnostic = status.diagnostic.unwrap();
        assert_eq!(diagnostic.part, altora_core::PackagePart::Body);
        assert_eq!(diagnostic.error.code(), expected, "{statement}");
    }
}

#[test]
fn actual_utf8_width_is_checked_on_input_return_formal_out_and_copy_back() {
    let mut s = session();
    install(
        &mut s,
        "create package app.p as
         procedure q(mode_n in number, src in varchar2(8),
                     a out varchar2(8), b out varchar2(8));
         end;",
    );
    install(
        &mut s,
        "create package body app.p as
         wide varchar2(8) := 'before';
         narrow varchar2(4) := 'old';
         procedure q(mode_n in number, src in varchar2(8),
                     a out varchar2(8), b out varchar2(8)) as
           function input4(t in varchar2(4)) return varchar2(8) is
           begin return t; end;
           function result4(t in varchar2(8)) return varchar2(4) is
           begin return t; end;
           procedure output4(t in varchar2(8), u out varchar2(4)) as
           begin u := t; end;
           procedure pair(t in varchar2(8), u out varchar2(8), w out varchar2(8)) as
           begin u := 'changed'; w := t; end;
         begin
           if mode_n = 1 then wide := input4(src);
           elsif mode_n = 2 then wide := result4(src);
           elsif mode_n = 3 then output4(src, wide);
           elsif mode_n = 4 then pair(src, wide, narrow);
           end if;
           a := wide; b := narrow;
         end; end;",
    );
    let plan = s
        .prepare_output("begin app.p.q(:m,:s,:a,:b); end;")
        .unwrap();
    let text = |t: &str| Value::Text(t.into());
    let mut run = |mode, src: &str| {
        s.execute_output(&plan, &[In(Number(mode)), In(text(src)), Out(8), Out(8)])
    };
    for mode in 1..=4 {
        assert_eq!(
            run(mode, "ёж!").unwrap_err().code(),
            "STRING_LENGTH",
            "mode {mode}"
        );
        assert_eq!(run(0, "").unwrap(), [text("before"), text("old")]);
    }
    for mode in 1..=3 {
        assert_eq!(run(mode, "ёж").unwrap(), [text("ёж"), text("old")]);
        assert_eq!(run(mode, "").unwrap(), [Null, text("old")]);
    }
    assert_eq!(run(4, "ёж").unwrap(), [text("changed"), text("ёж")]);
}

#[test]
fn return_in_a_while_handler_unwinds_only_the_current_invocation() {
    let mut run = program(
        "function next_n(k in number) return number is begin return k+1; end;
         function lookup_n(bound_n in number) return number as
           k number := 0; hit number;
         begin
           while next_n(k) <= bound_n loop
             k := next_n(k);
             begin
               select n into hit from app.t where n=k;
             exception when no_data_found then return next_n(k)*10;
             end;
           end loop;
           return -1;
         end;
         procedure pick(bound_n in number, z out number) as
         begin
           while bound_n > 0 loop
             z := lookup_n(bound_n);
             return;
           end loop;
           z := 0;
         end;",
        "pick(x,v); v := v + 7;",
    );
    assert_eq!(run(5).unwrap(), [Number(47)]);
    assert_eq!(run(2).unwrap(), [Number(6)]);
    assert_eq!(run(0).unwrap(), [Number(7)]);
}

#[test]
fn a_second_exception_in_a_local_handler_skips_sibling_handlers() {
    let mut run = program(
        "function lookup_n(k in number) return number as
           hit number;
         begin
           select n into hit from app.t where n=k;
           return hit;
         exception
           when no_data_found then select n into hit from app.t; return hit;
           when too_many_rows then return -1;
         end;",
        "begin
           v := 10 + lookup_n(x) * 2;
         exception when too_many_rows then v := 5 + lookup_n(1);
         end;",
    );
    assert_eq!(run(0).unwrap(), [Number(6)]);
    assert_eq!(run(2).unwrap(), [Number(14)]);
}

#[test]
fn nested_named_inputs_run_once_in_source_order_before_formal_reordering() {
    let mut s = session();
    install(
        &mut s,
        "create package app.p as procedure q(v out number); end;",
    );
    install(
        &mut s,
        "create package body app.p as
         procedure q(v out number) as
           z number;
           function mark(msg in varchar2(1), n in number) return number as
           begin dbms_output.put_line(msg); return n; end;
           function digits(a in number, b in number, c in number) return number as
           begin return a*100 + b*10 + c; end;
           procedure append_n(a in number, dest out number, b in number default 5) is
           begin dest := a*10+b; end;
         begin
           append_n(b => mark('D',4), dest => v,
                    a => digits(mark('A',1), c => mark('C',3), b => mark('B',2)));
           append_n(mark('E',6), z);
           v := v*100 + z;
         end; end;",
    );
    let plan = s.prepare_output("begin app.p.q(:v); end;").unwrap();
    s.dbms_output().enable();
    assert_eq!(
        s.execute_output(&plan, &[Out(8)]).unwrap(),
        [Number(123465)]
    );
    assert_eq!(s.dbms_output().get_lines(10), ["D", "A", "C", "B", "E"]);
}

#[test]
fn local_function_arithmetic_and_short_circuiting_survive_a_failed_call() {
    let mut run = program(
        "function discounted(a in number, pct in number default 5) return number is
         begin return a - a*pct/100; end;
         function identity_n(n in number) return number as begin return n; end;
         function reciprocal(n in number) return number as begin return 1/n; end;",
        "if x < 0 then v := identity_n(-9223372036854775808); return; end if;
         if x > 1 and reciprocal(0)=1 then v := -1;
         elsif x=0 or reciprocal(0)=1 then v := 1 + discounted(100)*2;
         else v := 0; end if;",
    );
    assert_eq!(run(0).unwrap(), [Number(191)]);
    assert_eq!(run(-1).unwrap(), [Number(i64::MIN)]);
    assert_eq!(run(1).unwrap_err().code(), "DIVISION_BY_ZERO");
    assert_eq!(run(2).unwrap_err().code(), "DIVISION_BY_ZERO");
    assert_eq!(run(0).unwrap(), [Number(191)]);
}

#[test]
fn signed_literals_share_the_same_depth_limit_in_compilation_and_ddl() {
    let mut s = session();
    let spec = "create package app.p as procedure q(v out number); end;";
    let signature = s.compile_package_specification(spec).unwrap();
    install(&mut s, spec);
    for (literal, expected) in [
        ("1", 1),
        ("+1", 1),
        ("-1", -1),
        ("- /* sign */ 1", -1),
        ("-9223372036854775808", i64::MIN),
    ] {
        let body = |n| {
            format!(
                "create or replace package body app.p as procedure q(v out number) as
             function f(n in number) return number is begin return n; end;
             begin v := f({}{literal}{}); end; end;",
                "(".repeat(n),
                ")".repeat(n)
            )
        };
        s.compile_package_body(&body(31), &signature).unwrap();
        install(&mut s, &body(31));
        let plan = s.prepare_output("begin app.p.q(:v); end;").unwrap();
        let too_deep = body(32);
        let direct = s.compile_package_body(&too_deep, &signature).unwrap_err();
        assert_eq!(direct.error.code(), "NESTING_LIMIT");
        assert_eq!(
            s.execute_package_ddl_status(&too_deep).unwrap_err(),
            direct.error
        );
        assert_eq!(
            s.execute_output(&plan, &[Out(8)]).unwrap(),
            [Number(expected)]
        );
    }
}
