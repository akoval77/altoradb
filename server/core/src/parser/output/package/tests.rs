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
    assert_eq!(replace, Some(true));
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
    assert_eq!(s.parse_package_ddl(spec).unwrap().1, Some(false));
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
