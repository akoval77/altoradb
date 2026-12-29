use altora_core::prepare;

fn reject(sql: &str, code: &str) {
    assert_eq!(prepare(sql).err().unwrap().code(), code);
}

#[test]
fn literal_range_and_extreme_sort_keys() {
    let stmt = prepare(
        "select 9223372036854775807 from dual
        union all select -9223372036854775808 from dual order by 1 asc",
    )
    .unwrap();
    let mut cursor = stmt.execute(&[]).unwrap();
    assert_eq!(cursor.fetch(2).unwrap(), [[i64::MIN], [i64::MAX]]);
    for n in [
        "9223372036854775808",
        "-9223372036854775809",
        &"9".repeat(1000),
    ] {
        reject(&format!("select {n} from dual"), "NUMERIC_OVERFLOW");
    }
}

#[test]
fn checked_arithmetic_and_recovery() {
    for (expr, input) in [
        (":x + 1 - 1", i64::MAX),
        (":x - 1", i64::MIN),
        (":x * 2", i64::MAX),
        ("-:x", i64::MIN),
        (":x / -1", i64::MIN),
    ] {
        let stmt = prepare(&format!(
            "select 1 from dual union all select {expr} from dual"
        ))
        .unwrap();
        assert_eq!(
            stmt.execute(&[input]).err().unwrap().code(),
            "NUMERIC_OVERFLOW"
        );
        assert_eq!(stmt.execute(&[0]).unwrap().fetch(2).unwrap().len(), 2);
    }
    let stmt = prepare("select 12 / :d from dual").unwrap();
    assert_eq!(stmt.execute(&[0]).err().unwrap().code(), "DIVISION_BY_ZERO");
    assert_eq!(
        stmt.execute(&[5]).err().unwrap().code(),
        "FRACTIONAL_RESULT"
    );
    assert_eq!(stmt.execute(&[-4]).unwrap().fetch(1).unwrap(), [[-3]]);
}

#[test]
fn branch_and_fetch_limits() {
    let mut sql = "select 1 from dual".to_string();
    let branch = " union all select 1 from dual";
    sql.push_str(&branch.repeat(1023));
    let mut cursor = prepare(&sql).unwrap().execute(&[]).unwrap();
    for limit in [0, 1025, usize::MAX] {
        assert_eq!(cursor.fetch(limit).unwrap_err().code(), "FETCH_LIMIT");
    }
    assert_eq!(cursor.fetch(1024).unwrap(), [[1]; 1024]);
    assert!(cursor.fetch(1024).unwrap().is_empty());
    sql.push_str(branch);
    reject(&sql, "BRANCH_LIMIT");
}

#[test]
fn identifier_and_projection_limits() {
    let name = "a".repeat(30);
    let stmt = prepare(&format!("select :{name} as {name} from dual")).unwrap();
    assert_eq!(stmt.params(), ["A".repeat(30)]);
    assert_eq!(stmt.params(), stmt.columns());
    reject(&format!("select :{name}a from dual"), "NAME_LENGTH");
    reject(&format!("select 1 as {name}a from dual"), "NAME_LENGTH");

    let params: Vec<_> = (0..32).map(|i| format!(":p{i}")).collect();
    let columns = params.join(",");
    let stmt = prepare(&format!("select {columns} from dual order by 32")).unwrap();
    assert_eq!(stmt.columns().len(), 32);
    assert_eq!(stmt.params().len(), 32);
    assert_eq!(
        stmt.execute(&[42; 32]).unwrap().fetch(1).unwrap(),
        [[42; 32]]
    );
    reject(&format!("select {columns}, 1 from dual"), "COLUMN_LIMIT");
    let sum = params.join("+");
    assert!(prepare(&format!("select {sum}+ :P0 from dual")).is_ok());
    reject(&format!("select {sum}+ :P32 from dual"), "PARAM_LIMIT");
}

#[test]
fn input_size_and_stack_bounds() {
    let query = "select 1 from dual";
    let sql = query.to_owned() + &" ".repeat(65_536 - query.len());
    assert!(prepare(&sql).is_ok());
    reject(&(sql + " "), "SQL_LENGTH");

    let nested = |depth| {
        format!(
            "select {}1{} from dual",
            "(".repeat(depth),
            ")".repeat(depth)
        )
    };
    assert!(prepare(&nested(32)).is_ok());
    reject(&nested(33), "NESTING_LIMIT");
    reject(
        &format!("select {}1 from dual", "+".repeat(60_000)),
        "NESTING_LIMIT",
    );

    let flat = format!("select {}1 from dual", "1+".repeat(32_000));
    let mut cursor = prepare(&flat).unwrap().execute(&[]).unwrap();
    assert_eq!(cursor.fetch(1).unwrap(), [[32_001]]);
}
