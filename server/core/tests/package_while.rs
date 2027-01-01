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
