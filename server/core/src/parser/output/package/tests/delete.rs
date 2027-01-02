use super::update::{bind, diagnostic, TABLE};
use super::*;
use crate::Privilege::{Delete, Select};

const PAIR: &str = "delete from app.t where id = k and held = prev; n := sql%rowcount;";

#[test]
fn delete_binds_key_predicates_and_count_in_an_unreachable_branch() {
    for database in [Database::new(), Database::new_typed()] {
        let db = Instance::new(database.unwrap()).unwrap();
        db.create_principal("other").unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        let table = s.table("app.t").unwrap();
        s.set_current_schema("other").unwrap();
        let sql = "create package body app.p as procedure q(k in number, n out number) as
            prev number; z number; begin if 0=1 then
              declare z varchar2(8); n number; begin
                delete from ApP.T where id = k and zone = z and held = prev;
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
            let code = &body.code[0];
            assert!(code.has_delete && !code.has_update && !code.has_insert);
            let Action::If { yes, .. } = &code.actions[0].action else {
                panic!()
            };
            let Action::Block(block) = &yes[0].action else {
                panic!()
            };
            assert!(block.has_delete);
            let step = &block.actions[0];
            let Action::Change {
                table: target,
                assignment: None,
                predicates,
                count_slot,
                count_offset,
            } = &step.action
            else {
                panic!()
            };
            assert!(std::sync::Arc::ptr_eq(target, &table));
            assert_eq!(
                predicates,
                &[(1, PARAM_LIMIT), (2, PARAM_LIMIT + 4), (0, PARAM_LIMIT + 2)]
            );
            assert_eq!(*count_slot, PARAM_LIMIT + 5);
            assert_eq!(step.offset, sql.find("delete").unwrap());
            assert_eq!(*count_offset, sql.find("n := SQL").unwrap());
        }
    }
}

#[test]
fn delete_checks_numeric_key_distinct_columns_scalar_inputs_and_writable_number() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    s.execute_ddl("create table app.no_key(id number, held number)")
        .unwrap();
    s.execute_ddl("create table app.labels(id varchar2(4) primary key, held number)")
        .unwrap();
    s.execute_ddl("create table app.dates(id number primary key, held number, dt date)")
        .unwrap();
    diagnostic(
        &s,
        &PAIR
            .replace("app.t", "app.labels")
            .replace("id = k", "@id = z"),
        "TYPE_MISMATCH",
    );
    for (from, to, code) in [
        ("app.t", "@app.no_key", "NO_PRIMARY_KEY"),
        ("app.t", "@app.dates", "UNSUPPORTED_COLUMN_TYPE"),
        ("app.t", "@app.missing", "NO_TABLE"),
        ("id = k", "@held = k", "SYNTAX"),
        ("id = k", "id = @z", "TYPE_MISMATCH"),
        ("held =", "@ID =", "DUPLICATE_COLUMN"),
        ("held =", "@bad =", "UNKNOWN_NAME"),
        ("= prev", "= prev and @HELD = v", "DUPLICATE_COLUMN"),
        ("= prev", "= @bad", "UNKNOWN_NAME"),
        ("= prev", "= prev and zone = @v", "TYPE_MISMATCH"),
        ("n :=", "@z :=", "TYPE_MISMATCH"),
        ("n :=", "@k :=", "WRITE_TO_IN"),
    ] {
        diagnostic(&s, &PAIR.replace(from, to), code);
    }
    diagnostic(
        &s,
        &format!(
            "for i in 1..2 loop {} end loop;",
            PAIR.replace("n :=", "@i :=")
        ),
        "WRITE_TO_INDEX",
    );
    diagnostic(
        &s,
        &format!(
            "{}{}",
            "n := 0;".repeat(1022),
            PAIR.replace("n :=", "@n :=")
        ),
        "ACTION_LIMIT",
    );
}

#[test]
fn delete_refuses_a_target_outside_the_package_schema_even_with_select_and_delete() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("other").unwrap();
    let mut other = db.open_session_as("other").unwrap();
    other
        .execute_ddl(&TABLE.replace("app.t", "other.t"))
        .unwrap();
    let table = other.table("other.t").unwrap();
    let mut s = db.open_session().unwrap();
    other.grant(&table, s.user(), &[Select, Delete]).unwrap();
    s.set_current_schema("other").unwrap();
    for privilege in [Select, Delete] {
        assert!(s.has_privilege(&table, privilege).unwrap());
    }
    diagnostic(&s, &PAIR.replace("app.t", "@other.t"), "NO_TABLE");
}

#[test]
fn delete_propagates_through_local_procedures_and_is_forbidden_from_functions() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(TABLE).unwrap();
    let locals = "k number; prev number; n number;";
    let sql = format!(
        "create package body app.p as procedure q(k in number, n out number) as
         procedure remove_row is {locals} begin if 0=1 then {PAIR} end if; end;
         procedure forward_row is begin begin remove_row(); end; end;
         function read_only return number is {locals} begin n := 0; return n; end;
         begin forward_row(); end; end;"
    );
    let lookup = |name| s.lookup_table(name, Select);
    for context in [Context::Session(&s), Context::Recovery(&lookup)] {
        let body = bind(context, &sql).unwrap();
        let helpers = &body.routines[0];
        assert!(helpers[0].code.has_delete && helpers[1].code.has_delete);
        assert!(!helpers[2].code.has_delete);
        assert!(body.code[0].has_delete);
        let unused = bind(
            context,
            &sql.replace("begin forward_row();", "begin n := read_only();"),
        )
        .unwrap();
        assert!(!unused.code[0].has_delete);
        assert_eq!(unused.dependencies().len(), 1);
        for action in [PAIR, "remove_row();", "forward_row();"] {
            let invalid = sql.replace("n := 0;", action);
            assert_eq!(
                bind(context, &invalid).unwrap_err().error,
                SYNTAX,
                "{action}"
            );
        }
    }
}
