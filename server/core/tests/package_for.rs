//! Целочисленный FOR доступен только в реализации процедуры пакета.
use altora_core::{
    Database, Instance,
    OutputBind::{In, Out},
    PackageStatus, Session, Value,
};

const SPEC: &str = "create package app.p as procedure run(n in number, z out number); end;";

fn body(locals: &str, actions: &str) -> String {
    format!(
        "create package body app.p as seed number := 0;
         procedure run(n in number, z out number) as {locals}
         begin {actions} end; end;"
    )
}

fn session() -> Session {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.open_session().unwrap()
}

fn check_calls(source: &str, cases: &[(i64, i64)]) {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    let p = s.execute_package_ddl(source).unwrap();
    assert_eq!(p.body.as_ref().unwrap().status, PackageStatus::Valid);
    let call = s.prepare_output("begin app.p.run(:n,:z); end;").unwrap();
    for &(n, expected) in cases {
        assert_eq!(
            s.execute_output(&call, &[In(Value::Number(n)), Out(8)])
                .unwrap(),
            [Value::Number(expected)]
        );
    }
}

#[test]
fn bounds_are_evaluated_once_per_entry_and_sibling_indices_can_reuse_names() {
    check_calls(
        &body(
            "k number := n;",
            "z := seed;
             for i in 1..k loop
                 k := 0;
                 if i > 1 then
                     for j in reverse (i - 1)..i loop
                         z := z * 10 + j;
                     end loop;
                 else
                     z := i;
                 end if;
             end loop;
             for I in 9..9 loop z := z * 10 + i; end loop;",
        ),
        &[(3, 121329), (1, 19), (0, 9)],
    );
}

#[test]
fn keywords_are_contextual_and_anonymous_blocks_keep_their_grammar() {
    check_calls(
        &body(
            "for number := n; reverse number := 1; loop number := 3;",
            "for /* target */ := for + reverse;
             z := for;
             for i in reverse /* lower */ .. loop loop z := z * 10 + i; end loop;
             for i in reverse -1..+1 loop z := z * 10 + i; end loop;",
        ),
        &[(1, 2123099)],
    );
    let s = session();
    s.prepare_output("declare for number; begin for := 1; end;")
        .unwrap();
    assert!(s
        .prepare_output("begin for i in 1..2 loop :n := i; end loop; end;")
        .is_err());
}

#[test]
fn both_passes_reject_bad_ranges_empty_bodies_and_unsupported_loops() {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for actions in [
        "for i in 1.2 loop z := i; end loop;",
        "for i in 1. .2 loop z := i; end loop;",
        "for i in 1./* gap */.2 loop z := i; end loop;",
        "for i in 1...2 loop z := i; end loop;",
        "for i in 1..2 loop /* empty */ end loop;",
        "for i in 1..2 loop z := i; end;",
        "for i in 1..2 loop z := i; end loop i;",
        "for i in reverse (select id from app.t) loop z := 1; end loop;",
        "loop z := 1; end loop;",
        "while n > 0 loop z := n; end loop named;",
    ] {
        let source = body("", actions);
        assert_eq!(s.execute_package_ddl(&source).unwrap_err().code(), "SYNTAX");
        assert!(s.compile_package_body(&source, &spec).is_err());
    }
}

#[test]
fn skipped_bodies_are_bound_and_all_active_indices_are_read_only() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let rejected = |actions: &str, code: &str| {
        let source = body("v number;", actions);
        let error = s.compile_package_body(&source, &spec).unwrap_err();
        assert_eq!(error.error.code(), code);
    };
    for name in ["n", "Z", "v", "SEED", "i"] {
        rejected(
            &format!("for i in 2..1 loop for {name} in 1..2 loop z := 0; end loop; end loop;"),
            "DUPLICATE_NAME",
        );
    }
    for actions in [
        "for i in i..n loop z := i; end loop;",
        "for i in 1..i loop z := i; end loop;",
        "for i in 2..1 loop z := missing; end loop;",
        "for i in 1..n loop z := i; end loop; z := i;",
    ] {
        rejected(actions, "UNKNOWN_NAME");
    }
    for action in [
        "I := 3;",
        "select id into i from app.t;",
        "select id, qty into v, I from app.t;",
        "for j in 1..2 loop if j = 1 then i := j; end if; end loop;",
    ] {
        rejected(
            &format!("for i in 2..1 loop {action} end loop;"),
            "WRITE_TO_INDEX",
        );
    }
    rejected("for i in 1..n loop n := i; end loop;", "WRITE_TO_IN");
    rejected("for i in 'x'..n loop z := i; end loop;", "TYPE_MISMATCH");
    rejected("for i in 1..'x' loop z := i; end loop;", "TYPE_MISMATCH");
    rejected("for i in 2..1 loop z := 'x'; end loop;", "TYPE_MISMATCH");
}

#[test]
fn active_indices_share_local_limit_and_each_static_action_counts_once() {
    let locals = (0..63).map(|i| format!("v{i} number;")).collect::<String>();
    let loops = "for i in n..n loop z := i; end loop;".repeat(512);
    check_calls(&body(&locals, &loops), &[(7, 7)]);
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for (extra, actions, code) in [
        ("", format!("{loops} z := 0;"), "ACTION_LIMIT"),
        ("more number;", loops, "LOCAL_LIMIT"),
        (
            "",
            "for i in 1..2 loop for j in 1..2 loop z := i + j; end loop; end loop;".into(),
            "LOCAL_LIMIT",
        ),
    ] {
        let source = body(&format!("{locals}{extra}"), &actions);
        assert_eq!(
            s.compile_package_body(&source, &spec)
                .unwrap_err()
                .error
                .code(),
            code
        );
    }
}

#[test]
fn for_and_if_share_the_nesting_limit_in_both_passes() {
    let nested = |depth| {
        body(
            "",
            &format!(
                "{} for i in 1..n loop z := i; end loop; {}",
                "if n > 0 then ".repeat(depth),
                "end if; ".repeat(depth)
            ),
        )
    };
    check_calls(&nested(31), &[(3, 3)]);
    let mut s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let source = nested(32);
    assert_eq!(
        s.compile_package_body(&source, &spec)
            .unwrap_err()
            .error
            .code(),
        "NESTING_LIMIT"
    );
    s.execute_package_ddl(SPEC).unwrap();
    assert_eq!(
        s.execute_package_ddl(&source).unwrap_err().code(),
        "NESTING_LIMIT"
    );
}
