use altora_core::{
    BindDirection::{In, Out},
    ColumnType::{Number, Varchar2},
    Database, Instance, OutputParam, PackageDependency, PackageError,
    PackagePart::{self, Body, Specification},
    Privilege::{Metadata, Select},
    Session, Value,
};

const SPEC: &str = "CREATE PACKAGE app.echo_pkg AS
  PROCEDURE echo_num(p_in IN NUMBER, p_out OUT NUMBER);
END echo_pkg;";
const BODY: &str = "CREATE PACKAGE BODY app.echo_pkg AS
  PROCEDURE echo_num(p_in IN NUMBER, p_out OUT NUMBER) AS
  BEGIN
    p_out := p_in;
  END echo_num;
END echo_pkg;";
const TABLE: &str = "create table app.t(id number, label varchar2(16))";

fn session() -> Session {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    s
}

fn check(e: PackageError, part: PackagePart, code: &str, line: usize, column: usize) {
    assert_eq!(
        (e.part, e.error.code(), e.line, e.column),
        (part, code, line, column)
    );
}

#[test]
fn repair_one_error_and_bind_without_running_a_query_or_changing_output() {
    let mut s = session();
    let spec = s
        .compile_package_specification(
            "create package app.counter_pkg as
        procedure take(p_id in number, p_n out number, p_text out varchar2(16));
        end;",
        )
        .unwrap();
    let body = "CREATE OR REPLACE PACKAGE BODY app.counter_pkg AS
  calls NUMBER := 0;
  PROCEDURE take(p_id IN NUMBER, p_n OUT NUMBER, p_text OUT VARCHAR2(16)) AS
  BEGIN
    calls := calls + 1;
    SELECT label INTO p_text FROM app.t WHERE id = p_id;
    p_n := calls;
    DBMS_OUTPUT.PUT_LINE(p_text);
  END take;
END counter_pkg;";
    s.dbms_output().enable();
    s.dbms_output().put_line("до").unwrap();
    let stmt = s.prepare("select 1 from dual").unwrap();
    let cursor = s.execute(stmt, &[]).unwrap();

    let broken = body.replace("SELECT label", "SELECT absent_col");
    let error = s.compile_package_body(&broken, &spec).unwrap_err();
    check(error, Body, "UNKNOWN_NAME", 6, 12);
    let fixed = broken.replace("absent_col", "label");
    assert_eq!(fixed, body);
    let plan = s.compile_package_body(&fixed, &spec).unwrap();
    assert_eq!((plan.schema(), plan.name()), ("APP", "COUNTER_PKG"));
    assert!(!spec.replace() && plan.replace());
    assert_eq!(spec.procedures(), plan.procedures());
    let take = &plan.procedures()[0];
    assert_eq!(take.name, "TAKE");
    assert_eq!(
        take.params,
        [
            OutputParam {
                name: "P_ID".into(),
                direction: In,
                column_type: Number
            },
            OutputParam {
                name: "P_N".into(),
                direction: Out,
                column_type: Number
            },
            OutputParam {
                name: "P_TEXT".into(),
                direction: Out,
                column_type: Varchar2(16)
            },
        ]
    );
    assert_eq!(
        plan.dependencies(),
        [PackageDependency {
            schema: "APP".into(),
            name: "T".into(),
            version: s.table("app.t").unwrap().version,
        }]
    );
    assert_eq!(s.fetch(cursor, 1).unwrap(), [[Value::Number(1)]]);
    assert_eq!(s.dbms_output().get_lines(10), ["до"]);
}

#[test]
fn both_units_require_one_matching_declaration_and_definition() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let twice = SPEC.replace("END echo_pkg;", "  PROCEDURE ECHO_NUM;\nEND echo_pkg;");
    check(
        s.compile_package_specification(&twice).unwrap_err(),
        Specification,
        "DUPLICATE_PROCEDURE",
        3,
        13,
    );
    let extra = SPEC.replace("END echo_pkg;", "  PROCEDURE extra;\nEND echo_pkg;");
    let two = s.compile_package_specification(&extra).unwrap();
    check(
        s.compile_package_body(BODY, &two).unwrap_err(),
        Body,
        "MISSING_IMPLEMENTATION",
        6,
        1,
    );
    let changed = s
        .compile_package_specification(&SPEC.replace("OUT NUMBER", "IN NUMBER"))
        .unwrap();
    check(
        s.compile_package_body(BODY, &changed).unwrap_err(),
        Body,
        "DIRECTION_MISMATCH",
        2,
        44,
    );
    for (before, after, code) in [
        (
            "p_in IN NUMBER, p_out OUT NUMBER",
            "p_out OUT NUMBER, p_in IN NUMBER",
            "PARAM_NAME_MISMATCH",
        ),
        (", p_out OUT NUMBER", "", "PARAM_COUNT"),
        ("p_in IN NUMBER", "p_in IN VARCHAR2(12)", "TYPE_MISMATCH"),
        ("p_out OUT NUMBER", "P_IN OUT NUMBER", "DUPLICATE_NAME"),
        (
            "END echo_pkg;",
            "procedure ECHO_NUM as begin p_out := 0; end; end;",
            "DUPLICATE_PROCEDURE",
        ),
        (
            "END echo_pkg;",
            "procedure other as begin p_out := 0; end; end;",
            "UNKNOWN_NAME",
        ),
        ("app.echo_pkg", "other.echo_pkg", "PACKAGE_MISMATCH"),
        ("END echo_num;", "END echo_pkg;", "END_NAME_MISMATCH"),
        ("END echo_pkg;", "END echo_num;", "END_NAME_MISMATCH"),
    ] {
        assert_eq!(
            s.compile_package_body(&BODY.replace(before, after), &spec)
                .unwrap_err()
                .error
                .code(),
            code,
            "{after}"
        );
    }
    assert!(s
        .compile_package_body(BODY, &spec)
        .unwrap()
        .dependencies()
        .is_empty());
}

#[test]
fn diagnostics_use_original_tokens_in_skipped_branches_and_queries() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for (stmt, code, column) in [
        (
            "IF 1 = 0 THEN SYS.DBMS_OUTPUT.PUT_LINE('ёж'); unknown_var := 0; END IF;",
            "UNKNOWN_NAME",
            51,
        ),
        (
            "IF 1 = 0 THEN SYS.DBMS_OUTPUT.PUT_LINE(1); p_out := 0; END IF;",
            "TYPE_MISMATCH",
            44,
        ),
        ("IF 1 = 0 THEN p_in := 1; END IF;", "WRITE_TO_IN", 19),
        (
            "WHILE /*ёж*/ absent <= p_in LOOP p_out := 0; END LOOP;",
            "UNKNOWN_NAME",
            18,
        ),
        (
            "WHILE p_in < /*ёж*/ 'нет' LOOP p_out := 0; END LOOP;",
            "TYPE_MISMATCH",
            25,
        ),
        (
            "WHILE 1 = 0 LOOP EXIT WHEN 1 = /*ёж*/ absent; END LOOP;",
            "UNKNOWN_NAME",
            43,
        ),
        (
            "WHILE 1 = 0 LOOP EXIT WHEN /*ёж*/ 'да' = 1; END LOOP;",
            "TYPE_MISMATCH",
            39,
        ),
        (
            "WHILE 1 = 0 LOOP /*ёж*/ p_out := 'нет'; END LOOP;",
            "TYPE_MISMATCH",
            38,
        ),
        ("SELECT id INTO p_in FROM app.t;", "WRITE_TO_IN", 20),
        (
            "FOR i IN 2..1 LOOP /*ёж*/ I := 0; END LOOP;",
            "WRITE_TO_INDEX",
            31,
        ),
        (
            "FOR i IN 2..1 LOOP /*ёж*/ SELECT id INTO I FROM app.t; END LOOP;",
            "WRITE_TO_INDEX",
            46,
        ),
        ("SELECT id INTO p_out FROM t;", "TABLE_SCHEMA_REQUIRED", 31),
        ("p_out := 1 + :b;", "BIND_IN_PACKAGE", 18),
        (
            "SELECT id INTO p_out FROM app.t WHERE id = :b;",
            "BIND_IN_PACKAGE",
            48,
        ),
        (
            "SELECT id INTO p_out FROM app.t WHERE /*ёж*/ absent = 0;",
            "UNKNOWN_NAME",
            50,
        ),
    ] {
        let sql = BODY.replace("p_out := p_in;", stmt).replace('\n', "\r\n");
        check(
            s.compile_package_body(&sql, &spec).unwrap_err(),
            Body,
            code,
            4,
            column,
        );
    }
}

#[test]
fn declarations_and_protocol_boundaries() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for (find, replacement, code) in [
        (
            "PROCEDURE",
            "x number; X number; PROCEDURE",
            "DUPLICATE_NAME",
        ),
        ("PROCEDURE", "p_in number; PROCEDURE", "DUPLICATE_NAME"),
        ("PROCEDURE", "echo_num number; PROCEDURE", "DUPLICATE_NAME"),
        ("PROCEDURE", "x number := 1+2; PROCEDURE", "SYNTAX"),
        ("PROCEDURE", "x number := 'a'; PROCEDURE", "TYPE_MISMATCH"),
        (
            "PROCEDURE",
            "x varchar2(3) := 'ёж'; PROCEDURE",
            "STRING_LENGTH",
        ),
        ("BEGIN", "x varchar2(3) := 'ёж'; BEGIN", "STRING_LENGTH"),
        ("BEGIN", "p_out number; BEGIN", "DUPLICATE_NAME"),
        (
            "BEGIN",
            "v number := 9223372036854775808; BEGIN",
            "NUMERIC_OVERFLOW",
        ),
        ("p_in;", "'текст';", "TYPE_MISMATCH"),
        (
            "p_out := p_in;",
            "select label into p_out from app.t;",
            "TYPE_MISMATCH",
        ),
        (
            "p_out := p_in;",
            "select id,id into p_out,p_out from app.t;",
            "DUPLICATE_NAME",
        ),
        (
            "p_out := p_in;",
            "select * into p_out from app.t;",
            "COLUMN_COUNT",
        ),
    ] {
        assert_eq!(
            s.compile_package_body(&BODY.replace(find, replacement), &spec)
                .unwrap_err()
                .error
                .code(),
            code,
            "{replacement}"
        );
    }
    let ambiguous = BODY
        .replace("BEGIN", "id number; BEGIN")
        .replace("p_out := p_in;", "select id into p_out from app.t;");
    check(
        s.compile_package_body(&ambiguous, &spec).unwrap_err(),
        Body,
        "AMBIGUOUS_NAME",
        4,
        12,
    );
    let insert = BODY.replace("p_out := p_in;", "insert into app.t values(1,null);");
    let plan = s.compile_package_body(&insert, &spec).unwrap();
    assert_eq!(plan.dependencies().len(), 1);
    assert_eq!(plan.dependencies()[0].name, "T");
    for stmt in [
        "dbms_output.enable;",
        "dbms_output.get_line(p_out,p_in);",
        "other.p();",
        "echo_num(p_in,p_out);",
        "select 1 into p_out from sys.dual;",
        "select table_name into p_out from sys.user_tables;",
        "select id into p_out from app.t join app.t on t.id = t.id;",
        "insert into app.t(id,label) values(1,null);",
        "insert into app.t values(1,null) returning id into p_out;",
        "drop table app.t;",
        "commit;",
        "rollback;",
        "execute immediate 'select 1 from dual';",
        "p_out := p_in; exception when others then p_out := 0;",
    ] {
        assert!(
            s.compile_package_body(&BODY.replace("p_out := p_in;", stmt), &spec)
                .is_err(),
            "{stmt}"
        );
    }
    for bad in [
        SPEC.replace("app.echo_pkg", "app.Dbms_output"),
        SPEC.replace("app.echo_pkg", "dbms_output"),
        SPEC.replace("IN NUMBER", "IN OUT NUMBER"),
        SPEC.replace("OUT NUMBER", "OUT VARCHAR2(32768)"),
        SPEC.replace("PROCEDURE", "FUNCTION"),
        SPEC.replace("OUT NUMBER", "OUT VARCHAR2(0)"),
        SPEC.replace("p_out OUT", "p_IN OUT"),
    ] {
        assert!(s.compile_package_specification(&bad).is_err(), "{bad}");
    }
    let collection = BODY.replace("BEGIN", "batch dbms_output.chararr; BEGIN");
    assert!(s.compile_package_body(&collection, &spec).is_err());
}

#[test]
fn names_default_to_current_schema_and_alter_is_only_parsed() {
    let mut s = session();
    s.set_current_schema("app").unwrap();
    let spec = s
        .compile_package_specification(&SPEC.replace("app.", ""))
        .unwrap();
    assert_eq!((spec.schema(), spec.name()), ("APP", "ECHO_PKG"));
    s.compile_package_body(BODY, &spec).unwrap();
    for (name, part) in [
        ("compile body;", Body),
        ("CoMpIlE specification", Specification),
    ] {
        let cmd = s
            .parse_alter_package(&format!("alter package missing {name}"))
            .unwrap();
        assert_eq!(
            (cmd.schema.as_str(), cmd.name.as_str(), cmd.part),
            ("APP", "MISSING", part)
        );
    }
    assert_eq!(
        s.parse_alter_package("alter package altora.p compile body")
            .unwrap()
            .schema,
        "ALTORA"
    );
    for bad in [
        "alter package p compile",
        "alter package p compile spec;",
        "alter package p compile body; commit;",
        "alter package sys.dbms_output compile body;",
    ] {
        assert!(s.parse_alter_package(bad).is_err(), "{bad}");
    }
    check(
        s.compile_package_body(&format!("{BODY}\nSELECT 1 FROM app.t;"), &spec)
            .unwrap_err(),
        Body,
        "SYNTAX",
        7,
        1,
    );
    check(
        s.compile_package_specification(&SPEC.replace("END", "\0END"))
            .unwrap_err(),
        Specification,
        "SYNTAX",
        3,
        1,
    );
}

#[test]
fn table_privileges_and_persistent_versions_are_resolved_on_each_compilation() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("reader").unwrap();
    let mut owner = db.open_session().unwrap();
    let s = db.open_session_as("reader").unwrap();
    owner.execute_ddl(TABLE).unwrap();
    let table = owner.table("app.t").unwrap();
    let spec = s
        .compile_package_specification(&SPEC.replace("app.", ""))
        .unwrap();
    let body = BODY.replace("app.echo_pkg", "echo_pkg").replace(
        "p_out := p_in;",
        "select id into p_out from app.t; if 0=1 then select id into p_out from APP.T; end if;",
    );
    owner.grant(&table, "reader", &[Metadata]).unwrap();
    check(
        s.compile_package_body(&body, &spec).unwrap_err(),
        Body,
        "NO_TABLE",
        4,
        31,
    );
    owner.grant(&table, "reader", &[Select]).unwrap();
    let first = s.compile_package_body(&body, &spec).unwrap();
    assert_eq!(first.dependencies().len(), 1);
    owner.revoke(&table, "reader", &[Select]).unwrap();
    assert!(s.compile_package_body(&body, &spec).is_err());
    owner.execute_ddl("drop table app.t").unwrap();
    owner.execute_ddl(TABLE).unwrap();
    let next = owner.table("app.t").unwrap();
    owner.grant(&next, "reader", &[Select]).unwrap();
    let second = s.compile_package_body(&body, &spec).unwrap();
    assert_eq!(first.dependencies()[0].version, table.version);
    assert_eq!(second.dependencies()[0].version, next.version);
    assert_ne!(first.dependencies(), second.dependencies());
}

#[test]
fn reserved_package_names_do_not_depend_on_schema_qualification() {
    let s = session();
    for name in ["begin", "IF", "Dbms_Output", "body", "procedure"] {
        for prefix in ["", "app."] {
            let full = format!("{prefix}{name}");
            let spec = format!("create package {full} as procedure echo_num; end;");
            let alter = format!("alter package {full} compile body;");
            assert!(s.compile_package_specification(&spec).is_err(), "{full}");
            assert!(s.parse_alter_package(&alter).is_err(), "{full}");
        }
    }
}

#[test]
fn for_loop_and_reverse_remain_usable_as_package_and_member_names() {
    let mut s = session();
    for name in ["FoR", "LoOp", "ReVeRsE"] {
        let spec =
            format!("create package app.{name} as procedure loop(reverse out number); end {name};");
        let body = format!(
            "create package body app.{name} as
                procedure loop(reverse out number) as for number;
                begin for := 7; reverse := for; end loop;
            end {name};"
        );
        s.execute_package_ddl(&spec).unwrap();
        s.execute_package_ddl(&body).unwrap();
        let plan = s
            .prepare_output(&format!("begin app.{name}.loop(:v); end;"))
            .unwrap();
        assert_eq!(
            s.execute_output(&plan, &[altora_core::OutputBind::Out(8)])
                .unwrap(),
            [Value::Number(7)]
        );
    }
}

#[test]
fn source_limits_are_per_unit_and_count_utf8_bytes() {
    let s = session();
    let pad = |sql: &str| {
        let prefix = "-- ёж\n";
        format!(
            "{prefix}{}{sql}",
            " ".repeat(65536 - prefix.len() - sql.len())
        )
    };
    let spec = pad(SPEC);
    let body = pad(BODY);
    let interface = s.compile_package_specification(&spec).unwrap();
    s.compile_package_body(&body, &interface).unwrap();
    check(
        s.compile_package_specification(&format!(" {spec}"))
            .unwrap_err(),
        Specification,
        "SQL_LENGTH",
        4,
        13,
    );
    check(
        s.compile_package_body(&format!(" {body}"), &interface)
            .unwrap_err(),
        Body,
        "SQL_LENGTH",
        7,
        13,
    );
    let cut = format!("--{}ё", " ".repeat(65_533));
    check(
        s.compile_package_specification(&cut).unwrap_err(),
        Specification,
        "SQL_LENGTH",
        1,
        65_536,
    );
}

#[test]
fn parameters_private_variables_locals_and_actions_have_independent_limits() {
    let s = session();
    let arguments = (0..32)
        .map(|i| format!("p{i} in number"))
        .collect::<Vec<_>>()
        .join(",");
    let header = format!("procedure f({arguments})");
    let spec = format!("create package p as {header}; end;");
    let interface = s.compile_package_specification(&spec).unwrap();
    let variables = |prefix: &str| {
        (0..64)
            .map(|i| format!("{prefix}{i} number;"))
            .collect::<String>()
    };
    let body = format!(
        "create package body p as {} {header} as {} begin {} end; end;",
        variables("g"),
        variables("l"),
        "l63:=g63+p31;".repeat(1024)
    );
    s.compile_package_body(&body, &interface).unwrap();
    // Первый параметр после 64 закрытых переменных не должен стать NULL.
    let with_text = |sql: &str| sql.replace("p0 in number", "p0 in varchar2(16)");
    let changed = s.compile_package_specification(&with_text(&spec)).unwrap();
    let mixed = with_text(&body).replacen("g63+p31", "g63+p0", 1);
    assert_eq!(
        s.compile_package_body(&mixed, &changed)
            .unwrap_err()
            .error
            .code(),
        "TYPE_MISMATCH"
    );
    let too_many = spec.replace("p31 in number", "p31 in number, extra out number");
    assert_eq!(
        s.compile_package_specification(&too_many)
            .unwrap_err()
            .error
            .code(),
        "PARAM_LIMIT"
    );
    for (from, to, code) in [
        ("g63 number;", "g63 number; more number;", "PRIVATE_LIMIT"),
        ("l63 number;", "l63 number; more number;", "LOCAL_LIMIT"),
        ("begin", "begin l0:=0;", "ACTION_LIMIT"),
        ("l63 number;", "l63 varchar2(16);", "TYPE_MISMATCH"),
    ] {
        assert_eq!(
            s.compile_package_body(&body.replace(from, to), &interface)
                .unwrap_err()
                .error
                .code(),
            code
        );
    }
    let nested = |n| {
        format!(
            "{} l63:=0; {}",
            "if 1=1 then ".repeat(n),
            "end if; ".repeat(n)
        )
    };
    let one = body.replace(&"l63:=g63+p31;".repeat(1024), "PLACE");
    s.compile_package_body(&one.replace("PLACE", &nested(32)), &interface)
        .unwrap();
    assert_eq!(
        s.compile_package_body(&one.replace("PLACE", &nested(33)), &interface)
            .unwrap_err()
            .error
            .code(),
        "NESTING_LIMIT"
    );
}

#[test]
fn distinguish_sort_directions_from_names_in_select_into() {
    let mut s = session();
    s.execute_ddl("create table app.sorts (id number, asc number, desc number)")
        .unwrap();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let template = BODY.replace("BEGIN", "asc number; desc number; BEGIN");
    for direction in ["asc", "DESC"] {
        let statement =
            format!("select id into p_out from app.sorts where id = p_in order by id {direction};");
        let body = template.replace("p_out := p_in;", &statement);
        s.compile_package_body(&body, &spec).unwrap();
        for sql in [
            format!("select {direction} into p_out from app.sorts;"),
            format!("select id into p_out from app.sorts where {direction} = p_in;"),
            format!("select id into p_out from app.sorts where id = {direction};"),
            format!("select id into p_out from app.sorts order by {direction};"),
        ] {
            let body = template.replace("p_out := p_in;", &sql);
            let e = s.compile_package_body(&body, &spec).unwrap_err();
            check(
                e,
                Body,
                "AMBIGUOUS_NAME",
                4,
                5 + sql.find(direction).unwrap(),
            );
        }
    }
}

#[test]
fn while_requires_a_body_and_exit_when_requires_an_enclosing_loop() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for statement in [
        "while 1 = 0 loop end loop;",
        "while 1 = 0 p_out := 1; end loop;",
        "while 1 = 0 loop p_out := 1; end;",
        "while 1 = 0 loop exit; end loop;",
        "while 1 = 0 loop exit 1 = 1; end loop;",
        "exit when 1 = 1;",
        "if 1 = 0 then exit when 1 = 1; end if;",
        "while 1 = 0 loop p_out := 1; end loop; exception when no_data_found then exit when 1 = 1;",
        "p_out := 0; exception when no_data_found then for i in 1..2 loop exit when i = 1; end loop; when too_many_rows then exit when 1 = 1;",
    ] {
        let source = BODY.replace("p_out := p_in;", statement);
        let error = s.compile_package_body(&source, &spec).unwrap_err();
        assert_eq!((error.part, error.error.code()), (Body, "SYNTAX"));
    }
}

#[test]
fn exception_syntax_and_handler_diagnostics_use_the_original_body() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for statement in [
        "p_out := 1; exception",
        "p_out := 1; exception when no_data_found then",
        "p_out := 1; exception when no_data_found then when too_many_rows then p_out := 2;",
        "p_out := 1; exception when no_data_found then p_out := 2; when too_many_rows then",
        "p_out := 1; exception when no_data_found p_out := 2;",
        "p_out := 1; exception when no_data_found then p_out := 2; when NO_DATA_FOUND then p_out := 3;",
        "p_out := 1; exception when missing_row then p_out := 2;",
        "p_out := 1; exception when others then p_out := 2;",
        "p_out := 1; exception when no_data_found or too_many_rows then p_out := 2;",
        "p_out := 1; exception when no_data_found then p_out := 2; exception when too_many_rows then p_out := 3;",
        "if 1=1 then p_out := 1; exception when no_data_found then p_out := 2; end if;",
        "for i in 1..2 loop p_out := i; exception when too_many_rows then p_out := 2; end loop;",
    ] {
        let source = BODY.replace("p_out := p_in;", statement);
        let error = s.compile_package_body(&source, &spec).unwrap_err();
        assert_eq!((error.part, error.error.code()), (Body, "SYNTAX"));
    }

    let source = BODY
        .replace(
            "p_out := p_in;",
            "p_out := p_in;\n  EXCEPTION WHEN NO_DATA_FOUND THEN\n    /*ёж*/ unknown_var := 1;",
        )
        .replace('\n', "\r\n");
    check(
        s.compile_package_body(&source, &spec).unwrap_err(),
        Body,
        "UNKNOWN_NAME",
        6,
        12,
    );
}

#[test]
fn null_predicates_and_elsif_require_complete_nonempty_branches() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for stmt in [
        "if p_in = 1 and then p_out := 1; end if;",
        "if 1=1 then p_out := 1; elsif p_in = 0 or then p_out := 2; end if;",
        "while not loop p_out := 1; end loop;",
        "for i in 1..2 loop exit when (); end loop;",
        "if (p_in = 1 or p_in = 2 then p_out := 1; end if;",
        "if p_in = 1) then p_out := 1; end if;",
        "if 0 < p_in < 2 then p_out := 1; end if;",
        "if 1 + (p_in = 0) > 0 then p_out := 1; end if;",
        "p_out := 1; exception when no_data_found then if 1=1 or not then p_out := 0; end if;",
        "if p_in is not then p_out := 1; end if;",
        "while p_in is not loop p_out := 1; end loop;",
        "for i in 1..2 loop exit when i is not; end loop;",
        "if p_in is null p_out := 1; end if;",
        "if 1=1 then p_out := 1; elsif p_in is not null p_out := 2; end if;",
        "if 1=1 then elsif p_in is null then p_out := 2; end if;",
        "if 1=1 then p_out := 1; elsif p_in is null then end if;",
        "if 1=1 then p_out := 1; elsif 1=0 then else p_out := 2; end if;",
        "if 1=1 then p_out := 1; elsif 1=0 then p_out := 2; else end if;",
        "if 1=1 then p_out := 1; else p_out := 2; elsif 1=0 then p_out := 3; end if;",
    ] {
        let source = BODY.replace("p_out := p_in;", stmt);
        let e = s.compile_package_body(&source, &spec).unwrap_err();
        assert_eq!((e.part, e.error.code()), (Body, "SYNTAX"), "{stmt}");
    }
}

#[test]
fn skipped_elsif_conditions_use_original_body_coordinates() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let template = BODY
        .replace("BEGIN", "msg VARCHAR2(16); BEGIN")
        .replace(
            "p_out := p_in;",
            "IF NULL IS NULL THEN p_out := 1;\n    /*ёж*/ ELSIF expr IS NOT NULL THEN p_out := 2; END IF;",
        )
        .replace('\n', "\r\n");
    for (expr, code) in [("absent", "UNKNOWN_NAME"), ("msg + 1", "TYPE_MISMATCH")] {
        let source = template.replace("expr", expr);
        check(
            s.compile_package_body(&source, &spec).unwrap_err(),
            Body,
            code,
            5,
            18,
        );
    }
}

#[test]
fn short_circuited_predicates_still_report_the_original_operand() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for statement in [
        "IF 1=1 OR\n    /*ёж*/ expr = 0 THEN p_out := 1; END IF;",
        "IF 1=0 THEN p_out := 1; ELSIF 1=0 AND 0 =\n    /*ёж*/ expr THEN p_out := 2; END IF;",
        "WHILE 1=0 AND NOT (\n    /*ёж*/ expr > 1) LOOP p_out := 1; END LOOP;",
        "p_out := 0; EXCEPTION WHEN NO_DATA_FOUND THEN FOR i IN 1..2 LOOP EXIT WHEN 1=1 OR i =\n    /*ёж*/ expr; END LOOP;",
    ] {
        for (expr, code) in [("absent", "UNKNOWN_NAME"), ("'нет'", "TYPE_MISMATCH")] {
            let source = BODY
                .replace("p_out := p_in;", &statement.replace("expr", expr))
                .replace('\n', "\r\n");
            check(s.compile_package_body(&source, &spec).unwrap_err(), Body, code, 5, 12);
        }
    }
}

#[test]
fn loop_can_still_start_a_predicate_after_not() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let source = BODY.replace("BEGIN", "loop number := 1; BEGIN").replace(
        "p_out := p_in;",
        "while not loop is null loop p_out := loop; loop := null; end loop;",
    );
    s.compile_package_body(&source, &spec).unwrap();
}

#[test]
fn lookahead_preserves_position_of_lexical_errors() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for predicate in ["p_in /*ёж*/ @", "(p_in /*ёж*/ @)", "loop /*ёж*/ @"] {
        let source = BODY
            .replace("BEGIN", "loop number; BEGIN")
            .replace(
                "p_out := p_in;",
                &format!("if {predicate} then p_out := 1; end if;"),
            )
            .replace('\n', "\r\n");
        let line = source.lines().nth(3).unwrap();
        let col = line.split_once('@').unwrap().0.chars().count() + 1;
        check(
            s.compile_package_body(&source, &spec).unwrap_err(),
            Body,
            "SYNTAX",
            4,
            col,
        );
    }
}

#[test]
fn missing_predicate_before_assignment_to_is_is_a_syntax_error() {
    let mut s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    s.execute_package_ddl(SPEC).unwrap();
    for stmt in [
        "if p_in=1 and then is := 1; end if;",
        "if p_in=1 or then is := 1; end if;",
        "while not loop is /* имя */ := 1; end loop;",
    ] {
        let source = BODY
            .replace("BEGIN", "is number; BEGIN")
            .replace("p_out := p_in;", stmt);
        assert_eq!(
            s.compile_package_body(&source, &spec)
                .unwrap_err()
                .error
                .code(),
            "SYNTAX"
        );
        assert_eq!(s.execute_package_ddl(&source).unwrap_err().code(), "SYNTAX");
    }
}

#[test]
fn nested_loop_diagnostics_point_to_the_original_body_tokens() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for (tail, code, column) in [
        ("end loop;", "SYNTAX", 16),
        (
            "when NO_DATA_FOUND then p_out := 1; end; end loop;",
            "SYNTAX",
            17,
        ),
        ("end; end loop; continue;", "SYNTAX", 27),
        (
            "if 1=0 then absent := 1; end if; end; end loop;",
            "UNKNOWN_NAME",
            24,
        ),
    ] {
        let stmt = format!(
            "for i in 1..1 loop declare x number; begin x := i;
    exception when no_data_found then continue;
    /*ёж*/ {tail}"
        );
        let source = BODY.replace("p_out := p_in;", &stmt).replace('\n', "\r\n");
        check(
            s.compile_package_body(&source, &spec).unwrap_err(),
            Body,
            code,
            6,
            column,
        );
    }
}

#[test]
fn public_function_signatures_keep_member_order_and_separate_result_types() {
    use altora_core::PackageMember::{Function, Procedure};
    let s = session();
    let spec = s
        .compile_package_specification(
            "create package p as
           function free_qty(p_id in number) return number;
           procedure read_qty(p_id in number, qty out number);
           function raise(dup_val_on_index in number) return number;
           procedure f;
         end p;",
        )
        .unwrap();
    assert_eq!(
        spec.members(),
        [Function(0), Procedure(0), Function(1), Procedure(1)]
    );
    assert_eq!(spec.procedures().len(), 2);
    assert_eq!(spec.procedures()[0].name, "READ_QTY");
    assert_eq!(spec.procedures()[1].name, "F");
    assert_eq!(spec.functions().len(), 2);
    let first = &spec.functions()[0];
    assert_eq!(first.name, "FREE_QTY");
    assert_eq!(
        first.params,
        [OutputParam {
            name: "P_ID".into(),
            direction: In,
            column_type: Number
        }]
    );
    assert_eq!(first.returns, Number);
    let source = "create package body p as
      procedure f as begin dbms_output.put_line('function'); end;
      function raise(dup_val_on_index in number) return number as begin return dup_val_on_index; end raise;
      procedure read_qty(p_id in number, qty out number) as begin qty := p_id; end;
      function free_qty(p_id in number) return number as begin return p_id; end free_qty;
      end p;";
    let body = s.compile_package_body(source, &spec).unwrap();
    assert_eq!(spec.members(), body.members());
    assert_eq!(spec.procedures(), body.procedures());
    assert_eq!(spec.functions(), body.functions());
    for bad in [
        source.replace("procedure f as", "function f(x in number) return number as"),
        source.replace("function free_qty", "procedure free_qty"),
        source.replace("p_id in number) return", "other in number) return"),
        source.replace("end free_qty;", "end read_qty;"),
        source.replace(
            "procedure f as",
            "procedure f as begin return; end; procedure f as",
        ),
        source.replace(
            "procedure f as",
            "procedure f as begin dbms_output.put_line('x'); end; procedure f as",
        ),
    ] {
        assert!(s.compile_package_body(&bad, &spec).is_err(), "{bad}");
    }
}

#[test]
fn public_functions_accept_only_one_explicit_numeric_input_and_a_numeric_result() {
    let s = session();
    for declaration in [
        "function f return number",
        "function f() return number",
        "function f(x number) return number",
        "function f(x in number, y in number) return number",
        "function f(x out number) return number",
        "function f(x in out number) return number",
        "function f(x in number default 1) return number",
        "function f(x in varchar2(3)) return number",
        "function f(x in number) return varchar2(3)",
        "function f(x in number)",
    ] {
        let sql = format!("create package p as {declaration}; end;");
        assert!(s.compile_package_specification(&sql).is_err(), "{sql}");
    }
    let f = "function f(x in number) return number";
    for members in [
        format!("{f}; procedure F"),
        format!("procedure F; {f}"),
        format!("{f}; {f}"),
    ] {
        let sql = format!("create package p as {members}; end;");
        assert_eq!(
            s.compile_package_specification(&sql)
                .unwrap_err()
                .error
                .code(),
            "DUPLICATE_PROCEDURE"
        );
    }
}

#[test]
fn public_function_diagnostics_locate_bad_types_formals_and_implementations() {
    let s = session();
    let header = "function f(x in number) return number";
    let spec = s
        .compile_package_specification(&format!("create package p as {header}; end p;"))
        .unwrap();
    for (signature, bad, expected) in [
        (
            "function f(other in number) return number",
            "other",
            "PARAM_NAME_MISMATCH",
        ),
        (
            "function f(x out number) return number",
            "out",
            "DIRECTION_MISMATCH",
        ),
        (
            "function f(x in varchar2(5)) return number",
            "varchar2",
            "TYPE_MISMATCH",
        ),
        (
            "function f(x in number) return varchar2(5)",
            "varchar2",
            "TYPE_MISMATCH",
        ),
        (
            "function f(x in number, y in number) return number",
            "y in",
            "PARAM_COUNT",
        ),
    ] {
        let line = format!("  /* ёж */ {signature}");
        let column = line.split_once(bad).unwrap().0.chars().count() + 1;
        if expected != "PARAM_NAME_MISMATCH" {
            let sql = format!("create package p as\r\n{line}; end p;");
            check(
                s.compile_package_specification(&sql).unwrap_err(),
                Specification,
                expected,
                2,
                column,
            );
        }
        let sql = format!("create package body p as\r\n{line} as begin return x; end f; end p;");
        check(
            s.compile_package_body(&sql, &spec).unwrap_err(),
            Body,
            expected,
            2,
            column,
        );
    }
    let start = format!("create package body p as\n{header} as begin ");
    for (suffix, token, error) in [
        ("return 'oops'; end f; end p;", "'oops'", "TYPE_MISMATCH"),
        ("return; end f; end p;", "return;", "TYPE_MISMATCH"),
        ("return x; end other; end p;", "other", "END_NAME_MISMATCH"),
        ("return x; end f; function f(x in number) return number as begin return x; end f; end p;", "f(x", "DUPLICATE_PROCEDURE"),
    ] {
        let suffix = format!("/* ёж */ {suffix}");
        let source = format!("{start}\r\n{suffix}");
        let column = suffix.split_once(token).unwrap().0.chars().count()+1;
        check(s.compile_package_body(&source, &spec).unwrap_err(), Body, error, 3, column);
    }
}

#[test]
fn public_functions_check_unreachable_writes_and_cannot_call_or_declare_helpers() {
    let mut s = session();
    s.execute_ddl("create table app.stock(id number primary key, qty number)")
        .unwrap();
    let f = "function f(x in number) return number";
    let spec = s
        .compile_package_specification(&format!("create package p as {f}; end;"))
        .unwrap();
    for (statement, code) in [
        ("x := 7;", "WRITE_TO_IN"),
        (
            "select qty into x from app.stock where id = x;",
            "WRITE_TO_IN",
        ),
        ("insert into app.stock values (x,1);", "SYNTAX"),
        (
            "update app.stock set qty=x where id=x; v := sql%rowcount;",
            "SYNTAX",
        ),
        (
            "delete from app.stock where id=x; v := sql%rowcount;",
            "SYNTAX",
        ),
    ] {
        let sql = format!(
            "create package body p as {f} as v number; begin
            if 1 = 0 then {statement} end if; return x; end; end;"
        );
        assert_eq!(
            s.compile_package_body(&sql, &spec)
                .unwrap_err()
                .error
                .code(),
            code,
            "{statement}"
        );
    }
    for source in [
        "function g return number is begin return 1; end; begin return x;",
        "procedure g is begin return; end; begin return x;",
        "begin return f(x);",
        "begin return p.f(x);",
    ] {
        let sql = format!("create package body p as {f} as {source} end; end;");
        assert!(s.compile_package_body(&sql, &spec).is_err(), "{source}");
    }
}

#[test]
fn public_return_does_not_change_the_next_procedures_identifier_or_diagnostic() {
    let s = session();
    let f = "function f(x in number) return number";
    let member = format!("{f} as begin return (x + 1); end f;");
    for (decl, implementation) in [("".to_owned(), "".to_owned()), (format!("{f};"), member)] {
        let spec = s
            .compile_package_specification(&format!("create package p as {decl} procedure q; end;"))
            .unwrap();
        let prefix = format!("create package body p as {implementation} procedure q as ");
        let valid = format!("{prefix}return number; begin return := 9; end; end;");
        s.compile_package_body(&valid, &spec).unwrap();
        let invalid = format!("{prefix}begin\n  return; end; end;");
        check(
            s.compile_package_body(&invalid, &spec).unwrap_err(),
            Body,
            "UNKNOWN_NAME",
            2,
            3,
        );
    }
}

#[test]
fn compiling_public_select_into_binds_metadata_without_reading_rows() {
    let mut s = session();
    let f = "function f(x in number) return number";
    let signature = s
        .compile_package_specification(&format!("create package p as {f}; end;"))
        .unwrap();
    let sql = format!(
        "create package body p as {f} as v number; begin
        select id into v from app.t; return v; end f; end;"
    );
    let table = s.table("app.t").unwrap();
    let dependency = PackageDependency {
        schema: "APP".into(),
        name: "T".into(),
        version: table.version,
    };
    s.enable_transactions();
    for n in 0..=2 {
        let body = s.compile_package_body(&sql, &signature).unwrap();
        assert_eq!(body.dependencies(), std::slice::from_ref(&dependency));
        assert_eq!(s.row_snapshot(&table).unwrap().scan().len(), n);
        if n < 2 {
            s.execute_insert("insert into app.t values (1,'x')", &[])
                .unwrap();
        }
    }
    s.rollback().unwrap();
}
