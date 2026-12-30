use altora_core::{prepare, ColumnType, Value};

const BANNER: &str = "AltoraDB Database 0.13.1";
const USER: &str = "ALTORA";

#[test]
fn version_has_one_column_and_one_row() {
    for sql in [
        "select banner from v$version",
        "SELECT * FROM V$VERSION",
        "/* test */ select * from sys /* owner */ . V$VeRsIoN; -- end",
    ] {
        let stmt = prepare(sql).unwrap();
        assert_eq!(stmt.columns(), ["BANNER"]);
        assert_eq!(stmt.column_types(), [ColumnType::Varchar2(BANNER.len())]);
        assert!(stmt.params().is_empty());
        for _ in 0..2 {
            let mut cursor = stmt.execute_typed(&[]).unwrap();
            assert_eq!(cursor.fetch(2).unwrap(), [[Value::Text(BANNER.into())]]);
            assert!(cursor.fetch(1).unwrap().is_empty());
        }
    }
}

#[test]
fn user_is_the_local_profile_and_does_not_shadow_binds_or_literals() {
    for source in ["dual", "SYS.DUAL"] {
        let stmt = prepare(&format!(
            "select uSeR, :user + 1 as No_, 'user', USER login from {source}"
        ))
        .unwrap();
        assert_eq!(stmt.columns(), ["USER", "NO_", "EXPR_3", "LOGIN"]);
        assert_eq!(stmt.params(), ["USER"]);
        assert_eq!(
            stmt.column_types(),
            [
                ColumnType::Varchar2(USER.len()),
                ColumnType::Number,
                ColumnType::Varchar2(4),
                ColumnType::Varchar2(USER.len()),
            ]
        );
        let mut cursor = stmt.execute_typed(&[41]).unwrap();
        assert_eq!(
            cursor.fetch(1).unwrap(),
            [[
                Value::Text(USER.into()),
                Value::Number(42),
                Value::Text("user".into()),
                Value::Text(USER.into()),
            ]]
        );
        assert!(cursor.fetch(1).unwrap().is_empty());
    }
}

#[test]
fn projected_fields_and_aggregates_use_their_own_branch_source() {
    let stmt = prepare(
        "select user as who, banner product, 2 from v$version
         union all select 'local', user, 1 from dual order by 3",
    )
    .unwrap();
    assert_eq!(stmt.columns(), ["WHO", "PRODUCT", "EXPR_3"]);
    assert_eq!(
        stmt.column_types(),
        [
            ColumnType::Varchar2(USER.len()),
            ColumnType::Varchar2(BANNER.len()),
            ColumnType::Number,
        ]
    );
    let mut cursor = stmt.execute_typed(&[]).unwrap();
    assert_eq!(
        cursor.fetch(2).unwrap(),
        [
            [
                Value::Text("local".into()),
                Value::Text(USER.into()),
                Value::Number(1)
            ],
            [
                Value::Text(USER.into()),
                Value::Text(BANNER.into()),
                Value::Number(2)
            ],
        ]
    );
    let stmt = prepare("select count(*) n from v$version union all select count(*) from sys.dual")
        .unwrap();
    assert_eq!(stmt.execute(&[]).unwrap().fetch(2).unwrap(), [[1], [1]]);
}

#[test]
fn wildcard_respects_names_and_types_of_previous_branches() {
    let stmt = prepare("select user from dual union all select * from v$version").unwrap();
    assert_eq!(stmt.columns(), ["USER"]);
    assert_eq!(stmt.column_types(), [ColumnType::Varchar2(BANNER.len())]);
    assert_eq!(
        stmt.execute_typed(&[]).unwrap().fetch(2).unwrap(),
        [[Value::Text(USER.into())], [Value::Text(BANNER.into())]]
    );
    for (sql, code) in [
        ("select banner from dual", "UNKNOWN_NAME"),
        (
            "select 1 from dual union all select * from v$version",
            "TYPE_MISMATCH",
        ),
        (
            "select 1, 2 from dual union all select * from v$version",
            "COLUMN_COUNT",
        ),
        ("begin :result := user; end;", "SYNTAX"),
    ] {
        assert_eq!(prepare(sql).err().unwrap().code(), code);
    }
}

#[test]
fn reject_unknown_fields_invalid_sources_and_plsql() {
    for sql in [
        "select user from dual union all select banner from sys.dual",
        "select banner_full from v$version",
        "select * from dual",
        "select *, user from v$version",
        "select * as name from v$version",
        "select * from other.v$version",
        "select * from v$version2",
        "select * from v $ version",
        "select * from v$instance",
        "select :v$version from dual",
        "select 1 as v$version from dual",
        "select user() from dual",
        "select user from dual where 1=1",
        "select sys_context('USERENV', 'SESSION_USER') from dual",
        "declare u varchar2(30); begin u := user; end;",
    ] {
        assert!(prepare(sql).is_err(), "{sql}");
    }
}
