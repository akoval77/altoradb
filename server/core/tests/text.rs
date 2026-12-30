use altora_core::{prepare, ColumnType, Value};
use ColumnType::Varchar2;
use Value::{Null, Number, Text};

#[test]
fn mixed_columns_and_independent_executions() {
    let stmt = prepare(
        "sElEcT /* кавычка ' */ :kEy + 1 as Id, 'O''Brien' nAme, '' from sys.dual
         union all select :KEY, 'Ёжик № 7 — Москва', '' from dual
         union all select 1, ' ', '' from dual order by 1",
    )
    .unwrap();
    let sample = "Ёжик № 7 — Москва";
    assert_eq!(stmt.columns(), ["ID", "NAME", "EXPR_3"]);
    assert_eq!(stmt.params(), ["KEY"]);
    assert_eq!(
        stmt.column_types(),
        [ColumnType::Number, Varchar2(sample.len()), Varchar2(1)]
    );
    assert_eq!(stmt.execute(&[3]).err().unwrap().code(), "TYPE_MISMATCH");
    assert_eq!(stmt.execute_typed(&[]).err().unwrap().code(), "BIND_COUNT");

    let mut first = stmt.execute_typed(&[3]).unwrap();
    for limit in [0, 1025, usize::MAX] {
        assert_eq!(first.fetch(limit).unwrap_err().code(), "FETCH_LIMIT");
    }
    assert_eq!(
        first.fetch(1).unwrap(),
        [[Number(1), Text(" ".into()), Null]]
    );
    assert_eq!(
        stmt.execute_typed(&[i64::MAX]).err().unwrap().code(),
        "NUMERIC_OVERFLOW"
    );
    let mut second = stmt.execute_typed(&[-5]).unwrap();
    drop(stmt);
    assert_eq!(
        second.fetch(2).unwrap(),
        [
            [Number(-5), Text(sample.into()), Null],
            [Number(-4), Text("O'Brien".into()), Null],
        ]
    );
    drop(second);
    assert_eq!(
        first.fetch(1024).unwrap(),
        [
            [Number(3), Text(sample.into()), Null],
            [Number(4), Text("O'Brien".into()), Null],
        ]
    );
    assert!(first.fetch(1).unwrap().is_empty());
    assert!(first.fetch(2).unwrap().is_empty());
}

#[test]
fn quoted_text_is_opaque_to_the_sql_scanner() {
    let stmt =
        prepare("select 'MiXeD;-- :x /*:y*/\n, from dual' as message, '''', '''Тест''' from dual")
            .unwrap();
    assert!(stmt.params().is_empty());
    assert_eq!(
        stmt.column_types(),
        [
            Varchar2("MiXeD;-- :x /*:y*/\n, from dual".len()),
            Varchar2(1),
            Varchar2("'Тест'".len()),
        ]
    );
    assert_eq!(
        stmt.execute_typed(&[]).unwrap().fetch(1).unwrap(),
        [[
            Text("MiXeD;-- :x /*:y*/\n, from dual".into()),
            Text("'".into()),
            Text("'Тест'".into()),
        ]]
    );
}

#[test]
fn binary_text_order_is_stable_and_reverses_null_placement() {
    let sql = "select '' k, 1 from dual
               union all select 'a', 2 from dual
               union all select 'A', 3 from dual
               union all select 'Я', 4 from dual
               union all select 'a', 5 from dual
               union all select '', 6 from dual";
    for (direction, ids) in [("asc", [3, 2, 5, 4, 1, 6]), ("desc", [1, 6, 4, 2, 5, 3])] {
        let stmt = prepare(&format!("{sql} order by 1 {direction}")).unwrap();
        assert_eq!(stmt.column_types(), [Varchar2(2), ColumnType::Number]);
        let mut cursor = stmt.execute_typed(&[]).unwrap();
        let keys: Vec<_> = cursor
            .fetch(6)
            .unwrap()
            .into_iter()
            .map(|row| row[1].clone())
            .collect();
        assert_eq!(keys, ids.map(Number));
    }
}

#[test]
fn union_requires_matching_column_types() {
    for sql in [
        "select 1 from dual union all select '2' from dual",
        "select '' from dual union all select count(*) from dual",
        "select 1, 'a' from dual union all select 1, :b from dual",
    ] {
        assert_eq!(prepare(sql).err().unwrap().code(), "TYPE_MISMATCH");
    }
    let stmt = prepare("select count(*) from dual union all select :n from dual").unwrap();
    assert_eq!(stmt.column_types(), [ColumnType::Number]);
    assert_eq!(
        stmt.execute_typed(&[8]).unwrap().fetch(2).unwrap(),
        [[Number(1)], [Number(8)]]
    );
}

#[test]
fn text_is_limited_in_utf8_bytes_after_unescaping() {
    for value in ["я".repeat(2000), "'".repeat(4000)] {
        let raw = value.replace('\'', "''");
        let stmt = prepare(&format!("select '{raw}' from dual")).unwrap();
        assert_eq!(stmt.column_types(), [Varchar2(4000)]);
        assert_eq!(
            stmt.execute_typed(&[]).unwrap().fetch(1).unwrap(),
            [[Text(value)]]
        );
        let sql = format!("select '{raw}x' from dual");
        assert_eq!(prepare(&sql).err().unwrap().code(), "STRING_LENGTH");
    }
}

#[test]
fn reject_incomplete_strings_nul_and_text_arithmetic() {
    for sql in [
        "select 'no end from dual",
        "select 'abc'' from dual",
        "select 'a\0b' from dual",
        "select '1' + 1 from dual",
        "select 1 * '2' from dual",
        "select 'a' 'b' from dual",
    ] {
        assert_eq!(prepare(sql).err().unwrap().code(), "SYNTAX");
    }
}

#[test]
fn unsupported_alternative_quotes_keep_the_syntax_diagnostic() {
    for prefix in ["q", "Q", "nq", "NQ"] {
        let sql =
            format!("select 'USER',{prefix}'[PRIVATE_FIXTURE '' from dual]' from all_objects");
        assert_eq!(prepare(&sql).err().unwrap().code(), "SYNTAX");
    }
    assert_eq!(
        prepare("select q from dual").err().unwrap().code(),
        "UNKNOWN_NAME"
    );
}
