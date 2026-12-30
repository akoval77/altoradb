use altora_core::{Database, Instance, Session};

fn setup() -> Session {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.t (id number, label varchar2(16))")
        .unwrap();
    s
}

fn check(s: &Session, sql: &str, code: &str, line: usize, column: usize) {
    let e = s.prepare_output_with_diagnostics(sql).unwrap_err();
    assert_eq!(
        (e.error.code(), e.line, e.column),
        (code, line, column),
        "{sql}"
    );
}

#[test]
fn source_lookahead_reports_the_invalid_token() {
    let s = setup();
    check(
        &s,
        "begin\n  select 1 = 1 into :x from dual; end;",
        "SYNTAX",
        2,
        12,
    );
}

#[test]
fn deferred_resolution_reports_the_unknown_column() {
    let s = setup();
    check(
        &s,
        "begin\n  select missing into :x from app.t; end;",
        "UNKNOWN_NAME",
        2,
        10,
    );
}

#[test]
fn lookahead_handles_first_token_and_unicode_comments() {
    let s = setup();
    check(
        &s,
        "begin\r\n  select /*ёж*/ <= 1 into :x from dual; end;",
        "SYNTAX",
        2,
        17,
    );
}

#[test]
fn resolution_uses_the_source_block_across_into() {
    let s = setup();
    for (sql, code, line, col) in [
        (
            "begin\r\nselect id, /*ёж*/ missing into :x,:y from app.t; end;",
            "UNKNOWN_NAME",
            2,
            19,
        ),
        (
            "begin\nselect missing into :x from all_tables; end;",
            "UNKNOWN_NAME",
            2,
            8,
        ),
        (
            "begin\r\nselect id into /*ёж*/\r\n :x from app.t where missing = 1; end;",
            "UNKNOWN_NAME",
            3,
            22,
        ),
        (
            "begin\r\nselect id into :x from app.t\r\n order by /*ёж*/ missing desc; end;",
            "UNKNOWN_NAME",
            3,
            18,
        ),
        (
            "begin\nselect id into :x from app.t\n order by 0 desc; end;",
            "ORDER_POSITION",
            3,
            11,
        ),
        (
            "begin\nselect missing into :x from absent; end;",
            "NO_TABLE",
            2,
            29,
        ),
    ] {
        check(&s, sql, code, line, col);
    }
}

#[test]
fn standalone_select_keeps_error_precedence() {
    let mut s = setup();
    for (sql, code) in [
        ("select missing = 0 from app.t", "SYNTAX"),
        ("select missing from absent", "NO_TABLE"),
        ("select id from app.t where missing @", "SYNTAX"),
        ("select id from app.t order by 0 =", "SYNTAX"),
    ] {
        assert_eq!(s.prepare(sql).unwrap_err().code(), code, "{sql}");
    }
}
