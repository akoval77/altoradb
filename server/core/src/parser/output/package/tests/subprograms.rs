use super::*;
use expression::{evaluate_local, Instruction};
use Value::{Null, Number as N};

fn session() -> Session {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.open_session().unwrap()
}

const SPEC: &str = "create package p as procedure run(v out number); end;";
const FUNCTION: &str = "function discounted(x in number, pct in number default 5)
    return number is begin return x - x * pct / 100; end discounted;";

fn source(declarations: &str, actions: &str) -> String {
    format!(
        "create or replace package body p as procedure run(v out number) as
        {declarations} begin {actions} end run; end p;"
    )
}

fn compile(declarations: &str, actions: &str) -> Result<PackageBody, PackageError> {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    s.compile_package_body(&source(declarations, actions), &spec)
}

#[test]
fn discount_maps_inputs_in_source_order_and_records_output_in_callers_slots() {
    let mut s = session();
    s.execute_ddl("create table altora.rates(code number, rate number)")
        .unwrap();
    let spec = s.compile_package_specification(
        "create package altora.pricing as procedure quote(p_amount in number, p_code in number, p_net out number); end;"
    ).unwrap();
    let body = s.compile_package_body(SUB, &spec).unwrap();
    assert_eq!(body.procedures(), spec.procedures());
    assert_eq!(body.dependencies()[0].name, "RATES");
    let helpers = &body.routines[0];
    assert_eq!(helpers.len(), 2);
    assert_eq!(helpers[0].signature.name, "DISCOUNTED");
    assert_eq!(helpers[0].code.local_types, [Number; 2]);
    assert_eq!(helpers[1].signature.name, "APPLY_RATE");
    assert_eq!(helpers[1].code.local_types, [Number; 4]);
    let Action::Call { inputs, call } = &body.code[0].actions[0].action else {
        panic!()
    };
    assert_eq!(call.index, 1);
    assert_eq!(call.offset, SUB.find("apply_rate(p_amount").unwrap());
    assert_eq!(call.inputs, [0, 1]);
    assert_eq!(call.outputs, [(2, PARAM_LIMIT + 2, Number)]);
    assert!(
        matches!(inputs.as_slice(), [Instruction::Load(a),Instruction::Load(k)] if *a == PARAM_LIMIT && *k == PARAM_LIMIT+1)
    );

    let Action::Assign {
        target,
        expr: Expr::Local(code),
    } = &helpers[1].code.actions[1].action
    else {
        panic!()
    };
    assert_eq!(*target, PARAM_LIMIT + 2);
    let [Instruction::Load(r), Instruction::Load(a), Instruction::Call(inner)] = code.as_slice()
    else {
        panic!()
    };
    assert_eq!((*r, *a), (PARAM_LIMIT + 3, PARAM_LIMIT));
    assert_eq!(inner.index, 0);
    assert_eq!(inner.inputs, [1, 0]);
    assert!(inner.outputs.is_empty());
    let Action::Assign {
        expr: Expr::Local(handler),
        ..
    } = &helpers[1].code.handlers[0].1[0].action
    else {
        panic!()
    };
    assert!(
        matches!(handler.last(), Some(Instruction::Call(c)) if c.index == 0 && c.inputs == [0])
    );
}

// Здесь функции состоят из одной команды RETURN. На границе вызова
// раскладываем готовые операнды по формальным слотам этой команды.
fn result(body: &PackageBody, expr: &Expr) -> Result<Value, Error> {
    let Expr::Local(code) = expr else { panic!() };
    evaluate_local(code, &[], |call, stack| {
        let routine = &body.routines[0][call.index];
        let mut values = vec![Null; PARAM_LIMIT + routine.code.local_types.len()];
        for (i, param) in routine.signature.params.iter().enumerate() {
            if let Some((_, value)) = &param.default {
                values[PARAM_LIMIT + i] = value.clone();
            }
        }
        for &index in call.inputs.iter().rev() {
            values[PARAM_LIMIT + index] = stack.pop().unwrap();
        }
        let Action::Return(Some(value)) = &routine.code.actions[0].action else {
            panic!()
        };
        value.eval(&values)
    })
}

#[test]
fn typed_postfix_code_preserves_priorities_nulls_signed_numbers_and_short_circuiting() {
    let functions =
        format!("{FUNCTION} function danger(x in number) return number as begin return 1/x; end;");
    for (expr, expected) in [
        ("1 + discounted(100) * 2", Ok(N(191))),
        ("discounted(pct => 20, x => 100)", Ok(N(80))),
        ("discounted(100, pct => null)", Ok(Null)),
        ("discounted(NULL)", Ok(Null)),
        ("discounted(discounted(100, 0))", Ok(N(95))),
        ("-(discounted(100) - 5) / 3 / 2", Ok(N(-15))),
        ("-9223372036854775808 + discounted(0)", Ok(N(i64::MIN))),
        ("discounted(99)", Err(Error("FRACTIONAL_RESULT"))),
        ("danger(0)", Err(Error("DIVISION_BY_ZERO"))),
    ] {
        let body = compile(&functions, &format!("v := {expr};")).unwrap();
        let Action::Assign { expr: code, .. } = &body.code[0].actions[0].action else {
            panic!()
        };
        assert_eq!(result(&body, code), expected, "{expr}");
    }

    let body = compile(
        &functions,
        "if 1=1 or danger(0)=1 then v:=1; end if;
         if 1=0 and danger(0)=1 then v:=2; end if;
         if null=0 or danger(1/0)=1 then v:=3; end if;",
    )
    .unwrap();
    for (step, expected) in
        body.code[0]
            .actions
            .iter()
            .zip([Ok(true), Ok(false), Err(Error("DIVISION_BY_ZERO"))])
    {
        let Action::If { condition, .. } = &step.action else {
            panic!()
        };
        assert_eq!(condition.eval(&[], &Execution::default()), expected);
    }
}

#[test]
fn separate_helper_lists_follow_the_specification_even_if_implementations_are_reversed() {
    let s = session();
    let spec = s
        .compile_package_specification("create package p as procedure a; procedure b; end;")
        .unwrap();
    let body = s
        .compile_package_body(
            "create package body p as
      procedure b as
        function f(x in number) return number as begin return x; end;
        procedure store(y in number) is z number := f(y); begin return; end;
      begin store(f(7)); exception when too_many_rows then store(f(8)); end;
      procedure a as
        function F(x in varchar2(4) default 'ёж') return varchar2(4) is begin return x; end;
      begin dbms_output.put_line(f()); end;
      end;",
            &spec,
        )
        .unwrap();
    assert_eq!(body.procedures(), spec.procedures());
    assert_eq!(body.routines[0].len(), 1);
    assert_eq!(
        body.routines[0][0].signature.returns,
        Some(ColumnType::Varchar2(4))
    );
    assert_eq!(body.routines[1].len(), 2);
    assert_eq!(body.routines[1][0].signature.returns, Some(Number));
    assert!(matches!(body.code[0].actions[0].action, Action::PutLine(_)));
    assert!(
        matches!(&body.code[1].handlers[0].1[0].action, Action::Call{call,..} if call.index == 1)
    );
    assert_eq!(body.routines[1][1].code.initializers.len(), 1);
}

#[test]
fn names_and_directions_are_checked_in_all_branches() {
    let proc = "procedure store(x in number, y out number) as begin y := x; end;";
    let both = format!("{FUNCTION} {proc}");
    for (stmt, code) in [
        ("v := unknown(1);", "UNKNOWN_NAME"),
        ("v := discounted(p => 1);", "UNKNOWN_NAME"),
        ("v := discounted(1, x => 1);", "DUPLICATE_NAME"),
        ("v := discounted(x=>1, X=>1);", "DUPLICATE_NAME"),
        ("v := discounted(x=>1, 1);", "SYNTAX"),
        ("v := discounted(pct=>5);", "PARAM_COUNT"),
        ("v := discounted(1,2,3);", "PARAM_COUNT"),
        ("v := discounted('a');", "TYPE_MISMATCH"),
        ("v := discounted(1, 'a');", "TYPE_MISMATCH"),
        ("v := store(1,v);", "TYPE_MISMATCH"),
        ("discounted(1);", "TYPE_MISMATCH"),
        ("store(1, v+1);", "DIRECTION_MISMATCH"),
        ("store(1, null);", "DIRECTION_MISMATCH"),
        ("store(1, 7);", "DIRECTION_MISMATCH"),
        ("store(y=>v);", "PARAM_COUNT"),
        ("for i in 1..2 loop store(1,i); end loop;", "WRITE_TO_INDEX"),
        ("return 1;", "TYPE_MISMATCH"),
    ] {
        let body = format!("if 0=1 then {stmt} end if;");
        let e = compile(&both, &body).unwrap_err();
        assert_eq!(e.error.code(), code, "{stmt}");
    }
    let two = "procedure two(x out number, y out number) is begin return; end;";
    assert_eq!(
        compile(two, "two(v,V);").unwrap_err().error,
        Error("DUPLICATE_NAME")
    );
    let nested = format!("{proc} procedure again(n in number) as begin store(1,n); end;");
    assert_eq!(
        compile(&nested, "return;").unwrap_err().error,
        Error("WRITE_TO_IN")
    );
}

#[test]
fn only_completed_neighbors_are_visible_and_outer_variables_are_inaccessible() {
    for (declarations, error) in [
        (
            "function f return number is begin return f(); end;",
            "UNKNOWN_NAME",
        ),
        (
            "procedure a is begin b(); end; procedure b is begin return; end;",
            "UNKNOWN_NAME",
        ),
        (
            "function f return number is begin return v; end;",
            "UNKNOWN_NAME",
        ),
        (
            "n number; function f return number is begin return n; end;",
            "UNKNOWN_NAME",
        ),
        ("procedure f is begin v:=1; end;", "UNKNOWN_NAME"),
        ("procedure V is begin return; end;", "DUPLICATE_NAME"),
        (
            "n number; procedure N is begin return; end;",
            "DUPLICATE_NAME",
        ),
        ("procedure run is begin return; end;", "DUPLICATE_NAME"),
        (
            "procedure f is begin return; end; function F return number as begin return 1; end;",
            "DUPLICATE_NAME",
        ),
        (
            "procedure f(x in number, X out number) as begin return; end;",
            "DUPLICATE_NAME",
        ),
        (
            "function f(x out number) return number as begin return 1; end;",
            "DIRECTION_MISMATCH",
        ),
        (
            "procedure f(x out number default 5) as begin return; end;",
            "DIRECTION_MISMATCH",
        ),
        (
            "function f return number is begin return; end;",
            "TYPE_MISMATCH",
        ),
        (
            "function f return number is begin return 'a'; end;",
            "TYPE_MISMATCH",
        ),
        (
            "function f(x in number default 'a') return number is begin return x; end;",
            "TYPE_MISMATCH",
        ),
    ] {
        let e = compile(declarations, "return;").unwrap_err();
        assert_eq!(e.error.code(), error, "{declarations}");
    }
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let private = source(
        "function f return number is begin return n; end;",
        "v := f();",
    )
    .replace("body p as", "body p as n number;");
    assert_eq!(
        s.compile_package_body(&private, &spec).unwrap_err().error,
        Error("UNKNOWN_NAME")
    );
}

#[test]
fn literal_width_is_checked_even_in_unused_text_helpers() {
    let f = "function f(x in varchar2(3) default null) return varchar2(3) as begin return x; end;";
    for bad in [
        f.replace("default null", "default 'ёж'"),
        f.replace("return x;", "return 'ёж';"),
    ] {
        assert_eq!(
            compile(&bad, "return;").unwrap_err().error,
            Error("STRING_LENGTH")
        );
    }
    for (stmt, error) in [
        ("dbms_output.put_line(f('ёж'));", "STRING_LENGTH"),
        ("dbms_output.put_line(f(1));", "TYPE_MISMATCH"),
        ("v := f('x') + 1;", "TYPE_MISMATCH"),
        ("v := -f();", "TYPE_MISMATCH"),
    ] {
        assert_eq!(compile(f, stmt).unwrap_err().error, Error(error));
    }
    compile(
        f,
        "if f() is null then dbms_output.put_line(f('я')); end if;",
    )
    .unwrap();
}

#[test]
fn public_api_exposes_only_specification_and_rejects_installation_before_execution_is_available() {
    let mut s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let sql = source(FUNCTION, "v:=discounted(100);");
    let body = s.compile_package_body(&sql, &spec).unwrap();
    assert_eq!(body.procedures(), spec.procedures());
    s.execute_package_ddl(SPEC).unwrap();
    let old = s.execute_package_ddl(&source("", "v:=1;")).unwrap();
    assert_eq!(s.execute_package_ddl(&sql), Err(SYNTAX));
    assert_eq!(s.package_info("p").unwrap(), old);
    s.enable_package_dictionary();
    let q = s
        .prepare("select object_name, argument_name from user_arguments where package_name='P'")
        .unwrap();
    let cursor = s.execute(q, &[]).unwrap();
    assert_eq!(
        s.fetch(cursor, 8).unwrap(),
        [[Value::Text("RUN".into()), Value::Text("V".into())]]
    );
    assert_eq!(
        s.prepare_output("begin p.discounted(:x); end;")
            .unwrap_err(),
        Error("UNKNOWN_NAME")
    );
}

#[test]
fn contextual_names_and_legacy_expressions_survive_a_neighbor_with_helpers() {
    let s = session();
    let spec = s
        .compile_package_specification("create package p as procedure run; procedure plain; end;")
        .unwrap();
    let sql = "create package body p as
        procedure run as
          return number; default number; continue number; is number;
          function f(default in number) return number is
          begin return default; end;
        begin
          return /* имя */ := f(default => 1);
          default := return;
          is := default;
          continue /* имя */ := is;
          return;
        end;
        procedure plain as x number; begin x := 3 + 4; end;
      end;";
    let body = s.compile_package_body(sql, &spec).unwrap();
    assert!(matches!(
        body.code[0].actions[4].action,
        Action::Return(None)
    ));
    assert!(body.routines[1].is_empty());
    assert!(matches!(
        body.code[1].actions[0].action,
        Action::Assign {
            expr: Expr::Arithmetic(_),
            ..
        }
    ));
    assert!(s
        .compile_package_body(&sql.replace("3 + 4", "f(1)"), &spec)
        .is_err());
}

#[test]
fn procedure_binding_retains_exact_text_target_width_and_checks_output_type() {
    let decl = "n varchar2(2);
        procedure store(out_value out varchar2(8), msg in varchar2(8) default 'я') as
        begin out_value := msg; end;";
    let body = compile(decl, "store(n);").unwrap();
    let Action::Call { inputs, call } = &body.code[0].actions[0].action else {
        panic!()
    };
    assert!(inputs.is_empty() && call.inputs.is_empty());
    assert_eq!(
        call.outputs,
        [(0, PARAM_LIMIT + 1, ColumnType::Varchar2(2))]
    );
    assert_eq!(compile(decl, "store(v);").unwrap_err().error, TYPE_MISMATCH);
    assert_eq!(
        compile(decl, "store(n,'123456789');").unwrap_err().error,
        Error("STRING_LENGTH")
    );
}

#[test]
fn contextual_procedure_calls_do_not_consume_control_statements() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for name in ["continue", "return", "exit", "for", "while", "elsif"] {
        let decl = format!("procedure {name} is begin return; end;");
        let sql = source(&decl, &format!("v := 0; {name} /* ) */ ();"));
        s.package_ddl_syntax(&sql, true)
            .unwrap_or_else(|e| panic!("{name} {e:?}"));
        let body = s.compile_package_body(&sql, &spec).unwrap();
        assert!(matches!(
            &body.code[0].actions[1].action,
            Action::Call { .. }
        ));
    }
    let sql = source(
        "procedure return(a in number) is begin return; end;
         function f(x in number) return number is begin return (x + 1); end;
         procedure elsif(a in number) is begin return; end;
         procedure while(a in number) is begin return; end;",
        "return(f(2)); while(1); elsif(a=>2);
         while (v = 0) loop
            if v = 1 then v := 2;
            elsif (v = 0) then continue;
            end if;
         end loop; return;",
    );
    s.package_ddl_syntax(&sql, true).unwrap();
    let body = s.compile_package_body(&sql, &spec).unwrap();
    let actions = &body.code[0].actions;
    assert!(actions[..3]
        .iter()
        .all(|step| matches!(step.action, Action::Call { .. })));
    assert!(matches!(actions[3].action, Action::While { .. }));
    assert!(matches!(actions[4].action, Action::Return(None)));
}
