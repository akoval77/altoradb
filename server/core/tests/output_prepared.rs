use altora_core::{
    BindDirection, ColumnType, Database, Instance, Outcome,
    OutputBind::{In, Out},
    Session, StatementKind,
    Value::{Null, Number, Text},
};

const READ: &str = "/* :fake */ -- BEGIN fake
    bEgIn sys.dbms_output.get_line(status => :rc, line => :txt); end;";
const WRITE: &str = "begin dbms_output.enable; dbms_output.put_line(:item); end;";

fn sessions() -> (Session, Session) {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    (
        instance.open_session().unwrap(),
        instance.open_session().unwrap(),
    )
}

#[test]
fn dispatch_and_describe_by_first_token_and_first_occurrence() {
    let (mut s, _) = sessions();
    for sql in [READ, WRITE] {
        assert!(s.prepare_statement(sql).is_err());
        assert!(s.prepare_additional(sql).is_err());
        assert!(s.prepare_additional_builtin(sql).is_err());
        assert!(s.explain(sql).is_err());
    }
    for sql in [
        "/* BEGIN */ select 1 from dual; begin dbms_output.disable; end;",
        "begin if 1=0 then dbms_output.fake; end if; end;",
        "begin_other dbms_output.disable; end;",
        "declare begin dbms_output.disable; end;",
    ] {
        assert!(s.prepare_with_output(sql).is_err());
    }
    let (read, kind) = s.prepare_with_output(READ).unwrap();
    assert_eq!(kind, StatementKind::Output);
    let d = s.describe(read).unwrap();
    assert!(d.columns.is_empty() && d.column_types.is_empty());
    assert_eq!(d.params, ["RC", "TXT"]);
    let params = s.output_params(read).unwrap().unwrap();
    assert!(params.iter().map(|p| &p.name).eq(d.params));
    assert!(params.iter().all(|p| p.direction == BindDirection::Out));
    assert_eq!(params[0].column_type, ColumnType::Number);
    assert_eq!(params[1].column_type, ColumnType::Varchar2(32767));
    let (echo, _) = s
        .prepare_with_output(
            "begin
        dbms_output.put_line(:t);
        dbms_output.get_line(:T,:status);
        end;",
        )
        .unwrap();
    assert_eq!(s.describe(echo).unwrap().params, ["T", "STATUS"]);
    assert_eq!(
        s.output_params(echo).unwrap().unwrap()[0].direction,
        BindDirection::InOut
    );
    let (plain, _) = s
        .prepare_with_output("begin dbms_output.disable; end;")
        .unwrap();
    assert_eq!(s.output_params(plain).unwrap(), Some([].as_slice()));
}

#[test]
fn wrong_execution_path_cannot_change_buffer_or_sql_cursor() {
    let (mut s, _) = sessions();
    let (select, kind) = s
        .prepare_with_output("/* begin */ select 'begin' from dual")
        .unwrap();
    assert_eq!(kind, StatementKind::Select);
    assert_eq!(s.output_params(select).unwrap(), None);
    let cursor = s.execute(select, &[]).unwrap();
    let (disable, _) = s
        .prepare_with_output("begin dbms_output.disable; end;")
        .unwrap();
    s.dbms_output().enable();
    s.dbms_output().put_line("ёж").unwrap();
    assert_eq!(
        s.execute_output_prepared(select, &[]).unwrap_err().code(),
        "NOT_OUTPUT"
    );
    assert_eq!(s.execute(disable, &[]).unwrap_err().code(), "NOT_SELECT");
    assert_eq!(s.analyze(disable, &[]).unwrap_err().code(), "NOT_SELECT");
    assert_eq!(
        s.execute_prepared(disable, &[]).unwrap_err().code(),
        "NOT_SQL"
    );
    let (read, _) = s.prepare_with_output(READ).unwrap();
    assert_eq!(
        s.execute_output_prepared(read, &[Out(4), Out(3)])
            .unwrap_err()
            .code(),
        "OUT_CAPACITY"
    );
    assert_eq!(
        s.execute_output_prepared(read, &[Out(4), Out(4)]).unwrap(),
        [Number(0), Text("ёж".into())]
    );
    assert_eq!(s.current_cursor(read), None);
    assert_eq!(s.fetch(cursor, 1).unwrap(), [[Text("begin".into())]]);
}

#[test]
fn mixed_registry_limit_release_and_foreign_id() {
    let (mut a, mut b) = sessions();
    let (write, _) = a.prepare_with_output(WRITE).unwrap();
    assert_eq!(a.statement_id(write.number()), Ok(write));
    assert_eq!(
        b.statement_id(write.number()).unwrap_err().code(),
        "NO_STATEMENT"
    );
    assert_eq!(b.output_params(write).unwrap_err().code(), "NO_STATEMENT");
    assert_eq!(
        b.execute_output_prepared(write, &[In(Null)])
            .unwrap_err()
            .code(),
        "NO_STATEMENT"
    );
    assert!(!b.release_stmt(write));
    for _ in 0..15 {
        a.prepare_statement("select 1 from dual").unwrap();
    }
    assert_eq!(
        a.prepare_with_output(READ).unwrap_err().code(),
        "STATEMENT_LIMIT"
    );
    assert_eq!(
        a.prepare_additional("select 2 from dual")
            .unwrap_err()
            .code(),
        "STATEMENT_LIMIT"
    );
    a.execute_output_prepared(write, &[In(Null)]).unwrap();
    assert!(a.release_stmt(write));
    assert!(!a.release_stmt(write));
    let (read, _) = a.prepare_with_output(READ).unwrap();
    assert_ne!(read, write);
    assert_eq!(a.output_params(write).unwrap_err().code(), "NO_STATEMENT");
    assert_eq!(
        a.execute_output_prepared(write, &[In(Null)])
            .unwrap_err()
            .code(),
        "NO_STATEMENT"
    );
    assert_eq!(
        a.execute_output_prepared(read, &[Out(4), Out(0)]).unwrap(),
        [Number(0), Text(String::new())]
    );
    let (other, _) = b.prepare_with_output(READ).unwrap();
    assert_eq!(
        b.execute_output_prepared(other, &[Out(4), Out(0)]).unwrap(),
        [Number(1), Null]
    );
}

#[test]
fn rollback_and_commit_change_table_but_keep_output() {
    let (mut s, _) = sessions();
    s.enable_transactions();
    s.execute_ddl("create table t (n number)").unwrap();
    let (insert, kind) = s.prepare_with_output("insert into t values (:v)").unwrap();
    assert_eq!(kind, StatementKind::Insert);
    assert_eq!(s.output_params(insert).unwrap(), None);
    assert_eq!(
        s.execute_output_prepared(insert, &[In(Number(3))])
            .unwrap_err()
            .code(),
        "NOT_OUTPUT"
    );
    let (write, _) = s.prepare_with_output(WRITE).unwrap();
    let (read, _) = s.prepare_with_output(READ).unwrap();
    for (number, op) in [(1, "rollback"), (2, "commit")] {
        assert_eq!(
            s.execute_prepared(insert, &[Number(number)]).unwrap(),
            Outcome::Affected(1)
        );
        s.execute_output_prepared(write, &[In(Text(op.into()))])
            .unwrap();
        s.execute_tx(op).unwrap();
    }
    let (query, _) = s.prepare_with_output("select n from t").unwrap();
    let cursor = s.execute(query, &[]).unwrap();
    assert_eq!(s.fetch(cursor, 10).unwrap(), [[Number(2)]]);
    for op in ["rollback", "commit"] {
        assert_eq!(
            s.execute_output_prepared(read, &[Out(4), Out(8)]).unwrap(),
            [Number(0), Text(op.into())]
        );
    }
}
