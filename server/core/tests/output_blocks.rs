use altora_core::{
    BindDirection, ColumnType, Database, Instance,
    OutputBind::{In, InOut, Out},
    OutputParam, Session,
    Value::{Null, Number, Text},
};

const READ: &str = "begin sys.dbms_output.get_line(:line, :status); end;";

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

#[test]
fn separate_plans_sessions_and_sql_cursors() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = instance.open_session().unwrap();
    let mut b = instance.open_session().unwrap();
    let control = a
        .prepare_output(
            "
        begin
            if :flag = 1 then sys.dbms_output.enable(buffer_size => :n);
            else dbms_output.disable; end if;
        end;",
        )
        .unwrap();
    let write = a
        .prepare_output("begin dbms_output.put_line(item => :s); end;")
        .unwrap();
    let read = a.prepare_output(READ).unwrap();
    assert_eq!(control.owner(), a.id());
    assert_eq!(
        control
            .params()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["FLAG", "N"]
    );
    let enabled = [In(Number(1)), In(Null)];
    assert_eq!(
        b.execute_output(&control, &enabled).unwrap_err().code(),
        "NO_STATEMENT"
    );
    assert!(a.execute_output(&control, &enabled).unwrap().is_empty());
    for item in [Text("ёж".into()), Null] {
        a.execute_output(&write, &[In(item)]).unwrap();
    }
    let select = a.prepare("select 7 from dual").unwrap();
    let cursor = a.execute(select, &[]).unwrap();
    let b_read = b.prepare_output(READ).unwrap();
    let outputs = [Out(4), Out(4)];
    assert_eq!(
        b.execute_output(&b_read, &outputs).unwrap(),
        [Null, Number(1)]
    );
    assert!(a
        .prepare_output("begin dbms_output.disable; bogus; end;")
        .is_err());
    let disable = a
        .prepare_output("begin dbms_output.disable(); end;")
        .unwrap();
    assert_eq!(a.fetch(cursor, 1).unwrap(), [[Number(7)]]);
    assert!(a.release_stmt(select));
    for expected in [
        [Text("ёж".into()), Number(0)],
        [Text(String::new()), Number(0)],
        [Null, Number(1)],
    ] {
        assert_eq!(a.execute_output(&read, &outputs).unwrap(), expected);
    }
    a.execute_output(&write, &[In(Text("old".into()))]).unwrap();
    a.execute_output(&control, &[In(Null), In(Number(2000))])
        .unwrap();
    a.execute_output(&write, &[In(Text("new".into()))]).unwrap();
    assert_eq!(
        a.execute_output(&read, &outputs).unwrap(),
        [Null, Number(1)]
    );
    a.execute_output(&disable, &[]).unwrap();
    drop(a);
    let mut c = instance.open_session().unwrap();
    assert!(c.execute_output(&control, &enabled).is_err());
    c.dbms_output().put_line("ignored").unwrap();
    assert_eq!(c.dbms_output().get_line(), (None, 1));
}

#[test]
fn named_arguments_follow_source_order_and_repeated_slots_share_values() {
    let mut s = session();
    let plan = s
        .prepare_output(
            "
        BEGIN -- :fake
          dbms_output.enable();
          SYS.dbms_output.put_line(:Msg);
          dbms_output.get_line(STATUS => :rc, LINE /* :ignored */ => :MSG);
          if :RC = 0 then
            dbms_output.put_line(item => :msg);
            dbms_output.put_line('O''Brien -- :fake; end;');
          end if;
        END; /* ok */",
        )
        .unwrap();
    assert_eq!(
        plan.params(),
        [
            OutputParam {
                name: "MSG".into(),
                column_type: ColumnType::Varchar2(32767),
                direction: BindDirection::InOut
            },
            OutputParam {
                name: "RC".into(),
                column_type: ColumnType::Number,
                direction: BindDirection::InOut
            },
        ]
    );
    let binds = [InOut(Text("Ё".into()), 2), InOut(Number(9), 4)];
    assert_eq!(
        s.execute_output(&plan, &binds).unwrap(),
        [Text("Ё".into()), Number(0)]
    );
    let reversed = s
        .prepare_output("begin dbms_output.get_line(status=>:s, line=>:v); end;")
        .unwrap();
    assert_eq!(
        s.execute_output(&reversed, &[Out(4), Out(2)]).unwrap(),
        [Number(0), Text("Ё".into())]
    );
    let mixed = s
        .prepare_output("begin dbms_output.get_line(:t, status=>:st); end;")
        .unwrap();
    assert_eq!(
        s.execute_output(&mixed, &[Out(100), Out(4)]).unwrap(),
        [Text("O'Brien -- :fake; end;".into()), Number(0)]
    );
}

#[test]
fn input_types_and_capacities_checked_before_consuming_data() {
    let mut s = session();
    let read = s.prepare_output(READ).unwrap();
    s.dbms_output().enable();
    s.dbms_output().put_line("ёж").unwrap();
    for (binds, code) in [
        (vec![Out(4)], "BIND_COUNT"),
        (vec![In(Null), Out(4)], "BIND_DIRECTION"),
        (vec![Out(4), InOut(Number(0), 4)], "BIND_DIRECTION"),
        (vec![Out(3), Out(4)], "OUT_CAPACITY"),
        (vec![Out(4), Out(3)], "OUT_CAPACITY"),
    ] {
        assert_eq!(s.execute_output(&read, &binds).unwrap_err().code(), code);
    }
    let skipped = s
        .prepare_output("begin if 1 = 0 then dbms_output.enable(:n); end if; end;")
        .unwrap();
    assert_eq!(
        s.execute_output(&skipped, &[In(Text("1".into()))])
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
    // Отказ не должен переключить очередь в режим чтения, иначе запись сотрёт «ёж».
    s.dbms_output().put_line("tail").unwrap();
    assert_eq!(
        s.execute_output(&read, &[Out(4), Out(4)]).unwrap(),
        [Text("ёж".into()), Number(0)]
    );
    assert_eq!(s.dbms_output().get_lines(10), ["tail"]);
}

#[test]
fn compound_failure_keeps_all_lines_and_partial_text() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable();
    output.put_line("a").unwrap();
    output.put_line("ёж").unwrap();
    output.put("pre").unwrap();
    let plan = s
        .prepare_output(
            "begin
        dbms_output.get_line(:one,:s);
        dbms_output.get_line(line => :two, status => :s);
        end;",
        )
        .unwrap();
    assert_eq!(
        s.execute_output(&plan, &[Out(1), Out(4), Out(3)])
            .unwrap_err()
            .code(),
        "OUT_CAPACITY"
    );
    let fail = s
        .prepare_output(
            "begin
        dbms_output.disable; dbms_output.enable(2000); dbms_output.put_line(:item);
        end;",
        )
        .unwrap();
    assert_eq!(
        s.execute_output(&fail, &[In(Text("x".repeat(2000)))])
            .unwrap_err()
            .code(),
        "ORU-10027"
    );
    s.dbms_output().put_line("fix").unwrap();
    assert_eq!(
        s.execute_output(&plan, &[Out(1), Out(4), Out(4)]).unwrap(),
        [Text("a".into()), Number(0), Text("ёж".into())]
    );
    assert_eq!(s.dbms_output().get_lines(10), ["prefix"]);
}

#[test]
fn limits_on_utf8_bytes_and_repeated_large_transfers() {
    let mut s = session();
    let write = s
        .prepare_output("begin dbms_output.enable(null); dbms_output.put_line(:v); end;")
        .unwrap();
    let line = "я".repeat(16383) + "!";
    assert_eq!(
        s.execute_output(&write, &[In(Text(line.clone() + "!"))])
            .unwrap_err()
            .code(),
        "ORU-10028"
    );
    s.execute_output(&write, &[In(Text(line.clone()))]).unwrap();
    let read = s.prepare_output(READ).unwrap();
    assert_eq!(
        s.execute_output(&read, &[Out(32766), Out(4)])
            .unwrap_err()
            .code(),
        "OUT_CAPACITY"
    );
    let repeated = s
        .prepare_output(&format!(
            "begin {} end;",
            "dbms_output.disable; dbms_output.enable(null); dbms_output.put_line(:v);".repeat(65)
        ))
        .unwrap();
    assert_eq!(
        s.execute_output(&repeated, &[In(Text(line.clone()))])
            .unwrap_err()
            .code(),
        "OUTPUT_LIMIT"
    );
    assert_eq!(
        s.execute_output(&read, &[Out(32767), Out(4)]).unwrap(),
        [Text(line), Number(0)]
    );
}

#[test]
fn validate_whole_block_and_signatures_including_skipped_branches() {
    let s = session();
    for invalid in [
        "end;",
        "begin end;",
        "begin dbms_output.enable; end",
        "begin dbms_output.enable; end; /",
        "begin dbms_output.enable; end; begin dbms_output.disable; end;",
        "begin if 1=1 then dbms_output.enable; else evil.dbms_output.disable; end if; end;",
        "begin if 1=0 then sys.dbms_output.get_lines(:v,:s); end if; end;",
        "begin if :v=1 then dbms_output.put_line(:V); end if; end;",
        "begin if 1=0 then dbms_output.enable; else end if; end;",
        "begin :s := 1 + ; end;",
        "declare begin dbms_output.enable; end;",
        "/* begin dbms_output.enable; end; */",
        "begin sys.fake.dbms_output.enable; end;",
        "begin dbms_output.enable; end; -- \0",
    ] {
        assert!(s.prepare_output(invalid).is_err(), "{invalid}");
    }
    for call in [
        "enable(1,2)",
        "enable(s=>1)",
        "enable('1')",
        "enable(buffer_size = > 1)",
        "disable(null)",
        "put_line()",
        "put_line(1)",
        "put_line(line=>'x')",
        "get_line(:v)",
        "get_line(null,:s)",
        "get_line(:v,1)",
        "get_line(:v,:V)",
        "get_line(line=>:v,:s)",
        "get_line(status=>:s,status=>:t)",
        "get_line(:v, line=>:x)",
        "get_line(:v,:s,:n)",
        "enable_extra",
        "put('x')",
    ] {
        let sql = format!("begin if 1=0 then dbms_output.{call}; end if; end;");
        assert!(s.prepare_output(&sql).is_err(), "{sql}");
    }
}

#[test]
fn parser_limits_and_sql_isolation() {
    let mut s = session();
    let sql = "begin dbms_output.enable; end;";
    assert!(s.prepare_statement(sql).is_err());
    assert!(altora_core::prepare(sql).is_err());
    assert!(s.prepare_statement("select 1 => 2 from dual").is_err());
    let exact = sql.to_owned() + &" ".repeat(65536 - sql.len());
    assert!(s.prepare_output(&exact).is_ok());
    assert_eq!(
        s.prepare_output(&(exact + " ")).unwrap_err().code(),
        "SQL_LENGTH"
    );
    let nested = |n| {
        format!(
            "begin {} dbms_output.enable; {} end;",
            "if 1=1 then ".repeat(n),
            "end if; ".repeat(n)
        )
    };
    let plan = s.prepare_output(&nested(32)).unwrap();
    s.execute_output(&plan, &[]).unwrap();
    assert_eq!(
        s.prepare_output(&nested(33)).unwrap_err().code(),
        "NESTING_LIMIT"
    );
    let params = |n| {
        format!(
            "begin {} end;",
            (0..n)
                .map(|i| format!("dbms_output.enable(:p{i});"))
                .collect::<String>()
        )
    };
    assert_eq!(s.prepare_output(&params(32)).unwrap().params().len(), 32);
    assert_eq!(
        s.prepare_output(&params(33)).unwrap_err().code(),
        "PARAM_LIMIT"
    );
    let many = |n| format!("begin {} end;", "dbms_output.enable;".repeat(n));
    assert!(s.prepare_output(&many(1024)).is_ok());
    assert_eq!(
        s.prepare_output(&many(1025)).unwrap_err().code(),
        "ACTION_LIMIT"
    );
}

#[test]
fn skipped_get_line_preserves_inout_and_leaves_out_null() {
    let mut s = session();
    let plan = s
        .prepare_output(
            "begin
        if :status = 0 then dbms_output.get_line(:msg, :STATUS); end if;
        end;",
        )
        .unwrap();
    s.dbms_output().enable();
    s.dbms_output().put_line("keep").unwrap();
    assert_eq!(
        s.execute_output(&plan, &[InOut(Number(i64::MAX), 4), Out(4)])
            .unwrap_err()
            .code(),
        "OUT_CAPACITY"
    );
    assert_eq!(
        s.execute_output(&plan, &[InOut(Number(i64::MAX), 8), Out(0)])
            .unwrap(),
        [Number(i64::MAX), Null]
    );
    assert_eq!(
        s.execute_output(&plan, &[InOut(Number(0), 4), Out(4)])
            .unwrap(),
        [Number(0), Text("keep".into())]
    );
}
