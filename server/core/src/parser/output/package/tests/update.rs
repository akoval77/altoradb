use super::*;
use crate::Privilege::{Select, Update};

const SPEC: &str = "create package app.p as procedure q(k in number, n out number); end;";
pub(super) const TABLE: &str =
    "create table app.t(held number, id number primary key, zone varchar2(16))";
const PAIR: &str = "update app.t set held = v where id = k and held = prev; n := sql%rowcount;";

pub(super) fn bind(context: Context<'_>, sql: &str) -> Result<PackageBody, PackageError> {
    let spec = context.compile_package_specification_in(SPEC, "OTHER")?;
    context.compile_package_body_in(sql, "OTHER", &spec)
}

#[test]
fn update_binds_nearest_slots_and_column_positions_even_in_unreachable_blocks() {
    for database in [Database::new(), Database::new_typed()] {
        let db = Instance::new(database.unwrap()).unwrap();
        db.create_principal("other").unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        let table = s.table("app.t").unwrap();
        s.set_current_schema("other").unwrap();
        let sql = "create package body app.p as procedure q(k in number, n out number) as
            v varchar2(2); prev number; z varchar2(8);
            begin if 0=1 then
              declare v number; n number; begin
                update ApP.T set held = v where id = k and zone = z and held = prev;
                /* ёж */ n := SQL%ROWCOUNT;
              end;
            end if; end; end;";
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
            assert!(body.code[0].has_update && !body.code[0].has_insert);
            let Action::If { yes, .. } = &body.code[0].actions[0].action else {
                panic!()
            };
            let Action::Block(block) = &yes[0].action else {
                panic!()
            };
            assert!(block.has_update);
            let step = &block.actions[0];
            let Action::Change {
                table: target,
                assignment,
                predicates,
                count_slot,
                count_offset,
            } = &step.action
            else {
                panic!()
            };
            assert!(std::sync::Arc::ptr_eq(target, &table));
            assert_eq!(*assignment, Some((0, PARAM_LIMIT + 5)));
            assert_eq!(
                predicates,
                &[(1, PARAM_LIMIT), (2, PARAM_LIMIT + 4), (0, PARAM_LIMIT + 3)]
            );
            assert_eq!(*count_slot, PARAM_LIMIT + 6);
            assert_eq!(step.offset, sql.find("update").unwrap());
            assert_eq!(*count_offset, sql.find("n := SQL").unwrap());
        }
    }
}

#[track_caller]
pub(super) fn diagnostic(s: &Session, stmt: &str, code: &'static str) {
    let marked = format!(
        "create package body app.p as\r\nprocedure q(k in number, n out number) as
         v number; prev number; z varchar2(8); begin\r\n  \
         if 0=1 then /* ёж */ {stmt} end if; end; end;"
    );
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
        assert_eq!(bind(context, &sql).unwrap_err(), expected, "{sql}");
    }
}

#[test]
fn update_requires_numeric_key_guarded_nonkey_number_and_writable_numeric_count() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    for (name, columns, code) in [
        ("stock", "id number, held number", "NO_PRIMARY_KEY"),
        (
            "dates",
            "id number primary key, held number, dt date",
            "UNSUPPORTED_COLUMN_TYPE",
        ),
        (
            "exact",
            "id number primary key, held number, qty number(5,1)",
            "UNSUPPORTED_COLUMN_TYPE",
        ),
    ] {
        s.execute_ddl(&format!("create table app.{name}({columns})"))
            .unwrap();
        diagnostic(&s, &PAIR.replace("app.t", &format!("@app.{name}")), code);
    }
    s.execute_ddl("create table app.labels(id varchar2(4) primary key, held number)")
        .unwrap();
    diagnostic(
        &s,
        &PAIR
            .replace("app.t", "app.labels")
            .replace("id = k", "@id = z"),
        "TYPE_MISMATCH",
    );
    for (from, to, code) in [
        ("app.t", "@app.missing", "NO_TABLE"),
        ("set held", "set @id", "SYNTAX"),
        ("set held", "set @zone", "TYPE_MISMATCH"),
        ("set held", "set @missing", "UNKNOWN_NAME"),
        ("= v ", "= @z ", "TYPE_MISMATCH"),
        ("= v ", "= @bad ", "UNKNOWN_NAME"),
        ("id = k", "@held = k", "SYNTAX"),
        ("id = k", "id = @z", "TYPE_MISMATCH"),
        ("and held", "and @ID", "DUPLICATE_COLUMN"),
        ("and held", "and @missing", "UNKNOWN_NAME"),
        ("= prev", "= /* юг */ @v_oldd", "UNKNOWN_NAME"),
        ("= prev", "= prev and zone = @v", "TYPE_MISMATCH"),
        ("= prev", "= prev and @HELD = v", "DUPLICATE_COLUMN"),
        ("n :=", "@z :=", "TYPE_MISMATCH"),
        ("n :=", "@bad :=", "UNKNOWN_NAME"),
        ("n :=", "@k :=", "WRITE_TO_IN"),
    ] {
        diagnostic(&s, &PAIR.replace(from, to), code);
    }
    diagnostic(
        &s,
        &PAIR
            .replace("set held", "set @held")
            .replace("held = prev", "zone = z"),
        "SYNTAX",
    );
    diagnostic(
        &s,
        &format!(
            "for i in 1..2 loop {} end loop;",
            PAIR.replace("n :=", "@i :=")
        ),
        "WRITE_TO_INDEX",
    );
}

#[test]
fn update_refuses_other_schema_even_with_both_privileges() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("other").unwrap();
    let mut other = db.open_session_as("other").unwrap();
    other
        .execute_ddl(&TABLE.replace("app.t", "other.t"))
        .unwrap();
    let table = other.table("other.t").unwrap();
    let mut s = db.open_session().unwrap();
    other.grant(&table, s.user(), &[Select, Update]).unwrap();
    s.set_current_schema("other").unwrap();
    assert!(s.has_privilege(&table, Update).unwrap());
    assert!(s.has_privilege(&table, Select).unwrap());
    diagnostic(&s, &PAIR.replace("app.t", "@other.t"), "NO_TABLE");
}

#[test]
fn update_propagates_through_called_helpers_and_cannot_escape_from_a_function() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    let locals = "k number; v number; prev number; n number;";
    let sql = format!(
        "create package body app.p as procedure q(k in number, n out number) as
         procedure change_row is {locals} begin if 0=1 then {PAIR} end if; end;
         procedure forward_row is begin begin change_row(); end; end;
         function read_only return number is {locals} begin n := 0; return n; end;
         begin forward_row(); end; end;"
    );
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(&s), Context::Recovery(&lookup)] {
        let body = bind(context, &sql).unwrap();
        let helpers = &body.routines[0];
        assert!(helpers[0].code.has_update && helpers[1].code.has_update);
        assert!(!helpers[2].code.has_update);
        assert!(body.code[0].has_update && !body.code[0].has_insert);
        let unused = bind(
            context,
            &sql.replace("begin forward_row();", "begin n := read_only();"),
        )
        .unwrap();
        assert!(!unused.code[0].has_update);
        assert_eq!(unused.dependencies().len(), 1);
        for action in [PAIR, "change_row();", "forward_row();"] {
            let invalid = sql.replace("n := 0;", action);
            assert_eq!(
                bind(context, &invalid).unwrap_err().error,
                SYNTAX,
                "{action}"
            );
        }
    }
}

#[test]
fn update_counts_the_result_as_a_second_action() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    let stmt = format!(
        "{}{}",
        "n := 0;".repeat(1022),
        PAIR.replace("n :=", "@n :=")
    );
    // IF занимает первое место, UPDATE — последнее.
    diagnostic(&s, &stmt, "ACTION_LIMIT");
}
