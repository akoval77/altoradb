use altora_core::{
    Database, Date, Instance, Nullability, ResultType,
    ResultValue::{self, Decimal, Null, Number, Text},
    Session, StatementKind, Value,
};

const MASK: &str = "YYYY-MM-DD HH24:MI:SS";
const LEAP: &str = "to_date('2000-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

#[test]
fn mixed_projection_keeps_date_metadata_across_executions() {
    let mut s = session();
    let sql = format!(
        "select cast(null as date) as n, {LEAP} as d, cast(:p as varchar2(8)) as s,
         1 as i, cast(-12.30 as number(5,2)) as amount from dual"
    );
    let (id, kind) = s.prepare_v7(&sql).unwrap();
    assert_eq!(kind, StatementKind::Select);
    let check = |s: &Session| {
        let d = s.describe_result(id).unwrap();
        assert_eq!(d.columns, ["N", "D", "S", "I", "AMOUNT"]);
        assert_eq!(d.params, ["P"]);
        assert_eq!(d.descriptors.len(), 5);
        for (column, nullability) in d.descriptors[..2]
            .iter()
            .zip([Nullability::Nullable, Nullability::NotNull])
        {
            assert_eq!(column.data_type, ResultType::Date);
            assert_eq!(column.nullability, nullability);
            assert_eq!(
                (column.precision(), column.scale(), column.size()),
                (0, 0, 7)
            );
        }
        assert_eq!(d.descriptors[2].data_type, ResultType::Varchar2(8));
        assert_eq!(d.descriptors[3].data_type, ResultType::Number);
        assert_eq!(
            d.descriptors[4].data_type,
            ResultType::Decimal {
                precision: 5,
                scale: 2
            }
        );
    };
    check(&s);
    assert_eq!(s.describe(id).unwrap_err().code(), "TYPE_MISMATCH");
    let date = Date::new(2000, 2, 29, 23, 59, 59).unwrap();
    for (input, output) in [
        (Value::Text("ok".into()), Text("ok".into())),
        (Value::Null, Null),
    ] {
        let cursor = s.execute_result(id, &[input]).unwrap();
        check(&s);
        assert_eq!(s.fetch(cursor, 1).unwrap_err().code(), "TYPE_MISMATCH");
        assert_eq!(s.fetch_result(cursor, 0).unwrap_err().code(), "FETCH_LIMIT");
        assert_eq!(
            s.fetch_result(cursor, 1).unwrap(),
            [[
                Null,
                ResultValue::Date(date),
                output,
                Number(1),
                Decimal(-1230)
            ]]
        );
        assert!(s.fetch_result(cursor, 1).unwrap().is_empty());
    }

    let (other, _) = s.prepare_v7("select cast(null as date) from dual").unwrap();
    let neighbor = s.execute_result(other, &[]).unwrap();
    let previous = s.execute_result(id, &[Value::Null]).unwrap();
    let too_long = Value::Text("123456789".into());
    assert_eq!(
        s.execute_result(id, &[too_long]).unwrap_err().code(),
        "STRING_LENGTH"
    );
    assert!(s.current_cursor(id).is_none());
    assert_eq!(s.fetch_result(previous, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(s.fetch_result(neighbor, 1).unwrap(), [[Null]]);
    check(&s);
    let retry = s.execute_result(id, &[Value::Null]).unwrap();
    assert_eq!(
        s.fetch_result(retry, 1).unwrap()[0][1],
        ResultValue::Date(date)
    );
}

#[test]
fn date_only_preserves_both_midnights_and_year_limits() {
    let mut s = session();
    for value in [
        "0001-01-01 00:00:00",
        "1582-10-10 12:34:56",
        "2000-02-28 23:59:59",
        "2000-02-29 00:00:00",
        "2000-02-29 23:59:59",
        "2000-03-01 00:00:00",
        "2024-03-10 02:30:00",
        "2024-11-03 01:30:00",
        "9999-12-31 23:59:59",
    ] {
        let sql = format!("select to_date('{value}', '{MASK}') as d from dual");
        let (id, _) = s.prepare_v7(&sql).unwrap();
        let cursor = s.execute_result(id, &[]).unwrap();
        let rows = s.fetch_result(cursor, 2).unwrap();
        let ResultValue::Date(d) = &rows[0][0] else {
            panic!("expected DATE for {value}, got {rows:?}");
        };
        assert_eq!(d.to_string(), value);
        assert!(s.release_stmt(id));
    }
}

#[test]
fn prepare_distinguishes_call_syntax_from_invalid_dates() {
    let mut s = session();
    for args in [
        "'2000-02-29 00:00:00', 'yyyy-mm-dd hh24:mi:ss'",
        "'2000-02-29 00:00:00', 'YYYY-MM-DD HH24:MI:SS '",
        "'bad', 'YYYY-MM-DD'",
        "'2000-02-29 00:00:00', 'YYYY-MM-DD HH24:MM:SS'",
        ":p, 'YYYY-MM-DD HH24:MI:SS'",
        "'2000-02-29 00:00:00', :mask",
        "null, 'YYYY-MM-DD HH24:MI:SS'",
        "'2000-02-29 00:00:00'",
        "'2000-02-29 00:00:00', 'YYYY-MM-DD HH24:MI:SS', 1",
    ] {
        let sql = format!("select to_date({args}) from dual");
        assert_eq!(s.prepare_v7(&sql).unwrap_err().code(), "SYNTAX", "{sql}");
    }
    for sql in [
        "select cast(:p as date) from dual",
        "select cast('2000-02-29 00:00:00' as date) from dual",
        "select cast(null as date(7)) from dual",
    ] {
        assert_eq!(s.prepare_v7(sql).unwrap_err().code(), "SYNTAX", "{sql}");
    }
    for value in [
        "",
        "0000-01-01 00:00:00",
        "10000-01-01 00:00:00",
        "1900-02-29 12:34:56",
        "2100-02-29 12:34:56",
        "2000-04-31 12:34:56",
        "2000-02-29 24:00:00",
        "2000-02-29 00:60:00",
        "2000-02-29 00:00:60",
        "２０００-02-29 00:00:00",
        "2000-02-29 00:00:00Z",
        "2000-02-29 00:00:00.0",
    ] {
        let sql = format!("select to_date('{value}', '{MASK}') from dual");
        assert_eq!(
            s.prepare_v7(&sql).unwrap_err().code(),
            "INVALID_DATE",
            "{sql}"
        );
    }
    let (id, _) = s.prepare_v7(&format!("select {LEAP} from dual")).unwrap();
    assert!(s.describe_result(id).unwrap().params.is_empty());
}

#[test]
fn date_is_limited_to_top_level_dual_items_in_v7() {
    let mut s = session();
    s.execute_ddl("create table t(k number)").unwrap();
    for expr in [LEAP, "cast(null as date)"] {
        for sql in [
            format!("select {expr} + 1 from dual"),
            format!("select 1 + {expr} from dual"),
            format!("select max({expr}) from dual"),
            format!("select min({expr}) from dual"),
            format!("select 1 from dual where {expr} = 1"),
            format!("select {expr} as d from dual order by d"),
            format!("select {expr} from dual union all select 1 from dual"),
            format!("select 1 from dual union all select {expr} from dual"),
            format!("select {expr} from t"),
        ] {
            assert_eq!(
                s.prepare_v7(&sql).unwrap_err().code(),
                "TYPE_MISMATCH",
                "{sql}"
            );
        }
        for sql in [
            format!("insert into t values ({expr})"),
            format!("begin dbms_output.put_line({expr}); end;"),
        ] {
            assert!(s.prepare_v7(&sql).is_err(), "{sql}");
        }
    }
    for (expr, code) in [(LEAP, "UNKNOWN_NAME"), ("cast(null as date)", "SYNTAX")] {
        let sql = format!("select {expr} from dual");
        assert_eq!(
            s.prepare_with_output(&sql).unwrap_err().code(),
            code,
            "{sql}"
        );
    }
    let sql = "select cast(:p as varchar2(8)) as to_date from dual";
    let (id, _) = s.prepare_with_output(sql).unwrap();
    let (v7, _) = s.prepare_v7(sql).unwrap();
    for plan in [id, v7] {
        assert_eq!(s.describe(plan).unwrap().columns, ["TO_DATE"]);
        let cursor = s.execute_result(plan, &[Value::Text("ok".into())]).unwrap();
        assert_eq!(s.fetch_result(cursor, 1).unwrap(), [[Text("ok".into())]]);
    }
}

#[test]
fn date_name_is_not_a_function_in_a_collection_or_a_qualified_call() {
    let mut s = session();
    for (sql, code) in [
        (
            "declare to_date dbms_output.chararr; begin :v := to_date(0); end;",
            "ARRAY_INDEX",
        ),
        (
            "begin dbms_output.to_date('2000-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS'); end;",
            "UNKNOWN_NAME",
        ),
    ] {
        assert_eq!(s.prepare_with_output(sql).unwrap_err().code(), code);
        assert_eq!(s.prepare_v7(sql).unwrap_err().code(), code);
    }
}
