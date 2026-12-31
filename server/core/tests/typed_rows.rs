use altora_core::{
    AccessPath, Database, Date, Instance, Operation, Outcome, ResultValue, Session, Value,
};

const LEDGER: &str =
    "create table ledger (id number primary key, amount number(5,2), occurred_at date)";
const MASK: &str = "YYYY-MM-DD HH24:MI:SS";

fn sessions() -> (Session, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let b = db.open_session().unwrap();
    a.execute_ddl(LEDGER).unwrap();
    (a, b)
}

fn change(s: &mut Session, sql: &str) -> Result<Outcome, altora_core::Error> {
    let (id, _) = s.prepare_v7(sql)?;
    let result = s.execute_prepared(id, &[]);
    assert!(s.release_stmt(id));
    result
}

fn read(s: &mut Session) -> Vec<Vec<ResultValue>> {
    let (id, _) = s.prepare_v7("select * from ledger order by id").unwrap();
    let cursor = s.execute_result(id, &[]).unwrap();
    let mut rows = Vec::new();
    loop {
        let batch = s.fetch_result(cursor, 3).unwrap();
        if batch.is_empty() {
            break;
        }
        rows.extend(batch);
    }
    assert!(s.release_stmt(id));
    rows
}

// Десять операций wave19-ref. Ожидаемые коэффициенты взяты из эталона,
// не вычисляются парсером или округлением самого ядра.
#[test]
fn reference_ledger_keeps_the_open_snapshot() {
    let operations = [
        (1, Some("-12.305"), Some(-1231), Some("2024-02-28 23:59:59")),
        (2, Some("12.305"), Some(1231), Some("2024-02-29 00:00:00")),
        (3, Some("99.995"), Some(10000), Some("2024-02-29 23:59:59")),
        (4, Some("-0.004"), Some(0), Some("2024-03-01 00:00:00")),
        (5, None, None, None),
        (6, Some("999.994"), Some(99999), Some("2000-02-29 12:00:00")),
        (
            7,
            Some("-999.994"),
            Some(-99999),
            Some("0001-01-01 00:00:00"),
        ),
        (8, Some("0.005"), Some(1), Some("9999-12-31 23:59:59")),
        (9, None, None, Some("2024-02-29 00:00:00")),
        (10, Some("0.005"), Some(1), None),
    ];
    let (mut a, mut b) = sessions();
    a.enable_transactions();
    b.enable_transactions();
    let mut expected = Vec::new();
    for (id, literal, amount, time) in operations {
        let value = literal.unwrap_or("null");
        let date = time.map_or_else(
            || "cast(null as date)".into(),
            |t| format!("to_date('{t}','{MASK}')"),
        );
        let sql = format!("insert into ledger values (:id,cast({value} as number(5,2)),{date})");
        let (stmt, _) = a.prepare_v7(&sql).unwrap();
        assert_eq!(
            a.execute_prepared(stmt, &[Value::Number(id)]),
            Ok(Outcome::Affected(1))
        );
        a.release_stmt(stmt);
        expected.push(vec![
            ResultValue::Number(id),
            amount.map_or(ResultValue::Null, ResultValue::Decimal),
            time.map_or(ResultValue::Null, |t| {
                ResultValue::Date(Date::parse(t, MASK).unwrap())
            }),
        ]);
    }
    assert!(read(&mut a) == expected);
    assert!(read(&mut b).is_empty());
    a.commit().unwrap();
    let stmt = b.prepare("select * from ledger order by id").unwrap();
    let snapshot = b.execute_result(stmt, &[]).unwrap();
    let mut before = b.fetch_result(snapshot, 3).unwrap();
    a.savepoint("keep").unwrap();
    assert_eq!(
        change(
            &mut a,
            "update ledger set amount=cast(-12.305 as number(5,2)) where id>0"
        ),
        Ok(Outcome::Affected(10))
    );
    assert!(read(&mut a)
        .iter()
        .all(|row| row[1] == ResultValue::Decimal(-1231)));
    assert_eq!(
        change(&mut a, "delete from ledger where id>0"),
        Ok(Outcome::Affected(10))
    );
    assert!(read(&mut a).is_empty());
    a.rollback_to("keep").unwrap();
    assert!(read(&mut a) == expected);
    assert_eq!(
        change(&mut a, "update ledger set occurred_at=null where id>0"),
        Ok(Outcome::Affected(10))
    );
    a.rollback().unwrap();
    assert!(read(&mut a) == expected);
    assert_eq!(
        change(&mut a, "delete from ledger where id>0"),
        Ok(Outcome::Affected(10))
    );
    assert!(read(&mut b) == expected);
    a.commit().unwrap();
    before.extend(b.fetch_result(snapshot, 10).unwrap());
    assert!(before == expected);
    assert!(read(&mut b).is_empty());
}

#[test]
fn failed_assignments_leave_rows_and_savepoint_intact() {
    let (mut s, mut other) = sessions();
    s.enable_transactions();
    s.execute_insert("insert into ledger values (1,null,null)", &[])
        .unwrap();
    s.execute_insert("insert into ledger values (2,null,null)", &[])
        .unwrap();
    s.savepoint("keep").unwrap();
    let before = read(&mut s);
    for (expr, error) in [
        ("cast(999.995 as number(5,2))", "NUMERIC_OVERFLOW"),
        ("cast(-999.995 as number(6,2))", "NUMERIC_OVERFLOW"),
        ("cast(999.995 as number(6,3))", "NUMERIC_OVERFLOW"),
        ("cast(null as date)", "TYPE_MISMATCH"),
    ] {
        for sql in [
            format!("insert into ledger values (3,{expr},null)"),
            format!("update ledger set amount={expr} where id>0"),
        ] {
            assert_eq!(change(&mut s, &sql).unwrap_err().code(), error);
            assert!(read(&mut s) == before);
        }
    }
    assert_eq!(change(&mut s,"update ledger set occurred_at=to_date('1900-02-29 12:00:00','YYYY-MM-DD HH24:MI:SS') where id>0").unwrap_err().code(),"INVALID_DATE");
    s.rollback_to("keep").unwrap();
    s.commit().unwrap();
    assert!(read(&mut other) == before);
}

#[test]
fn decimal_bounds_check_scale_before_planning() {
    let (mut s, _) = sessions();
    s.execute_insert(
        "insert into ledger values (1,cast(-1.005 as number(5,2)),null)",
        &[],
    )
    .unwrap();
    let sql = "select id from ledger where amount < cast(-1 as number(4,2))";
    let (id, _) = s.prepare_v7(sql).unwrap();
    let (cursor, nodes) = s.analyze(id, &[]).unwrap();
    assert!(matches!(nodes[0].operation, Operation::IndexRange { .. }));
    assert_eq!(s.fetch(cursor, 1).unwrap(), [[Value::Number(1)]]);
    // Допустимая точность границы может превышать точность колонки.
    let sql = "select id from ledger where amount < cast(1000 as number(6,2))";
    let id = s.prepare(sql).unwrap();
    let (cursor, _) = s
        .analyze_with_access(id, &[], AccessPath::IndexRange)
        .unwrap();
    assert_eq!(s.fetch(cursor, 1).unwrap(), [[Value::Number(1)]]);
    for bound in ["cast(-1 as number(4,3))", "cast(null as number(5,1))"] {
        let sql = format!("select id from ledger where amount < {bound}");
        assert_eq!(s.prepare(&sql).unwrap_err().code(), "TYPE_MISMATCH");
        for path in [
            AccessPath::Auto,
            AccessPath::TableScan,
            AccessPath::IndexRange,
        ] {
            assert_eq!(
                s.explain_with_access(&sql, path).unwrap_err().code(),
                "TYPE_MISMATCH"
            );
        }
        assert_eq!(
            s.prepare_dml(&format!("delete from ledger where amount < {bound}"))
                .unwrap_err()
                .code(),
            "TYPE_MISMATCH"
        );
    }
    assert_eq!(
        change(
            &mut s,
            "delete from ledger where amount=cast(-1.01 as number(5,2))"
        ),
        Ok(Outcome::Affected(1))
    );
}

#[test]
fn not_null_and_bind_rules_apply_before_modification() {
    let (mut s, _) = sessions();
    s.execute_ddl("create table strict_t(n number(5,2) not null, d date not null)")
        .unwrap();
    let date = "to_date('2000-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";
    let number = "cast(1.2 as number(2,1))";
    for (n, d) in [
        ("null", date),
        ("cast(null as number(5,2))", date),
        (number, "null"),
        (number, "cast(null as date)"),
    ] {
        let sql = format!("insert into strict_t values ({n},{d})");
        assert_eq!(s.execute_insert(&sql, &[]).unwrap_err().code(), "NOT_NULL");
    }
    s.execute_insert(
        &format!("insert into strict_t values ({number},{date})"),
        &[],
    )
    .unwrap();
    let table = s.table("strict_t").unwrap();
    let snapshot = s.row_snapshot(&table).unwrap();
    assert_eq!(snapshot.scan().len(), 1);
    let row = snapshot.scan().next().unwrap();
    assert!(matches!(&row[0],Value::Decimal(n) if i128::from(n)==120));
    for column in ["n", "d"] {
        let sql = format!("update strict_t set {column}=:v where d={date}");
        let plan = s.prepare_dml(&sql).unwrap();
        assert_eq!(
            s.execute_dml(&plan, &[Value::Null]).unwrap_err().code(),
            "NOT_NULL"
        );
        for value in row {
            let result = s.execute_dml(&plan, std::slice::from_ref(value));
            if column == "d" && matches!(value, Value::Date(_)) {
                assert_eq!(result.unwrap(), 1);
            } else {
                assert_eq!(result.unwrap_err().code(), "TYPE_MISMATCH");
            }
        }
    }
    assert_eq!(
        s.execute_insert("insert into strict_t values (:n,:d)", row)
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
    assert!(s.row_snapshot(&table).unwrap().scan().eq(snapshot.scan()));
}

#[test]
fn mixed_transaction_preserves_extremes_and_midnight() {
    let (mut s, other) = sessions();
    s.execute_ddl("create table extremes(d date, n number(38,0), f number(38,38))")
        .unwrap();
    s.execute_ddl("create table plain(n number)").unwrap();
    s.enable_transactions();
    let limit = 10i128.pow(38) - 1;
    let wide = other.table("extremes").unwrap();
    let plain = other.table("plain").unwrap();
    for sign in ["-", ""] {
        let sql = format!("insert into extremes values (to_date('2024-02-29 23:59:59','{MASK}'), cast({sign}{limit}.4 as number(38,0)),cast({sign}0.{limit} as number(38,38)))");
        s.execute_insert(&sql, &[]).unwrap();
    }
    s.execute_insert("insert into plain values (1)", &[])
        .unwrap();
    assert_eq!(other.row_snapshot(&plain).unwrap().scan().len(), 0);
    assert_eq!(other.row_snapshot(&wide).unwrap().scan().len(), 0);
    s.commit().unwrap();
    assert_eq!(other.row_snapshot(&plain).unwrap().scan().len(), 1);
    let snapshot = other.row_snapshot(&wide).unwrap();
    assert_eq!(snapshot.scan().len(), 2);
    for (row, expected) in snapshot.scan().zip([-limit, limit]) {
        for cell in &row[1..] {
            assert!(matches!(cell,Value::Decimal(n) if i128::from(n)==expected));
        }
    }
    for sql in [
        format!(
            "update extremes set f=cast({limit} as number(38,0)) where n>cast(0 as number(1,0))"
        ),
        format!(
            "update extremes set n=cast(-{limit}.5 as number(38,0)) where n<cast(0 as number(1,0))"
        ),
    ] {
        assert_eq!(change(&mut s, &sql).unwrap_err().code(), "NUMERIC_OVERFLOW");
    }
    let midnight = format!("to_date('2024-03-01 00:00:00','{MASK}')");
    let sql = format!("update extremes set d={midnight} where n>cast(0 as number(1,0))");
    assert_eq!(change(&mut s, &sql), Ok(Outcome::Affected(1)));
    assert!(other
        .row_snapshot(&wide)
        .unwrap()
        .scan()
        .eq(snapshot.scan()));
    s.commit().unwrap();
    let sql = format!("select * from extremes where d>={midnight}");
    let id = s.prepare(&sql).unwrap();
    let (cursor, plan) = s.analyze(id, &[]).unwrap();
    assert!(matches!(plan[0].operation, Operation::IndexRange { .. }));
    assert_eq!(plan[0].actual.unwrap().reads, 1);
    let rows = s.fetch(cursor, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(matches!(&rows[0][0],Value::Date(d) if *d==Date::new(2024,3,1,0,0,0).unwrap()));
    assert!(matches!(&rows[0][1],Value::Decimal(n) if i128::from(n)==limit));
    assert!(matches!(&rows[0][2],Value::Decimal(n) if i128::from(n)==limit));
    assert!(snapshot
        .scan()
        .all(|row| matches!(row[0],Value::Date(d) if d.day()==29)));
    let (scan, plan) = s
        .analyze_with_access(id, &[], AccessPath::TableScan)
        .unwrap();
    assert!(matches!(plan[0].operation, Operation::TableScan(_)));
    assert_eq!(plan[0].actual.unwrap().reads, 2);
    assert_eq!(s.fetch(scan, 10).unwrap(), rows);
}

#[test]
fn target_rounding_and_predicate_bounds_are_distinct() {
    let (mut s, _) = sessions();
    for (id, n) in [(1, "12.305"), (2, "-12.305"), (3, "0.004")] {
        s.execute_insert(
            &format!("insert into ledger values ({id},cast({n} as number(6,3)),null)"),
            &[],
        )
        .unwrap();
    }
    let rows = read(&mut s);
    assert_eq!(rows.len(), 3);
    for (row, expected) in rows.iter().zip([1231, -1231, 0]) {
        assert!(row[1] == ResultValue::Decimal(expected));
    }
    let sql = "delete from ledger where amount < cast(1000 as number(6,2))";
    assert_eq!(change(&mut s, sql), Ok(Outcome::Affected(3)));
    for sql in [
        "delete from ledger where amount=cast(0 as number(1,0))",
        "update ledger set amount=null where occurred_at=cast(null as number(5,2))",
        "delete from ledger where amount=:n",
    ] {
        assert_eq!(s.prepare_dml(sql).unwrap_err().code(), "TYPE_MISMATCH");
    }
}

#[test]
fn mixed_projection_reserves_exactly_two_mib_until_close() {
    let (mut s, _) = sessions();
    s.execute_ddl(
        "create table mixed(id number primary key, n number(2,1), d date, s varchar2(4000))",
    )
    .unwrap();
    let (insert,_) = s.prepare_statement("insert into mixed values (:id,cast(1 as number(2,1)),to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS'),:s)").unwrap();
    // Пять ячеек, две проекции коэффициента. В x86 оба хранятся отдельно.
    let extra = if cfg!(target_pointer_width = "32") {
        32
    } else {
        0
    };
    let len = 4096 - size_of::<Vec<Value>>() - 5 * size_of::<Value>() - extra;
    for id in 1..=512 {
        assert_eq!(
            s.execute_prepared(insert, &[Value::Number(id), Value::Text("x".repeat(len))]),
            Ok(Outcome::Affected(1))
        );
    }
    let all = s.prepare("select id,n,d,n,s from mixed").unwrap();
    let one = s
        .prepare_additional("select n from mixed where id=1")
        .unwrap();
    let full = s.execute_result(all, &[]).unwrap();
    assert_eq!(
        s.execute_result(one, &[]).unwrap_err().code(),
        "RESULT_LIMIT"
    );
    assert_eq!(s.fetch_result(full, 512).unwrap().len(), 512);
    assert!(s.close_cursor(full));
    let cursor = s.execute_result(one, &[]).unwrap();
    assert!(s.fetch_result(cursor, 1).unwrap() == [[ResultValue::Decimal(10)]]);
}

#[test]
fn direct_insert_checks_binds_before_row_width() {
    for db in [Database::new().unwrap(), Database::new_typed().unwrap()] {
        let mut s = Instance::new(db).unwrap().open_session().unwrap();
        s.execute_ddl("create table t (id number, label varchar2(10))")
            .unwrap();
        let sql = "insert into t values (:label)";
        for (args, error) in [
            (vec![], "BIND_COUNT"),
            (vec![Value::Text("x".repeat(4001))], "STRING_LENGTH"),
            (vec![Value::Null], "COLUMN_COUNT"),
        ] {
            assert_eq!(s.execute_insert(sql, &args).unwrap_err().code(), error);
        }
    }
}
