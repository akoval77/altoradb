use altora_core::{
    BindDirection, ColumnType, Database, Instance,
    OutputBind::{In, InOut, Out},
    StatementKind,
    Value::{Null, Number, Text},
};

const BATCH: &str = "/* :ignored */ DeClare tray sys.dbms_output.chararr;
    begin
        :total := 3;
        sys.dbms_output.get_lines(lines => TRAY, numlines => :TOTAL);
        if :total >= 1 then :head := Tray(1); end if;
        if :total >= 2 then :middle := tray(2); end if;
        if :total >= 3 then :tail := tray(3); end if;
    end;";

#[test]
fn chararr_prepared_batch_resets_outputs_and_keeps_cursor() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    let select = s.prepare("select 17 from dual").unwrap();
    let cursor = s.execute(select, &[]).unwrap();
    let (plan, kind) = s.prepare_with_output(BATCH).unwrap();
    assert_eq!(kind, StatementKind::Output);
    let description = s.describe(plan).unwrap();
    assert!(description.columns.is_empty());
    assert_eq!(description.params, ["TOTAL", "HEAD", "MIDDLE", "TAIL"]);
    let params = s.output_params(plan).unwrap().unwrap();
    assert!(params.iter().all(|p| p.direction == BindDirection::Out));
    assert_eq!(params[0].column_type, ColumnType::Number);
    assert!(params[1..]
        .iter()
        .all(|p| p.column_type == ColumnType::Varchar2(32767)));

    s.dbms_output().enable();
    for item in ["alpha", "", "ёж", "end"] {
        s.dbms_output().put_line(item).unwrap();
    }
    let slots = [Out(4), Out(5), Out(0), Out(4)];
    for expected in [
        [
            Number(3),
            Text("alpha".into()),
            Text("".into()),
            Text("ёж".into()),
        ],
        [Number(1), Text("end".into()), Null, Null],
        [Number(0), Null, Null, Null],
    ] {
        assert_eq!(s.execute_output_prepared(plan, &slots).unwrap(), expected);
    }
    assert_eq!(s.current_cursor(plan), None);
    assert_eq!(s.fetch(cursor, 1).unwrap(), [[Number(17)]]);
}

#[test]
fn chararr_late_capacity_error_keeps_queue_and_partial_line() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    let mut other = instance.open_session().unwrap();
    let plan = s.prepare_output(BATCH).unwrap();
    let output = s.dbms_output();
    output.enable();
    for line in ["a", "b", "ёж"] {
        output.put_line(line).unwrap();
    }
    output.put("pre").unwrap();
    let slots = [Out(4), Out(1), Out(1), Out(4)];
    assert_eq!(
        other.execute_output(&plan, &slots).unwrap_err().code(),
        "NO_STATEMENT"
    );
    for (binds, code) in [
        (
            [InOut(Number(3), 4), Out(1), Out(1), Out(4)],
            "BIND_DIRECTION",
        ),
        ([Out(3), Out(1), Out(1), Out(4)], "OUT_CAPACITY"),
        ([Out(4), Out(1), Out(1), Out(3)], "OUT_CAPACITY"),
    ] {
        assert_eq!(s.execute_output(&plan, &binds).unwrap_err().code(), code);
    }
    // Запись после неудачного чтения не должна сбросить остаток очереди.
    s.dbms_output().put_line("fix").unwrap();
    assert_eq!(
        s.execute_output(&plan, &slots).unwrap(),
        [
            Number(3),
            Text("a".into()),
            Text("b".into()),
            Text("ёж".into())
        ]
    );
    assert_eq!(s.dbms_output().get_lines(3), ["prefix"]);
}

#[test]
fn chararr_only_definite_assignments_eliminate_count_input() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    let sql = "declare stash sys.dbms_output.chararr;
        begin
            if :mode = 9 then :n := 1; else :n := 2; end if;
            dbms_output.get_lines(lines => stash, numlines => :n);
            if :n > 0 then :line := stash(1); end if;
        end;";
    let both = s.prepare_output(sql).unwrap();
    let one = s.prepare_output(&sql.replace("else :n := 2;", "")).unwrap();
    assert_eq!(both.params()[1].direction, BindDirection::Out);
    assert_eq!(one.params()[1].direction, BindDirection::InOut);
    s.dbms_output().enable();
    for item in ["a", "b", "c", "d"] {
        s.dbms_output().put_line(item).unwrap();
    }
    for value in [Null, Number(-1), Number(65537)] {
        assert_eq!(
            s.execute_output(&one, &[In(Number(0)), InOut(value, 4), Out(1)])
                .unwrap_err()
                .code(),
            "INVALID_NUMLINES"
        );
    }
    assert_eq!(
        s.execute_output(&one, &[In(Number(0)), InOut(Number(0), 4), Out(1)])
            .unwrap(),
        [Number(0), Null]
    );
    assert_eq!(
        s.execute_output(&both, &[In(Number(9)), Out(4), Out(1)])
            .unwrap(),
        [Number(1), Text("a".into())]
    );
    assert_eq!(
        s.execute_output(&both, &[In(Number(8)), Out(4), Out(1)])
            .unwrap(),
        [Number(2), Text("b".into())]
    );
    assert_eq!(
        s.execute_output(&one, &[In(Number(0)), InOut(Number(65536), 4), Out(1)])
            .unwrap(),
        [Number(1), Text("d".into())]
    );
}

#[test]
fn chararr_second_read_replaces_collection_and_rolls_back_on_missing_index() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    let sql = "declare rack sys.dbms_output.chararr;
        begin
            :n := 2;
            sys.dbms_output.get_lines(lines => rack, numlines => :n);
            :first := rack(2);
            sys.dbms_output.get_lines(lines => rack, numlines => :n);
            :second := rack(2);
        end;";
    let plan = s.prepare_output(sql).unwrap();
    s.dbms_output().enable();
    for item in ["a", "b", "c"] {
        s.dbms_output().put_line(item).unwrap();
    }
    let slots = [Out(4), Out(1), Out(1)];
    assert_eq!(
        s.execute_output(&plan, &slots).unwrap_err().code(),
        "ARRAY_INDEX"
    );
    s.dbms_output().put_line("d").unwrap();
    assert_eq!(
        s.execute_output(&plan, &slots).unwrap(),
        [Number(2), Text("b".into()), Text("d".into())]
    );
}

#[test]
fn chararr_rejects_invalid_names_arguments_and_assignments_before_execution() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    assert!(s.prepare_statement(BATCH).is_err());
    assert!(s.prepare_statement("select :n := 2 from dual").is_err());
    s.dbms_output().enable();
    s.dbms_output().put_line("keep").unwrap();
    for (from, to) in [
        ("sys.dbms_output.chararr", "other.dbms_output.chararr"),
        ("chararr", "number"),
        ("chararr;", "chararr; extra sys.dbms_output.chararr;"),
        (":= 3", ": = 3"),
        (":= 3", ":= :limit"),
        (":= 3", ":= '3'"),
        ("lines => TRAY", "lines => other"),
        ("lines => TRAY", "lines => :ext"),
        ("lines => TRAY", "TRAY"),
        ("numlines => :TOTAL", "lines => tray"),
        ("numlines => :TOTAL", "numlines => 3"),
        (":tail :=", ":total :="),
        ("tray(3)", "unknown(3)"),
        ("tray(3)", "tray(:n)"),
        ("tray(3)", "tray(0)"),
        ("tray(3)", "tray(65537)"),
        ("tray(3)", "tray(1 + 2)"),
        ("end;", "end; select 1 from dual"),
    ] {
        let invalid = BATCH.replace(from, to);
        assert!(s.prepare_with_output(&invalid).is_err(), "{invalid}");
    }
    assert_eq!(s.dbms_output().get_lines(3), ["keep"]);
}
