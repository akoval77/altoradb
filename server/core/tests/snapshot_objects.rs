use altora_core::{
    Database, Instance,
    Privilege::{Metadata, Select},
    Session, StatementId,
    Value::Text,
};

const ALL: &str = "select * from sys.all_objects order by object_type";
const USER: &str = "select * from user_objects order by object_type";
const SPEC: &str = "create package p as procedure read_n(v out number); end p;";
const BODY: &str = "create or replace package body p as procedure read_n(v out number) as begin select n into v from app.t; end read_n; end p;";

fn verify(s: &mut Session, sql: &str, plan: StatementId, count: usize) {
    let estimates = s.explain(sql).unwrap();
    assert!(estimates
        .iter()
        .all(|n| n.estimated_rows == count && n.actual.is_none()));
    let (cursor, report) = s.analyze(plan, &[]).unwrap();
    assert!(report.iter().all(|n| {
        let actual = n.actual.unwrap();
        (n.estimated_rows, actual.reads, actual.rows) == (count, count, count)
    }));
    let rows = s.fetch(cursor, 32).unwrap();
    assert_eq!(rows.len(), count);
    assert!(rows
        .iter()
        .all(|row| row[0] == Text("ADA".into()) || row[2] == Text("TABLE".into())));
    assert!(s.close_cursor(cursor));
}

#[test]
fn object_stats_and_open_cursor_use_one_publication() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    db.create_principal("ada").unwrap();
    let mut o = db.open_session().unwrap();
    let mut a = db.open_session_as("ada").unwrap();
    let mut b = db.open_session_as("ada").unwrap();
    let legacy = a.prepare(ALL).unwrap();
    a.enable_package_dictionary();
    let all = a.prepare_additional(ALL).unwrap();
    let user = a.prepare_additional(USER).unwrap();
    verify(&mut a, ALL, all, 0);
    o.execute_ddl("create table app.t(n number)").unwrap();
    let t = o.table("app.t").unwrap();
    o.set_current_schema("app").unwrap();
    o.execute_package_ddl(SPEC).unwrap();
    o.execute_package_ddl(BODY).unwrap();
    o.grant(&t, "ada", &[Select]).unwrap();
    a.set_current_schema("app").unwrap();
    verify(&mut a, ALL, all, 0);
    b.execute_package_ddl(SPEC).unwrap();
    verify(&mut a, USER, user, 1);
    b.execute_package_ddl(BODY).unwrap();
    verify(&mut a, ALL, all, 2);
    o.grant(&t, "ada", &[Metadata]).unwrap();
    verify(&mut a, USER, user, 2);
    verify(&mut a, ALL, all, 3);
    let old = a.execute(legacy, &[]).unwrap();
    let old_rows = a.fetch(old, 32).unwrap();
    assert_eq!((old_rows.len(), old_rows[0].len()), (1, 3));
    let cursor = a.execute(all, &[]).unwrap();
    assert_eq!(a.fetch(cursor, 1).unwrap().len(), 1);
    o.revoke(&t, "ada", &[Select, Metadata]).unwrap();
    let tail = a.fetch(cursor, 32).unwrap();
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[0][3], Text("VALID".into()));
    verify(&mut a, ALL, all, 2);
    let cursor = a.execute(all, &[]).unwrap();
    assert_eq!(a.fetch(cursor, 32).unwrap()[1][3], Text("INVALID".into()));
}

fn rows(s: &mut Session, sql: &str) -> Vec<Vec<altora_core::Value>> {
    let id = s.prepare(sql).unwrap();
    let cursor = s.execute(id, &[]).unwrap();
    let result = s.fetch(cursor, 32).unwrap();
    assert!(s.close_cursor(cursor));
    result
}

#[test]
fn extended_layout_is_opt_in_and_does_not_change_the_other_views() {
    use altora_core::ColumnType::Varchar2;
    for db in [Database::new().unwrap(), Database::new_typed().unwrap()] {
        let instance = Instance::new(db).unwrap();
        let mut s = instance.open_session().unwrap();
        let mut legacy = instance.open_session().unwrap();
        s.enable_package_dictionary();
        for (prefix, owner) in [("user", "SCHEMA_NAME"), ("all", "OWNER")] {
            for qualifier in ["", "sys."] {
                let sql = format!("select * from {qualifier}{prefix}_objects");
                let id = s.prepare(&sql).unwrap();
                let desc = s.describe(id).unwrap();
                assert_eq!(
                    desc.columns,
                    [owner, "OBJECT_NAME", "OBJECT_TYPE", "STATUS"]
                );
                assert_eq!(
                    desc.column_types,
                    [Varchar2(30), Varchar2(30), Varchar2(12), Varchar2(7)]
                );
                assert!(rows(&mut s, &sql).is_empty());
                let old = legacy.prepare(&sql).unwrap();
                assert_eq!(
                    legacy.describe(old).unwrap().column_types,
                    [Varchar2(30), Varchar2(30), Varchar2(5)]
                );
            }
        }
        s.execute_ddl("create table app.t(n number)").unwrap();
        for view in [
            "user_tables",
            "all_tables",
            "user_tab_columns",
            "all_tab_columns",
        ] {
            let sql = format!("select * from {view}");
            assert_eq!(rows(&mut s, &sql), rows(&mut legacy, &sql));
        }
    }
}

#[test]
fn both_object_views_distinguish_absent_invalid_and_repaired_bodies() {
    use altora_core::Value;
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.enable_package_dictionary();
    s.execute_ddl("create table app.t(n number)").unwrap();
    s.execute_package_ddl(SPEC).unwrap();
    let item = |schema: &str, name: &str, kind: &str, status: &str| -> Vec<Value> {
        [schema, name, kind, status]
            .map(|v| Text(v.to_string()))
            .into()
    };
    let mut expected = vec![
        item("ALTORA", "P", "PACKAGE", "VALID"),
        item("APP", "T", "TABLE", "VALID"),
    ];
    for sql in [USER, ALL] {
        assert_eq!(rows(&mut s, sql), expected);
    }
    for (column, status) in [("missing", "INVALID"), ("n", "VALID")] {
        s.execute_package_ddl(&BODY.replace("select n ", &format!("select {column} ")))
            .unwrap();
        expected.insert(1, item("ALTORA", "P", "PACKAGE BODY", status));
        for sql in [USER, ALL] {
            assert_eq!(rows(&mut s, sql), expected);
        }
        assert_eq!(
            rows(
                &mut s,
                "select status from sys.user_objects where object_type = 'PACKAGE BODY'"
            ),
            [[Text(status.into())]]
        );
        expected.remove(1);
    }
}

#[test]
fn object_views_are_read_only_even_with_a_matching_user_table() {
    use altora_core::Value::Number;
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.enable_package_dictionary();
    for name in ["user_objects", "all_objects"] {
        s.execute_ddl(&format!("create table app.{name} (n number)"))
            .unwrap();
        s.execute_insert(&format!("insert into app.{name} values (7)"), &[])
            .unwrap();
        for prefix in ["", "sys."] {
            let view = format!("{prefix}{name}");
            assert_eq!(
                s.execute_ddl(&format!("drop table {view}"))
                    .unwrap_err()
                    .code(),
                "BUILTIN_TABLE"
            );
            for sql in [
                format!("insert into {view} values (8)"),
                format!("update {view} set n=8"),
                format!("delete from {view}"),
            ] {
                assert_eq!(
                    s.prepare_statement(&sql).unwrap_err().code(),
                    "BUILTIN_TABLE"
                );
            }
            assert_eq!(
                rows(
                    &mut s,
                    &format!(
                        "select status from {view} where object_name='{}'",
                        name.to_uppercase()
                    )
                ),
                [[Text("VALID".into())]]
            );
        }
        assert_eq!(
            rows(&mut s, &format!("select * from app.{name}")),
            [[Number(7)]]
        );
    }
}

#[test]
fn changing_the_dictionary_never_changes_stored_code_diagnostics() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let body = BODY.replace("n into v from app.t", "status into v from sys.user_objects");
    let before = s.compile_package_body(&body, &spec).unwrap_err();
    s.enable_package_dictionary();
    assert_eq!(s.compile_package_body(&body, &spec).unwrap_err(), before);
}
