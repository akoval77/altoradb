use super::*;
use crate::Privilege::{Metadata, Select};

const SPEC: &str = "create package p as procedure q; end;";

#[test]
fn declarations_share_dependencies_with_queries_in_first_use_order() {
    for database in [Database::new(), Database::new_typed()] {
        let db = Instance::new(database.unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl("create table app.stock(id number primary key, zone varchar2(16))")
            .unwrap();
        s.execute_ddl("create table app.pick_list(zone varchar2(8) not null)")
            .unwrap();
        s.execute_ddl("create table app.user_source(type number)")
            .unwrap();
        let sql = "create package body p as procedure q as
            z aPp.Pick_List.ZoNe%type;
            procedure unused is n app.stock.id%type;
            begin
              if 0 = 1 then
                declare k app.user_source.type%type; begin k := n; end;
              end if;
            end;
            begin
              select zone into z from app.stock;
              for r in (select zone from app.stock) loop z := r.zone; end loop;
            end; end;";
        let spec = s.compile_package_specification(SPEC).unwrap();
        let expected = ["PICK_LIST", "STOCK", "USER_SOURCE"].map(|name| PackageDependency {
            schema: "APP".into(),
            name: name.into(),
            version: s.table(&format!("app.{name}")).unwrap().version,
        });
        let lookup = |name: crate::parser::ddl::TableName| {
            assert!(name.has_schema());
            s.lookup_table(name, Select)
        };
        for context in [Context::Session(&s), Context::Recovery(&lookup)] {
            let body = context
                .compile_package_body_in(sql, spec.schema(), &spec)
                .unwrap();
            assert_eq!(body.dependencies(), expected);
            assert_eq!(body.code[0].local_types, [ColumnType::Varchar2(8)]);
            assert!(body.code[0].initializers.is_empty());
            assert_eq!(body.routines[0][0].code.local_types, [Number]);
        }
        s.execute_package_ddl(SPEC).unwrap();
        let package = s.execute_package_ddl(sql).unwrap();
        let body = package.body.as_ref().unwrap();
        assert_eq!(body.status, crate::PackageStatus::Valid, "{body:?}");
        assert_eq!(&*body.dependencies, &expected);
    }
}

fn declaration(reference: &str) -> String {
    format!(
        "create package body p as procedure q as\r\n  procedure unused is begin\r\n  \
        if 0=1 then declare x /* ёж */ {reference}%TYPE; begin x := null; end; end if;\r\n  \
        end; begin dbms_output.put_line('ok'); end; end;"
    )
}

#[track_caller]
fn diagnostic(s: &Session, reference: &str, code: &'static str) {
    let spec = s.compile_package_specification(SPEC).unwrap();
    let marked = declaration(reference);
    let (before, _) = marked.split_once('@').unwrap();
    let sql = marked.replace('@', "");
    let expected = PackageError {
        part: PackagePart::Body,
        error: Error(code),
        line: before.lines().count(),
        column: before.lines().last().unwrap().chars().count() + 1,
    };
    assert_eq!(s.compile_package_body(&sql, &spec).unwrap_err(), expected);
    let lookup = |name| s.lookup_table(name, Select);
    let recovery = Context::Recovery(&lookup);
    assert_eq!(
        recovery
            .compile_package_body_in(&sql, spec.schema(), &spec)
            .unwrap_err(),
        expected
    );
}

#[test]
fn select_precedes_column_checks_even_in_skipped_helper_blocks() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("ada").unwrap();
    let mut owner = db.open_session().unwrap();
    let s = db.open_session_as("ada").unwrap();
    owner
        .execute_ddl("create table app.stock(id number primary key)")
        .unwrap();
    let table = owner.table("app.stock").unwrap();
    owner.grant(&table, "ada", &[Metadata]).unwrap();
    s.table("app.stock").unwrap();
    for name in ["@app.absent.id", "@app.stock.id", "@app.stock.missing"] {
        diagnostic(&s, name, "NO_TABLE");
    }
    owner.revoke(&table, "ada", &[Metadata]).unwrap();
    owner.grant(&table, "ada", &[Select]).unwrap();
    assert_eq!(s.table("app.stock").unwrap_err().code(), "NO_TABLE");
    diagnostic(&s, "app.stock. /* юг */ @missing", "UNKNOWN_NAME");
    let spec = s.compile_package_specification(SPEC).unwrap();
    let body = s
        .compile_package_body(&declaration("app.stock.id"), &spec)
        .unwrap();
    assert_eq!(body.dependencies()[0].version, table.version);
}

#[test]
fn exact_columns_exclude_the_entire_table() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    for ty in ["date", "number(8,2)"] {
        s.execute_ddl(&format!("create table app.t(n number, extra {ty})"))
            .unwrap();
        for name in ["@app.t.n", "@app.t.extra"] {
            diagnostic(&s, name, "UNSUPPORTED_COLUMN_TYPE");
        }
        diagnostic(&s, "app.t.@missing", "UNKNOWN_NAME");
        s.execute_ddl("drop table app.t").unwrap();
    }
}
