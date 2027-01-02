use super::*;
use crate::{Database, Instance};

const TOTALS: &str = "create or replace package body altora.stock_cursor as
  procedure totals(p_last in number, p_rows out number, p_total out number, p_first out number) as
  begin
    p_rows := 0; p_total := 0; p_first := null;
    if p_last is not null then
      for r in ( /* ёж */ -- скобка )
           SeLeCt id, qty from altora.stock where id <= p_last order by id asc) loop
        if p_rows = 0 then p_first := r.id; end if;
        p_rows := p_rows + 1;
        if r.qty is null then continue; end if;
        p_total := p_total + r.qty;
      end loop;
    end if;
  end totals;
end stock_cursor;";

fn shape(sql: &str) -> Result<bool, Error> {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let mut parser = BlockParser::new(Context::Session(&s), sql).unwrap();
    let (key, _) = parser.create_syntax("ALTORA")?;
    assert_eq!(key.part, PackagePart::Body);
    Ok(parser.cursor_count != 0)
}

#[test]
fn cursor_for_shape_accepts_fields_in_values_targets_and_nested_loops() {
    assert_eq!(shape(TOTALS), Ok(true));
    for stmt in [
        "r.qty := 1;",
        "select * into p_first, r.qty from altora.stock order by 1;",
        "declare n number := r /* комментарий */ . qty; begin exit when n = r.id; end;",
        "dbms_output.put_line(R.label);",
        "for i in r.id..p_last loop continue; end loop;",
        "for i in reverse (p_rows)..r.id loop exit when i < r.qty; end loop;",
        "for i in p_rows..r.id loop continue; end loop;",
        "for q in (select n from app.t order by 1 desc) loop p_total := r.qty + q.n; end loop;",
        "for q in (select n from app.t where n > (p_last - 2)) loop continue; end loop;",
        "for q in (select n from app.t) loop continue; end loop;",
        "for := 1; continue := 2; exit := 3; while := 4; elsif := 5;",
    ] {
        let sql = TOTALS.replace("p_total := p_total + r.qty;", stmt);
        assert_eq!(shape(&sql), Ok(true), "{stmt}");
    }
    for name in ["for", "while", "continue", "exit", "elsif"] {
        let sql = TOTALS
            .replace("for r in", &format!("for {name} in"))
            .replace("p_total := p_total + r.qty;", &format!("{name}.qty := 1;"));
        assert_eq!(shape(&sql), Ok(true), "{name}");
    }
    let escaped = TOTALS.replace("end loop;", "end loop; p_rows := r.qty;");
    assert_eq!(shape(&escaped), Ok(true));
}

#[test]
fn cursor_for_shape_in_local_routines_keeps_sql_separate_from_local_calls() {
    let sql = "create package body p as procedure run as
      function f(n in number) return number is begin
        for q in (select k from app.t) loop return q.k; end loop;
        return n;
      end;
      procedure g(a in number, b out number) is begin
        for r in (select n from app.t where k = a) loop b := f(r.n); end loop;
      end;
      begin for r in (select k, n from app.t) loop g(f(r.k), b => r.n); end loop; end;
    end;";
    assert_eq!(shape(sql), Ok(true));
    for invalid in ["f(a)", "q.k", "a and n = 1"] {
        assert_eq!(
            shape(&sql.replace("k = a", &format!("k = {invalid}"))),
            Err(SYNTAX)
        );
    }
}

#[test]
fn cursor_for_shape_rejects_malformed_queries_bodies_and_tails() {
    for (from, to) in [
        ("for r in", "for r in reverse"),
        ("for r in", "for r"),
        ("id, qty", "*"),
        ("id, qty", ""),
        ("id, qty", "id,"),
        ("id, qty", "sum(qty)"),
        ("id, qty", "id as k"),
        ("id, qty", "id k"),
        ("id, qty", "s.id"),
        ("id, qty", "id into p_first"),
        ("altora.stock", "altora.stock s"),
        ("altora.stock", "altora.stock join app.t on id = n"),
        ("altora.stock", "sys.dual"),
        ("id <= p_last", "id <="),
        ("id <= p_last", "id <= f(p_last)"),
        ("id <= p_last", "id <= p_last and qty > 0"),
        ("id asc)", "id, qty)"),
        ("id asc)", "1 asc desc)"),
        ("id asc)", "id asc"),
        ("id asc)", "id asc))"),
        ("asc) loop", "asc)"),
        ("r.qty is", "r. is"),
        ("r.qty is", "r.qty.x is"),
        ("p_total + r.qty", "f(r.qty)"),
        ("p_total + r.qty", "r.qty()"),
        ("p_total + r.qty", "r.qty +"),
        ("p_total := p_total + r.qty", "r. := 0"),
        ("p_total := p_total + r.qty", "select n into r. from app.t"),
        ("end loop;", "end;"),
        ("end loop;", "end loop"),
        ("end loop;", "end loop; continue;"),
        ("end loop;", "end loop; exit when 1=1;"),
        ("end stock_cursor;", "end stock_cursor; rollback;"),
    ] {
        assert_eq!(
            shape(&TOTALS.replace(from, to)),
            Err(SYNTAX),
            "{from} -> {to}"
        );
    }
    let empty = "create package body p as procedure run as begin
        for q in (select k from app.t) loop /* пусто */ end loop; end; end;";
    assert_eq!(shape(empty), Err(SYNTAX));
    for (from, to, code) in [
        ("altora.stock ", "stock ", "TABLE_SCHEMA_REQUIRED"),
        ("id <= p_last", "id <= :limit", "BIND_IN_PACKAGE"),
    ] {
        assert_eq!(shape(&TOTALS.replace(from, to)), Err(Error(code)));
    }
}

#[test]
fn cursor_for_does_not_change_numeric_ranges_or_anonymous_blocks() {
    let sql = "create package body p as procedure run as lo number; hi number; begin
        for i in ( /* select */ lo)..hi loop continue; end loop;
        for i in reverse (lo)..hi loop continue; end loop;
        select * into lo, hi from app.t where k = lo order by 2 desc;
        end; end;";
    assert_eq!(shape(sql), Ok(false));
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let anonymous = "begin for r in (select id from app.t) loop :v := r.id; end loop; end;";
    assert!(s.prepare_output(anonymous).is_err());
    assert!(s.prepare_extended_output(anonymous).is_err());
    let (key, replace) = s.parse_package_ddl(TOTALS).unwrap();
    assert_eq!(
        replace,
        Some(CreatePackage {
            replace: true,
            has_functions: false
        })
    );
    assert_eq!(
        Context::Session(&s).parse_package_create(TOTALS, "ALTORA"),
        Ok((
            key,
            CreatePackage {
                replace: true,
                has_functions: false
            }
        ))
    );
}

#[test]
fn cursor_for_keeps_outer_expression_scope_after_inner_end_loop() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.t(id number)").unwrap();
    s.execute_package_ddl("create package p as procedure q; end;")
        .unwrap();
    let body = "create package body p as procedure q as v varchar2(8); n number; begin
        for r in (select id from app.t) loop
          for x in (select id from app.t) loop continue; end loop;
          v := ('a');
          n := (r.id);
        end loop;
        for i in n..n loop v := 'b'; end loop;
        end; end;";
    let info = s.execute_package_ddl_status(body).unwrap();
    assert_eq!(info.status, crate::PackageStatus::Valid, "{info:?}");
    let invalid = body.replace("v := 'b';", "v := ('b');");
    assert_eq!(s.parse_package_ddl(&invalid), Err(SYNTAX));
}

const PICK: &str = "create or replace package body p as
    procedure q(v out number) as
      type AlToRa /* ёж */ . -- точка
          Pick_List . Stock_Id /* % */ % -- суффикс
          tYpe := 1;
      function f return number is x altora.t.type%type; begin return x; end;
      procedure g is y altora.type.n%TYPE; begin y := f(); end;
    begin
      declare z type.t.n%TYPE := type; begin v := z; end;
    end;
end;";

fn column_shape(sql: &str) -> Result<(AlterPackage, CreatePackage), Error> {
    let context = Context::Recovery(&|_| panic!("каталог до фиксации DDL"));
    context.parse_package_create(sql, "ALTORA")
}

#[test]
fn column_type_keeps_qualified_names_and_byte_offsets() {
    let sql = "/* ёж */\r\n  AlToRa /* . */ . Pick_List -- %\r\n . /* я */ ZoNe % /* . */ tYpe;";
    let mut parser = BlockParser::new(Context::Recovery(&|_| unreachable!()), sql).unwrap();
    assert_eq!(
        parser.declaration_type().unwrap(),
        expression::DeclarationType::Column {
            table: crate::parser::ddl::name("ALTORA.PICK_LIST").unwrap(),
            table_offset: sql.find("AlToRa").unwrap(),
            column: "ZONE".into(),
            column_offset: sql.find("ZoNe").unwrap(),
        }
    );
    parser.p.expect(Symbol(b';')).unwrap();
    parser.p.expect(Token::End).unwrap();
}

#[test]
fn column_type_is_local_and_both_ddl_paths_check_syntax_before_binding() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    for body in [
        PICK,
        "create package body p as procedure q as
            procedure f is x a.b.c%TYPE; begin x := 1; end;
            begin f(); end; end;",
        "create package body p as procedure q as begin
            if 0 = 1 then declare x a.b.c%TYPE; begin x := 1; end; end if;
            end; end;",
    ] {
        let (target, replace) = column_shape(body).unwrap();
        assert_eq!(target.part, PackagePart::Body);
        assert_eq!(s.parse_package_ddl(body), Ok((target, Some(replace))));
    }
    let spec = s
        .compile_package_specification("create package p as procedure q(v out number); end;")
        .unwrap();
    let error = s.compile_package_body(PICK, &spec).unwrap_err();
    assert_eq!(
        (error.error, error.line, error.column),
        (Error("NO_TABLE"), 3, 12)
    );
    let sql = "create package body p as procedure q(v out number) as
        type number; a varchar2(20) := 'a.b.c%TYPE :x'; begin type := 1; v := type; end; end;";
    column_shape(sql).unwrap();
    s.compile_package_body(sql, &spec).unwrap();
}

#[test]
fn column_type_does_not_expand_other_type_or_expression_contexts() {
    for bad in [
        "create package p as procedure q(v out a.b.c%type); end;",
        "create package body p as x a.b.c%type; end;",
        "create package body p as procedure q(v in a.b.c%type) as begin v := 0; end; end;",
    ] {
        assert_eq!(column_shape(bad), Err(SYNTAX), "{bad}");
    }
    for bad in [
        "function f(n in a.b.c%type) return number",
        "function f return a.b.c%type",
    ] {
        assert_eq!(
            column_shape(&PICK.replace("function f return number", bad)),
            Err(SYNTAX)
        );
    }
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let anonymous = "declare x a.b.c%TYPE; begin x := 1; end;";
    assert!(s.prepare_output(anonymous).is_err());
    assert!(s.prepare_extended_output(anonymous).is_err());
    assert_eq!(
        crate::parser::prepare("select 5 % 2 from dual").err(),
        Some(SYNTAX)
    );
}

#[test]
fn column_type_rejects_broken_references_and_tails_before_binding() {
    let sql = "create package body p as procedure q as x a.b.c%TYPE; begin x := 1; end; end;";
    for invalid in [
        "x%TYPE",
        "a.b.%TYPE",
        "a..c%TYPE",
        ".b.c%TYPE",
        "a.b.c%",
        "a.b.c TYPE",
        "a.b.c%ROWTYPE",
        "a.b%ROWTYPE := 1",
        "a.b.c.d%TYPE",
        "a.b.c%TYPE(3)",
        "(a.b.c%TYPE)",
        "a.b.c%TYPE.d",
        "a.b.c%%TYPE",
        "a.b.from%TYPE",
        "app.dual.dummy%TYPE",
        "sys.v$version.banner%TYPE",
        "sys.user_tables.table_name%TYPE",
        "sys.user_source.text%TYPE",
        "number % 2",
    ] {
        assert_eq!(
            column_shape(&sql.replace("a.b.c%TYPE", invalid)),
            Err(SYNTAX),
            "{invalid}"
        );
    }
    assert_eq!(
        column_shape(&sql.replace("a.b.c%TYPE", "b.c%TYPE")),
        Err(Error("TABLE_SCHEMA_REQUIRED"))
    );
    for (tail, code) in [
        ("x := 4 % 2;", "SYNTAX"),
        ("x := :external;", "BIND_IN_PACKAGE"),
        ("x := 1; /*", "SYNTAX"),
    ] {
        assert_eq!(
            column_shape(&sql.replace("x := 1;", tail)),
            Err(Error(code))
        );
    }
}

const ROW_BODY: &str = "create or replace package body p as
  procedure q(v out number) as
    r altora.stock%ROWTYPE;
    n altora.stock.qty%TYPE := r.qty;
  begin
    select * into r from altora.stock where id = n;
    if r.qty is not null and (r.held + n) <= r.qty then
      r.qty := r.qty - r.held;
    end if;
    for i in r.held..r.qty loop v := v + i; end loop;
    v := r.qty;
  end;
end;";

fn row_shape(sql: &str) -> Result<(), Error> {
    let context = Context::Recovery(&|_| panic!("каталог до фиксации DDL"));
    let mut parser = BlockParser::new(context, sql).unwrap();
    parser.create_syntax("ALTORA")?;
    assert!(parser.rowtype_syntax);
    Ok(())
}

#[test]
fn rowtype_keeps_table_offset_and_checks_all_local_declaration_sites_without_lookup() {
    let sql = "/* ёж */\r\n  AlToRa /* . */ . StOcK -- %\r\n % /* . */ rOwTyPe;";
    let mut parser = BlockParser::new(Context::Recovery(&|_| unreachable!()), sql).unwrap();
    assert_eq!(
        parser.declaration_type().unwrap(),
        expression::DeclarationType::Row {
            table: crate::parser::ddl::name("ALTORA.STOCK").unwrap(),
            table_offset: sql.find("AlToRa").unwrap(),
        }
    );
    parser.p.expect(Symbol(b';')).unwrap();
    parser.p.expect(Token::End).unwrap();
    row_shape(ROW_BODY).unwrap();
    row_shape(
        "create package body p as procedure q(v out number) as
        function f return number is r a.b%rowtype; begin return r.x; end;
        procedure g is r a.b%rowtype; begin r.x := f(); end;
        begin declare rowtype a.rowtype%ROWTYPE; begin
          select n into rowtype.x from a.b;
          v := rowtype /* . */ . x + f();
        end; end; end;",
    )
    .unwrap();
    for name in [
        "for", "continue", "while", "exit", "elsif", "rowtype", "reverse",
    ] {
        let body = ROW_BODY
            .replace("r altora", &format!("{name} altora"))
            .replace("into r ", &format!("into {name} "))
            .replace("r.", &format!("{name}."));
        assert_eq!(row_shape(&body), Ok(()), "{name}");
    }
}

#[test]
fn rowtype_fields_use_the_same_grammar_in_the_binding_pass_without_enabling_calls() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.stock(qty number, held number)")
        .unwrap();
    let spec = s
        .compile_package_specification("create package p as procedure q; end;")
        .unwrap();
    let body = "create package body p as procedure q as for app.stock%rowtype; begin
        if for.qty > for.held then for.qty := for.qty - for.held; end if;
        for i in for.held..for.qty loop for.held := i; end loop; end; end;";
    s.compile_package_body(body, &spec).unwrap();
    let bad = body.replace("for.held := i", "for.held := f(i)");
    assert_eq!(
        s.compile_package_body(&bad, &spec).unwrap_err().error,
        SYNTAX
    );
}

#[test]
fn rowtype_rejects_malformed_declarations_fields_sql_and_calls() {
    for bad in [
        "altora.stock.qty%ROWTYPE",
        "altora.stock%ROWTYPE := null",
        "altora.stock%ROWTYPE(1)",
        "altora.stock ROWTYPE",
        "altora.stock%%ROWTYPE",
        "sys.user_tables%ROWTYPE",
        "app.dual%ROWTYPE",
    ] {
        assert_eq!(
            row_shape(&ROW_BODY.replace("altora.stock%ROWTYPE", bad)),
            Err(SYNTAX),
            "{bad}"
        );
    }
    assert_eq!(
        row_shape(&ROW_BODY.replace("altora.stock%ROWTYPE", "stock%rowtype")),
        Err(Error("TABLE_SCHEMA_REQUIRED"))
    );
    for bad in [
        "v := r.;",
        "r. := 0;",
        "v := r..qty;",
        "v := r.qty.x;",
        "v := f(r.qty);",
        "f(r.qty);",
        "v := r.qty();",
        "for i in r.qty. .n loop continue; end loop;",
        "select n into r. from a.b;",
        "select r.qty into n from a.b;",
        "select n into v from a.b where id = r.qty;",
    ] {
        assert_eq!(
            row_shape(&ROW_BODY.replace("v := r.qty;", bad)),
            Err(SYNTAX),
            "{bad}"
        );
    }
    for bad in [
        "create package p as procedure q(v in a.b%rowtype); end;",
        "create package body p as r a.b%rowtype; end;",
        "create package body p as procedure q(v out a.b%rowtype) as begin v := 1; end; end;",
        "create package body p as procedure q as procedure h(v in a.b%rowtype) is begin v := 1; end; begin h(1); end; end;",
    ] {
        assert_eq!(row_shape(bad), Err(SYNTAX), "{bad}");
    }
}

#[test]
fn rowtype_is_package_local_and_is_still_an_ordinary_identifier() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let s = db.open_session().unwrap();
    let anonymous = "declare r a.b%rowtype; begin r.x := 1; end;";
    assert!(s.prepare_output(anonymous).is_err());
    assert!(s.prepare_extended_output(anonymous).is_err());
    let spec = s
        .compile_package_specification("create package p as procedure q(v out number); end;")
        .unwrap();
    let (target, replace) = column_shape(ROW_BODY).unwrap();
    assert_eq!(s.parse_package_ddl(ROW_BODY), Ok((target, Some(replace))));
    assert_eq!(
        s.compile_package_body(ROW_BODY, &spec).unwrap_err().error,
        Error("NO_TABLE")
    );
    let old = "create package body p as procedure q(v out number) as
        rowtype number := 1; begin v := ROWTYPE; end; end;";
    s.parse_package_ddl(old).unwrap();
    s.compile_package_body(old, &spec).unwrap();
}

#[test]
fn insert_syntax_checks_qualified_target_and_one_full_row_without_lookup() {
    let shape = |stmt: &str| {
        let sql = format!(
            "create package body p as procedure q as begin
             if 0=1 then {stmt}; end if; end; end;"
        );
        let mut parser =
            BlockParser::new(Context::Recovery(&|_| panic!("каталог до DDL")), &sql).unwrap();
        parser.create_syntax("APP")?;
        Ok(parser.insert_count != 0)
    };
    for stmt in [
        "InSeRt /* ; */ -- ёж\r\n iNtO app.t VALUES (n)",
        "insert into app.t values (-9223372036854775808,+1,'зона ''юг''',NULL,insert)",
        "insert into app.t values ('; end; rollback; :bad')",
    ] {
        assert_eq!(shape(stmt), Ok(true), "{stmt}");
    }
    let full = ["n"; 32].join(",");
    assert_eq!(
        shape(&format!("insert into app.t values ({full})")),
        Ok(true)
    );
    assert_eq!(
        shape(&format!("insert into app.t values ({full},n)")),
        Err(Error("COLUMN_LIMIT"))
    );
    for tail in [
        "app.t values ()",
        "app.t values (1,)",
        "app.t values (1,,2)",
        "app.t values (select n from app.t)",
        "app.t select n from app.t",
        "app.t (n) values (1)",
        "app.t values (r.n)",
        "app.t values (f())",
        "app.t values ((1))",
        "app.t values (x+1)",
        "app.t values (-x)",
        "app.t values (1),(2)",
        "app.t values (1) returning n into v",
        "sys.dual values (1)",
        "sys.user_source values (1)",
        "app.t values (end)",
    ] {
        assert_eq!(shape(&format!("insert into {tail}")), Err(SYNTAX), "{tail}");
    }
    assert_eq!(
        shape("insert into t values (1)"),
        Err(Error("TABLE_SCHEMA_REQUIRED"))
    );
    assert_eq!(
        shape("insert into app.t values (:v)"),
        Err(Error("BIND_IN_PACKAGE"))
    );
    assert_eq!(shape("insert := 1"), Ok(false));
}

const UPDATE_PAIR: &str =
    "update app.t set held = v_new where id = p_id and held = v_old; n := sql%rowcount;";

fn update_shape(actions: &str) -> Result<usize, Error> {
    let (updates, deletes) = change_shape(actions)?;
    assert_eq!(deletes, 0);
    Ok(updates)
}

fn change_shape(actions: &str) -> Result<(usize, usize), Error> {
    let sql = format!(
        "create package body app.p as procedure q as
         r app.t%rowtype; n app.t.held%type;
         begin if 0=1 then {actions} end if; end; end;"
    );
    let mut parser =
        BlockParser::new(Context::Recovery(&|_| panic!("каталог до DDL")), &sql).unwrap();
    parser.create_syntax("APP")?;
    assert!(!parser.p.percent_suffix);
    Ok((parser.update_count, parser.delete_count))
}

#[test]
fn update_and_rowcount_form_one_pair_in_one_branch_without_lookup() {
    assert_eq!(update_shape(UPDATE_PAIR), Ok(1));
    let reserve = "UpDaTe /* ; */ app.t SET held=v_new
        WHERE id=p_id AND qty=v_qty AND held=v_old AND zone=v_zone;
        -- пропускаем комментарии и переводы строк\r\n
        v_count := SqL /* ёж */ % RowCount;";
    assert_eq!(
        update_shape(&format!("begin {reserve} end; else {UPDATE_PAIR}")),
        Ok(2)
    );
    let predicates = (1..=32)
        .map(|i| format!("c{i} = v{i}"))
        .collect::<Vec<_>>()
        .join(" and ");
    let full = UPDATE_PAIR.replace("id = p_id and held = v_old", &predicates);
    assert_eq!(update_shape(&full), Ok(1));
    assert_eq!(
        update_shape(&full.replace("; n", " and c33 = v33; n")),
        Err(Error("COLUMN_LIMIT"))
    );
    assert_eq!(
        update_shape(&UPDATE_PAIR.replace("app.t", "t")),
        Err(Error("TABLE_SCHEMA_REQUIRED"))
    );
    for bind in ["v_new", "p_id", "n :="] {
        assert_eq!(
            update_shape(&UPDATE_PAIR.replace(bind, &format!(":{bind}"))),
            Err(Error("BIND_IN_PACKAGE"))
        );
    }
}

#[test]
fn update_syntax_rejects_other_dml_forms_and_a_detached_result() {
    for (from, to) in [
        ("app.t", "sys.dual"),
        ("app.t", "app.t a"),
        ("set held", "set r.held"),
        ("v_new", "v_new, qty = v_qty"),
        ("v_new", "v_new + 1"),
        ("v_new", "null"),
        ("v_new", "r.held"),
        ("v_new", "f()"),
        ("where id = p_id and held = v_old", ""),
        ("and held = v_old", ""),
        ("and held", "or held"),
        ("id =", "id <="),
        ("p_id", "1"),
        ("p_id", "(p_id)"),
        ("p_id", "r.id"),
        ("held = v_old", "r.held = v_old"),
        ("v_old", "v_old returning held into n"),
        ("n := sql%rowcount;", ""),
        ("n :=", "else n :="),
        ("n :=", "n := 0; n :="),
        ("n :=", "r.held :="),
        ("sql%rowcount", "n"),
        ("sql%rowcount", "sql%found"),
        ("sql%rowcount", "sql%rowcount + 1"),
        ("sql%rowcount", "sql%rowcount; n := sql%rowcount"),
    ] {
        let sql = UPDATE_PAIR.replace(from, to);
        assert_eq!(update_shape(&sql), Err(SYNTAX), "{sql}");
    }
    assert_eq!(update_shape("n := sql%rowcount;"), Err(SYNTAX));
}

#[test]
fn update_keeps_variable_and_subprogram_names_and_stays_package_only() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.t(id number primary key, held number)")
        .unwrap();
    let spec = s
        .compile_package_specification("create package app.p as procedure q; end;")
        .unwrap();
    for body in [
        "update app.t.id%type; sql number; begin update := 1; sql := update;",
        "update app.t%rowtype; begin update.id := 7;",
        "procedure update(sql in varchar2(16)) is begin dbms_output.put_line(sql); end;
         begin update /* SET */ ('ok');",
    ] {
        let sql = format!("create package body app.p as procedure q as {body} end; end;");
        s.parse_package_ddl(&sql).unwrap();
        s.compile_package_body(&sql, &spec).unwrap();
    }
    let block = format!("begin {UPDATE_PAIR} end;");
    assert!(s.prepare_output(&block).is_err());
    assert!(s.prepare_extended_output(&block).is_err());

    let sql = format!(
        "create package body app.p as procedure q as
         v_old number; v_new number; p_id number; n number; {block} end;"
    );
    let body = s.compile_package_body(&sql, &spec).unwrap();
    assert!(body.code[0].has_update && !body.code[0].has_insert);
    let (target, replace) = s.parse_package_ddl(&sql).unwrap();
    assert_eq!(
        Context::Recovery(&|_| panic!("каталог до DDL")).parse_package_create(&sql, "APP"),
        Ok((target, replace.unwrap()))
    );
}

const DELETE_PAIR: &str = "delete from app.t where id = p_id and held = v_old; n := sql%rowcount;";

#[test]
fn delete_requires_a_qualified_target_and_two_to_thirty_two_equalities_then_rowcount() {
    let release = "DeLeTe /* ; */ FROM app.t WHERE id=p_id AND held=v_old AND zone=v_zone;
        -- результат той же ветви\r\n
        v_count := SqL /* ёж */ % RowCount;";
    assert_eq!(
        change_shape(&format!("begin {release} end; else {UPDATE_PAIR}")),
        Ok((1, 1))
    );
    let predicates = (1..=32)
        .map(|i| format!("c{i}=v{i}"))
        .collect::<Vec<_>>()
        .join(" and ");
    let full = DELETE_PAIR.replace("id = p_id and held = v_old", &predicates);
    assert_eq!(change_shape(&full), Ok((0, 1)));
    for (from, to, error) in [
        ("app.t", "t", Error("TABLE_SCHEMA_REQUIRED")),
        ("p_id", ":p_id", Error("BIND_IN_PACKAGE")),
        ("n :=", ":n :=", Error("BIND_IN_PACKAGE")),
        ("from", "", SYNTAX),
        ("app.t", "sys.dual", SYNTAX),
        ("app.t", "app.t a", SYNTAX),
        ("where id = p_id and held = v_old", "", SYNTAX),
        ("and held = v_old", "", SYNTAX),
        ("and held", "or held", SYNTAX),
        ("id =", "id <=", SYNTAX),
        ("p_id", "1", SYNTAX),
        ("p_id", "r.id", SYNTAX),
        ("v_old", "v_old + 1", SYNTAX),
        ("v_old", "v_old returning held into n", SYNTAX),
        ("n := sql%rowcount;", "", SYNTAX),
        ("n :=", "else n :=", SYNTAX),
        ("n :=", "n := 0; n :=", SYNTAX),
        ("n :=", "r.held :=", SYNTAX),
        ("sql%rowcount", "sql%found", SYNTAX),
        ("sql%rowcount", "sql%rowcount + 1", SYNTAX),
    ] {
        let sql = DELETE_PAIR.replace(from, to);
        assert_eq!(change_shape(&sql), Err(error), "{sql}");
    }
    assert_eq!(
        change_shape(&full.replace("; n", " and c33=v33; n")),
        Err(Error("COLUMN_LIMIT"))
    );
}

#[test]
fn delete_requires_package_context_and_unused_helpers_still_bind_the_target() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table app.t(id number primary key, held number)")
        .unwrap();
    let spec = s
        .compile_package_specification("create package app.p as procedure q; end;")
        .unwrap();
    let block = format!("begin {DELETE_PAIR} end;");
    assert!(s.prepare_output(&block).is_err());
    assert!(s.prepare_extended_output(&block).is_err());
    for (prefix, suffix) in [
        ("", ""),
        (
            "procedure unused is ",
            "begin dbms_output.put_line('ok'); end;",
        ),
    ] {
        let sql = format!(
            "create package body app.p as procedure q as {prefix}
            v_old number; p_id number; n number; {block} {suffix} end;"
        );
        let body = s.compile_package_body(&sql, &spec).unwrap();
        assert_eq!(body.code[0].has_delete, prefix.is_empty());
        assert_eq!(body.dependencies().len(), 1);
        let (target, replace) = s.parse_package_ddl(&sql).unwrap();
        assert_eq!(
            Context::Recovery(&|_| panic!("каталог до DDL")).parse_package_create(&sql, "APP"),
            Ok((target, replace.unwrap()))
        );
    }
}
