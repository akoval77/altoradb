use altora_core::{
    AccessPath, Checkpoint,
    ColumnType::{Number as Num, Varchar2},
    Database, Execution, Instance, Operation, Outcome,
    Privilege::{Delete, Insert, Metadata, Select, Update},
    Session, StatementId,
    Value::{self, Null, Number, Text},
};
use std::sync::Arc;

const CREATE: &str =
    "create table app.t (id number primary key, label varchar2(8), grp number not null)";
const D1: &str =
    "select owner, table_name, column_name, column_id, data_type, data_length, nullable
                  from all_tab_columns where owner = 'APP' order by column_id";

fn instance() -> Arc<Instance> {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("reader").unwrap();
    db
}

fn text(value: &str) -> Value {
    Text(value.into())
}

fn fetch(s: &mut Session, plan: StatementId) -> Vec<Vec<Value>> {
    let Outcome::Cursor(cursor) = s.execute_prepared(plan, &[]).unwrap() else {
        panic!()
    };
    let rows = s.fetch(cursor, 1024).unwrap();
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
    assert!(s.close_cursor(cursor));
    rows
}

fn query(s: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let id = s.prepare_additional(sql).unwrap();
    let rows = fetch(s, id);
    assert!(s.release_stmt(id));
    rows
}

// Набор таблиц тестовой базы известен. Сверяем видимость независимо
// от словаря, затем строим ожидаемые строки из описаний Session::table.
fn compare(s: &mut Session, expected: &[&str]) {
    let mut accessible = Vec::new();
    for name in ["ALTORA.T", "APP.T", "READER.T"] {
        let result = s.table(name);
        if expected.contains(&name) {
            let table = result.unwrap();
            assert_eq!(format!("{}.{}", table.schema, table.name), name);
            s.check_table(table.id, table.version).unwrap();
            accessible.push(table);
        } else {
            assert_eq!(result.unwrap_err().code(), "NO_TABLE");
        }
    }
    for prefix in ["USER", "ALL"] {
        let mut tables = Vec::new();
        let mut objects = Vec::new();
        let mut columns = Vec::new();
        for table in &accessible {
            let owner = if table.schema == "APP" {
                "ALTORA"
            } else {
                &table.schema
            };
            if prefix == "USER" && owner != s.user() {
                continue;
            }
            let identity = vec![text(&table.schema), text(&table.name)];
            tables.push(identity.clone());
            let mut object = identity.clone();
            object.push(text("TABLE"));
            objects.push(object);
            for (position, column) in table.columns.iter().enumerate() {
                let mut row = identity.clone();
                let (ty, len) = match column.column_type {
                    Num => (text("NUMBER"), Null),
                    Varchar2(n) => (text("VARCHAR2"), Number(n as i64)),
                    altora_core::ColumnType::Decimal(_) | altora_core::ColumnType::Date => {
                        panic!("typed column in v6")
                    }
                };
                row.extend([
                    text(&column.name),
                    Number(position as i64 + 1),
                    ty,
                    len,
                    text(if column.nullable { "Y" } else { "N" }),
                    text(if column.primary_key { "Y" } else { "N" }),
                ]);
                columns.push(row);
            }
        }
        for (suffix, mut expected) in [
            ("TABLES", tables),
            ("OBJECTS", objects),
            ("TAB_COLUMNS", columns),
        ] {
            let sql = format!("select * from {prefix}_{suffix}");
            let mut actual = query(s, &sql);
            expected.sort();
            actual.sort();
            assert_eq!(actual, expected, "{sql} / {}", s.user());
        }
    }
}

fn both(owner: &mut Session, reader: &mut Session, app_exists: bool, shared: bool) {
    compare(
        owner,
        if app_exists {
            &["ALTORA.T", "APP.T"]
        } else {
            &["ALTORA.T"]
        },
    );
    compare(
        reader,
        if shared {
            &["READER.T", "APP.T"]
        } else {
            &["READER.T"]
        },
    );
}

fn no_select(s: &mut Session) {
    assert_eq!(
        s.prepare_additional("select * from app.t")
            .unwrap_err()
            .code(),
        "NO_TABLE"
    );
}

fn d1(length: i64) -> Vec<Vec<Value>> {
    vec![
        vec![
            text("APP"),
            text("T"),
            text("ID"),
            Number(1),
            text("NUMBER"),
            Null,
            text("N"),
        ],
        vec![
            text("APP"),
            text("T"),
            text("LABEL"),
            Number(2),
            text("VARCHAR2"),
            Number(length),
            text("Y"),
        ],
        vec![
            text("APP"),
            text("T"),
            text("GRP"),
            Number(3),
            text("NUMBER"),
            Null,
            text("N"),
        ],
    ]
}

#[test]
fn six_views_follow_catalog_for_owner_and_grantee_after_ddl_grants_and_revocation() {
    let db = instance();
    let mut owner = db.open_session().unwrap();
    let mut reader = db.open_session_as("reader").unwrap();
    let a = owner.prepare(D1).unwrap();
    let b = reader.prepare(D1).unwrap();
    compare(&mut owner, &[]);
    compare(&mut reader, &[]);
    owner.execute_ddl("create table t (id number)").unwrap();
    reader
        .execute_ddl("create table t (k varchar2(30), primary key (k))")
        .unwrap();
    owner.execute_ddl(CREATE).unwrap();
    let t = owner.table("app.t").unwrap();
    both(&mut owner, &mut reader, true, false);
    no_select(&mut reader);
    assert_eq!(fetch(&mut owner, a), d1(8));
    assert!(fetch(&mut reader, b).is_empty());

    owner.set_current_schema("reader").unwrap();
    reader.set_current_schema("app").unwrap();
    both(&mut owner, &mut reader, true, false);
    owner.grant(&t, "reader", &[Select]).unwrap();
    both(&mut owner, &mut reader, true, false);
    assert!(query(&mut reader, "select * from t").is_empty());
    owner.grant(&t, "reader", &[Metadata]).unwrap();
    both(&mut owner, &mut reader, true, true);
    assert_eq!(fetch(&mut reader, b), d1(8));
    assert!(query(&mut reader, "select * from app.t").is_empty());
    assert_eq!(
        query(
            &mut reader,
            "select column_name from all_tab_columns where primary_key='Y' order by 1"
        ),
        [[text("ID")], [text("K")]]
    );

    let other = reader.prepare_additional(D1).unwrap();
    let cursor = reader.execute(other, &[]).unwrap();
    assert_eq!(reader.fetch(cursor, 0).unwrap_err().code(), "FETCH_LIMIT");
    assert_eq!(reader.fetch(cursor, 1).unwrap(), d1(8)[..1]);
    owner.revoke(&t, "reader", &[Metadata]).unwrap();
    both(&mut owner, &mut reader, true, false);
    assert!(fetch(&mut reader, b).is_empty());
    assert!(query(&mut reader, "select * from t").is_empty());
    owner.revoke(&t, "reader", &[Select]).unwrap();
    owner
        .grant(&t, "reader", &[Insert, Update, Delete])
        .unwrap();
    both(&mut owner, &mut reader, true, false);
    no_select(&mut reader);
    owner
        .revoke(&t, "reader", &[Insert, Update, Delete])
        .unwrap();
    owner.grant(&t, "reader", &[Metadata]).unwrap();
    both(&mut owner, &mut reader, true, true);
    no_select(&mut reader);
    assert_eq!(fetch(&mut reader, b), d1(8));

    owner.execute_ddl("drop table app.t").unwrap();
    both(&mut owner, &mut reader, false, false);
    assert!(fetch(&mut owner, a).is_empty());
    assert!(fetch(&mut reader, b).is_empty());
    owner.execute_ddl(&CREATE.replace("(8)", "(16)")).unwrap();
    both(&mut owner, &mut reader, true, false);
    no_select(&mut reader);
    assert_eq!(fetch(&mut owner, a), d1(16));
    assert!(fetch(&mut reader, b).is_empty());
    assert_eq!(reader.fetch(cursor, 2).unwrap(), d1(8)[1..]);
    assert!(reader.release_stmt(other));
    assert_eq!(reader.fetch(cursor, 1).unwrap_err().code(), "NO_CURSOR");
    let new = owner.table("app.t").unwrap();
    assert_ne!(new.id, t.id);
    owner.grant(&new, "reader", &[Metadata]).unwrap();
    both(&mut owner, &mut reader, true, true);
    assert_eq!(fetch(&mut reader, b), d1(16));
}

#[test]
fn descriptions_do_not_depend_on_the_number_of_visible_rows() {
    let mut s = instance().open_session().unwrap();
    for (prefix, schema) in [("user", "SCHEMA_NAME"), ("all", "OWNER")] {
        for (suffix, fields, types) in [
            (
                "objects",
                vec![schema, "OBJECT_NAME", "OBJECT_TYPE"],
                vec![Varchar2(30), Varchar2(30), Varchar2(5)],
            ),
            (
                "tables",
                vec![schema, "TABLE_NAME"],
                vec![Varchar2(30), Varchar2(30)],
            ),
            (
                "tab_columns",
                vec![
                    schema,
                    "TABLE_NAME",
                    "COLUMN_NAME",
                    "COLUMN_ID",
                    "DATA_TYPE",
                    "DATA_LENGTH",
                    "NULLABLE",
                    "PRIMARY_KEY",
                ],
                vec![
                    Varchar2(30),
                    Varchar2(30),
                    Varchar2(30),
                    Num,
                    Varchar2(8),
                    Num,
                    Varchar2(1),
                    Varchar2(1),
                ],
            ),
        ] {
            let sql = format!("select * from sys.{prefix}_{suffix}");
            let id = s.prepare(&sql).unwrap();
            let description = s.describe(id).unwrap();
            assert_eq!(description.columns, fields);
            assert_eq!(description.column_types, types);
            assert!(description.params.is_empty());
            assert!(fetch(&mut s, id).is_empty());
            s.execute_ddl(CREATE).unwrap();
            assert_eq!(s.describe(id).unwrap().column_types, types);
            assert!(!fetch(&mut s, id).is_empty());
            s.execute_ddl("drop table app.t").unwrap();
        }
    }
}

#[test]
fn reports_and_numeric_predicates_use_only_visible_rows() {
    let db = instance();
    let mut s = db.open_session_as("reader").unwrap();
    let mut owner = db.open_session().unwrap();
    let sql = "select column_name, column_name from sys.all_tab_columns where column_id >= :start+1 order by column_id desc";
    let plan = s.prepare(sql).unwrap();
    let empty = s.explain(sql).unwrap();
    assert!(empty
        .iter()
        .all(|n| n.estimated_rows == 0 && n.actual.is_none()));
    owner.execute_ddl(CREATE).unwrap();
    let t = owner.table("app.t").unwrap();
    assert_eq!(s.explain(sql).unwrap(), empty);
    let (_, hidden) = s.analyze(plan, &[1]).unwrap();
    assert!(hidden
        .iter()
        .all(|n| n.actual.unwrap().reads == 0 && n.actual.unwrap().rows == 0));
    owner.grant(&t, "reader", &[Metadata]).unwrap();
    assert_eq!(s.describe(plan).unwrap().params, ["START"]);
    let (cursor, report) = s.analyze(plan, &[1]).unwrap();
    assert_eq!(
        s.fetch(cursor, 1024).unwrap(),
        [[text("GRP"), text("GRP")], [text("LABEL"), text("LABEL")]]
    );
    assert_eq!(report.len(), 4);
    for (node, (op, reads, rows)) in report.iter().zip([
        (Operation::BuiltinScan("SYS.ALL_TAB_COLUMNS"), 3, 3),
        (Operation::Filter, 3, 2),
        (Operation::Sort, 2, 2),
        (Operation::Project, 2, 2),
    ]) {
        assert_eq!(node.operation, op);
        let stats = node.actual.unwrap();
        assert_eq!((stats.starts, stats.reads, stats.rows), (1, reads, rows));
    }
    assert_eq!(s.execute(plan, &[]).unwrap_err().code(), "BIND_COUNT");
    assert_eq!(s.current_cursor(plan), None);
    assert_eq!(
        s.explain_with_access(sql, AccessPath::IndexRange)
            .unwrap_err()
            .code(),
        "NO_TABLE_ACCESS"
    );
    assert_eq!(
        query(
            &mut s,
            "select column_name from all_tab_columns where data_length<>0"
        ),
        [[text("LABEL")]]
    );
    assert_eq!(
        query(
            &mut s,
            "select column_name from all_tab_columns order by 1 desc"
        ),
        [[text("LABEL")], [text("ID")], [text("GRP")]]
    );
    owner.revoke(&t, "reader", &[Metadata]).unwrap();
    assert_eq!(s.explain(sql).unwrap(), empty);
    assert_eq!(s.analyze(plan, &[1]).unwrap().1, hidden);
}

#[test]
fn short_and_sys_names_are_read_only_and_qualified_user_tables_are_preserved() {
    let mut s = instance().open_session().unwrap();
    s.execute_ddl("create table altora.all_tables (n number)")
        .unwrap();
    s.execute_insert("insert into altora.all_tables values (5)", &[])
        .unwrap();
    for view in ["all_tables", "sys.all_tables"] {
        assert_eq!(
            query(&mut s, &format!("select * from {view}")),
            [[text("ALTORA"), text("ALL_TABLES")]]
        );
        for ddl in [
            format!("create table {view} (n number)"),
            format!("drop table {view}"),
        ] {
            assert_eq!(s.execute_ddl(&ddl).unwrap_err().code(), "BUILTIN_TABLE");
        }
        let insert = format!("insert into {view} values (6)");
        assert_eq!(
            s.execute_insert(&insert, &[]).unwrap_err().code(),
            "BUILTIN_TABLE"
        );
        for dml in [
            insert,
            format!("update {view} set n=6 where n=5"),
            format!("delete from {view} where n=5"),
        ] {
            assert_eq!(
                s.prepare_statement(&dml).unwrap_err().code(),
                "BUILTIN_TABLE"
            );
        }
    }
    assert_eq!(
        query(&mut s, "select * from altora.all_tables"),
        [[Number(5)]]
    );
    s.execute_ddl("drop table altora.all_tables").unwrap();
    assert!(query(&mut s, "select * from all_tables").is_empty());
    assert!(s.prepare_builtin("select * from all_tables").is_err());
    assert_eq!(query(&mut s, "select user from dual"), [[text("ALTORA")]]);
    assert_eq!(query(&mut s, "select banner from sys.v$version").len(), 1);
    for (sql, code) in [
        ("select owner from user_tables", "UNKNOWN_NAME"),
        ("select schema_name from all_tables", "UNKNOWN_NAME"),
        (
            "select * from all_tables where owner=:owner",
            "TYPE_MISMATCH",
        ),
        ("select * from all_tables order by 3", "ORDER_POSITION"),
        ("select * from all_tables where owner like 'A%'", "SYNTAX"),
        (
            "select * from all_tables where owner='APP' and table_name='T'",
            "SYNTAX",
        ),
        ("select * from user_tables join all_tables", "SYNTAX"),
    ] {
        assert_eq!(s.prepare(sql).unwrap_err().code(), code, "{sql}");
    }
    let too_many = format!("select {}owner from all_tables", "owner,".repeat(32));
    assert_eq!(s.prepare(&too_many).unwrap_err().code(), "COLUMN_LIMIT");
}

#[test]
fn cancellation_and_shared_result_limit_release_the_reservation() {
    let mut s = instance().open_session().unwrap();
    for n in 0..300 {
        s.execute_ddl(&format!("create table t{n} (a number,b number,c number,d number,e number,f number,g number,h number)")).unwrap();
    }
    let sql = format!(
        "select {}table_name from all_tab_columns order by table_name",
        "table_name,".repeat(23)
    );
    let first = s.prepare(&sql).unwrap();
    let second = s.prepare_additional(&sql).unwrap();
    for point in [
        Checkpoint::Pin,
        Checkpoint::Scan,
        Checkpoint::Sort,
        Checkpoint::Merge,
        Checkpoint::Publish,
    ] {
        let cancel = |p| p == point;
        let execution = Execution::new(&cancel, &|| false);
        assert_eq!(
            s.execute_with(first, &[], &execution).unwrap_err().code(),
            "CANCELLED"
        );
        assert_eq!(s.current_cursor(first), None);
    }
    let live = s.execute(first, &[]).unwrap();
    assert_eq!(s.fetch(live, 1024).unwrap().len(), 1024);
    assert_eq!(s.execute(second, &[]).unwrap_err().code(), "RESULT_LIMIT");
    assert!(s.close_cursor(live));
    s.execute(second, &[]).unwrap();
}
