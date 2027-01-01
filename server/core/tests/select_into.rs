use altora_core::{
    BindDirection, Checkpoint, Database, Execution, Instance,
    OutputBind::{In, InOut, Out},
    Privilege, Session, StatementKind,
    Value::{Null, Number, Text},
};
use std::sync::Arc;

const BLOCK: &str = "DECLARE
  v_id NUMBER := :id;
  v_label VARCHAR2(16);
BEGIN
  SELECT label INTO v_label FROM app.t WHERE id = v_id;
  :result := v_label;
EXCEPTION
  WHEN NO_DATA_FOUND THEN :result := 'нет';
  WHEN TOO_MANY_ROWS THEN :result := 'много';
END;";

fn setup() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.enable_transactions();
    s.execute_ddl("create table app.t (id number, label varchar2(16))")
        .unwrap();
    for row in ["1,'ёж'", "2,'а'", "2,'б'", "3,null"] {
        s.execute_insert(&format!("insert into app.t values ({row})"), &[])
            .unwrap();
    }
    s.commit().unwrap();
    (db, s)
}

#[test]
fn prepared_block_handles_cardinality_and_resets_locals() {
    let (_, mut s) = setup();
    assert!(s.prepare_statement(BLOCK).is_err());
    let (id, kind) = s.prepare_with_output(BLOCK).unwrap();
    assert_eq!(kind, StatementKind::Output);
    assert_eq!(s.describe(id).unwrap().params, ["ID", "RESULT"]);
    let params = s.output_params(id).unwrap().unwrap();
    assert_eq!(params[0].direction, BindDirection::In);
    assert_eq!(params[1].direction, BindDirection::Out);
    for (key, expected) in [(1, "ёж"), (0, "нет"), (2, "много"), (3, ""), (1, "ёж")] {
        let answer = s
            .execute_output_prepared(id, &[In(Number(key)), Out(16)])
            .unwrap();
        assert_eq!(
            answer,
            [if expected.is_empty() {
                Null
            } else {
                Text(expected.into())
            }]
        );
    }
}

#[test]
fn unhandled_errors_report_original_coordinates_and_do_not_poison_plan() {
    let (_, mut s) = setup();
    let source = BLOCK.split_once("EXCEPTION").unwrap().0.to_owned() + "END;";
    let plan = s.prepare_output(&source.replace('\n', "\r\n")).unwrap();
    for (key, code) in [(0, "NO_DATA_FOUND"), (2, "TOO_MANY_ROWS")] {
        let error = s
            .execute_output_with_diagnostics(
                &plan,
                &[In(Number(key)), Out(16)],
                &Execution::default(),
            )
            .unwrap_err();
        assert_eq!((error.error.code(), error.line, error.column), (code, 5, 3));
    }
    assert_eq!(
        s.execute_output(&plan, &[In(Number(1)), Out(16)]).unwrap(),
        [Text("ёж".into())]
    );
    assert_eq!(
        s.execute_output(&plan, &[In(Null), Out(16)])
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
}

#[test]
fn complete_parse_checks_skipped_code_and_preserves_unicode_columns() {
    let (_, mut s) = setup();
    for (sql, code, line, column) in [
        (
            "declare a number; A number; begin a := 1; end;",
            "DUPLICATE_NAME",
            1,
            19,
        ),
        (
            "declare v number := later; later number; begin v := 0; end;",
            "UNKNOWN_NAME",
            1,
            21,
        ),
        (
            "declare v varchar2(0); begin v := null; end;",
            "STRING_LENGTH",
            1,
            20,
        ),
        ("begin :x := null; end;", "TYPE_MISMATCH", 1, 7),
        ("begin :x := :y; end;", "TYPE_MISMATCH", 1, 7),
        (
            "begin\r\n if 1=0 then /*ёж*/ :x := 1+; end if; end;",
            "SYNTAX",
            2,
            29,
        ),
        (
            "begin\r\nselect id,label into :a from app.t; end;",
            "COLUMN_COUNT",
            2,
            17,
        ),
        (
            "declare v number; begin\n select label into v from app.t; end;",
            "TYPE_MISMATCH",
            2,
            20,
        ),
        (
            "begin\nselect id into :a from app.t where id = +; end;",
            "SYNTAX",
            2,
            42,
        ),
        (
            "begin :x := 1; exception when no_data_found then\n  :x := ; end;",
            "SYNTAX",
            2,
            9,
        ),
    ] {
        let e = s.prepare_output_with_diagnostics(sql).unwrap_err();
        assert_eq!(
            (e.error.code(), e.line, e.column),
            (code, line, column),
            "{sql}"
        );
    }
    for sql in [
        "begin :x := 1; exception when others then :x := 0; end;",
        "begin :x := 1; exception when no_data_found then :x := 0; when no_data_found then :x := 1; end;",
        "begin insert into app.t values (1,null); end;",
        "begin drop table app.t; end;",
        "begin commit; end;",
        "begin rollback; end;",
        "begin execute immediate 'select 1 from dual'; end;",
        "begin select id into :n from app.t join app.t on t.id = t.id; end;",
    ] {
        assert!(s.prepare_output(sql).is_err(), "{sql}");
    }
    let plan = s.prepare_output("begin :s := 1; end;").unwrap();
    assert_eq!(s.execute_output(&plan, &[Out(4)]).unwrap(), [Number(1)]);
}

#[test]
fn locals_arithmetic_slot_order_and_handler_input() {
    let (_, mut s) = setup();
    let plan = s
        .prepare_output(
            "declare n number := 2; k number := n*3;
        begin
          select :n + 1, 'x''; INTO' /* into :fake */ into :x, :msg from dual;
          if :X = k then select id into :y from app.t where id = :key + n;
          else :Y := :y + 1; end if;
        exception when no_data_found then :Y := :y + k;
        end;",
        )
        .unwrap();
    assert_eq!(
        plan.params()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["N", "X", "MSG", "Y", "KEY"]
    );
    assert_eq!(plan.params()[1].direction, BindDirection::Out);
    assert_eq!(plan.params()[3].direction, BindDirection::InOut);
    for (n, key, y) in [(5, -1, 1), (5, 9, 13), (4, 0, 8)] {
        let args = [
            In(Number(n)),
            Out(4),
            Out(8),
            InOut(Number(7), 4),
            In(Number(key)),
        ];
        assert_eq!(
            s.execute_output(&plan, &args).unwrap(),
            [Number(n + 1), Text("x'; INTO".into()), Number(y)]
        );
    }
    let plan = s
        .prepare_output(
            "declare v number; begin
        if :flag = 1 then v := 5; end if;
        :value := v + 1;
        end;",
        )
        .unwrap();
    for (flag, value) in [(1, Number(6)), (0, Null)] {
        assert_eq!(
            s.execute_output(&plan, &[In(Number(flag)), Out(4)])
                .unwrap(),
            [value]
        );
    }
    let plan = s
        .prepare_output(
            "begin select id into :y from app.t where id = 9;
        exception when no_data_found then :copy := :Y; end;",
        )
        .unwrap();
    assert_eq!(
        s.execute_output(&plan, &[InOut(Number(7), 4), Out(4)])
            .unwrap(),
        [Number(7), Number(7)]
    );
}

#[test]
fn errors_in_handler_and_late_target_preserve_queue() {
    let (_, mut s) = setup();
    s.dbms_output().enable();
    s.dbms_output().put_line("старое").unwrap();
    for (sql, code, line, column) in [
        (
            "begin dbms_output.put_line('первое'); select id into :x from app.t where id=9;
        exception when no_data_found then
  :x := 1 / 0; end;",
            "DIVISION_BY_ZERO",
            3,
            3,
        ),
        (
            "begin select id into :x from app.t where id=9;
        exception when no_data_found then
  select id into :x from app.t where id=2;
        when too_many_rows then :x := 0; end;",
            "TOO_MANY_ROWS",
            3,
            3,
        ),
        (
            "declare v varchar2(3); begin dbms_output.put_line('нет');
  select id,label into :x,v from app.t where id=1; end;",
            "STRING_LENGTH",
            2,
            27,
        ),
        (
            "begin\n  :x := 9223372036854775807 + 1; end;",
            "NUMERIC_OVERFLOW",
            2,
            3,
        ),
        ("begin\n  :x := 3/2; end;", "FRACTIONAL_RESULT", 2, 3),
        ("begin\n  :x := 2147483648; end;", "OUT_CAPACITY", 2, 3),
    ] {
        let plan = s.prepare_output(sql).unwrap();
        let e = s
            .execute_output_with_diagnostics(&plan, &[Out(4)], &Execution::default())
            .unwrap_err();
        assert_eq!(
            (e.error.code(), e.line, e.column),
            (code, line, column),
            "{sql}"
        );
    }
    let plan = s
        .prepare_output(
            "declare v varchar2(8) := 'нов'; begin
        dbms_output.put_line(v); select id,label into :x,:y from app.t where id=1; end;",
        )
        .unwrap();
    assert_eq!(
        s.execute_output(&plan, &[Out(4), Out(3)])
            .unwrap_err()
            .code(),
        "OUT_CAPACITY"
    );
    assert_eq!(
        s.execute_output(&plan, &[Out(4), Out(4)]).unwrap(),
        [Number(1), Text("ёж".into())]
    );
    assert_eq!(s.dbms_output().get_lines(10), ["старое", "нов"]);
}

#[test]
fn private_writes_savepoint_cancel_and_commit() {
    let (db, mut a) = setup();
    let mut b = db.open_session().unwrap();
    let sql = "begin dbms_output.put_line('шаг');
        select id into :v from app.t where id = :n; end;";
    let (left, _) = a.prepare_with_output(sql).unwrap();
    let (right, _) = b.prepare_with_output(sql).unwrap();
    let args = |n| [Out(4), In(Number(n))];
    a.dbms_output().enable();
    a.dbms_output().put_line("до").unwrap();
    a.execute_insert("insert into app.t values(4, null)", &[])
        .unwrap();
    a.savepoint("keep").unwrap();
    a.execute_insert("insert into app.t values(5, null)", &[])
        .unwrap();
    // Проверка Scan срабатывает между порциями по 256 строк.
    for _ in 0..257 {
        a.execute_insert("insert into app.t values(12, null)", &[])
            .unwrap();
    }
    for point in [Checkpoint::Scan, Checkpoint::Publish] {
        let stop = |p| p == point;
        let exec = Execution::new(&stop, &|| false);
        assert_eq!(
            a.execute_output_prepared_with(
                left,
                &args(if point == Checkpoint::Scan { 12 } else { 4 }),
                &exec
            )
            .unwrap_err()
            .code(),
            "CANCELLED"
        );
    }
    assert_eq!(
        a.execute_output_prepared(left, &args(2))
            .unwrap_err()
            .code(),
        "TOO_MANY_ROWS"
    );
    assert_eq!(a.dbms_output().get_lines(10), ["до"]);
    for key in [4, 5] {
        assert_eq!(
            a.execute_output_prepared(left, &args(key)).unwrap(),
            [Number(key)]
        );
        assert_eq!(
            b.execute_output_prepared(right, &args(key))
                .unwrap_err()
                .code(),
            "NO_DATA_FOUND"
        );
    }
    a.rollback_to("keep").unwrap();
    assert_eq!(
        a.execute_output_prepared(left, &args(5))
            .unwrap_err()
            .code(),
        "NO_DATA_FOUND"
    );
    a.commit().unwrap();
    assert_eq!(
        a.execute_output_prepared(left, &args(4)).unwrap(),
        [Number(4)]
    );
    assert_eq!(
        b.execute_output_prepared(right, &args(4)).unwrap(),
        [Number(4)]
    );
    a.execute_insert("insert into app.t values(6, null)", &[])
        .unwrap();
    a.rollback().unwrap();
    assert_eq!(
        a.execute_output_prepared(left, &args(6))
            .unwrap_err()
            .code(),
        "NO_DATA_FOUND"
    );
    let handled = a
        .prepare_output(&sql.replace("end;", "exception when no_data_found then :v := 0; end;"))
        .unwrap();
    assert_eq!(a.execute_output(&handled, &args(6)).unwrap(), [Number(0)]);
    assert_eq!(a.dbms_output().get_lines(10), ["шаг"; 4]);
}

#[test]
fn recheck_rights_identity_and_dictionary_without_an_extra_statement() {
    let (db, mut owner) = setup();
    db.create_principal("reader").unwrap();
    let mut reader = db.open_session_as("reader").unwrap();
    let table = owner.table("app.t").unwrap();
    owner
        .grant(&table, "reader", &[Privilege::Select, Privilege::Metadata])
        .unwrap();
    let dictionary = reader
        .prepare_output("begin select table_name into :t from all_tables where owner = 'APP'; end;")
        .unwrap();
    assert_eq!(
        reader.execute_output(&dictionary, &[Out(1)]).unwrap(),
        [Text("T".into())]
    );
    let (id, _) = reader.prepare_with_output(BLOCK).unwrap();
    let cursor_plan = reader
        .prepare_additional("select id from app.t order by id")
        .unwrap();
    let cursor = reader.execute(cursor_plan, &[]).unwrap();
    assert_eq!(reader.fetch(cursor, 1).unwrap(), [[Number(1)]]);
    for _ in 2..16 {
        reader.prepare_additional("select 1 from dual").unwrap();
    }
    assert_eq!(
        reader.prepare_with_output(BLOCK).unwrap_err().code(),
        "STATEMENT_LIMIT"
    );
    let args = [In(Number(1)), Out(16)];
    assert_eq!(
        reader.execute_output_prepared(id, &args).unwrap(),
        [Text("ёж".into())]
    );
    assert_eq!(reader.current_cursor(id), None);
    owner
        .revoke(&table, "reader", &[Privilege::Select, Privilege::Metadata])
        .unwrap();
    assert_eq!(
        reader
            .execute_output_prepared(id, &args)
            .unwrap_err()
            .code(),
        "ACCESS_DENIED"
    );
    assert_eq!(
        reader
            .execute_output(&dictionary, &[Out(1)])
            .unwrap_err()
            .code(),
        "NO_DATA_FOUND"
    );
    owner.execute_ddl("drop table app.t").unwrap();
    owner
        .execute_ddl("create table app.t (id number, label varchar2(16))")
        .unwrap();
    assert_eq!(
        reader
            .execute_output_prepared(id, &args)
            .unwrap_err()
            .code(),
        "STALE_TABLE"
    );
    assert_eq!(
        reader.fetch(cursor, 10).unwrap(),
        [[Number(2)], [Number(2)], [Number(3)]]
    );
}

#[test]
fn limits_on_locals_assignments_and_sql_result_memory() {
    let (_, mut s) = setup();
    let declarations = (0..64)
        .map(|i| format!("v{i} number := 1; "))
        .collect::<String>();
    let sql = format!("declare {declarations} begin :n := v63; end;");
    let block = s.prepare_output(&sql).unwrap();
    assert_eq!(s.execute_output(&block, &[Out(4)]).unwrap(), [Number(1)]);
    assert_eq!(
        s.prepare_output(&sql.replace("begin", "extra number; begin"))
            .unwrap_err()
            .code(),
        "LOCAL_LIMIT"
    );
    let repeated = format!(
        "declare item varchar2(32767) := :v; begin {} end;",
        ":out := item;".repeat(65)
    );
    let block = s.prepare_output(&repeated).unwrap();
    assert_eq!(
        s.execute_output(&block, &[In(Text("x".repeat(32767))), Out(32767)])
            .unwrap_err()
            .code(),
        "OUTPUT_LIMIT"
    );
    assert_eq!(
        s.prepare_output("declare v varchar2(1); begin :n := +v; end;")
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
    s.execute_ddl("create table wide (v varchar2(4000))")
        .unwrap();
    for _ in 0..512 {
        s.execute_insert("insert into wide values(:v)", &[Text("x".repeat(4000))])
            .unwrap();
    }
    let outer = s.prepare("select v from wide").unwrap();
    let cursor = s.execute(outer, &[]).unwrap();
    let inner = s
        .prepare_output("begin select v into :x from wide; end;")
        .unwrap();
    assert_eq!(
        s.execute_output(&inner, &[Out(4000)]).unwrap_err().code(),
        "RESULT_LIMIT"
    );
    assert!(s.close_cursor(cursor));
    assert_eq!(
        s.execute_output(&inner, &[Out(4000)]).unwrap_err().code(),
        "TOO_MANY_ROWS"
    );
    s.execute(outer, &[]).unwrap();
}

#[test]
fn join_remains_a_standalone_statement() {
    let (_, mut s) = setup();
    s.execute_ddl("create table app.u (id number)").unwrap();
    let join = "from app.t join app.u on t.id = u.id";
    s.prepare(&format!("select t.id {join}")).unwrap();
    let block = format!("begin select t.id into :n {join}; end;");
    assert_eq!(s.prepare_output(&block).unwrap_err().code(), "SYNTAX");
}

#[test]
fn block_diagnostics_distinguish_calls_from_unknown_names() {
    let (_, s) = setup();
    for (rhs, expected) in [("missing(1)", "SYNTAX"), ("missing", "UNKNOWN_NAME")] {
        let sql = format!("begin :result := {rhs}; end;");
        assert_eq!(s.prepare_output(&sql).unwrap_err().code(), expected);
    }
    let sql = "declare v number; begin dbms_output.get_line(:line,:status); end;";
    s.prepare_output(sql).unwrap();
    let malformed = sql.strip_suffix(';').unwrap();
    assert_eq!(s.prepare_output(malformed).unwrap_err().code(), "SYNTAX");
}

#[test]
fn prepare_diagnostics_point_at_builtin_names_and_oversized_numbers() {
    let (_, s) = setup();
    for (fragment, code, column) in [
        (":x := 9223372036854775808", "NUMERIC_OVERFLOW", 9),
        (":x := 2 + 9223372036854775808", "NUMERIC_OVERFLOW", 13),
        (":x := -9223372036854775809", "NUMERIC_OVERFLOW", 10),
        ("select count into :x from dual", "UNKNOWN_NAME", 10),
        ("select 1, banner into :x, :y from dual", "UNKNOWN_NAME", 13),
    ] {
        let sql = format!("begin\r\n  {fragment}; end;");
        let e = s.prepare_output_with_diagnostics(&sql).unwrap_err();
        assert_eq!(
            (e.error.code(), e.line, e.column),
            (code, 2, column),
            "{fragment}"
        );
    }
}

#[test]
fn handlers_match_once_regardless_of_order() {
    let (_, mut s) = setup();
    let missing = "when no_data_found then :v := 10;";
    let many = "when too_many_rows then :v := 20;";
    let block = |handlers: &str| {
        format!("begin select id into :v from app.t where id=:k; exception {handlers} end;")
    };
    let args = |key| [Out(8), In(Number(key))];
    for (first, second, key, code) in [
        (missing, many, 2, "TOO_MANY_ROWS"),
        (many, missing, 0, "NO_DATA_FOUND"),
    ] {
        let one = s.prepare_output(&block(first)).unwrap();
        assert_eq!(s.execute_output(&one, &args(key)).unwrap_err().code(), code);
        let both = s
            .prepare_output(&block(&format!("{first} {second}")))
            .unwrap();
        for (id, value) in [(0, 10), (2, 20), (1, 1)] {
            assert_eq!(s.execute_output(&both, &args(id)).unwrap(), [Number(value)]);
        }
    }

    let plan = s.prepare_output(&block(
        "when too_many_rows then\n  select id into :v from app.t where id=0;\nwhen no_data_found then :v := 10;"
    )).unwrap();
    let error = s
        .execute_output_with_diagnostics(&plan, &args(2), &Execution::default())
        .unwrap_err();
    assert_eq!(
        (error.error.code(), error.line, error.column),
        ("NO_DATA_FOUND", 2, 3)
    );
    assert_eq!(s.execute_output(&plan, &args(0)).unwrap(), [Number(10)]);
}
