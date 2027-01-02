//! Публичный результат располагается перед входом, но не является
//! фиктивным формальным параметром. Все вызовы через публичное API ядра.
#[path = "common/warehouse_sql.rs"]
mod warehouse_sql;

use altora_core::{
    BindDirection, Checkpoint, ColumnType, Database, Error, Execution, Instance,
    OutputBind::{self, In, InOut, Out},
    OutputPlan, PackageDependency,
    PackageInvalidation::{SelectRevoked, TableDropped},
    PackageMember::{Function, Procedure},
    PackageStatus::{Invalid, Valid},
    Privilege::{Metadata, Select},
    Session, StatementKind,
    Value::{self, Null, Number, Text},
};
use std::cell::Cell;
use warehouse_sql::{BODY, CALL, CHANGE, DUPLICATE, LARGE, READ, SEED, SPEC, STOCK};

const COMPILE: &str = "alter package altora.warehouse compile body";
const NAME: &str = "altora.warehouse";

fn each(test: impl Fn(Database)) {
    for db in [Database::new(), Database::new_typed()] {
        test(db.unwrap());
    }
}

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert_eq!(result.err().map(|e| e.code()), Some(code));
}

#[track_caller]
fn valid(s: &mut Session, ddl: &str) {
    let report = s.execute_package_ddl_status(ddl).unwrap();
    assert_eq!(report.status, Valid, "{:?}", report.diagnostic);
}

fn seed(a: &mut Session) {
    a.execute_ddl(STOCK).unwrap();
    for sql in SEED {
        a.execute_insert(sql, &[]).unwrap();
    }
}

fn warehouse(db: Database) -> (Session, Session) {
    let db = Instance::new(db).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    seed(&mut a);
    a.enable_package_functions();
    b.enable_package_functions();
    valid(&mut a, SPEC);
    valid(&mut a, BODY);
    (a, b)
}

fn input(id: i64) -> [OutputBind; 2] {
    [Out(8), In(Number(id))]
}

#[track_caller]
fn quantity(s: &mut Session, p: &OutputPlan, id: i64, expected: Value) {
    assert_eq!(
        s.execute_output(p, &input(id)).unwrap(),
        [expected],
        "id={id}"
    );
}

#[test]
fn function_requires_session_opt_in_and_keeps_procedure_abi_and_member_order() {
    each(|db| {
        let db = Instance::new(db).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        seed(&mut a);
        a.enable_package_dictionary();
        rejected(a.execute_package_ddl(SPEC), "PACKAGE_FUNCTION_DISABLED");
        rejected(a.package_info(NAME), "NO_PACKAGE");
        a.enable_package_functions();
        let interface = a.compile_package_specification(SPEC).unwrap();
        assert_eq!(interface.members(), [Function(0), Procedure(0)]);
        assert_eq!(interface.procedures().len(), 1);
        assert_eq!(interface.procedures()[0].name, "READ_QTY");
        assert_eq!(interface.functions().len(), 1);
        let f = &interface.functions()[0];
        assert_eq!(f.name, "FREE_QTY");
        assert_eq!(f.returns, ColumnType::Number);
        assert_eq!(f.params.len(), 1);
        assert_eq!(f.params[0].name, "P_ID");
        assert_eq!(f.params[0].direction, BindDirection::In);
        valid(&mut a, SPEC);
        rejected(b.execute_package_ddl(BODY), "PACKAGE_FUNCTION_DISABLED");
        valid(&mut a, BODY);
        assert!(b.prepare_output(CALL).is_err());
        b.enable_package_functions();

        // Прежняя процедура и новая функция определены в обратном порядке в теле.
        let proc = b.prepare_output(READ).unwrap();
        assert_eq!(
            b.execute_output(&proc, &[In(Number(1)), Out(8)]).unwrap(),
            [Number(7)]
        );
        let (stmt, kind) = a.prepare_with_output(CALL).unwrap();
        assert_eq!(kind, StatementKind::Output);
        assert_eq!(a.describe(stmt).unwrap().params, ["P1", "P2"]);
        assert!(a.describe(stmt).unwrap().columns.is_empty());
        let params = a.output_params(stmt).unwrap().unwrap();
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].direction, BindDirection::Out);
        assert_eq!(params[1].direction, BindDirection::In);
        assert!(params.iter().all(|p| p.column_type == ColumnType::Number));
        assert_eq!(
            a.execute_output_prepared(stmt, &input(1)).unwrap(),
            [Number(5)]
        );
        rejected(b.execute_output_prepared(stmt, &input(1)), "NO_STATEMENT");
        rejected(a.execute_prepared(stmt, &[]), "NOT_SQL");
        assert!(a.release_stmt(stmt));
        rejected(a.execute_output_prepared(stmt, &input(1)), "NO_STATEMENT");
        let short = b
            .prepare_output("BEGIN :answer := Warehouse /*x*/ . Free_Qty(:id); END;")
            .unwrap();
        quantity(&mut b, &short, 1, Number(5));
    });
}

#[test]
fn public_function_accepts_only_a_single_result_slot_and_a_distinct_number_input() {
    each(|db| {
        let (mut s, _) = warehouse(db);
        for invalid in [
            "begin :n := warehouse.free_qty(:N); end;",
            "begin warehouse.free_qty(:n); end;",
            "begin :n := warehouse.read_qty(:id,:out); end;",
            "begin :n := warehouse.read_qty(:id); end;",
            "begin :n := warehouse.free_qty(1); end;",
            "begin :n := warehouse.free_qty(:id+1); end;",
            "begin :n := warehouse.free_qty(:id)+1; end;",
            "begin :n := warehouse.free_qty(p_id => :id); end;",
            "begin :n := warehouse.free_qty(); end;",
            "begin :n := warehouse.free_qty(:id,:id2); end;",
            "begin :n := warehouse.free_qty(:id); :x:=1; end;",
            "begin :x := 0; :n := warehouse.free_qty(:id); end;",
            "begin :n := warehouse.free_qty(:id); exception when no_data_found then :n:=0; end;",
            "declare x number; begin :n := warehouse.free_qty(:id); end;",
            "begin :n := warehouse.free_qty(:id); end; select 1 from dual",
        ] {
            assert!(s.prepare_output(invalid).is_err(), "{invalid}");
            assert!(s.prepare_extended_output(invalid).is_err(), "{invalid}");
        }
        assert!(s.prepare_statement(CALL).is_err());
        assert!(s
            .prepare_statement("select altora.warehouse.free_qty(1) from dual")
            .is_err());
        let p = s.prepare_output(CALL).unwrap();
        rejected(s.execute_output(&p, &[Out(8)]), "BIND_COUNT");
        rejected(
            s.execute_output(&p, &[In(Number(1)), Out(8)]),
            "BIND_DIRECTION",
        );
        rejected(
            s.execute_output(&p, &[InOut(Null, 8), In(Number(1))]),
            "BIND_DIRECTION",
        );
        rejected(
            s.execute_output(&p, &[Out(8), In(Text("1".into()))]),
            "TYPE_MISMATCH",
        );
        rejected(
            s.execute_output(&p, &[Out(3), In(Number(1))]),
            "OUT_CAPACITY",
        );
        quantity(&mut s, &p, 1, Number(5));
        let ordinary = s.prepare_output("begin :n := :x + 1; end;").unwrap();
        assert_eq!(s.execute_output(&ordinary, &input(4)).unwrap(), [Number(5)]);
    });
}

#[test]
fn free_quantity_distinguishes_null_zero_large_values_and_duplicate_rows() {
    each(|db| {
        let (mut s, _) = warehouse(db);
        s.execute_insert(LARGE, &[]).unwrap();
        for row in [
            "5,7,null,'юг'",
            "6,-1,0,'юг'",
            "7,8,-1,'юг'",
            "8,8,9,'юг'",
            "0,7,2,'юг'",
            "0,9,3,'юг'",
            "-1,7,2,'юг'",
            "-1,9,3,'юг'",
            "9,0,0,null",
        ] {
            s.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
                .unwrap();
        }
        let p = s.prepare_output(CALL).unwrap();
        assert_eq!(s.execute_output(&p, &[Out(8), In(Null)]).unwrap(), [Null]);
        for id in [i64::MIN, -1, 0, 3, 5, 6, 7, 8, 99] {
            quantity(&mut s, &p, id, Null);
        }
        for id in [2, 9] {
            quantity(&mut s, &p, id, Number(0));
        }
        rejected(
            s.execute_output(&p, &[Out(4), In(Number(4))]),
            "OUT_CAPACITY",
        );
        quantity(&mut s, &p, 4, Number(4_294_967_296));
        s.enable_transactions();
        s.execute_insert(DUPLICATE, &[]).unwrap();
        rejected(s.execute_output(&p, &input(1)), "TOO_MANY_ROWS");
        assert!(s.has_pending_writes().unwrap());
        s.rollback().unwrap();
        quantity(&mut s, &p, 1, Number(5));
        assert!(!s.has_pending_writes().unwrap());
    });
}

#[test]
fn same_function_plans_follow_transaction_visibility_without_reserving_stock() {
    each(|db| {
        let (mut a, mut b) = warehouse(db);
        a.enable_transactions();
        b.enable_transactions();
        let left = a.prepare_output(CALL).unwrap();
        let right = b.prepare_output(CALL).unwrap();
        let change = a.prepare_dml(CHANGE).unwrap();
        quantity(&mut a, &left, 1, Number(5));
        quantity(&mut b, &right, 1, Number(5));
        assert!(!a.has_pending_writes().unwrap());
        for commit in [false, true] {
            assert_eq!(a.execute_dml(&change, &[]).unwrap(), 1);
            quantity(&mut a, &left, 1, Number(2));
            quantity(&mut b, &right, 1, Number(5));
            assert!(a.has_pending_writes().unwrap());
            if commit {
                a.commit().unwrap();
            } else {
                a.rollback().unwrap();
            }
            let free = if commit { 2 } else { 5 };
            quantity(&mut a, &left, 1, Number(free));
            quantity(&mut b, &right, 1, Number(free));
            assert!(!a.has_pending_writes().unwrap());
            assert!(!b.has_pending_writes().unwrap());
        }
    });
}

#[test]
fn replacing_or_recompiling_either_part_invalidates_both_member_plans() {
    each(|db| {
        let (mut a, mut b) = warehouse(db);
        let old = a.prepare_output(CALL).unwrap();
        let bad = BODY.replace("select qty, held", "select qty, held_typo");
        let report = b.execute_package_ddl_status(&bad).unwrap();
        assert_eq!(report.status, Invalid);
        let d = report.diagnostic.unwrap();
        assert_eq!((d.error.code(), d.line, d.column), ("UNKNOWN_NAME", 11, 17));
        rejected(a.prepare_output(CALL), "INVALID_PACKAGE");
        rejected(a.prepare_output(READ), "INVALID_PACKAGE");
        rejected(a.execute_output(&old, &input(1)), "STALE_PACKAGE");
        valid(&mut b, BODY);
        for ddl in [
            BODY,
            COMPILE,
            SPEC,
            "alter package altora.warehouse compile specification",
        ] {
            let f = a.prepare_output(CALL).unwrap();
            let p = b.prepare_output(READ).unwrap();
            quantity(&mut a, &f, 1, Number(5));
            valid(&mut b, ddl);
            rejected(a.execute_output(&f, &input(1)), "STALE_PACKAGE");
            rejected(
                b.execute_output(&p, &[In(Number(1)), Out(8)]),
                "STALE_PACKAGE",
            );
            if ddl == SPEC || ddl.ends_with("specification") {
                rejected(a.prepare_output(CALL), "INVALID_PACKAGE");
                valid(&mut b, COMPILE);
            }
            rejected(a.execute_output(&old, &input(1)), "STALE_PACKAGE");
        }
        let fresh = a.prepare_output(CALL).unwrap();
        quantity(&mut a, &fresh, 1, Number(5));
    });
}

#[test]
fn a_function_alone_tracks_the_selected_table_and_its_owner_rights() {
    each(|db| {
        let db = Instance::new(db).unwrap();
        db.create_principal("ada").unwrap();
        let mut admin = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        admin.enable_package_functions();
        ada.enable_package_functions();
        seed(&mut admin);
        valid(&mut admin, SPEC);
        valid(&mut admin, BODY);
        let table = admin.table("altora.stock").unwrap();
        admin.grant(&table, "ada", &[Metadata]).unwrap();
        ada.set_current_schema("altora").unwrap();
        rejected(ada.prepare_output(CALL), "NO_PACKAGE");
        ada.set_current_schema("ada").unwrap();

        // В своей схеме ADA использует одноимённую функцию без READ_QTY.
        // Так зависимость от STOCK нельзя получить из тела процедуры.
        valid(
            &mut ada,
            "create package ada.warehouse as
            function free_qty(p_id in number) return number;
            end warehouse;",
        );
        let body = "create package body ada.warehouse as
            function free_qty(p_id in number) return number as n number;
            begin select qty into n from altora.stock where id=p_id;
              return n;
            end free_qty;
            end warehouse;";
        let denied = ada.execute_package_ddl_status(body).unwrap();
        assert_eq!(denied.status, Invalid);
        assert_eq!(denied.diagnostic.unwrap().error.code(), "NO_TABLE");
        let call = CALL.replace("altora.", "ada.");
        let compile = COMPILE.replace("altora.", "ada.");
        admin.grant(&table, "ada", &[Select]).unwrap();
        rejected(ada.prepare_output(CALL), "NO_PACKAGE");
        rejected(admin.prepare_output(&call), "NO_PACKAGE");
        rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
        valid(&mut ada, &compile);
        let info = ada.package_info("warehouse").unwrap();
        assert_eq!(
            info.body.as_ref().unwrap().dependencies.as_ref(),
            [PackageDependency {
                schema: "ALTORA".into(),
                name: "STOCK".into(),
                version: table.version,
            }]
        );
        let p = ada.prepare_output(&call).unwrap();
        let owner = admin.prepare_output(CALL).unwrap();
        admin.revoke(&table, "ada", &[Metadata]).unwrap();
        quantity(&mut ada, &p, 1, Number(7));
        quantity(&mut admin, &owner, 1, Number(5));
        admin.revoke(&table, "ada", &[Select]).unwrap();
        let revoked = ada.package_info("warehouse").unwrap();
        assert_eq!(
            revoked.body.as_ref().unwrap().invalidation,
            Some(SelectRevoked)
        );
        rejected(ada.execute_output(&p, &input(1)), "STALE_PACKAGE");
        quantity(&mut admin, &owner, 1, Number(5));
        admin.grant(&table, "ada", &[Select]).unwrap();
        rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
        valid(&mut ada, &compile);
        rejected(ada.execute_output(&p, &input(1)), "STALE_PACKAGE");
        let refreshed = ada.prepare_output(&call).unwrap();
        quantity(&mut ada, &refreshed, 1, Number(7));
        admin.execute_ddl("drop table altora.stock").unwrap();
        let dropped = ada.package_info("warehouse").unwrap();
        assert_eq!(
            dropped.body.as_ref().unwrap().invalidation,
            Some(TableDropped)
        );
        rejected(admin.execute_output(&owner, &input(1)), "STALE_PACKAGE");
        seed(&mut admin);
        let replacement = admin.table("altora.stock").unwrap();
        assert_ne!(replacement.version, table.version);
        admin.grant(&replacement, "ada", &[Select]).unwrap();
        rejected(ada.prepare_output(&call), "INVALID_PACKAGE");
        valid(&mut ada, &compile);
        rejected(ada.execute_output(&refreshed, &input(1)), "STALE_PACKAGE");
        let fresh = ada.prepare_output(&call).unwrap();
        quantity(&mut ada, &fresh, 1, Number(7));
    });
}

#[test]
fn a_late_output_error_discards_return_value_private_state_and_staged_lines_together() {
    each(|db| {
        let db = Instance::new(db).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.enable_package_functions();
        b.enable_package_functions();
        a.dbms_output().enable();
        b.dbms_output().enable();
        valid(
            &mut a,
            "create package probe as
            function echo(p_id in number) return number;
            procedure read_calls(n out number);
            end probe;",
        );
        valid(
            &mut a,
            "create package body probe as
            calls number := 0;
            function echo(p_id in number) return number as
            begin
                calls := calls + 1;
                dbms_output.put_line('staged');
                return p_id;
            end echo;
            procedure read_calls(n out number) as
            begin n := calls; end read_calls;
            end probe;",
        );
        let p = a
            .prepare_output("begin :r := probe.echo(:id); end;")
            .unwrap();
        let read = "begin probe.read_calls(:n); end;";
        let count = a.prepare_output(read).unwrap();
        let other = b.prepare_output(read).unwrap();
        quantity(&mut a, &p, 1, Number(1));
        assert_eq!(a.dbms_output().get_lines(100), ["staged"]);
        for (target, capacity, code) in [
            (None, 4, "OUT_CAPACITY"),
            (Some(Checkpoint::Publish), 8, "CANCELLED"),
            (Some(Checkpoint::Apply), 8, "CANCELLED"),
        ] {
            a.dbms_output().put_line("old").unwrap();
            a.dbms_output().put("part").unwrap();
            let reached = Cell::new(false);
            let cancel = |point| {
                let stop = Some(point) == target;
                if stop {
                    reached.set(true);
                }
                stop
            };
            // Четыре байта допустимы для NUMBER, но слишком малы для этого ответа.
            let args = [Out(capacity), In(Number(4_294_967_296))];
            let execution = Execution::new(&cancel, &|| false);
            let err = a
                .execute_output_with_diagnostics(&p, &args, &execution)
                .unwrap_err();
            assert_eq!(err.error.code(), code, "{target:?}");
            assert_eq!(reached.get(), target.is_some());
            a.dbms_output().put_line("ial").unwrap();
            assert_eq!(a.dbms_output().get_lines(100), ["old", "partial"]);
            assert_eq!(a.execute_output(&count, &[Out(8)]).unwrap(), [Number(1)]);
            assert_eq!(b.execute_output(&other, &[Out(8)]).unwrap(), [Number(0)]);
        }
        quantity(&mut a, &p, 4_294_967_296, Number(4_294_967_296));
        assert_eq!(a.execute_output(&count, &[Out(8)]).unwrap(), [Number(2)]);
        assert_eq!(a.dbms_output().get_lines(100), ["staged"]);
        assert!(b.dbms_output().get_lines(100).is_empty());
    });
}

#[test]
fn old_sessions_can_call_procedures_but_cannot_publish_function_parts_or_commit_implicitly() {
    each(|db| {
        let db = Instance::new(db).unwrap();
        let mut a = db.open_session().unwrap();
        let mut old = db.open_session().unwrap();
        seed(&mut a);
        a.enable_package_functions();
        valid(&mut a, SPEC);
        valid(&mut a, BODY);
        let initial = a.package_info(NAME).unwrap();
        old.enable_package_dictionary();
        old.enable_transactions();
        old.execute_insert(LARGE, &[]).unwrap();
        old.savepoint("keep").unwrap();
        let read = old.prepare_output(READ).unwrap();
        let f = a.prepare_output(CALL).unwrap();
        for ddl in [
            SPEC,
            BODY,
            COMPILE,
            "alter package warehouse compile specification",
            "create or replace package warehouse as procedure q; end;",
            "create or replace package body warehouse as procedure q as begin q := 1; end; end;",
        ] {
            rejected(old.execute_package_ddl(ddl), "PACKAGE_FUNCTION_DISABLED");
            assert_eq!(old.package_info(NAME).unwrap(), initial);
            rejected(old.prepare_output(CALL), "PACKAGE_FUNCTION_DISABLED");
            assert_eq!(
                old.execute_output(&read, &[In(Number(4)), Out(8)]).unwrap(),
                [Number(4_294_967_296)]
            );
            quantity(&mut a, &f, 4, Null);
            old.rollback_to("keep").unwrap();
        }
        old.rollback().unwrap();
        assert_eq!(
            old.execute_output(&read, &[In(Number(1)), Out(8)]).unwrap(),
            [Number(7)]
        );
    });
}

#[test]
fn return_can_also_name_an_input_and_result_errors_point_to_their_own_bind() {
    each(|db| {
        let db = Instance::new(db).unwrap();
        let mut s = db.open_session().unwrap();
        s.enable_package_functions();
        valid(
            &mut s,
            "create package p as function return(return in number) return number; end;",
        );
        valid(
            &mut s,
            "create package body p as function return(return in number) return number as
            begin return return; end return; end p;",
        );
        let plan = s
            .prepare_output("begin\r\n  :outval := p.return(\r\n   :inval); end;")
            .unwrap();
        for (input, code, line, column) in [
            ([Out(4), In(Number(i64::MAX))], "OUT_CAPACITY", 2, 3),
            ([Out(8), In(Text("bad".into()))], "TYPE_MISMATCH", 3, 4),
        ] {
            let err = s
                .execute_output_with_diagnostics(&plan, &input, &Execution::default())
                .unwrap_err();
            assert_eq!(
                (err.error.code(), err.line, err.column),
                (code, line, column)
            );
        }
        quantity(&mut s, &plan, 7, Number(7));
    });
}
