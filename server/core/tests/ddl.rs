use altora_core::{ColumnType, Database, Instance};

const CREATE: &str =
    "create table app.t (id number primary key, label varchar2(40), code number not null)";

#[test]
fn shared_catalog_and_stale_reference() {
    let x = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = x.open_session().unwrap();
    let mut b = x.open_session().unwrap();
    let mut other = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();

    a.execute_ddl(CREATE).unwrap();
    let t = b.table("App.t").unwrap();
    assert_eq!(a.table("APP.T").unwrap(), t);
    assert_eq!((t.schema.as_str(), t.name.as_str()), ("APP", "T"));
    let columns: Vec<_> = t
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.column_type, c.nullable, c.primary_key))
        .collect();
    assert_eq!(
        columns,
        [
            ("ID", ColumnType::Number, false, true),
            ("LABEL", ColumnType::Varchar2(40), true, false),
            ("CODE", ColumnType::Number, false, false),
        ]
    );
    assert_eq!(other.table("app.t").unwrap_err().code(), "NO_TABLE");
    other.execute_ddl(CREATE).unwrap();
    assert_eq!(
        other.check_table(t.id, t.version).unwrap_err().code(),
        "STALE_TABLE"
    );
    assert_eq!(
        b.execute_ddl(&CREATE.to_uppercase()).unwrap_err().code(),
        "TABLE_EXISTS"
    );
    assert_eq!(a.table("app.t").unwrap(), t);
    b.execute_ddl("create table t (x number, primary key(x));")
        .unwrap();
    assert_eq!(a.table("t").unwrap(), b.table("altora.t").unwrap());
    assert!(a.table("t").unwrap().columns[0].primary_key);
    a.check_table(t.id, t.version).unwrap();
    assert_eq!(
        b.check_table(t.id, t.version + 1).unwrap_err().code(),
        "STALE_TABLE"
    );
    b.execute_ddl("drop table app.t").unwrap();
    assert_eq!(a.table("app.t").unwrap_err().code(), "NO_TABLE");
    assert_eq!(
        a.execute_ddl("drop table app.t").unwrap_err().code(),
        "NO_TABLE"
    );
    a.execute_ddl(CREATE).unwrap();
    let new = b.table("app.t").unwrap();
    assert_ne!(new.id, t.id);
    assert!(new.version > t.version);
    assert_eq!(
        b.check_table(t.id, t.version).unwrap_err().code(),
        "STALE_TABLE"
    );
    assert_eq!(
        b.check_table(new.id, t.version).unwrap_err().code(),
        "STALE_TABLE"
    );
    other
        .check_table(other.table("app.t").unwrap().id, t.version)
        .unwrap();
}

#[test]
fn failed_ddl_never_publishes_a_partial_change() {
    let x = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = x.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    let original = a.table("app.t").unwrap();
    for (body, code) in [
        ("id number, ID varchar2(4)", "DUPLICATE_COLUMN"),
        (
            "id number primary key, y number primary key",
            "MULTIPLE_PRIMARY_KEYS",
        ),
        (
            "id number primary key, primary key(id)",
            "MULTIPLE_PRIMARY_KEYS",
        ),
        ("id number, primary key(unknown_column)", "UNKNOWN_NAME"),
        ("id varchar2(0)", "STRING_LENGTH"),
        ("id varchar2(4001)", "STRING_LENGTH"),
        ("id varchar2(99999999999999999999999999)", "STRING_LENGTH"),
        ("id varchar2(-1)", "SYNTAX"),
        ("id number, bad", "SYNTAX"),
        ("id number,", "SYNTAX"),
        ("id number default 1", "SYNTAX"),
        ("id number, y number, primary key(id,y)", "SYNTAX"),
    ] {
        let sql = format!("create table tmp ({body})");
        assert_eq!(a.execute_ddl(&sql).unwrap_err().code(), code, "{sql}");
        assert_eq!(a.table("tmp").unwrap_err().code(), "NO_TABLE");
    }
    for sql in [
        "drop table app.t; drop table app.t",
        "drop table app.t /*",
        "drop table app.t\0",
        "drop table app.t where 1",
        "create table tmp(id number); drop table app.t",
    ] {
        assert_eq!(a.execute_ddl(sql).unwrap_err().code(), "SYNTAX");
    }
    assert_eq!(a.table("app.t").unwrap(), original);
    assert_eq!(
        a.execute_ddl("create table sys.dual(id number)")
            .unwrap_err()
            .code(),
        "BUILTIN_TABLE"
    );
    a.execute_ddl(
        "/* ddl */ create table tmp (id number not null primary key, y varchar2(4000)) -- end",
    )
    .unwrap();
    assert_eq!(a.table("tmp").unwrap().version, original.version + 1);
}

#[test]
fn names_and_limits_match_the_sql_profile() {
    let x = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = x.open_session().unwrap();
    let name = "a".repeat(30);
    let columns = (1..=32)
        .map(|i| format!("c{i} number"))
        .collect::<Vec<_>>()
        .join(",");
    a.execute_ddl(&format!("create table {name} ({columns})"))
        .unwrap();
    assert_eq!(a.table(&name).unwrap().columns.len(), 32);
    assert_eq!(
        a.execute_ddl(&format!("drop table {name}x"))
            .unwrap_err()
            .code(),
        "NAME_LENGTH"
    );
    assert_eq!(
        a.execute_ddl(&format!("create table big ({columns}, last_col number)"))
            .unwrap_err()
            .code(),
        "COLUMN_LIMIT"
    );
    assert_eq!(
        a.execute_ddl(&" ".repeat(65_537)).unwrap_err().code(),
        "SQL_LENGTH"
    );
    assert!(a.table("a.b.c").is_err());
}

#[test]
fn concurrent_create_publishes_exactly_one_definition() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let ready = std::sync::Barrier::new(2);
    let create = || {
        let mut session = instance.open_session().unwrap();
        ready.wait();
        let result = session.execute_ddl(CREATE);
        (result, session.table("app.t").unwrap())
    };
    std::thread::scope(|scope| {
        let other = scope.spawn(create);
        let (first, t) = create();
        let (second, u) = other.join().unwrap();
        assert_eq!(t, u);
        let mut outcomes = [first, second];
        outcomes.sort_by_key(Result::is_err);
        assert!(outcomes[0].is_ok());
        assert_eq!(outcomes[1].unwrap_err().code(), "TABLE_EXISTS");
    });
}
