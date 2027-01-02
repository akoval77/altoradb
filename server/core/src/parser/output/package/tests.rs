use super::*;
use crate::{select::Plan, Database, Instance};

#[test]
fn procedure_code_owns_typed_slots_and_bound_selects_in_declaration_order() {
    let compiled = {
        let instance = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = instance.open_session().unwrap();
        s.execute_ddl("create table app.t (id number, label varchar2(16))")
            .unwrap();
        s.execute_ddl("create table app.u (id number)").unwrap();
        let spec = s
            .compile_package_specification(
                "create package p as
            procedure get_value(k in number, v out varchar2(16));
            procedure reset;
        end;",
            )
            .unwrap();
        s.compile_package_body(
            "create package body p as
            total number := -9223372036854775808;
            msg varchar2(4) := 'ёж';
            empty_value number := null;
            procedure reset() as
            begin total := 0; end;
            procedure get_value(k in number, v out varchar2(16)) as
                key_value number := k + 1;
            begin
                if k > 0 then
                    select label into v from app.t where id = key_value;
                else
                    select id into total from app.u;
                end if;
                sys.dbms_output.put_line(msg);
            end;
        end;",
            &spec,
        )
        .unwrap()
    };
    assert_eq!(
        compiled.initial,
        [
            Value::Number(i64::MIN),
            Value::Text("ёж".into()),
            Value::Null
        ]
    );
    assert_eq!(compiled.procedures()[0].name, "GET_VALUE");
    assert_eq!(
        compiled
            .dependencies
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["T", "U"]
    );
    let first = &compiled.code[0];
    assert_eq!(
        first.local_types,
        [
            Number,
            ColumnType::Varchar2(4),
            Number,
            Number,
            ColumnType::Varchar2(16),
            Number
        ]
    );
    let base = PARAM_LIMIT;
    assert_eq!(first.initializers.len(), 1);
    assert_eq!(first.actions.len(), 2);
    assert!(
        matches!(first.initializers[0].action, Action::Assign { target, expr: Expr::Arithmetic(_) } if target == base + 5)
    );
    let Action::If { yes, no, .. } = &first.actions[0].action else {
        panic!()
    };
    let Action::Select(query) = &yes[0].action else {
        panic!()
    };
    let Plan::Table(plan) = &query.plan else {
        panic!()
    };
    assert!(
        matches!(&plan.projection, crate::select::Projection::Columns(columns) if columns == &[1])
    );
    assert_eq!(query.inputs, [base + 5]);
    assert_eq!(query.targets[0].0, base + 4);
    assert!(matches!(&no[0].action, Action::Select(q) if q.targets[0].0 == base));
    assert!(matches!(first.actions[1].action, Action::PutLine(Expr::Slot(i)) if i == base + 1));
    assert!(
        matches!(compiled.code[1].actions[0].action, Action::Assign { target, .. } if target == base)
    );
}

#[test]
fn syntax_pass_consumes_nested_actions_without_resolving_names_or_columns() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let sql = "create or replace package body app.example as
        calls number := -1;
        procedure run(k in number, v out varchar2(8)) as
            n number := -(missing + 2) * 3;
        begin
            if n < k then
                select id, label into n, v from app.absent
                    where id = k + 1 order by 1 desc;
            else
                if 1 = 0 then sys.dbms_output.put_line(item => 'a;end;');
                else v := null; end if;
            end if;
        end run; end example;";
    let (unit, replace) = s.parse_package_ddl(sql).unwrap();
    assert_eq!(unit.part, PackagePart::Body);
    assert_eq!(
        (unit.schema.as_str(), unit.name.as_str()),
        ("APP", "EXAMPLE")
    );
    assert_eq!(
        replace,
        Some(CreatePackage {
            replace: true,
            has_functions: false
        })
    );
    for broken in [
        sql.replace("id, label", "id,"),
        sql.replace("app.absent", "sys.dual"),
        sql.replace("app.absent", "sys.user_tables"),
        sql.replace("v from", "v, from"),
        sql.replace("id = k + 1", "id = k +"),
        sql.replace("1 desc", "1 desc asc"),
        sql.replace("v := null", "v := end"),
        sql.replace("v := null", "v := f(1)"),
        sql.replace("then sys", "sys"),
        sql.replace("end if;", "end;"),
        sql.replace("end run;", "end run"),
        format!("{sql} /* ; */ rollback;"),
    ] {
        assert_eq!(s.parse_package_ddl(&broken), Err(SYNTAX), "{broken}");
    }
    let spec = "create package p as procedure q(); procedure q; end;";
    assert_eq!(
        s.parse_package_ddl(spec).unwrap().1,
        Some(CreatePackage {
            replace: false,
            has_functions: false
        })
    );
    assert_eq!(
        s.parse_package_ddl(&format!("{spec} drop table app.t")),
        Err(SYNTAX)
    );
    assert_eq!(
        s.parse_package_ddl("alter package p compile body")
            .unwrap()
            .1,
        None
    );
    assert_eq!(s.parse_package_name("app.p.x"), Err(SYNTAX));
    assert_eq!(s.parse_package_name("app.p;"), Err(SYNTAX));
}

#[test]
fn elsif_steps_keep_their_own_keyword_offsets() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let spec = s
        .compile_package_specification("create package p as procedure run; end;")
        .unwrap();
    let source = "create package body p as procedure run as x number; begin
        if x = 0 then x := 0;
        elsif x = 1 then x := 1;
        /* ё */ elsif x is null then x := 2; end if; end; end;";
    let compiled = s.compile_package_body(source, &spec).unwrap();
    let step = &compiled.code[0].actions[0];
    let Action::If { elsif, .. } = &step.action else {
        panic!()
    };
    assert_eq!(step.offset, source.find("if x").unwrap());
    assert_eq!(
        elsif.iter().map(|e| e.offset).collect::<Vec<_>>(),
        source
            .match_indices("elsif")
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
    );
}

const SUB: &str = "
    create or replace package body altora.pricing as
      procedure quote(p_amount in number, p_code in number, p_net out number) as
        total number := 0;
        function discounted(x in number, pct in number default 5) return number is
        begin
          return x - x * pct / 100;
        end discounted;
        procedure apply_rate(a in number, k in number, z out number) as
          r number;
        begin
          select rate into r from altora.rates where code = k;
          z := discounted(pct => r, x => a);
        exception when no_data_found then
          z := discounted(a);
        end;
      begin
        apply_rate(p_amount, p_code, z => p_net);
      end quote;
    end pricing;";

#[test]
fn subprograms_parse_complete_bodies_before_looking_up_names_or_types() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let syntax = |sql: &str| s.parse_package_ddl(sql);
    let (key, replace) = syntax(SUB).unwrap();
    assert_eq!(key.part, PackagePart::Body);
    assert_eq!(
        replace,
        Some(CreatePackage {
            replace: true,
            has_functions: false
        })
    );
    assert_eq!(
        Context::Session(&s)
            .parse_package_create(SUB, "APP")
            .unwrap(),
        (
            key,
            CreatePackage {
                replace: true,
                has_functions: false
            }
        )
    );
    for (from, to) in [
        ("return number is", "return number as"),
        ("z out number) as", "z out number) is"),
        ("pct in number default 5", "pct out number default 'ёж'"),
        ("default 5", "default NULL"),
        ("pct => r, x => a", "pct => r, pct => 'текст'"),
        ("pct => r, x => a", "p => 'текст'"),
        ("discounted(a)", "absent()"),
        ("discounted(a)", "discounted(1, 2, 3)"),
        (
            "discounted(a)",
            "1 + discounted(x => -(a + discounted(7))) * 2",
        ),
        ("r number;", "r number := discounted(a);"),
        (
            "end quote;",
            "exception when too_many_rows then apply_rate(1,2,total); end quote;",
        ),
        (
            "return x",
            "for i in 1..discounted(x) loop continue; end loop; return x",
        ),
        (
            "return x",
            "if discounted(x) is null then return null; end if; return x",
        ),
        (
            "return x",
            "declare v number := discounted(x); begin return v; end; return x",
        ),
    ] {
        syntax(&SUB.replace(from, to)).unwrap_or_else(|e| panic!("{to}: {e:?}"));
    }
}

#[test]
fn subprograms_are_local_to_one_implementation_and_one_declaration_level() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    let syntax = |sql: &str| s.parse_package_ddl(sql);
    let helper = "procedure save_n is begin return; end save_n;";
    let sibling = "procedure q as begin save_n(); end q;";
    let one =
        format!("create package body p as procedure run as {helper} begin save_n(); end; end;");
    syntax(&one).unwrap();
    for sql in [
        one.replace("procedure run", &format!("{sibling} procedure run")),
        one.replace("end; end;", &format!("end; {sibling} end;")),
        one.replace("begin return;", "begin end save_n; begin return;"),
        one.replace("begin return;", &format!("{helper} begin return;")),
        one.replace("begin save_n();", "v number; begin save_n();"),
        one.replace(
            "begin save_n();",
            &format!("begin declare {helper} begin return; end;"),
        ),
        one.replace(helper, "procedure save_n;"),
        one.replace(helper, "function f return number is begin end;"),
        one.replace(
            "begin return;",
            "begin return; exception when no_data_found then",
        ),
        SUB.replace("code = k", "code = discounted(k)"),
        SUB.replace("z := discounted(a);", "z := other.discounted(a);"),
        SUB.replace("x in number", "x in out number"),
        SUB.replace("return number is", "is"),
        SUB.replace("default 5", "default 1+2"),
        SUB.replace("return number is", "return number"),
    ] {
        assert_eq!(syntax(&sql), Err(SYNTAX), "{sql}");
    }

    let spec = "create package p as procedure run; end;";
    let body = "create package body p as procedure run as
      return number; default number; is number; continue number;
      begin return /*ёж*/ := 1; default := return; is := default;
            continue /* имя */ := is; end; end;";
    syntax(body).unwrap();
    syntax(&body.replace(
        "begin return /*ёж*/",
        &format!("{helper} begin return /*ёж*/"),
    ))
    .unwrap();
    s.execute_package_ddl(spec).unwrap();
    assert_eq!(
        s.execute_package_ddl_status(body).unwrap().status,
        crate::PackageStatus::Valid
    );
}

#[test]
fn subprogram_call_and_expression_parentheses_share_a_depth_limit() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let nested = |n| {
        let expr = format!(
            "{}{}x{}",
            "f(".repeat(n),
            "(".repeat(16),
            ")".repeat(16 + n)
        );
        s.parse_package_ddl(&SUB.replace("return x", &format!("return {expr}")))
    };
    nested(16).unwrap();
    assert_eq!(nested(17), Err(Error("NESTING_LIMIT")));
}

#[test]
fn subprogram_signature_keeps_offsets_and_distinguishes_null_from_missing_default() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let source = "function /*ёж*/ f(x in number,\r\n pct in number default null, msg in varchar2(8) default 'я') return varchar2(8) is begin";
    let mut parser = BlockParser::new(Context::Session(&s), source).unwrap();
    let signature = parser.local_signature().unwrap();
    assert_eq!(signature.name, "F");
    assert_eq!(signature.offset, source.find("f(").unwrap());
    assert_eq!(signature.returns, Some(ColumnType::Varchar2(8)));
    assert_eq!(signature.params.len(), 3);
    assert_eq!(signature.params[0].default, None);
    assert_eq!(signature.params[1].offset, source.find("pct").unwrap());
    assert_eq!(
        signature.params[1].default,
        Some((source.find("null").unwrap(), Value::Null))
    );
    let msg = &signature.params[2];
    assert_eq!(msg.param.name, "MSG");
    assert_eq!(msg.param.direction, BindDirection::In);
    assert_eq!(msg.param.column_type, ColumnType::Varchar2(8));
    assert_eq!(
        msg.default,
        Some((source.find("'я'").unwrap(), Value::Text("я".into())))
    );
    assert!(parser.p.at(Word("BEGIN")));
}

mod column_type;
mod cursor;
mod delete;
mod insert;
mod rowtype;
mod subprograms;
mod update;

#[test]
fn raise_reaches_only_the_missing_row_handler_and_has_no_fallthrough() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    for (tail, caught) in [
        ("", false),
        (
            "exception when too_many_rows then dbms_output.put_line('wrong');",
            false,
        ),
        (
            "exception when no_data_found then dbms_output.put_line('caught');",
            true,
        ),
        (
            "exception when no_data_found then raise no_data_found;",
            false,
        ),
    ] {
        let sql =
            format!("begin raise no_data_found; dbms_output.put_line('skipped'); {tail} end;");
        let mut b = BlockParser::new(Context::Session(&s), &sql).unwrap();
        b.procedure = Some(Scope::default());
        b.p.expect(Word("BEGIN")).unwrap();
        let mut before = [false; PARAM_LIMIT];
        before[2] = true;
        b.assigned = Some(before);
        let code = b.executable(Vec::new(), 0, 0, false).unwrap();
        assert!(matches!(
            code.actions[0].action,
            Action::Raise(Error("NO_DATA_FOUND"))
        ));
        assert_eq!(b.assigned, caught.then_some(before), "{tail}");
        assert_eq!(
            b.on_error,
            [(!caught).then_some(before), None, None],
            "{tail}"
        );
    }
}

#[test]
fn exception_paths_distinguish_select_insert_and_named_raise() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.t(id number primary key)")
        .unwrap();
    s.execute_ddl("create table app.u(id number)").unwrap();
    let spec = s
        .compile_package_specification("create package app.p as procedure q; end;")
        .unwrap();
    for (body, normal, errors) in [
        ("select id into n from app.t;", true, [true,true,false]),
        ("insert into app.t values (1);", true, [false,false,true]),
        ("insert into app.u values (1);", true, [false,false,false]),
        ("raise dup_val_on_index; n := 1;", false, [false,false,true]),
        ("raise dup_val_on_index; exception when no_data_found then n := 1;", false, [false,false,true]),
        ("raise dup_val_on_index; exception when dup_val_on_index then n := 1;", true, [false,false,false]),
        ("raise dup_val_on_index; exception when dup_val_on_index then begin raise no_data_found; exception when no_data_found then n := 0; end; raise;", false, [false,false,true]),
        ("select id into n from app.t; exception when no_data_found then n := 0; when too_many_rows then raise;", true, [false,true,false]),
        ("raise dup_val_on_index; exception when dup_val_on_index then raise no_data_found; when no_data_found then n := 1;", false, [true,false,false]),
    ] {
        let sql = format!("create package body app.p as procedure q as n number; begin {body} end; end;");
        let mut b = BlockParser::new(Context::Session(&s), &sql).unwrap();
        b.p.comparisons = true;
        b.p.allow_binds = false;
        b.body("APP", &spec).unwrap();
        assert_eq!(b.assigned.is_some(), normal, "{body}");
        assert_eq!(b.on_error.map(|path| path.is_some()), errors, "{body}");
    }
}
