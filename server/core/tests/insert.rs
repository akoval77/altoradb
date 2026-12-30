use altora_core::{Database, Instance, RowSnapshot, Session, Table, Value, Value::*};

const CREATE: &str =
    "create table app.t (id number primary key, label varchar2(8), grp number not null)";
const INSERT: &str = "insert into app.t values (:id, :label, :grp)";

fn sessions() -> (Session, Session) {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = instance.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    (a, instance.open_session().unwrap())
}

fn text(s: &str) -> Value {
    Text(s.into())
}

fn check_scan(snapshot: &RowSnapshot, expected: &[&[Value]]) {
    let mut actual: Vec<_> = snapshot.scan().collect();
    actual.sort();
    let mut expected = expected.to_vec();
    expected.sort();
    assert_eq!(actual, expected);
}

#[test]
fn failures_leave_rows_and_index_intact() {
    let (mut a, b) = sessions();
    let table = b.table("app.t").unwrap();
    let first = [Number(1), text("ёж"), Number(7)];
    let second = [Number(2), Null, Number(7)];
    let one = a.execute_insert(INSERT, &first).unwrap();
    let two = a.execute_insert(INSERT, &second).unwrap();
    assert_ne!(one, two);
    let old = b.row_snapshot(&table).unwrap();
    let check = || {
        for (row, id) in [(&first, one), (&second, two)] {
            assert_eq!(
                b.row_by_key(&table, &row[0]).unwrap(),
                Some((id, row.to_vec()))
            );
        }
        assert_eq!(b.row_by_key(&table, &Number(3)).unwrap(), None);
        check_scan(&b.row_snapshot(&table).unwrap(), &[&first, &second]);
    };
    check();
    assert_eq!(
        b.row_by_key(&table, &text("")).unwrap_err().code(),
        "NOT_NULL"
    );
    for (binds, code) in [
        (vec![Number(1), text("зам"), Number(8)], "DUPLICATE_KEY"),
        (vec![Null, text("x"), Number(7)], "NOT_NULL"),
        (vec![Number(3), text("x"), Null], "NOT_NULL"),
        (vec![Number(3), text("x"), text("7")], "TYPE_MISMATCH"),
        (vec![Number(3), Number(7), Number(7)], "TYPE_MISMATCH"),
        (vec![Number(3), text("яяяяя"), Number(7)], "STRING_LENGTH"),
        (vec![Number(3), Null], "BIND_COUNT"),
        (vec![Number(3), Null, Number(7), Null], "BIND_COUNT"),
    ] {
        assert_eq!(a.execute_insert(INSERT, &binds).unwrap_err().code(), code);
        check();
    }
    for (sql, code) in [
        (
            "insert into app.t values(3,null,7); drop table app.t",
            "SYNTAX",
        ),
        ("insert into app.t values(3,null)", "COLUMN_COUNT"),
        ("insert into app.t values(3,null,7,8)", "COLUMN_COUNT"),
        (
            "insert into app.t values(3,null,9223372036854775808)",
            "NUMERIC_OVERFLOW",
        ),
        ("insert into missing values(1)", "NO_TABLE"),
    ] {
        assert_eq!(a.execute_insert(sql, &[]).unwrap_err().code(), code);
        check();
    }
    let third = [Number(3), text("яяяя"), Number(7)];
    let three = a.execute_insert(INSERT, &third).unwrap();
    assert_eq!(
        b.row_by_key(&table, &Number(3)).unwrap(),
        Some((three, third.to_vec()))
    );
    let mut reader = old.scan();
    let start = reader.next().unwrap();
    check_scan(&old, &[&first, &second]);
    assert_eq!(old.scan().next(), Some(start));
    assert_eq!(reader.count(), 1);
    check_scan(&b.row_snapshot(&table).unwrap(), &[&third, &first, &second]);
}

#[test]
fn one_winner_per_key_under_concurrent_inserts() {
    let (mut a, mut b) = sessions();
    let barrier = std::sync::Barrier::new(2);
    let insert = |s: &mut Session, label: &str| {
        let row = vec![Number(1), text(label), Number(8)];
        barrier.wait();
        (s.execute_insert(INSERT, &row), row)
    };
    let mut results = std::thread::scope(|scope| {
        let worker = scope.spawn(|| insert(&mut a, "A"));
        [insert(&mut b, "B"), worker.join().unwrap()]
    });
    results.sort_by_key(|(result, _)| result.is_err());
    let [(winner, row), (loser, _)] = results;
    assert_eq!(loser.unwrap_err().code(), "DUPLICATE_KEY");
    let table = b.table("app.t").unwrap();
    check_scan(&b.row_snapshot(&table).unwrap(), &[&row]);
    assert_eq!(
        b.row_by_key(&table, &Number(1)).unwrap(),
        Some((winner.unwrap(), row))
    );
}

#[test]
fn text_key_uses_real_metadata_and_rejects_empty_strings() {
    let (mut a, b) = sessions();
    a.execute_ddl("create table t (n number, label varchar2(3), primary key(label))")
        .unwrap();
    let t = b.table("t").unwrap();
    let id = a
        .execute_insert("insert into t values (NULL, 'a''b')", &[])
        .unwrap();
    for (key, code) in [
        (text("a'b"), "DUPLICATE_KEY"),
        (text(""), "NOT_NULL"),
        (Null, "NOT_NULL"),
        (Number(1), "TYPE_MISMATCH"),
        (text("ёж"), "STRING_LENGTH"),
    ] {
        assert_eq!(
            a.execute_insert("insert into t values(1,:key)", &[key])
                .unwrap_err()
                .code(),
            code
        );
    }
    let spoof = Table {
        id: t.id,
        version: t.version,
        schema: t.schema.clone(),
        name: t.name.clone(),
        columns: vec![],
    };
    let row = [Null, text("a'b")];
    assert_eq!(
        b.row_by_key(&spoof, &row[1]).unwrap(),
        Some((id, row.to_vec()))
    );
    assert_eq!(
        b.row_by_key(&spoof, &Number(1)).unwrap_err().code(),
        "TYPE_MISMATCH"
    );
    check_scan(&b.row_snapshot(&spoof).unwrap(), &[&row]);
}

#[test]
fn heap_accepts_duplicates_nulls_and_case_insensitive_binds() {
    let (mut a, b) = sessions();
    a.execute_ddl("create table heap(a number, b varchar2(2), c number)")
        .unwrap();
    let t = b.table("heap").unwrap();
    let sql = "/* :skip */ InSeRt Into heap values (:x, :s, :X); -- :y";
    let id = a
        .execute_insert(sql, &[Number(i64::MIN), text("")])
        .unwrap();
    let other = a
        .execute_insert(
            "insert into altora.heap values (-9223372036854775808, '', -9223372036854775808)",
            &[],
        )
        .unwrap();
    assert_ne!(id, other);
    a.execute_insert(sql, &[Null, Null]).unwrap();
    let row = [Number(i64::MIN), Null, Number(i64::MIN)];
    check_scan(
        &b.row_snapshot(&t).unwrap(),
        &[&row, &row, &[Null, Null, Null]],
    );
    assert_eq!(
        b.row_by_key(&t, &Number(0)).unwrap_err().code(),
        "NO_PRIMARY_KEY"
    );
}

fn assert_stale(s: &Session, table: &Table) {
    assert_eq!(
        s.row_by_key(table, &Number(1)).unwrap_err().code(),
        "STALE_TABLE"
    );
    assert_eq!(s.row_snapshot(table).unwrap_err().code(), "STALE_TABLE");
}

#[test]
fn snapshots_outlive_drop_but_handles_check_table_identity_and_version() {
    let (mut a, b) = sessions();
    let t = b.table("app.t").unwrap();
    let (other, _) = sessions();
    assert_stale(&other, &t);
    let wrong = Table {
        id: t.id,
        version: t.version + 1,
        schema: t.schema.clone(),
        name: t.name.clone(),
        columns: t.columns.clone(),
    };
    assert_stale(&b, &wrong);
    let old = [Number(1), Null, Number(7)];
    let id = a.execute_insert(INSERT, &old).unwrap();
    a.execute_ddl("create table other (x number)").unwrap();
    let snapshot = b.row_snapshot(&t).unwrap();
    a.execute_ddl("drop table app.t").unwrap();
    assert_stale(&b, &t);
    a.execute_ddl(CREATE).unwrap();
    assert_stale(&b, &t);
    let new = b.table("app.t").unwrap();
    check_scan(&b.row_snapshot(&new).unwrap(), &[]);
    assert_eq!(b.row_by_key(&new, &Number(1)).unwrap(), None);
    let replacement = [Number(1), text("new"), Number(8)];
    assert_ne!(id, a.execute_insert(INSERT, &replacement).unwrap());
    check_scan(&snapshot, &[&old]);
    check_scan(&b.row_snapshot(&new).unwrap(), &[&replacement]);
}
