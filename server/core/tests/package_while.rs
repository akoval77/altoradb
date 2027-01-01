//! Условие вычисляется заново перед каждой итерацией процедуры.
use altora_core::{
    Database, Instance,
    OutputBind::{In, Out},
    PackageStatus, Session,
    Value::{self, Null, Number},
};

const SPEC: &str = "create package app.p as procedure run(n in number, z out number); end;";

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

fn body(locals: &str, actions: &str) -> String {
    format!(
        "create package body app.p as procedure run(n in number, z out number) as
             {locals} begin {actions} end; end;"
    )
}

fn runner(
    locals: &str,
    actions: &str,
) -> impl FnMut(Value) -> Result<Vec<Value>, altora_core::Error> {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    let pkg = s.execute_package_ddl(&body(locals, actions)).unwrap();
    assert_eq!(pkg.body.as_ref().unwrap().status, PackageStatus::Valid);
    let plan = s.prepare_output("begin app.p.run(:n,:z); end;").unwrap();
    move |value| s.execute_output(&plan, &[In(value), Out(8)])
}

#[test]
fn while_rechecks_both_operands_and_skips_null_conditions() {
    let mut run = runner(
        "a number := 0; b number := n;",
        "while a+1 <= b loop a := a+1; b := b-1; end loop; z := a;",
    );
    for (n, expected) in [(Number(6), 3), (Null, 0), (Number(-1), 0), (Number(1), 1)] {
        assert_eq!(run(n).unwrap(), [Number(expected)]);
    }
    let mut fail = runner(
        "a number := n;",
        "while a+1 > 0 loop a := a+1; end loop; z := a;",
    );
    assert_eq!(
        fail(Number(i64::MAX - 1)).unwrap_err().code(),
        "NUMERIC_OVERFLOW"
    );
    assert_eq!(fail(Number(-1)).unwrap(), [Number(-1)]);
}

#[test]
fn last_false_comparison_consumes_one_step() {
    let actions = "z := 0; while z < n loop z := z+1; end loop;";
    let mut exact = runner("", actions);
    assert_eq!(exact(Number(2047)).unwrap(), [Number(2047)]);
    assert_eq!(exact(Number(2048)).unwrap_err().code(), "STEP_LIMIT");
    let mut extra = runner("", &format!("{actions} z := 1;"));
    assert_eq!(extra(Number(2047)).unwrap_err().code(), "STEP_LIMIT");
    assert_eq!(extra(Number(2046)).unwrap(), [Number(1)]);
    let mut infinite = runner("", "while 1 = 1 loop z := n; end loop;");
    assert_eq!(infinite(Number(1)).unwrap_err().code(), "STEP_LIMIT");
}

#[test]
fn while_is_contextual_and_requires_a_nonempty_procedure_loop() {
    let mut run = runner(
        "while number := 0;",
        "while while < n loop while /* target */ := while+1; end loop; z := while;",
    );
    assert_eq!(run(Number(3)).unwrap(), [Number(3)]);
    let mut s = session();
    assert!(s
        .prepare_output("begin while 1 = 0 loop :v := 1; end loop; end;")
        .is_err());
    s.prepare_output("declare while number; begin while := 0; end;")
        .unwrap();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for actions in [
        "while 1 = 0 loop end loop;",
        "while 1 = 0 z := 1; end loop;",
        "while 1 loop z := 1; end loop;",
        "while 1 = 0 loop z := 1; end;",
    ] {
        let text = body("", actions);
        assert_eq!(s.execute_package_ddl(&text).unwrap_err().code(), "SYNTAX");
        assert_eq!(
            s.compile_package_body(&text, &spec)
                .unwrap_err()
                .error
                .code(),
            "SYNTAX"
        );
    }
}

#[test]
fn exit_skips_the_tail_and_the_next_comparison() {
    let mut exact = runner(
        "",
        "z := 0; while 1 = 1 loop z := z+1; exit when z=n; end loop;",
    );
    assert_eq!(exact(Number(1365)).unwrap(), [Number(1365)]);
    assert_eq!(exact(Number(1366)).unwrap_err().code(), "STEP_LIMIT");
    let mut run = runner(
        "exit number := 0;",
        "z := 0; while exit < 3 loop exit /* target */ := exit+1;
         exit when exit = n; z := z+1; end loop;",
    );
    for (n, want) in [(Number(1), 0), (Number(3), 2), (Null, 3), (Number(4), 3)] {
        assert_eq!(run(n).unwrap(), [Number(want)]);
    }
}

#[test]
fn nested_if_propagates_exit_only_to_the_nearest_loop() {
    let mut inner_while = runner(
        "a number;",
        "z := 0; for i in reverse 1..3 loop a := 0;
           while 1=1 loop a := a+1;
             if a = i then if n = 1 then exit when a = i; else exit when n = 2; end if; end if;
             z := z+1;
           end loop;
           z := z+i;
         end loop;",
    );
    for n in [1, 2] {
        assert_eq!(inner_while(Number(n)).unwrap(), [Number(9)]);
    }
    let mut inner_for = runner(
        "a number := 0;",
        "z := 0; while a < 3 loop a := a+1;
           for i in reverse 1..3 loop exit when i = a; z := z+i; end loop;
           z := z+a;
         end loop;",
    );
    assert_eq!(inner_for(Null).unwrap(), [Number(14)]);
}

#[test]
fn exit_validates_scope_dead_code_and_shared_limits() {
    let mut s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let locals = (0..64).map(|i| format!("v{i} number;")).collect::<String>();
    let actions = "while 1 = 0 loop exit when n = 1; end loop;".repeat(512);
    let nested = |d| {
        format!(
            "{}for i in 1..2 loop while 1=1 loop exit when i=1; end loop; end loop; {}",
            "if n > 0 then ".repeat(d),
            "end if; ".repeat(d)
        )
    };
    s.compile_package_body(&body(&locals, &actions), &spec)
        .unwrap();
    s.compile_package_body(&body("", &nested(30)), &spec)
        .unwrap();
    for (vars, code, expected) in [
        ("", format!("{actions} z := 0;"), "ACTION_LIMIT"),
        ("", nested(31), "NESTING_LIMIT"),
        (
            locals.as_str(),
            "while 1=0 loop for i in 1..1 loop exit when i=1; end loop; end loop;".into(),
            "LOCAL_LIMIT",
        ),
        (
            "",
            "while 1=0 loop exit when 1=1; z := 'x'; end loop;".into(),
            "TYPE_MISMATCH",
        ),
    ] {
        assert_eq!(
            s.compile_package_body(&body(vars, &code), &spec)
                .unwrap_err()
                .error
                .code(),
            expected
        );
    }
    s.execute_package_ddl(SPEC).unwrap();
    for actions in [
        "if n=1 then exit when n=1; end if;",
        "while n=0 loop z := 0; end loop; exit when n=0;",
        "for i in 1..2 loop exit; end loop;",
        "while n=0 loop exit 1=1; end loop;",
    ] {
        let text = body("", actions);
        assert_eq!(s.execute_package_ddl(&text).unwrap_err().code(), "SYNTAX");
        assert_eq!(
            s.compile_package_body(&text, &spec)
                .unwrap_err()
                .error
                .code(),
            "SYNTAX"
        );
    }
    s.prepare_output("declare exit number; begin exit := 0; end;")
        .unwrap();
    assert!(s.prepare_output("begin exit when 1=1; end;").is_err());
}
