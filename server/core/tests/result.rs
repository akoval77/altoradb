use altora_core::{
    Checkpoint, ColumnType, Database, Descriptor, Execution, Instance, Nullability, ResultType,
    ResultValue::{self, Null, Number, Text},
    Session, Value,
};

// Независимые размеры до выделения результата на обеих целевых архитектурах.
#[cfg(all(target_arch = "x86", target_os = "windows"))]
const _: () = {
    assert!(size_of::<Vec<Value>>() == 12);
    assert!(size_of::<Value>() == 16);
    assert!(size_of::<ColumnType>() == 8);
};
#[cfg(target_arch = "x86_64")]
const _: () = {
    assert!(size_of::<Vec<Value>>() == 24);
    assert!(size_of::<Value>() == 24);
    assert!(size_of::<ColumnType>() == 16);
};

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

#[test]
fn description_precedes_values_and_survives_nulls_retries_and_errors() {
    let mut s = session();
    let sql = "select cast(:p as varchar2(4)) as x, 1 as n, cast(:P as varchar2(8)) as x from dual";
    let (id, _) = s.prepare_with_output(sql).unwrap();
    let check = |s: &Session| {
        let d = s.describe(id).unwrap();
        assert_eq!(d.columns, ["X", "N", "X"]);
        assert_eq!(d.params, ["P"]);
        assert_eq!(
            d.column_types,
            [
                ColumnType::Varchar2(4),
                ColumnType::Number,
                ColumnType::Varchar2(8)
            ]
        );
        let types = [
            ResultType::Varchar2(4),
            ResultType::Number,
            ResultType::Varchar2(8),
        ];
        assert_eq!(
            d.descriptors,
            types.map(|data_type| Descriptor {
                data_type,
                nullability: Nullability::Unknown
            })
        );
        assert_eq!(
            d.descriptors
                .iter()
                .map(|c| (c.precision(), c.scale(), c.size()))
                .collect::<Vec<_>>(),
            [(0, 0, 4), (19, 0, 8), (0, 0, 8)]
        );
    };
    check(&s);
    for (value, expected) in [
        (Value::Null, Null),
        (Value::Text("яя".into()), Text("яя".into())),
        (Value::Text(String::new()), Null),
    ] {
        let c = s.execute_result(id, &[value]).unwrap();
        check(&s);
        assert_eq!(s.fetch(c, 1).unwrap_err().code(), "TYPE_MISMATCH");
        for n in [0, 1025] {
            assert_eq!(s.fetch_result(c, n).unwrap_err().code(), "FETCH_LIMIT");
        }
        assert_eq!(
            s.fetch_result(c, 1).unwrap(),
            [[expected.clone(), Number(1), expected]]
        );
    }
    assert_eq!(
        s.execute_result(id, &[Value::Text("яяя".into())])
            .unwrap_err()
            .code(),
        "STRING_LENGTH"
    );
    assert!(s.current_cursor(id).is_none());
    check(&s);

    let sql = "select '' as x from dual union all select 'яб' from dual";
    let id = s.prepare(sql).unwrap();
    let statement = altora_core::prepare(sql).unwrap();
    assert_eq!(s.describe(id).unwrap().descriptors, statement.descriptors());
    assert_eq!(
        statement.descriptors()[0].data_type,
        ResultType::Varchar2(4)
    );
    let c = s.execute_result(id, &[]).unwrap();
    assert_eq!(s.fetch_result(c, 2).unwrap(), [[Null], [Text("яб".into())]]);
    assert_eq!(s.describe(id).unwrap().descriptors, statement.descriptors());
}

#[test]
fn existing_sources_keep_projection_and_writes_stay_separate() {
    let mut s = session();
    for sql in [
        "create table bad(n number(5,2))",
        "create table bad(d date)",
    ] {
        assert!(s.execute_ddl(sql).is_err());
    }
    for sql in [
        "select cast(-12.30 as number(5,2)) from dual",
        "select cast(null as date) from dual",
        "select to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS') from dual",
    ] {
        assert!(s.prepare_with_output(sql).is_err());
    }
    s.execute_ddl("create table a(k number, v varchar2(8))")
        .unwrap();
    s.execute_ddl("create table b(k number)").unwrap();
    let empty = s.prepare("select v from a").unwrap();
    let desc = s.describe(empty).unwrap().descriptors.to_vec();
    assert_eq!(desc[0].data_type, ResultType::Varchar2(8));
    let c = s.execute_result(empty, &[]).unwrap();
    assert!(s.fetch_result(c, 1).unwrap().is_empty());

    let (id, _) = s
        .prepare_statement("insert into a values (:k, :v)")
        .unwrap();
    assert!(s.describe(id).unwrap().descriptors.is_empty());
    let args = [Value::Number(1), Value::Text("я".into())];
    assert_eq!(
        s.execute_result(id, &args).unwrap_err().code(),
        "NOT_SELECT"
    );
    s.execute_prepared(id, &args).unwrap();
    s.execute_insert("insert into b values (1)", &[]).unwrap();
    assert_eq!(s.describe(empty).unwrap().descriptors, desc);
    for (sql, rows) in [
        ("select k,v from a", vec![[Number(1), Text("я".into())]]),
        (
            "select b.k,a.v from a join b on a.k=b.k",
            vec![[Number(1), Text("я".into())]],
        ),
        (
            "select data_type,data_length from user_tab_columns where table_name='A' order by column_id",
            vec![[Text("NUMBER".into()), Null], [Text("VARCHAR2".into()), Number(8)]],
        ),
    ] {
        let id = s.prepare(sql).unwrap();
        let c = s.execute_result(id, &[]).unwrap();
        assert_eq!(s.fetch(c, 2).unwrap_err().code(), "TYPE_MISMATCH");
        assert_eq!(s.fetch_result(c, 2).unwrap(), rows);
        let legacy = s.execute(id, &[]).unwrap();
        assert_eq!(s.fetch_result(legacy, 2).unwrap_err().code(), "TYPE_MISMATCH");
        assert_eq!(s.fetch(legacy, 2).unwrap().len(), rows.len());
    }
}

#[test]
fn exact_shared_budget_released_on_failed_execute_cancel_close_and_release() {
    let mut s = session();
    // 512 строк по 4096 байт. Последний параметр меняет только последнюю строку.
    let mut branches =
        vec!["select cast(:a as varchar2(4000)),cast(:b as varchar2(4000)) from dual"; 511];
    branches.push("select cast(:a as varchar2(4000)),cast(:c as varchar2(4000)) from dual");
    let (id, _) = s
        .prepare_with_output(&branches.join(" union all "))
        .unwrap();
    let other = s.prepare_additional("select 1 from dual").unwrap();
    let pad = 4096 - size_of::<Vec<ResultValue>>() - 2 * size_of::<ResultValue>() - 3000;
    let args = |last| {
        [
            Value::Text("я".repeat(1500)),
            Value::Text("x".repeat(pad)),
            Value::Text("x".repeat(last)),
        ]
    };
    let first = s.execute_result(id, &args(pad - 1)).unwrap();
    let full = s.execute_result(id, &args(pad)).unwrap();
    assert_eq!(s.fetch_result(first, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(s.fetch_result(full, 1024).unwrap().len(), 512);
    assert!(s.fetch_result(full, 1).unwrap().is_empty());
    assert_eq!(s.execute(other, &[]).unwrap_err().code(), "RESULT_LIMIT");
    assert_eq!(
        s.execute_result(id, &args(pad + 1)).unwrap_err().code(),
        "RESULT_LIMIT"
    );
    assert!(s.current_cursor(id).is_none());
    let neighbor = s.execute(other, &[]).unwrap();
    assert_eq!(
        s.execute_result(id, &args(pad)).unwrap_err().code(),
        "RESULT_LIMIT"
    );
    assert_eq!(s.fetch(neighbor, 1).unwrap(), [[Value::Number(1)]]);
    assert!(s.close_cursor(neighbor));
    s.execute_result(id, &args(pad)).unwrap();
    let cancel = Execution::new(&|point| point == Checkpoint::Publish, &|| false);
    assert_eq!(
        s.execute_result_with(id, &args(pad), &cancel)
            .unwrap_err()
            .code(),
        "CANCELLED"
    );
    assert!(s.current_cursor(id).is_none());
    let full = s.execute_result(id, &args(pad)).unwrap();
    assert!(s.close_cursor(full));
    s.execute_result(id, &args(pad)).unwrap();
    assert!(s.release_stmt(id));
    s.execute(other, &[]).unwrap();
}
