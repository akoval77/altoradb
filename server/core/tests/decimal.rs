use altora_core::{
    Checkpoint, Database, Execution, Instance, Nullability, ResultType,
    ResultValue::{self, Decimal, Null, Number, Text},
    Session, Value,
};

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

fn error(s: &mut Session, sql: &str, code: &str) {
    assert_eq!(s.prepare_v7(sql).unwrap_err().code(), code, "{sql}");
}

#[test]
fn all_precisions_round_before_checking_overflow() {
    let mut s = session();
    let mut pairs = 0;
    for p in 1..=38u8 {
        for scale in 0..=p {
            pairs += 1;
            let cast = |literal: &str| format!("cast({literal} as number({p},{scale}))");
            let top = "9".repeat(usize::from(p - scale));
            let fraction = "9".repeat(usize::from(scale));
            let max = format!("0{top}.{fraction}");
            let tiny = format!("0.{}", "0".repeat(usize::from(scale)));
            let expressions = [
                format!("{tiny}4"),
                format!("+{tiny}5"),
                format!("-{tiny}5"),
                format!("{max}4"),
                format!("-{max}4"),
                "null".into(),
            ]
            .map(|x| cast(&x));
            let sql = format!("select {} from dual", expressions.join(","));
            let (id, _) = s.prepare_v7(&sql).unwrap();
            for (i, d) in s
                .describe_result(id)
                .unwrap()
                .descriptors
                .iter()
                .enumerate()
            {
                assert_eq!((d.precision(), d.scale(), d.size()), (p, scale, 16));
                assert_eq!(
                    d.nullability,
                    if i == 5 {
                        Nullability::Nullable
                    } else {
                        Nullability::NotNull
                    }
                );
            }
            let cursor = s.execute_result(id, &[]).unwrap();
            let limit = 10i128.pow(p.into()) - 1;
            assert_eq!(
                s.fetch_result(cursor, 1).unwrap(),
                [[
                    Decimal(0),
                    Decimal(1),
                    Decimal(-1),
                    Decimal(limit),
                    Decimal(-limit),
                    Null
                ]]
            );
            assert!(s.release_stmt(id));
            for sign in ["", "-"] {
                error(
                    &mut s,
                    &format!("select {} from dual", cast(&format!("{sign}{max}5"))),
                    "NUMERIC_OVERFLOW",
                );
            }
        }
    }
    assert_eq!(pairs, 779);
}

#[test]
fn mixed_projection_preserves_descriptor_and_bind_order() {
    let mut s = session();
    let sql="select cast(-12.305 as number(5,2)) x,cast(9223372036854775808 as number(19,0)) x, :a+1, cast(:t as varchar2(8)),:A, 'ёж',cast(9.995 as number(4,2)) from sys.dual;";
    assert!(s.prepare_with_output(sql).is_err());
    let (id, _) = s.prepare_v7(sql).unwrap();
    let d = s.describe_result(id).unwrap();
    assert_eq!(d.params, ["A", "T"]);
    assert_eq!(d.columns[..2], ["X", "X"]);
    assert_eq!(
        d.descriptors[1].data_type,
        ResultType::Decimal {
            precision: 19,
            scale: 0
        }
    );
    assert_eq!(d.descriptors[2].data_type, ResultType::Number);
    assert_eq!(d.descriptors[2].nullability, Nullability::Unknown);
    let args = [Value::Number(6), Value::Text("xy".into())];
    assert_eq!(s.describe(id).err().unwrap().code(), "TYPE_MISMATCH");
    assert_eq!(
        s.execute_prepared(id, &args).unwrap_err().code(),
        "TYPE_MISMATCH"
    );
    assert_eq!(s.execute(id, &[]).unwrap_err().code(), "TYPE_MISMATCH");
    assert_eq!(s.execute_result(id, &[]).unwrap_err().code(), "BIND_COUNT");
    for _ in 0..2 {
        let c = s.execute_result(id, &args).unwrap();
        assert_eq!(s.fetch(c, 1).unwrap_err().code(), "TYPE_MISMATCH");
        assert_eq!(s.fetch_result(c, 0).unwrap_err().code(), "FETCH_LIMIT");
        assert_eq!(
            s.fetch_result(c, 1).unwrap(),
            [[
                Decimal(-1231),
                Decimal(1i128 << 63),
                Number(7),
                Text("xy".into()),
                Number(6),
                Text("ёж".into()),
                Decimal(1000)
            ]]
        );
        assert!(s.fetch_result(c, 1).unwrap().is_empty());
    }
    assert_eq!(
        s.execute_result(id, &[Value::Number(6), Value::Text("x".repeat(9))])
            .unwrap_err()
            .code(),
        "STRING_LENGTH"
    );
    assert!(s.current_cursor(id).is_none());
    let (legacy, _) = s
        .prepare_v7("select 'cast(1 as number(9,2))', 1/2,cast(:v as varchar2(3)) from dual")
        .unwrap();
    assert_eq!(
        s.execute_result(legacy, &[Value::Null]).unwrap_err().code(),
        "FRACTIONAL_RESULT"
    );
}

#[test]
fn rejects_unsupported_uses_and_checks_full_literal() {
    let mut s = session();
    for (arg, code) in [
        ("null as number(0,0)", "DECIMAL_PRECISION"),
        ("1 as number(39,0)", "DECIMAL_PRECISION"),
        ("0 as number(1,2)", "DECIMAL_SCALE"),
        ("null as number(5,-1)", "DECIMAL_SCALE"),
        ("999.995 as number(5,2)", "NUMERIC_OVERFLOW"),
        ("1 as number", "SYNTAX"),
        (":n as number(5,2)", "SYNTAX"),
    ] {
        error(&mut s, &format!("select cast({arg}) from dual"), code);
    }
    for literal in [
        "+ 1", "1/*x*/.2", "1. 2", "-/*x*/1", "1.", "1e3", ".0", "1.1e-3", "1..2", "1,5",
    ] {
        error(
            &mut s,
            &format!("select cast({literal} as number(5,2)) from dual"),
            "SYNTAX",
        );
    }
    for sql in [
        "select 1 + # from dual",
        "select # * 1 from dual",
        "select # from t",
        "select # from dual order by 1",
        "select # from dual union all select 1 from dual",
        "select 1 from dual union all select # from dual",
        "select 1 from dual where 1=#",
        "begin :v := #; end;",
        "insert into t values (#)",
        "select max(#) from dual",
    ] {
        error(
            &mut s,
            &sql.replace('#', "cast(1 as number(5,2))"),
            "TYPE_MISMATCH",
        );
    }
    let prefix = "select cast(";
    let suffix = " as number(5,2)) from dual";
    let n = 65536 - prefix.len() - suffix.len();
    error(
        &mut s,
        &format!("{prefix}{}.{suffix}", "9".repeat(n - 1)),
        "SYNTAX",
    );
    let sql = format!("{prefix}{}1.235{suffix}", "0".repeat(n - 5));
    error(&mut s, &format!("{sql} "), "SQL_LENGTH");
    let (id, _) = s.prepare_v7(&sql).unwrap();
    let c = s.execute_result(id, &[]).unwrap();
    assert_eq!(s.fetch_result(c, 1).unwrap(), [[Decimal(124)]]);
}

#[test]
fn exact_budget_with_an_existing_cursor() {
    let mut s = session();
    let mut branches =
        vec!["select cast(:a as varchar2(4000)),cast(:b as varchar2(4000)) from dual"; 511];
    branches.push("select cast(:a as varchar2(4000)),cast(:c as varchar2(4000)) from dual");
    let (filler, _) = s.prepare_v7(&branches.join(" union all ")).unwrap();
    let (id, _) = s
        .prepare_v7("select cast(1 as number(1,0)), cast(:p as varchar2(8)) from dual")
        .unwrap();
    let header = size_of::<Vec<ResultValue>>() + 2 * size_of::<ResultValue>();
    let pad = 4096 - header - 3000;
    let neighbor = s
        .execute_result(
            filler,
            &[
                Value::Text("a".repeat(3000)),
                Value::Text("b".repeat(pad)),
                Value::Text("c".repeat(pad - header - 2)),
            ],
        )
        .unwrap();
    let args = |n| [Value::Text("x".repeat(n))];
    s.execute_result(id, &args(1)).unwrap();
    let full = s.execute_result(id, &args(2)).unwrap();
    assert_eq!(s.fetch_result(full, 1).unwrap().len(), 1);
    assert!(s.fetch_result(full, 1).unwrap().is_empty());
    assert_eq!(
        s.execute_result(id, &args(3)).unwrap_err().code(),
        "RESULT_LIMIT"
    );
    assert!(s.current_cursor(id).is_none());
    let cancel = Execution::new(&|p| p == Checkpoint::Publish, &|| false);
    assert_eq!(
        s.execute_result_with(id, &args(2), &cancel)
            .unwrap_err()
            .code(),
        "CANCELLED"
    );
    let full = s.execute_result(id, &args(2)).unwrap();
    assert!(s.close_cursor(full));
    s.execute_result(id, &args(2)).unwrap();
    assert!(s.release_stmt(id));
    assert_eq!(s.fetch_result(neighbor, 1024).unwrap().len(), 512);
}

#[test]
fn cast_identifiers_leave_block_diagnostics_unchanged() {
    let mut s = session();
    for (sql, expected) in [
        (
            "declare cast dbms_output.chararr; begin :v := cast(0); end;",
            "ARRAY_INDEX",
        ),
        ("begin dbms_output.cast(1); end;", "UNKNOWN_NAME"),
    ] {
        assert_eq!(s.prepare_with_output(sql).unwrap_err().code(), expected);
        error(&mut s, sql, expected);
    }
}
