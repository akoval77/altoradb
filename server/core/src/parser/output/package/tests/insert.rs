use super::*;
use crate::Privilege::{Insert, Select};

const SPEC: &str = "create package app.p as procedure q(n in number); end;";
const TABLE: &str = "create table app.t(id number, zone varchar2(16) not null, need number)";

fn bind(context: Context<'_>, sql: &str) -> Result<PackageBody, PackageError> {
    let spec = context.compile_package_specification_in(SPEC, "OTHER")?;
    context.package_unit(sql, PackagePart::Body, |b, _| {
        b.allow_insert = true;
        b.body("OTHER", &spec)
    })
}

#[test]
fn insert_binds_header_schema_nearest_slots_and_literals_in_column_order() {
    for database in [Database::new(), Database::new_typed()] {
        let db = Instance::new(database.unwrap()).unwrap();
        db.create_principal("other").unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        let table = s.table("app.t").unwrap();
        s.set_current_schema("other").unwrap();
        let sql = "create package body app.p as
            procedure q(n in number) as z app.t.zone%type; begin
              if 0=1 then
                declare n number; begin
                  insert /* ёж */ into ApP.T values (n, z, -7);
                end;
              end if;
              insert into app.t values (N, 'сев''ер', null);
            end; end;";
        let lookup = |name| s.lookup_table(name, Select);
        for context in [Context::Session(&s), Context::Recovery(&lookup)] {
            let body = bind(context, sql).unwrap();
            assert_eq!(
                body.dependencies(),
                [PackageDependency {
                    schema: "APP".into(),
                    name: "T".into(),
                    version: table.version,
                }]
            );
            let actions = &body.code[0].actions;
            let Action::If { yes, .. } = &actions[0].action else {
                panic!()
            };
            let Action::Block(block) = &yes[0].action else {
                panic!()
            };
            let Action::Insert {
                table: target,
                values,
            } = &block.actions[0].action
            else {
                panic!()
            };
            assert!(std::sync::Arc::ptr_eq(target, &table));
            assert!(matches!(values.as_slice(),
                [Expr::Slot(n), Expr::Slot(z), Expr::Literal(Value::Number(-7))]
                if *n == PARAM_LIMIT + 2 && *z == PARAM_LIMIT + 1));
            let Action::Insert { values, .. } = &actions[1].action else {
                panic!()
            };
            assert!(matches!(values.as_slice(),
                [Expr::Slot(n), Expr::Literal(Value::Text(z)), Expr::Literal(Value::Null)]
                if *n == PARAM_LIMIT && z == "сев'ер"));
        }
        assert!(s.row_snapshot(&table).unwrap().scan().next().is_none());
    }
}

#[track_caller]
fn diagnostic(s: &Session, target: &str, code: &'static str) {
    let marked = format!(
        "create package body app.p as\r\nprocedure q(n in number) as z varchar2(16); begin\r\n  \
         if 0=1 then /* ёж */ insert into {target}; end if; end; end;"
    );
    let (before, _) = marked.split_once('@').unwrap();
    let sql = marked.replace('@', "");
    let expected = PackageError {
        part: PackagePart::Body,
        error: Error(code),
        line: 3,
        column: before.lines().last().unwrap().chars().count() + 1,
    };
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(s), Context::Recovery(&lookup)] {
        assert_eq!(bind(context, &sql).unwrap_err(), expected, "{sql}");
    }
}

#[test]
fn insert_checks_unreachable_targets_and_value_offsets_in_both_contexts() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    diagnostic(&s, "@app.missing values (1)", "NO_TABLE");
    diagnostic(&s, "app.t @values (n,z)", "COLUMN_COUNT");
    diagnostic(&s, "app.t @values (n,z,n,n)", "COLUMN_COUNT");
    diagnostic(&s, "app.t values (@z,n,n)", "TYPE_MISMATCH");
    diagnostic(&s, "app.t values (n,@1,n)", "TYPE_MISMATCH");
    diagnostic(&s, "app.t values (n,'юг',@v_zon)", "UNKNOWN_NAME");
    for ty in ["date", "number(8,2)"] {
        s.execute_ddl(&format!("create table app.exact(id number, extra {ty})"))
            .unwrap();
        diagnostic(&s, "@app.exact values (n,null)", "UNSUPPORTED_COLUMN_TYPE");
        s.execute_ddl("drop table app.exact").unwrap();
    }
}

#[test]
fn insert_cannot_target_other_schema_even_with_select_and_insert() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("other").unwrap();
    let mut other = db.open_session_as("other").unwrap();
    other
        .execute_ddl("create table other.t(id number)")
        .unwrap();
    let table = other.table("other.t").unwrap();
    let mut s = db.open_session().unwrap();
    other.grant(&table, s.user(), &[Select, Insert]).unwrap();
    s.set_current_schema("other").unwrap();
    assert!(s.has_privilege(&table, Insert).unwrap());
    assert!(s.has_privilege(&table, Select).unwrap());
    diagnostic(&s, "@other.t values (n)", "NO_TABLE");
}

#[test]
fn insert_preserves_identifier_uses_and_public_refusals() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    let spec = s.compile_package_specification(SPEC).unwrap();
    for body in [
        "insert number; begin insert /* into */ := n;",
        "procedure insert is begin dbms_output.put_line('x'); end; begin insert();",
    ] {
        let sql =
            format!("create package body app.p as procedure q(n in number) as {body} end; end;");
        s.parse_package_ddl(&sql).unwrap();
        s.compile_package_body(&sql, &spec).unwrap();
        bind(Context::Session(&s), &sql).unwrap();
    }
    let stmt = "begin insert into app.t values (1,'юг',2); end;";
    assert!(s.prepare_output(stmt).is_err());
    assert!(s.prepare_extended_output(stmt).is_err());
    let sql = format!("create package body app.p as procedure q(n in number) as {stmt} end;");
    assert_eq!(
        s.compile_package_body(&sql, &spec).unwrap_err().error,
        Error("UNKNOWN_NAME")
    );
    assert_eq!(s.parse_package_ddl(&sql), Err(SYNTAX));
    let lookup = |name| s.lookup_table(name, Select);
    assert_eq!(
        Context::Recovery(&lookup).parse_package_create(&sql, "APP"),
        Err(SYNTAX)
    );
}

#[test]
fn insert_is_forbidden_in_functions_even_through_a_chain_of_helpers() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    let sql = "create package body app.p as procedure q(n in number) as
        procedure add_row is begin
          if 0=1 then insert into app.t values (1,'юг',2); end if;
        end;
        procedure forward_row is begin begin add_row(); end; end;
        procedure noop is begin dbms_output.put_line('ok'); end;
        function f return number is begin noop(); return 1; end;
        begin forward_row(); end; end;";
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(&s), Context::Recovery(&lookup)] {
        let body = bind(context, sql).unwrap();
        let helpers = &body.routines[0];
        assert!(helpers[0].code.has_insert && helpers[1].code.has_insert);
        assert!(body.code[0].has_insert);
        let read_only = bind(
            context,
            &sql.replace("begin forward_row();", "begin noop();"),
        )
        .unwrap();
        assert!(!read_only.code[0].has_insert);
        assert!(!helpers[2].code.has_insert && !helpers[3].code.has_insert);
        assert_eq!(body.dependencies().len(), 1);
        for action in [
            "insert into app.t values (1,null,2)",
            "add_row()",
            "forward_row()",
        ] {
            let invalid = sql.replace("noop()", action);
            assert_eq!(
                bind(context, &invalid).unwrap_err().error,
                SYNTAX,
                "{action}"
            );
        }
    }
}
