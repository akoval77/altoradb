use altora_core::{
    ColumnType, Database, DecimalType, Instance, Nullability, Privilege, ResultType, Session, Value,
};

const LEDGER: &str =
    "create table ledger(id number primary key, amount number(5,2), posted date not null)";
const UNSUPPORTED: &str = "UNSUPPORTED_COLUMN_TYPE";

#[test]
fn legacy_profile_never_enables_new_types() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    for ty in ["date", "number(5,2)", "number(0,0)", "number(1,-1)"] {
        assert_eq!(
            s.execute_ddl(&format!("create table t(x {ty})"))
                .unwrap_err()
                .code(),
            "SYNTAX"
        );
    }
    s.execute_ddl("create table date(date number)").unwrap();
}

#[test]
fn typed_columns_keep_precision_and_time() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.execute_ddl(LEDGER).unwrap();
    let t = b.table("ledger").unwrap();
    assert_eq!(a.table("ledger").unwrap(), t);
    assert_eq!(t.columns[0].column_type, ColumnType::Number);
    assert!(t.columns[0].primary_key);
    assert_eq!(t.columns[0].descriptor().nullability, Nullability::NotNull);
    assert_eq!(
        t.columns[1].column_type,
        ColumnType::Decimal(DecimalType::new(5, 2).unwrap())
    );
    assert_eq!(
        t.columns[1].descriptor().data_type,
        ResultType::Decimal {
            precision: 5,
            scale: 2
        }
    );
    assert_eq!(t.columns[1].descriptor().nullability, Nullability::Nullable);
    assert_eq!(t.columns[2].descriptor().data_type, ResultType::Date);
    assert_eq!(t.columns[2].descriptor().nullability, Nullability::NotNull);
    assert_eq!(
        db.checkpoint().unwrap_err().code(),
        "CHECKPOINT_UNSUPPORTED"
    );

    let dictionary = b
        .prepare(
            "select data_precision, data_scale from user_tab_columns
         where table_name = 'DATE' order by column_id",
        )
        .unwrap();
    let mut count = 0;
    for p in 1..=38 {
        for s in 0..=p {
            a.execute_ddl(&format!(
                "create table date(date date, n number(+{p},{s}), k varchar2(8), primary key(k))"
            ))
            .unwrap();
            let date = b.table("date").unwrap();
            assert_eq!(date.columns[0].name, "DATE");
            assert_eq!(date.columns[0].column_type, ColumnType::Date);
            assert_eq!(
                date.columns[1].descriptor().data_type,
                ResultType::Decimal {
                    precision: p,
                    scale: s
                }
            );
            assert!(date.columns[2].primary_key && !date.columns[2].nullable);
            let plan = b.prepare_additional("select n from date").unwrap();
            assert_eq!(
                b.describe_result(plan).unwrap().descriptors,
                [date.columns[1].descriptor()]
            );
            assert!(b.release_stmt(plan));
            let cursor = b.execute(dictionary, &[]).unwrap();
            assert_eq!(
                b.fetch(cursor, 4).unwrap(),
                [
                    [Value::Null, Value::Null],
                    [Value::Number(p.into()), Value::Number(s.into())],
                    [Value::Null, Value::Null],
                ]
            );
            a.execute_ddl("drop table date").unwrap();
            count += 1;
        }
    }
    assert_eq!(count, 779);
    b.check_table(t.id, t.version).unwrap();
}

fn visible(s: &Session, key: i64) -> bool {
    s.row_by_key(&s.table("guard").unwrap(), &Value::Number(key))
        .unwrap()
        .is_some()
}

#[test]
fn check_syntax_before_commit_and_key_type_after_commit() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    a.enable_transactions();
    b.enable_transactions();
    a.execute_ddl("create table guard(id number primary key)")
        .unwrap();
    let version = b.table("guard").unwrap().version;
    a.execute_insert("insert into guard values(1)", &[])
        .unwrap();
    a.savepoint("prior").unwrap();
    for (ty, error) in [
        ("number(39,0)", "DECIMAL_PRECISION"),
        ("number(0,1)", "DECIMAL_PRECISION"),
        ("number(-1,0)", "DECIMAL_PRECISION"),
        ("number(2,-1)", "DECIMAL_SCALE"),
        ("number(5,6)", "DECIMAL_SCALE"),
        ("number(10)", "SYNTAX"),
        ("number(,0)", "SYNTAX"),
        ("number(5,2,1)", "SYNTAX"),
        ("date(0)", "SYNTAX"),
    ] {
        assert_eq!(
            a.execute_ddl(&format!("create table t(x {ty})"))
                .unwrap_err()
                .code(),
            error
        );
        assert_eq!(b.table("t").unwrap_err().code(), "NO_TABLE");
        assert!(visible(&a, 1) && !visible(&b, 1));
        a.rollback_to("prior").unwrap();
    }
    let columns = (1..=32)
        .map(|n| format!("c{n} date"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        a.execute_ddl(&format!("create table t({columns},x number)"))
            .unwrap_err()
            .code(),
        "COLUMN_LIMIT"
    );
    assert!(!visible(&b, 1));
    a.execute_ddl(&format!("create table t({columns})"))
        .unwrap();
    assert_eq!(b.table("t").unwrap().columns.len(), 32);
    assert_eq!(b.table("t").unwrap().version, version + 1);
    assert!(visible(&b, 1));
    assert_eq!(a.rollback_to("prior").unwrap_err().code(), "NO_SAVEPOINT");

    let errors = [
        ("id number(19,0) primary key", "UNSUPPORTED_KEY_TYPE"),
        ("id date,primary key(id)", "UNSUPPORTED_KEY_TYPE"),
        ("id date primary key", "UNSUPPORTED_KEY_TYPE"),
        ("id number(38,38),primary key(id)", "UNSUPPORTED_KEY_TYPE"),
        ("id date primary key,id number", "DUPLICATE_COLUMN"),
        (
            "id number(1,0) primary key,k number primary key",
            "MULTIPLE_PRIMARY_KEYS",
        ),
        ("id date,primary key(absent)", "UNKNOWN_NAME"),
    ];
    for (offset, (columns, error)) in errors.into_iter().enumerate() {
        let key = offset as i64 + 2;
        a.execute_insert("insert into guard values(:id)", &[Value::Number(key)])
            .unwrap();
        a.savepoint("prior").unwrap();
        assert!(!visible(&b, key));
        assert_eq!(
            a.execute_ddl(&format!("create table bad({columns})"))
                .unwrap_err()
                .code(),
            error
        );
        assert_eq!(b.table("bad").unwrap_err().code(), "NO_TABLE");
        assert!(visible(&b, key));
        assert_eq!(a.rollback_to("prior").unwrap_err().code(), "NO_SAVEPOINT");
    }
    a.execute_ddl(LEDGER).unwrap();
    assert_eq!(b.table("ledger").unwrap().version, version + 2);
}

#[test]
fn replacement_invalidates_plans_and_checks_access_to_new_table() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    db.create_principal("reader").unwrap();
    let mut a = db.open_session().unwrap();
    let mut b = db.open_session().unwrap();
    let mut other = db.open_session_as("reader").unwrap();
    a.execute_ddl("create table ledger(id number)").unwrap();
    let (plan, _) = b.prepare_v7("select id from ledger").unwrap();
    let (insert, _) = b.prepare_statement("insert into ledger values(1)").unwrap();
    a.execute_ddl("drop table ledger").unwrap();
    a.execute_ddl(LEDGER).unwrap();
    assert_eq!(
        b.execute_result(plan, &[]).unwrap_err().code(),
        "STALE_TABLE"
    );
    assert_eq!(
        b.execute_prepared(insert, &[]).unwrap_err().code(),
        "STALE_TABLE"
    );

    let t = b.table("ledger").unwrap();
    assert_eq!(b.row_snapshot(&t).unwrap().scan().len(), 0);
    assert_eq!(
        b.execute_insert("insert into ledger values(1,null,null)", &[])
            .unwrap_err()
            .code(),
        "NOT_NULL"
    );
    for sql in ["select * from ledger", "select id from ledger"] {
        let (plan, _) = b.prepare_v7(sql).unwrap();
        let cursor = b.execute(plan, &[]).unwrap();
        assert!(b.fetch(cursor, 1).unwrap().is_empty());
        let cursor = b.execute_result(plan, &[]).unwrap();
        assert!(b.fetch_result(cursor, 1).unwrap().is_empty());
        assert_eq!(b.current_cursor(plan), Some(cursor));
        b.explain(sql).unwrap();
    }
    a.execute_ddl("create table other(id number)").unwrap();
    let (join, _) = b
        .prepare_v7("select ledger.id from ledger join other on ledger.id = other.id")
        .unwrap();
    let cursor = b.execute_result(join, &[]).unwrap();
    assert!(b.fetch_result(cursor, 1).unwrap().is_empty());
    assert_eq!(
        b.prepare_v7("begin select id into :x from ledger; end;")
            .unwrap_err()
            .code(),
        UNSUPPORTED
    );
    for sql in [
        "insert into ledger values(1,null,null)",
        "update ledger set id = 1 where id = 2",
        "delete from ledger where id = 2",
    ] {
        b.prepare_v7(sql).unwrap();
    }
    assert_eq!(other.table("altora.ledger").unwrap_err().code(), "NO_TABLE");
    let select = "select id from altora.ledger";
    assert_eq!(other.prepare(select).unwrap_err().code(), "NO_TABLE");
    a.grant(&t, "reader", &[Privilege::Metadata, Privilege::Select])
        .unwrap();
    assert_eq!(other.table("altora.ledger").unwrap(), t);
    let plan = other.prepare(select).unwrap();
    let cursor = other.execute_result(plan, &[]).unwrap();
    assert!(other.fetch_result(cursor, 1).unwrap().is_empty());
    let (dictionary, _) = b
        .prepare_v7("select * from user_tab_columns where table_name='LEDGER'")
        .unwrap();
    let cursor = b.execute_result(dictionary, &[]).unwrap();
    assert_eq!(b.fetch_result(cursor, 32).unwrap().len(), 3);
    a.execute_ddl("drop table ledger").unwrap();
    a.execute_ddl("create table ledger(id number)").unwrap();
    assert_eq!(
        b.check_table(t.id, t.version).unwrap_err().code(),
        "STALE_TABLE"
    );
    assert_eq!(other.table("altora.ledger").unwrap_err().code(), "NO_TABLE");
    b.execute_result(dictionary, &[]).unwrap();
    b.execute_insert("insert into ledger values(1)", &[])
        .unwrap();
}
