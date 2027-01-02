use super::*;
use expression::Instruction;

const SPEC: &str = "create package p as procedure q(p_last in number, v out number); end;";
const STOCK: &str = "create table altora.stock(id number, qty number, label varchar2(8))";

fn sessions(typed: bool) -> (Session, Session) {
    let database = if typed {
        Database::new_typed()
    } else {
        Database::new()
    };
    let db = Instance::new(database.unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(STOCK).unwrap();
    (s, db.open_session().unwrap())
}

fn source(declarations: &str, actions: &str) -> String {
    format!("create or replace package body p as\r\nprocedure q(p_last in number, v out number) as\r\n  {declarations}\r\nbegin\r\n  {actions}\r\nend; end;")
}

fn compile(s: &Session, declarations: &str, actions: &str) -> Result<PackageBody, PackageError> {
    let spec = s.compile_package_specification(SPEC).unwrap();
    s.compile_package_body(&source(declarations, actions), &spec)
}

fn cursor(step: &Step) -> &CursorFor {
    let Action::CursorFor(query) = &step.action else {
        panic!()
    };
    query
}

#[test]
fn cursor_for_uses_the_described_layout_and_number_inputs_in_sql_order() {
    for typed in [false, true] {
        let (s, _) = sessions(typed);
        let compiled = compile(
            &s,
            "lo number := 0;",
            "for r in ( /* ёж */ select label, ID, qty from altora.stock
             where id <= (lo + p_last - lo) order by 2 desc) loop
               dbms_output.put_line(R.label);
               if r.qty is null then continue; end if;
               v := r.QTY + r.id;
             end loop;
             for R in (select id from altora.stock) loop v := r.id; end loop;",
        )
        .unwrap();
        assert_eq!(compiled.dependencies().len(), 1);
        assert_eq!(
            compiled.dependencies()[0].version,
            s.table("altora.stock").unwrap().version
        );
        let code = &compiled.code[0];
        assert_eq!(code.local_types, [Number; 3]);
        let cur = cursor(&code.actions[0]);
        let first = PARAM_LIMIT + 3;
        assert_eq!(cur.first, first);
        assert_eq!(cursor(&code.actions[1]).first, first);
        assert_eq!(cur.types, [ColumnType::Varchar2(8), Number, Number]);
        let desc = cur.query.plan.describe().unwrap();
        assert_eq!(desc.columns, ["LABEL", "ID", "QTY"]);
        assert_eq!(desc.column_types, cur.types);
        assert_eq!(desc.params, ["$LO", "$P_LAST"]);
        assert_eq!(cur.query.inputs, [PARAM_LIMIT + 2, PARAM_LIMIT]);
        assert!(matches!(&cur.query.plan, Plan::Table(_)));
        let Action::PutLine(Expr::Local(load)) = &cur.body[0].action else {
            panic!()
        };
        assert!(matches!(load.as_slice(), [Instruction::Load(i)] if *i == first));
        let Action::Assign {
            expr: Expr::Local(sum),
            ..
        } = &cur.body[2].action
        else {
            panic!()
        };
        assert!(
            matches!(sum.as_slice(), [Instruction::Load(a), Instruction::Load(b), Instruction::Binary(_)] if (*a, *b) == (first+2, first+1))
        );
    }
}

#[test]
fn cursor_for_binds_nested_records_and_local_calls_even_in_unused_helpers() {
    let (s, _) = sessions(false);
    let body = compile(
        &s,
        "function f(x in number) return number is begin return x; end;
         procedure scan_rows(n in number, z out number) is begin
           for r in (select qty from altora.stock where id = n) loop
             for q in (select qty from altora.stock) loop
               z := f(x => R.qty) + q.qty;
             end loop;
             declare r number := r.qty; begin z := r; end;
             for i in r.qty..n loop z := i + r.qty; end loop;
           end loop;
         end;",
        "v := 0;",
    )
    .unwrap();
    assert_eq!(body.dependencies()[0].name, "STOCK");
    let outer = cursor(&body.routines[0][1].code.actions[0]);
    assert_eq!(outer.query.inputs, [PARAM_LIMIT]);
    let inner = cursor(&outer.body[0]);
    assert_eq!(inner.first, outer.first + 1);
    let Action::Assign {
        expr: Expr::Local(code),
        ..
    } = &inner.body[0].action
    else {
        panic!()
    };
    assert!(
        matches!(code.as_slice(), [Instruction::Load(a), Instruction::Call(f), Instruction::Load(b), Instruction::Binary(_)] if *a == outer.first && f.index == 0 && *b == inner.first)
    );
    let Action::Block(block) = &outer.body[1].action else {
        panic!()
    };
    assert_eq!(block.local_types, [Number]);
    let Action::Assign {
        expr: Expr::Local(load),
        ..
    } = &block.actions[0].action
    else {
        panic!()
    };
    assert!(matches!(load.as_slice(), [Instruction::Load(i)] if *i == inner.first));
}

#[track_caller]
fn diagnostic(s: &Session, declarations: &str, actions: &str, code: &str) {
    let marked = format!("if 0=1 then\r\n    /* ёж */ {actions}\r\n  end if;");
    let prefix = source(declarations, &marked);
    let (before, _) = prefix.split_once('@').unwrap();
    let error = compile(s, declarations, &marked.replace('@', "")).unwrap_err();
    assert_eq!(error.part, PackagePart::Body);
    assert_eq!(error.error.code(), code, "{actions}");
    assert_eq!(error.line, before.lines().count(), "{actions}");
    assert_eq!(
        error.column,
        before.lines().last().unwrap().chars().count() + 1,
        "{actions}"
    );
}

#[test]
fn cursor_for_checks_skipped_queries_in_the_original_source() {
    let (mut s, _) = sessions(true);
    for (declarations, query, code) in [
        ("", "@missing from altora.stock", "UNKNOWN_NAME"),
        ("", "id from @altora.missing", "NO_TABLE"),
        (
            "",
            "id from altora.stock where @missing = 1",
            "UNKNOWN_NAME",
        ),
        (
            "",
            "id from altora.stock where qty = @absent",
            "UNKNOWN_NAME",
        ),
        ("", "id from altora.stock order by @missing", "UNKNOWN_NAME"),
        ("", "id from altora.stock order by @0", "ORDER_POSITION"),
        ("", "id from altora.stock order by @2", "ORDER_POSITION"),
        ("", "id, @Id from altora.stock", "DUPLICATE_NAME"),
        ("qty number;", "@qty from altora.stock", "AMBIGUOUS_NAME"),
        (
            "qty number;",
            "id from altora.stock where id = @qty",
            "AMBIGUOUS_NAME",
        ),
        (
            "qty number;",
            "id from altora.stock order by @qty",
            "AMBIGUOUS_NAME",
        ),
        (
            "x varchar2(8);",
            "id from altora.stock where qty = @x",
            "TYPE_MISMATCH",
        ),
    ] {
        diagnostic(
            &s,
            declarations,
            &format!("for r in (select {query}) loop continue; end loop;"),
            code,
        );
    }
    for ty in ["date", "number(8,2)"] {
        s.execute_ddl(&format!(
            "create table altora.exact_t(n number, extra {ty})"
        ))
        .unwrap();
        diagnostic(
            &s,
            "",
            "for r in (select n from @altora.exact_t) loop continue; end loop;",
            "UNSUPPORTED_COLUMN_TYPE",
        );
        s.execute_ddl("drop table altora.exact_t").unwrap();
    }
}

#[test]
fn cursor_for_hides_fields_from_sql_and_rejects_writes_and_escaping_names() {
    let (s, _) = sessions(false);
    for (declarations, stmt, code) in [
        ("", "v := r.@missing;", "UNKNOWN_NAME"),
        ("", "v := @r;", "UNKNOWN_NAME"),
        ("", "v := @qty;", "UNKNOWN_NAME"),
        ("", "v := @r.label;", "TYPE_MISMATCH"),
        ("", "@r.qty := 2;", "WRITE_TO_INDEX"),
        (
            "",
            "select id into @r.qty from altora.stock;",
            "WRITE_TO_INDEX",
        ),
        (
            "procedure g(x out number) is begin x:=0; end;",
            "g(x => @r.qty);",
            "WRITE_TO_INDEX",
        ),
        (
            "",
            "for @R in 1..2 loop continue; end loop;",
            "DUPLICATE_NAME",
        ),
        (
            "",
            "for @R in (select qty from altora.stock) loop continue; end loop;",
            "DUPLICATE_NAME",
        ),
        (
            "",
            "for @v in (select qty from altora.stock) loop continue; end loop;",
            "DUPLICATE_NAME",
        ),
        (
            "",
            "for q in (select id from altora.stock where id = @qty) loop continue; end loop;",
            "UNKNOWN_NAME",
        ),
        (
            "",
            "select id into v from altora.stock where id = @qty;",
            "UNKNOWN_NAME",
        ),
    ] {
        diagnostic(
            &s,
            declarations,
            &format!("for r in (select qty, label from altora.stock) loop {stmt} end loop;"),
            code,
        );
    }
    diagnostic(
        &s,
        "",
        "for r in (select qty from altora.stock) loop continue; end loop; v := @r.qty;",
        "UNKNOWN_NAME",
    );
}

#[test]
fn cursor_for_compile_preserves_pending_writes_and_savepoint_on_success_and_error() {
    let (mut s, peer) = sessions(false);
    s.enable_transactions();
    s.execute_insert("insert into altora.stock values (4,7,null)", &[])
        .unwrap();
    s.savepoint("keep").unwrap();
    let position = peer.journal_position().unwrap();
    let table = s.table("altora.stock").unwrap();
    let actions = "for r in (select qty from altora.stock) loop v := r.qty; end loop;";
    compile(&s, "", actions).unwrap();
    diagnostic(
        &s,
        "",
        &actions.replace("r.qty", "r.@missing"),
        "UNKNOWN_NAME",
    );
    assert_eq!(peer.journal_position().unwrap(), position);
    assert!(peer.row_snapshot(&table).unwrap().scan().next().is_none());
    s.rollback_to("keep").unwrap();
    assert_eq!(s.row_snapshot(&table).unwrap().scan().count(), 1);
}

#[test]
fn cursor_for_counts_fields_but_not_record_names_as_active_locals() {
    let (mut s, _) = sessions(false);
    let names: Vec<_> = (1..=32).map(|i| format!("f{i}")).collect();
    let columns = names.join(",");
    s.execute_ddl(&format!(
        "create table altora.wide({} number)",
        names.join(" number,")
    ))
    .unwrap();
    let two = format!(
        "for r in (select {columns} from altora.wide) loop
        for t in (select {columns} from altora.wide) loop v := r.f1+t.f32; end loop; end loop;"
    );
    compile(&s, "", &two).unwrap();
    assert_eq!(
        compile(&s, "n number;", &two).unwrap_err().error,
        Error("LOCAL_LIMIT")
    );
    let extra =
        format!("for r in (select {columns}, @f1 from altora.wide) loop continue; end loop;");
    diagnostic(&s, "", &extra, "COLUMN_LIMIT");
}

#[test]
fn cursor_for_is_one_action_and_one_level_and_cannot_enable_calls() {
    let (s, _) = sessions(false);
    let in_loop =
        |body: &str| format!("for r in (select id from altora.stock) loop {body} end loop;");
    compile(&s, "", &in_loop(&"continue;".repeat(1023))).unwrap();
    assert_eq!(
        compile(&s, "", &in_loop(&"continue;".repeat(1024)))
            .unwrap_err()
            .error,
        Error("ACTION_LIMIT")
    );
    assert_eq!(
        compile(&s, "", &in_loop("v := f(r.id);"))
            .unwrap_err()
            .error,
        SYNTAX
    );
    diagnostic(
        &s,
        "procedure r is begin return; end;",
        "for @r in (select id from altora.stock) loop continue; end loop;",
        "DUPLICATE_NAME",
    );
    let nested = |depth: usize| {
        let mut sql = "v := r1.id;".to_owned();
        for i in 1..=depth {
            sql = format!("for r{i} in (select id from altora.stock) loop {sql} end loop;");
        }
        compile(&s, "", &sql)
    };
    nested(32).unwrap();
    assert_eq!(nested(33).unwrap_err().error, Error("NESTING_LIMIT"));
}

#[test]
fn cursor_for_releases_pinned_rows_on_eof_jump_error_and_cancellation() {
    use std::cell::Cell;
    use OutputBind::{In, Out};

    let (mut s, _) = sessions(false);
    s.execute_insert("insert into altora.stock values(1,7,null)", &[])
        .unwrap();
    s.execute_package_ddl(SPEC).unwrap();
    let sql = source(
        "function visit(mode_n in number) return number is
         begin
           for r in (select qty from altora.stock) loop
             if mode_n = 1 then exit when r.qty = 7;
             elsif mode_n = 2 then return r.qty;
             elsif mode_n = 3 then return r.qty / 0;
             end if;
           end loop;
           return 1;
         end;",
        "v := visit(p_last); v := v + 1;",
    );
    s.execute_package_ddl(&sql).unwrap();
    let call = s.prepare_output("begin p.q(:mode_n, :v); end;").unwrap();
    let snapshot = s.row_snapshot(&s.table("altora.stock").unwrap()).unwrap();
    let row = &snapshot.rows[0];
    let before = row.value_references();
    for (mode, expected) in [
        (0, Ok(vec![Value::Number(2)])),
        (1, Ok(vec![Value::Number(2)])),
        (2, Ok(vec![Value::Number(8)])),
        (3, Err(Error("DIVISION_BY_ZERO"))),
        (4, Err(Error("CANCELLED"))),
    ] {
        let opened = Cell::new(false);
        let closed = Cell::new(false);
        let observe = |point| {
            if point == Checkpoint::Output {
                if row.value_references() > before {
                    opened.set(true);
                    return mode == 4;
                }
                if opened.get() {
                    closed.set(true);
                }
            }
            false
        };
        let result = s.execute_output_with(
            &call,
            &[In(Value::Number(mode)), Out(8)],
            &Execution::new(&observe, &|| false),
        );
        assert_eq!(result, expected);
        assert!(opened.get());
        if result.is_ok() {
            assert!(closed.get(), "до выхода из внешней процедуры");
        }
        assert_eq!(row.value_references(), before);
    }
}
