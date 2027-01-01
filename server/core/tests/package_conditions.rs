//! Условия процедур проверяются и при публикации, и при повторном вызове.
use altora_core::{
    Database, Instance,
    OutputBind::{In, Out},
    PackageStatus, Session,
    Value::{self, Null, Number, Text},
};

const SPEC: &str =
    "create package app.p as procedure run(n in number, t in varchar2(16), z out number); end;";

fn session() -> Session {
    Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

fn body(actions: &str) -> String {
    format!(
        "create package body app.p as saved varchar2(16);
    procedure run(n in number, t in varchar2(16), z out number) as
      a number; b varchar2(16);
    begin {actions} end; end;"
    )
}

fn runner(
    mut s: Session,
    actions: &str,
) -> impl FnMut(Value, Value) -> Result<Vec<Value>, altora_core::Error> {
    s.execute_package_ddl(SPEC).unwrap();
    let status = s.execute_package_ddl_status(&body(actions)).unwrap();
    assert_eq!(
        status.status,
        PackageStatus::Valid,
        "{:?}",
        status.diagnostic
    );
    let plan = s.prepare_output("begin app.p.run(:n,:t,:z); end;").unwrap();
    move |n, t| s.execute_output(&plan, &[In(n), In(t), Out(8)])
}

#[test]
fn null_tests_distinguish_empty_text_space_and_zero() {
    let mut run = runner(
        session(),
        "
        if z is null then z := 0; end if;
        if n is not null then z := z+1; end if;
        if t is null then z := z+2; end if;
        if '' is null then z := z+4; end if;
        if null is not null then z := -1; end if;
        if null is null then z := z+8; end if;
        if ' ' is not null then z := z+16; end if;
        if n = null then z := -2; end if;",
    );
    for (n, t, expected) in [
        (Number(0), Text(" ".into()), 29),
        (Null, Null, 30),
        (Number(1), Text(String::new()), 31),
        (Null, Text("ёж".into()), 28),
    ] {
        assert_eq!(run(n, t).unwrap(), [Number(expected)]);
    }
}

#[test]
fn null_test_evaluates_arithmetic_and_propagates_overflow() {
    let mut run = runner(
        session(),
        "if n+1 is null then z := 1; else z := 2; end if;",
    );
    assert_eq!(run(Null, Null).unwrap(), [Number(1)]);
    assert_eq!(
        run(Number(i64::MAX), Null).unwrap_err().code(),
        "NUMERIC_OVERFLOW"
    );
    assert_eq!(run(Number(-1), Null).unwrap(), [Number(2)]);
}

#[test]
fn loop_rechecks_changed_slots_and_reads_the_selected_value() {
    let mut s = session();
    s.execute_ddl("create table app.items(k number, label varchar2(16))")
        .unwrap();
    for (k, label) in [(1, Null), (2, Text("тест".into()))] {
        s.execute_insert("insert into app.items values(:k,:v)", &[Number(k), label])
            .unwrap();
    }
    let mut run = runner(
        s,
        "
        a := 0; z := 0;
        while b is null loop
            a := a+1;
            select label into b from app.items where k = a;
            for i in 1..2 loop
                if i is not null then z := z+1; end if;
                exit when b is not null;
            end loop;
            z := z+10;
        end loop;
        if saved is not null then z := z+100; end if;
        saved := t;",
    );
    assert_eq!(run(Null, Text("x".into())).unwrap(), [Number(23)]);
    assert_eq!(run(Null, Null).unwrap(), [Number(123)]);
    assert_eq!(run(Null, Null).unwrap(), [Number(23)]);
}

#[test]
fn null_predicate_is_local_to_procedure_conditions() {
    let mut s = session();
    assert!(s
        .prepare_output("begin if 1 is null then :v := 1; end if; end;")
        .is_err());
    s.execute_package_ddl(SPEC).unwrap();
    for bad in [
        "if n is not then z := 1; end if;",
        "if t is 1 then z := 1; end if;",
        "select k into z from app.items where k is null;",
    ] {
        assert_eq!(
            s.execute_package_ddl(&body(bad)).unwrap_err().code(),
            "SYNTAX"
        );
    }
    let spec = s.compile_package_specification(SPEC).unwrap();
    for expr in ["t = 1", "t+1 is null", "'a' = 2"] {
        let source = body(&format!("if {expr} then z := 1; end if;"));
        assert_eq!(
            s.compile_package_body(&source, &spec)
                .unwrap_err()
                .error
                .code(),
            "TYPE_MISMATCH"
        );
    }
    for (suffix, valid) in [("x", true), ("я", false)] {
        let literal = "я".repeat(16383) + suffix;
        let source = body(&format!("if '{literal}' is not null then z := 1; end if;"));
        let result = s.compile_package_body(&source, &spec);
        if valid {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().error.code(), "STRING_LENGTH");
        }
    }
}

#[test]
fn elsif_stops_at_first_true_and_skips_later_overflow() {
    let mut run = runner(
        session(),
        "
      if n is null then z := 1;
      elsif n < 0 then z := 2;
      elsif n <= 0 then z := 3;
      elsif n > 3 then z := 4;
      elsif n+1 = 3 then z := 5;
      else z := 6; end if;",
    );
    for (n, want) in [
        (Null, 1),
        (Number(-1), 2),
        (Number(0), 3),
        (Number(i64::MAX), 4),
        (Number(2), 5),
        (Number(1), 6),
    ] {
        assert_eq!(run(n, Null).unwrap(), [Number(want)]);
    }
    let mut missed = runner(
        session(),
        "z := 8; if n=1 then z := 1; elsif n=2 then z := 2; end if;",
    );
    assert_eq!(missed(Null, Null).unwrap(), [Number(8)]);
}

#[test]
fn elsif_can_exit_an_inner_loop_in_a_handler() {
    let mut s = session();
    s.execute_ddl("create table app.items(k number)").unwrap();
    let mut run = runner(
        s,
        "
        select k into z from app.items;
        exception when no_data_found then
        z := 0;
        for i in 1..2 loop
          while 1=1 loop
            if n=1 then z := 1;
            elsif n is null then
              if t is null then exit when i > 0; end if;
            end if;
            z := -1;
          end loop;
          z := z+i;
        end loop;",
    );
    assert_eq!(run(Null, Null).unwrap(), [Number(3)]);
}

#[test]
fn elsif_chains_share_depth_and_count_each_condition_once() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let chain = |n| {
        format!(
            "if n=0 then z := 0; {} else z := 2; end if;",
            "elsif n=1 then z := 1; ".repeat(n)
        )
    };
    let actions = format!("{} z := z+1;", chain(510));
    let mut run = runner(session(), &actions);
    assert_eq!(run(Null, Null).unwrap(), [Number(3)]);
    for extra in ["z := 0;", "exception when no_data_found then z := 0;"] {
        let source = body(&format!("{actions} {extra}"));
        assert_eq!(
            s.compile_package_body(&source, &spec)
                .unwrap_err()
                .error
                .code(),
            "ACTION_LIMIT"
        );
    }
    let nested = |d| {
        body(&format!(
            "{} {} {}",
            "if n=0 then z := 1; elsif n=2 then ".repeat(d),
            chain(33),
            "end if; ".repeat(d)
        ))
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

#[test]
fn elsif_is_contextual_and_procedure_only() {
    let mut s = session();
    s.prepare_output(
        "declare elsif number; begin if 1=1 then elsif := 1; elsif := 2; end if; end;",
    )
    .unwrap();
    assert!(s
        .prepare_output("begin if 1=1 then :v := 1; elsif 1=2 then :v := 2; end if; end;")
        .is_err());
    let source=body("if t is null then z := 1; elsif /* name */ := 2; z := elsif; elsif n is null then z := 3; end if;")
        .replace("a number;", "elsif number;");
    s.execute_package_ddl(SPEC).unwrap();
    assert_eq!(
        s.execute_package_ddl_status(&source).unwrap().status,
        PackageStatus::Valid
    );
    let plan = s.prepare_output("begin app.p.run(:n,:t,:z); end;").unwrap();
    assert_eq!(
        s.execute_output(&plan, &[In(Null), In(Null), Out(8)])
            .unwrap(),
        [Number(2)]
    );
}

#[test]
fn empty_if_before_elsif_is_a_syntax_error() {
    let mut s = session();
    let source = body("if n is null then elsif n=1 then z := 1; end if;");
    s.execute_package_ddl(SPEC).unwrap();
    let spec = s.compile_package_specification(SPEC).unwrap();
    assert_eq!(
        s.compile_package_body(&source, &spec)
            .unwrap_err()
            .error
            .code(),
        "SYNTAX"
    );
    assert_eq!(s.execute_package_ddl(&source).unwrap_err().code(), "SYNTAX");
}

#[test]
fn logic_groups_preserve_scalar_parentheses_and_precedence() {
    let mut run = runner(
        session(),
        "
        z := 0;
        if (n + 1) * 2 > 3 and (t) is not null then z := z + 1; end if;
        if not ((n + 1) > 1 or t is null) then z := z + 2; end if;
        if not not n=1 or n=0 and n=2 then z := z + 4; end if;
        if (n=1 or n=0) and n=2 then z := z + 8; end if;
        if not n=1 and n=2 then z := z + 16; end if;
        if not (n=null) then z := z + 32; end if;
        if n=1 or n=0 or n=2 or 1/0=1 then z := z + 64; end if;",
    );
    for (n, result) in [(0, 66), (1, 69), (2, 81)] {
        assert_eq!(run(Number(n), Text("x".into())).unwrap(), [Number(result)]);
    }
}

#[test]
fn operators_remain_contextual_in_names_and_positions() {
    let mut s = session();
    let spec = "create package app.p as procedure run(and in number, z out number); end;";
    let source = "create package body app.p as
        procedure run(and in number, z out number) as or number; is number;
        begin
            or := 1; is := 2; z := 0;
            if and = or /* */ or or is null then z := (is) + or; end if;
        end; end;";
    s.execute_package_ddl(spec).unwrap();
    s.execute_package_ddl(source).unwrap();
    let plan = s.prepare_output("begin app.p.run(:x,:y); end;").unwrap();
    assert_eq!(
        s.execute_output(&plan, &[In(Number(1)), Out(8)]).unwrap(),
        [Number(3)]
    );
    let mut run = runner(
        session(),
        "
        z := 0;
        for or in 1..2 loop
            if (n = or and (n is not null)) then z := z + or; end if;
        end loop;
        for and in 1..2 loop
            if and = n then z := z + and; end if;
        end loop;",
    );
    assert_eq!(run(Number(2), Null).unwrap(), [Number(4)]);
}

#[test]
fn independent_condition_depth_and_flat_chains() {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for (prefix, groups) in [(32, 0), (16, 16), (0, 32)] {
        let nested = |extra: usize| {
            format!(
                "{}{}{}n{}=1{}",
                "not ".repeat(prefix + extra),
                "(".repeat(groups),
                "(".repeat(32),
                ")".repeat(32),
                ")".repeat(groups)
            )
        };
        let actions = format!(
            "{}if {} then z := 1; end if;{}",
            "if n=1 then ".repeat(31),
            nested(0),
            "end if;".repeat(31)
        );
        let mut run = runner(session(), &actions);
        assert_eq!(run(Number(1), Null).unwrap(), [Number(1)]);
        let invalid = body(&format!("if {} then z := 1; end if;", nested(1)));
        assert_eq!(
            s.compile_package_body(&invalid, &spec)
                .unwrap_err()
                .error
                .code(),
            "NESTING_LIMIT"
        );
        assert_eq!(
            s.execute_package_ddl(&invalid).unwrap_err().code(),
            "NESTING_LIMIT"
        );
    }
    for op in [" and ", " or "] {
        let chain = vec![if op == " and " { "n=1" } else { "n=0" }; 4000].join(op);
        let mut run = runner(
            session(),
            &format!("if {chain} then z := 1; else z := 0; end if;"),
        );
        assert_eq!(
            run(Number(1), Null).unwrap(),
            [Number(i64::from(op == " and "))]
        );
    }
}

#[test]
fn compound_conditions_stay_out_of_anonymous_blocks_and_select_into() {
    let mut s = session();
    for predicate in ["1=1 and 2=2", "1=1 or 2=2", "(1=1)", "not 1=1"] {
        assert!(s
            .prepare_output(&format!("begin if {predicate} then :x := 1; end if; end;"))
            .is_err());
        let sql = body(&format!(
            "select k into z from app.items where {};",
            predicate.replace("1=1", "k=1")
        ));
        assert_eq!(s.execute_package_ddl(&sql).unwrap_err().code(), "SYNTAX");
    }
}

fn classify(predicate: &str) -> impl FnMut(Value, Value) -> Result<Vec<Value>, altora_core::Error> {
    runner(
        session(),
        &format!(
        "if {predicate} then z := 1; elsif not ({predicate}) then z := 0; else z := -1; end if;"
    ),
    )
}

#[test]
fn full_three_valued_tables_preserve_unknown_until_branch_selection() {
    // Строки и столбцы в порядке ложь, истина, неизвестно.
    let states = ["1=2", "1=1", "1=null"];
    let and = [[0, 0, 0], [0, 1, -1], [0, -1, -1]];
    let or = [[0, 1, -1], [1, 1, 1], [-1, 1, -1]];
    for (i, left) in states.iter().enumerate() {
        let mut unary = classify(&format!("not {left}"));
        assert_eq!(unary(Null, Null).unwrap(), [Number([1, 0, -1][i])]);
        for (j, right) in states.iter().enumerate() {
            for (op, expected) in [("and", and[i][j]), ("or", or[i][j])] {
                let mut run = classify(&format!("{left} {op} {right}"));
                assert_eq!(run(Null, Null).unwrap(), [Number(expected)], "{i} {op} {j}");
            }
        }
    }
}

#[test]
fn null_comparisons_and_null_tests_give_distinct_answers() {
    for op in ["=", "<>", "<", "<=", ">", ">="] {
        for (a, b) in [("1", "n"), ("n", "1"), ("n", "n")] {
            let mut run = classify(&format!("{a} {op} {b}"));
            assert_eq!(run(Null, Null).unwrap(), [Number(-1)]);
        }
    }
    let mut run = classify("not (t is null or n is null) and n is not null");
    assert_eq!(run(Number(0), Text(" ".into())).unwrap(), [Number(1)]);
    assert_eq!(run(Number(0), Text(String::new())).unwrap(), [Number(0)]);
    assert_eq!(run(Null, Text("x".into())).unwrap(), [Number(0)]);
}

#[test]
fn only_decisive_left_values_skip_arithmetic_errors() {
    for (expr, error) in [("1/0", "DIVISION_BY_ZERO"), ("n+1", "NUMERIC_OVERFLOW")] {
        for (op, decisive, other, result) in [("and", "1=2", "1=1", 0), ("or", "1=1", "1=2", 1)] {
            let mut skip = classify(&format!("{decisive} {op} not (null={expr} and 1=1)"));
            assert_eq!(skip(Number(i64::MAX), Null).unwrap(), [Number(result)]);
            for prefix in [other, "1=null"] {
                let mut reached = classify(&format!("{prefix} {op} null={expr}"));
                assert_eq!(reached(Number(i64::MAX), Null).unwrap_err().code(), error);
            }
        }
    }
    for (expr, error) in [
        ("1/0=n+1", "DIVISION_BY_ZERO"),
        ("n+1=1/0", "NUMERIC_OVERFLOW"),
    ] {
        let mut run = classify(expr);
        assert_eq!(run(Number(i64::MAX), Null).unwrap_err().code(), error);
    }
}

#[test]
fn unknown_guard_and_nested_exit_in_a_handler_reread_changed_slots() {
    let mut s = session();
    s.execute_ddl("create table app.items(k number)").unwrap();
    let mut run = runner(
        s,
        "
        select k into z from app.items;
        exception when no_data_found then
          z := 0;
          for i in 1..2 loop
            a := 0;
            while a<5 and (n>=1 or t is not null) loop
              a := a+1;
              if a>=1 and i>0 then
                exit when n=null or (a>=i and not a=0);
              end if;
              z := z+10;
            end loop;
            z := z+a;
          end loop;",
    );
    assert_eq!(run(Null, Null).unwrap(), [Number(0)]);
    assert_eq!(run(Null, Text("x".into())).unwrap(), [Number(13)]);
    assert_eq!(run(Number(1), Null).unwrap(), [Number(13)]);
}
