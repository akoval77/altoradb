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
    assert_eq!(replace, Some(true));
    assert_eq!(
        Context::Session(&s).parse_package_create(TOTALS, "ALTORA"),
        Ok((key, true))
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
