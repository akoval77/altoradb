use super::*;
use crate::Privilege::{Metadata, Select};
use expression::Instruction;

const SPEC: &str = "create package p as procedure q; end;";
const STOCK: &str =
    "create table app.stock(id number primary key, zone varchar2(16) not null, qty number)";

fn session() -> Session {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(STOCK).unwrap();
    s
}

fn source(declarations: &str, actions: &str) -> String {
    format!(
        "create package body p as\r\nprocedure q as\r\n  {declarations}\r\nbegin\r\n  /* ёж */ {actions}\r\nend; end;"
    )
}

fn bind(
    context: Context<'_>,
    spec: &PackageSpecification,
    sql: &str,
) -> Result<PackageBody, PackageError> {
    context.compile_package_body_in(sql, spec.schema(), spec)
}

fn compile(s: &Session, declarations: &str, actions: &str) -> Result<PackageBody, PackageError> {
    let spec = s.compile_package_specification(SPEC).unwrap();
    bind(Context::Session(s), &spec, &source(declarations, actions))
}

#[track_caller]
fn diagnostic(s: &Session, declarations: &str, actions: &str, code: &'static str) {
    let spec = s.compile_package_specification(SPEC).unwrap();
    let marked = source(declarations, actions);
    let (before, _) = marked.split_once('@').unwrap();
    let sql = marked.replace('@', "");
    let expected = PackageError {
        part: PackagePart::Body,
        error: Error(code),
        line: before.lines().count(),
        column: before.lines().last().unwrap().chars().count() + 1,
    };
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(s), Context::Recovery(&lookup)] {
        assert_eq!(bind(context, &spec, &sql).unwrap_err(), expected, "{sql}");
    }
}

#[test]
fn rowtype_binds_in_definition_order_and_passes_fields_as_scalar_arguments() {
    let s = session();
    let sql = source(
        "r app.stock%rowtype; n app.stock.id%type := r.id;
         procedure copy_value(x in number, y out number) is
           r app.stock%rowtype;
         begin r.qty := x; y := r.qty; end;",
        "r.id := null; r.zone := null; r.qty := r.id + 1;
         copy_value(r.qty, y => R.ID);
         select qty into r.qty from app.stock where id = n;",
    );
    let spec = s.compile_package_specification(SPEC).unwrap();
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(&s), Context::Recovery(&lookup)] {
        let body = bind(context, &spec, &sql).unwrap();
        let code = &body.code[0];
        assert_eq!(body.dependencies().len(), 1);
        assert_eq!(
            body.dependencies()[0].version,
            s.table("app.stock").unwrap().version
        );
        let fields = [Number, ColumnType::Varchar2(16), Number];
        assert_eq!(code.local_types[..3], fields);
        assert_eq!(code.local_types.len(), 4);
        assert_eq!(body.routines[0][0].code.local_types[2..], fields);
        assert_eq!(code.initializers.len(), 1);
        for (i, step) in code.actions[..3].iter().enumerate() {
            assert!(
                matches!(step.action, Action::Assign { target, .. } if target == PARAM_LIMIT + i)
            );
        }
        let Action::Call { inputs, call } = &code.actions[3].action else {
            panic!()
        };
        assert!(matches!(inputs.as_slice(), [Instruction::Load(i)] if *i == PARAM_LIMIT + 2));
        assert_eq!(call.outputs, [(1, PARAM_LIMIT, Number)]);
        let Action::Select(query) = &code.actions[4].action else {
            panic!()
        };
        assert_eq!(query.targets[0].0, PARAM_LIMIT + 2);
        assert_eq!(query.inputs, [PARAM_LIMIT + 3]);
    }
    s.compile_package_body(&sql, &spec).unwrap();
    s.parse_package_ddl(&sql).unwrap();
}

#[test]
fn rowtype_uses_owner_select_and_tracks_even_unreachable_declarations() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    db.create_principal("ada").unwrap();
    let mut owner = db.open_session().unwrap();
    let s = db.open_session_as("ada").unwrap();
    owner.execute_ddl(STOCK).unwrap();
    let table = owner.table("app.stock").unwrap();
    owner.grant(&table, "ada", &[Metadata]).unwrap();
    let actions = "if 0=1 then declare r @app.stock%rowtype; begin r.id := 1; end; end if;";
    diagnostic(&s, "", actions, "NO_TABLE");
    owner.revoke(&table, "ada", &[Metadata]).unwrap();
    owner.grant(&table, "ada", &[Select]).unwrap();
    let sql = source("", &actions.replace('@', ""));
    let spec = s.compile_package_specification(SPEC).unwrap();
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(&s), Context::Recovery(&lookup)] {
        let body = bind(context, &spec, &sql).unwrap();
        assert_eq!(
            body.dependencies(),
            [PackageDependency {
                schema: "APP".into(),
                name: "STOCK".into(),
                version: table.version,
            }]
        );
    }
    for ty in ["date", "number(8,2)"] {
        owner
            .execute_ddl(&format!("create table app.t(id number, x {ty})"))
            .unwrap();
        diagnostic(
            &owner,
            "",
            &actions.replace("app.stock", "app.t"),
            "UNSUPPORTED_COLUMN_TYPE",
        );
        owner.execute_ddl("drop table app.t").unwrap();
    }
}

#[test]
fn rowtype_resolves_the_nearest_name_and_restores_outer_slots() {
    let s = session();
    let body = compile(
        &s,
        "r app.stock%rowtype; x number;",
        "declare r number := r.qty; x app.stock%rowtype; begin
           x.qty := r; r := x.qty;
         end;
         x := r.qty;",
    )
    .unwrap();
    let code = &body.code[0];
    let Action::Block(block) = &code.actions[0].action else {
        panic!()
    };
    let check = |step: &Step, lhs, rhs| {
        let Action::Assign {
            target,
            expr: Expr::Local(load),
        } = &step.action
        else {
            panic!()
        };
        assert_eq!(*target, PARAM_LIMIT + lhs);
        assert!(matches!(load.as_slice(), [Instruction::Load(i)] if *i == PARAM_LIMIT + rhs));
    };
    check(&block.initializers[0], 4usize, 2usize);
    check(&block.actions[0], 7, 4);
    check(&block.actions[1], 4, 7);
    check(&code.actions[1], 3, 2);
    diagnostic(
        &s,
        "x number;",
        "declare x app.stock%rowtype; begin x.qty := @x; end;",
        "UNKNOWN_NAME",
    );
    diagnostic(&s, "x number;", "declare x app.stock%rowtype; begin select qty into x.qty from app.stock where id = @x; end;", "UNKNOWN_NAME");
    diagnostic(
        &s,
        "",
        "declare r app.stock%rowtype; begin r.qty := 1; end; @r.qty := 2;",
        "UNKNOWN_NAME",
    );
    compile(
        &s,
        "r app.stock%rowtype;",
        "for c in (select qty from app.stock) loop
       declare c app.stock%rowtype; begin c.qty := r.qty; end; r.qty := c.qty; end loop;",
    )
    .unwrap();
    diagnostic(
        &s,
        "r app.stock%rowtype;",
        "for c in (select qty from app.stock) loop
       declare c app.stock%rowtype; begin c.qty := 1; end; @c.qty := r.qty; end loop;",
        "WRITE_TO_INDEX",
    );
}

#[test]
fn rowtype_checks_duplicates_fields_whole_records_and_sql_visibility() {
    let s = session();
    for declarations in [
        "r app.stock%rowtype; @R number;",
        "r number; @R app.stock%rowtype;",
        "r app.stock%rowtype; @R app.stock%rowtype;",
        "r app.stock%rowtype; procedure @R is begin return; end;",
    ] {
        diagnostic(&s, declarations, "r := 1;", "DUPLICATE_NAME");
    }
    let declarations = "r app.stock%rowtype; n number;
        procedure h(x in number, y out number) is begin y := x; end;";
    for stmt in [
        "n := r.@absent;",
        "r.@absent := n;",
        "n := @r;",
        "@r := n;",
        "h(@r, n);",
        "h(n, @r);",
        "select id into n from app.stock where id = @qty;",
        "declare h app.stock%rowtype; begin @h(r.id,n); end;",
    ] {
        diagnostic(&s, declarations, stmt, "UNKNOWN_NAME");
    }
    diagnostic(&s, declarations, "n := @r.zone;", "TYPE_MISMATCH");
}

#[test]
fn rowtype_does_not_cross_routine_boundaries() {
    let s = session();
    diagnostic(
        &s,
        "r app.stock%rowtype; procedure h is begin @r.id := 1; end;",
        "h();",
        "UNKNOWN_NAME",
    );
    diagnostic(
        &s,
        "procedure h is r app.stock%rowtype; begin r.id := 1; end;",
        "@r.id := 1;",
        "UNKNOWN_NAME",
    );
    let spec = s
        .compile_package_specification("create package p as procedure q; procedure h; end;")
        .unwrap();
    let sql = "create package body p as
        procedure q as r app.stock%rowtype; begin r.id := 1; end;
        procedure h as begin r.id := 2; end; end;";
    assert_eq!(
        bind(Context::Session(&s), &spec, sql).unwrap_err().error,
        Error("UNKNOWN_NAME")
    );
    bind(
        Context::Session(&s),
        &spec,
        &sql.replace("h as begin", "h as r app.stock%rowtype; begin"),
    )
    .unwrap();
}

#[test]
fn rowtype_counts_each_field_but_no_slot_for_the_record_name() {
    let mut s = session();
    let columns: Vec<_> = (1..=32).map(|i| format!("f{i} number")).collect();
    s.execute_ddl(&format!("create table app.wide({})", columns.join(",")))
        .unwrap();
    let declarations = "a app.wide%rowtype; b app.wide%rowtype;";
    let actions = "a.f1 := b.f32;";
    let body = compile(&s, declarations, actions).unwrap();
    assert_eq!(body.code[0].local_types, [Number; 64]);
    diagnostic(
        &s,
        &format!("{declarations} @extra number;"),
        actions,
        "LOCAL_LIMIT",
    );
    diagnostic(
        &s,
        "n number; a app.wide%rowtype; b @app.wide%rowtype;",
        actions,
        "LOCAL_LIMIT",
    );
}

#[test]
fn whole_record_targets_check_projection_and_forbid_mixed_lists() {
    let s = session();
    let declarations = "r app.stock%rowtype; n number;";
    for (stmt, code) in [
        ("select id, zone @into r from app.stock;", "COLUMN_COUNT"),
        (
            "select id, qty, zone into @r from app.stock;",
            "TYPE_MISMATCH",
        ),
        ("select * into @r, n from app.stock;", "TYPE_MISMATCH"),
        ("select * into n, @r from app.stock;", "TYPE_MISMATCH"),
        ("select * into @r, r.id from app.stock;", "TYPE_MISMATCH"),
        (
            "for c in (select id from app.stock) loop select id into @c from app.stock; end loop;",
            "UNKNOWN_NAME",
        ),
    ] {
        diagnostic(&s, declarations, stmt, code);
    }
    let spec = s.compile_package_specification(SPEC).unwrap();
    let sql = source(declarations, "select * into r from app.stock where id = n;");
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(&s), Context::Recovery(&lookup)] {
        let body = bind(context, &spec, &sql).unwrap();
        let Action::Select(query) = &body.code[0].actions[0].action else {
            panic!()
        };
        let offset = sql.find("r from").unwrap();
        assert_eq!(query.targets, [0, 1, 2].map(|i| (PARAM_LIMIT + i, offset)));
    }
}
