use altora_core::prepare;

const QUERY: &str = "select 1 as k, :delta + 10 as amount from dual
union all select 2, 20 from dual
union all select 3, 30 from dual
union all select 4, 40 from dual
union all select 5, 50 from dual
order by 1";

#[test]
fn fetch_batches_and_repeat_execution() {
    let stmt = prepare(QUERY).unwrap();
    assert_eq!(stmt.columns(), ["K", "AMOUNT"]);
    assert_eq!(stmt.params(), ["DELTA"]);
    for delta in [7, -3] {
        let mut cursor = stmt.execute(&[delta]).unwrap();
        assert_eq!(cursor.fetch(2).unwrap(), [[1, 10 + delta], [2, 20]]);
        assert_eq!(cursor.fetch(2).unwrap(), [[3, 30], [4, 40]]);
        assert_eq!(cursor.fetch(2).unwrap(), [[5, 50]]);
        assert!(cursor.fetch(2).unwrap().is_empty());
        assert!(cursor.fetch(1).unwrap().is_empty());
    }
}

#[test]
fn close_early_and_vary_batch_size() {
    let stmt = prepare(QUERY).unwrap();
    let mut first = stmt.execute(&[7]).unwrap();
    assert_eq!(first.fetch(1).unwrap(), [[1, 17]]);
    drop(first);
    let expected = [[1, 7], [2, 20], [3, 30], [4, 40], [5, 50]];
    for limit in [1, 5, 6] {
        let mut cursor = stmt.execute(&[-3]).unwrap();
        for chunk in expected.chunks(limit) {
            assert_eq!(cursor.fetch(limit).unwrap(), chunk);
        }
        assert!(cursor.fetch(limit).unwrap().is_empty());
    }
}

#[test]
fn binds_and_literals_with_reversed_order_and_duplicates() {
    for keys in [3, 9, 201] {
        let mut sql = format!("select {keys} as id, 31 - :delta as total from dual");
        for key in (1..keys).rev() {
            sql.push_str(&format!("\nunion all select {key}, {} from dual", key * 10));
        }
        sql.push_str("\nunion all select 2, 20 from dual\norder by 1");
        let stmt = prepare(&sql).unwrap();
        assert_eq!(stmt.columns(), ["ID", "TOTAL"]);
        for delta in [7, -3, 92] {
            let mut expected: Vec<_> = (1..keys).map(|k| [k, k * 10]).collect();
            expected.insert(2, [2, 20]);
            expected.push([keys, 31 - delta]);
            let window = prepare(&sql.replace(":delta", &delta.to_string())).unwrap();
            assert_eq!(window.columns(), stmt.columns());
            assert!(window.params().is_empty());
            for mut cursor in [
                stmt.execute(&[delta]).unwrap(),
                window.execute(&[]).unwrap(),
            ] {
                assert_eq!(cursor.fetch(1024).unwrap(), expected);
                assert!(cursor.fetch(1).unwrap().is_empty());
            }
        }
    }
}

#[test]
fn plan_resolves_names_once_and_binds_before_sorting() {
    let stmt = prepare(
        "sELect :Z code_1, :b - 7 as Score from dUal
         union all select :z+1 other, :A extra from dual
         union all select :B, :a from dual order by 2 desc;\r\n",
    )
    .unwrap();
    assert_eq!(stmt.columns(), ["CODE_1", "SCORE"]);
    assert_eq!(stmt.params(), ["Z", "B", "A"]);
    let mut first = stmt.execute(&[1, 9, -4]).unwrap();
    assert_eq!(first.fetch(1).unwrap(), [[1, 2]]);
    let mut second = stmt.execute(&[3, -2, 0]).unwrap();
    assert_eq!(second.fetch(3).unwrap(), [[4, 0], [-2, 0], [3, -9]]);
    assert_eq!(first.fetch(2).unwrap(), [[2, -4], [9, -4]]);
}

#[test]
fn arithmetic_precedence_and_branch_order() {
    let stmt = prepare(
        "select -(:x + 1) * +2, 3 - 5 - 7, 6 + 4 * 2 from dual
         union all select 8 / 2 / 2, 7 - -3, -8 / (3 - 5) from dual",
    )
    .unwrap();
    assert_eq!(stmt.columns(), ["EXPR_1", "EXPR_2", "EXPR_3"]);
    let mut cursor = stmt.execute(&[3]).unwrap();
    assert_eq!(cursor.fetch(2).unwrap(), [[-8, -9, 14], [2, 10, 4]]);
}

#[test]
fn reject_invalid_sql_and_recover() {
    for sql in [
        "",
        "select 1",
        "select 1 from dual; select 2 from dual",
        "select 1 as from dual",
        "select 1, from dual",
        "select : from dual",
        "select 1 + from dual",
        "select (1 from dual",
        "select name from dual",
        "select 1 from other",
        "select 1 from dual where 1 = 1",
        "select 1 from dual union select 2 from dual",
        "select 1 from dual union all select 1, 2 from dual",
        "select 1 from dual order by 0",
        "select 1 from dual order by 2",
        "select 1 from dual order by 9999999999999999999999999",
        "select 1 from dual order by 1 desc asc",
        "select 1.5 from dual",
        "select 1e3 from dual",
        "select 1--2 from dual",
        "select &delta from dual",
        "select : x from dual",
        "select 1 from dual\0",
        "select 1 as имя from dual",
        "delete from dual",
    ] {
        let err = prepare(sql).err().expect("query should be rejected");
        assert!((1..=40).contains(&err.code().len()));
        assert!(err
            .code()
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'_'));
    }
    let stmt = prepare("select :x from dual").unwrap();
    for values in [&[][..], &[1, 2]] {
        assert_eq!(stmt.execute(values).err().unwrap().code(), "BIND_COUNT");
    }
    assert_eq!(stmt.execute(&[6]).unwrap().fetch(1).unwrap(), [[6]]);
}

#[test]
fn qualified_dual_and_count_star() {
    for (sql, column) in [
        ("select 1 from SYS.DUAL", "EXPR_1"),
        ("select count(*) from dual", "EXPR_1"),
        ("SELECT COUNT(*) AS n FROM sys.dual", "N"),
        (
            "/* :ignored */ SeLeCt/**/CoUnT ( -- :x\r\n * ) total
             from sys /* source */ . dual; -- done",
            "TOTAL",
        ),
    ] {
        let stmt = prepare(sql).unwrap();
        assert_eq!(stmt.columns(), [column]);
        assert!(stmt.params().is_empty());
        for _ in 0..2 {
            let mut cursor = stmt.execute(&[]).unwrap();
            assert_eq!(cursor.fetch(2).unwrap(), [[1]]);
            assert!(cursor.fetch(1).unwrap().is_empty());
        }
    }
}

#[test]
fn count_is_local_to_each_union_branch() {
    let stmt = prepare(
        "select count(*) n from dual
         union all select :x * 2 from sys.dual
         union all select count(*) from sys.dual order by 1",
    )
    .unwrap();
    assert_eq!(stmt.columns(), ["N"]);
    assert_eq!(stmt.params(), ["X"]);
    assert_eq!(
        stmt.execute(&[4]).unwrap().fetch(3).unwrap(),
        [[1], [1], [8]]
    );
    assert_eq!(
        stmt.execute(&[-2]).unwrap().fetch(3).unwrap(),
        [[-4], [1], [1]]
    );
}

#[test]
fn reject_unsupported_aggregates_sources_and_malformed_comments() {
    for sql in [
        "select count(*), 1 from dual",
        "select :x, count(*) from dual",
        "select count(*) from dual union all select 1, 2 from dual",
        "select 1, 2 from dual union all select count(*) from dual",
        "select count(*) + 1 from dual",
        "select count(1) from dual",
        "select count(:x) from dual",
        "select count() from dual",
        "select count(**) from dual",
        "select count(*) from other.dual",
        "select count(*) from sys.other",
        "select count(*) from sys dual",
        "select count(*) from sys..dual",
        "select count(*) from sys.dual where 1 = 1",
        "select count(*) from dual group by 1",
        "select count(*) from dual /* unfinished",
        "select co/**/unt(*) from dual",
        "select 1 from sys.du/**/al",
        "select 1 from dual -- comment\nselect 2 from dual",
        "select 1 from dual /* \0 */",
    ] {
        assert!(prepare(sql).is_err(), "{sql}");
    }
}

#[test]
fn prepare_codes_remain_specific() {
    for (sql, code) in [
        ("select count from dual", "UNKNOWN_NAME"),
        ("select private_fixture from dual", "UNKNOWN_NAME"),
        ("select 1 from private_fixture", "EXPECTED_DUAL"),
        ("select 1 from other.dual", "EXPECTED_DUAL"),
        ("select 1 from sys.other", "EXPECTED_DUAL"),
        ("select )", "SYNTAX"),
        ("select count(1) from dual", "SYNTAX"),
    ] {
        assert_eq!(prepare(sql).err().unwrap().code(), code);
    }
}
