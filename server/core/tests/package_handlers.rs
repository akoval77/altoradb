//! Обработчики принадлежат одной реализации процедуры.
use altora_core::{
    Database, Instance,
    OutputBind::{In, Out},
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
