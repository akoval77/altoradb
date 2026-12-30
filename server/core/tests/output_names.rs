use altora_core::{
    BindDirection, Database, Instance,
    OutputBind::Out,
    Session,
    Value::{Number, Text},
};

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

#[test]
fn chararr_keeps_legacy_names_and_out_directions() {
    let mut s = session();
    s.dbms_output().enable();
    for name in [
        "sys",
        "dbms_output",
        "select",
        "into",
        "from",
        "where",
        "exception",
        "when",
        "number",
        "varchar2",
    ] {
        let sql = format!(
            "declare {name} dbms_output.chararr; begin :n := 1;
             dbms_output.get_lines(lines=>{name},numlines=>:n); :v := {name}(1); end;"
        );
        s.dbms_output().put_line("ok").unwrap();
        let plan = s.prepare_output_with_diagnostics(&sql).unwrap();
        assert_eq!(plan.params().len(), 2);
        assert!(plan
            .params()
            .iter()
            .all(|p| p.direction == BindDirection::Out));
        assert_eq!(
            s.execute_output(&plan, &[Out(4), Out(2)]).unwrap(),
            [Number(1), Text("ok".into())]
        );
        let scalar = format!("declare {name} number; begin dbms_output.enable; end;");
        let err = s.prepare_output_with_diagnostics(&scalar).unwrap_err();
        assert_eq!((err.error.code(), err.line, err.column), ("SYNTAX", 1, 9));
    }
}

#[test]
fn chararr_still_rejects_reserved_words() {
    let s = session();
    for name in ["declare", "begin", "end", "if", "then", "else", "null"] {
        let sql = format!("declare {name} dbms_output.chararr; begin dbms_output.enable; end;");
        assert_eq!(s.prepare_output(&sql).unwrap_err().code(), "SYNTAX");
    }
}

#[test]
fn put_line_accepts_local_item_as_positional_or_named_argument() {
    let mut s = session();
    s.dbms_output().enable();
    for arg in ["item", "ITEM /* comment */ => item"] {
        let sql =
            format!("declare item varchar2(5) := 'ok'; begin dbms_output.put_line({arg}); end;");
        let plan = s.prepare_output_with_diagnostics(&sql).unwrap();
        s.execute_output(&plan, &[]).unwrap();
        assert_eq!(s.dbms_output().get_line(), (Some("ok".into()), 0));
    }
}

#[test]
fn enable_accepts_local_buffer_size_as_positional_or_named_argument() {
    for arg in ["buffer_size", "BUFFER_SIZE => buffer_size"] {
        let mut s = session();
        let sql =
            format!("declare buffer_size number := 100; begin dbms_output.enable({arg}); end;");
        let plan = s.prepare_output_with_diagnostics(&sql).unwrap();
        s.execute_output(&plan, &[]).unwrap();
        let output = s.dbms_output();
        output.put_line(&"a".repeat(1999)).unwrap();
        assert_eq!(output.new_line().unwrap_err().code(), "ORU-10027");
    }
}
