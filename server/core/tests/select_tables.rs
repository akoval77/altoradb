use altora_core::{ColumnType, Database, Instance, Session, StatementId, Value};
use Value::{Null, Number, Text};

const CREATE: &str =
    "CREATE TABLE app.t (id NUMBER PRIMARY KEY, label VARCHAR2(8), grp NUMBER NOT NULL)";
const QUERY: &str = "SELECT label, id FROM app.t WHERE grp = :g ORDER BY id DESC";

fn sessions() -> (Session, Session) {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = instance.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    (a, instance.open_session().unwrap())
}

fn check_metadata(s: &Session, id: StatementId) {
    let d = s.describe(id).unwrap();
    let t = s.table("app.t").unwrap();
    assert_eq!(d.columns, ["LABEL", "ID"]);
    assert_eq!(
        d.column_types,
        [t.columns[1].column_type, t.columns[0].column_type]
    );
    assert_eq!(
        d.column_types,
        [ColumnType::Varchar2(8), ColumnType::Number]
    );
    assert_eq!(d.params, ["G"]);
}

#[test]
fn resolve_before_execute() {
    let (mut a, mut b) = sessions();
    let id = b.prepare(QUERY).unwrap();
    populate(&mut a);
    let cursor = b.execute(id, &[7]).unwrap();
    check_metadata(&b, id);
    for sql in [
        "select absent from app.t",
        "select id from app.t where absent = :p",
        "select id from app.t order by absent",
    ] {
        assert_eq!(
            b.prepare_additional(sql).unwrap_err().code(),
            "UNKNOWN_NAME"
        );
    }
    check_metadata(&b, id);
    assert_eq!(b.fetch(cursor, 1).unwrap(), expected(201, 201));
}

#[test]
fn dispatch_keeps_builtins_and_rejects_incomplete_queries() {
    let (_, mut b) = sessions();
    for sql in [
        "select user from dual",
        "select count(*) from sys.dual",
        "select banner from v$version",
        "select * from sys.v$version",
        "select 1 from dual union all select 2 from dual order by 1",
    ] {
        let p = b.prepare(sql).unwrap();
        let mut expected = altora_core::prepare(sql)
            .unwrap()
            .execute_typed(&[])
            .unwrap();
        let c = b.execute(p, &[]).unwrap();
        assert_eq!(b.fetch(c, 10).unwrap(), expected.fetch(10).unwrap());
    }
    for sql in [
        "select 'from app.t'",
        "select 1 /* from app.t */",
        "select from",
        "select count(*) from other.dual",
        "select banner from dual",
    ] {
        assert_eq!(
            b.prepare(sql).unwrap_err(),
            altora_core::prepare(sql).err().unwrap(),
            "{sql}"
        );
    }
}

fn populate(s: &mut Session) {
    for id in (1..=202).step_by(2).chain((2..=202).step_by(2)) {
        s.execute_insert(
            "insert into app.t values (:id, :label, :grp)",
            &[
                Number(id),
                Text("x".into()),
                Number(if id == 202 { 8 } else { 7 }),
            ],
        )
        .unwrap();
    }
}

fn expected(low: i64, high: i64) -> Vec<Vec<Value>> {
    (low..=high)
        .rev()
        .map(|n| vec![Text("x".into()), Number(n)])
        .collect()
}

#[test]
fn paged_result_and_empty_rerun() {
    let (mut a, mut b) = sessions();
    let id = b.prepare(QUERY).unwrap();
    check_metadata(&b, id);
    populate(&mut a);
    let cursor = b.execute(id, &[7]).unwrap();
    check_metadata(&b, id);
    for limit in [0, 1025] {
        assert_eq!(b.fetch(cursor, limit).unwrap_err().code(), "FETCH_LIMIT");
    }
    assert_eq!(b.fetch(cursor, 100).unwrap(), expected(102, 201));
    assert_eq!(b.fetch(cursor, 100).unwrap(), expected(2, 101));
    assert_eq!(b.fetch(cursor, 100).unwrap(), expected(1, 1));
    for _ in 0..2 {
        assert!(b.fetch(cursor, 100).unwrap().is_empty());
    }
    let empty = b.execute(id, &[9]).unwrap();
    assert!(b.fetch(empty, 100).unwrap().is_empty());
    check_metadata(&b, id);
}

#[test]
fn stale_plan_and_live_cursor_after_drop() {
    let (mut a, mut b) = sessions();
    populate(&mut a);
    let p = b.prepare_additional(QUERY).unwrap();
    let q = b.prepare_additional(QUERY).unwrap();
    let first = b.execute(p, &[7]).unwrap();
    assert_eq!(b.fetch(first, 100).unwrap(), expected(102, 201));
    a.execute_ddl("create table other (n number)").unwrap();
    let second = b.execute(q, &[7]).unwrap();
    a.execute_ddl("drop table app.t").unwrap();
    a.execute_ddl(CREATE).unwrap();
    assert_eq!(b.execute(q, &[7]).unwrap_err().code(), "STALE_TABLE");
    assert_eq!(b.current_cursor(q), None);
    assert_eq!(b.fetch(second, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(b.fetch(first, 1024).unwrap(), expected(1, 101));
    let fresh = b.prepare_additional(QUERY).unwrap();
    let cursor = b.execute(fresh, &[7]).unwrap();
    assert!(b.fetch(cursor, 1).unwrap().is_empty());
}

#[test]
fn table_and_builtin_plans_share_slots_but_not_cursors() {
    let (mut a, mut b) = sessions();
    populate(&mut a);
    let p = b.prepare(QUERY).unwrap();
    let q = b
        .prepare_additional("select 'from app.t' from /* from app.t */ sys.dual")
        .unwrap();
    let old = b.execute(p, &[7]).unwrap();
    let dual = b.execute(q, &[]).unwrap();
    assert_eq!(b.execute(p, &[]).unwrap_err().code(), "BIND_COUNT");
    assert_eq!(b.cursor_id(old.number()).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(b.fetch(dual, 1).unwrap(), [[Text("from app.t".into())]]);
    let current = b.execute(p, &[8]).unwrap();
    assert_eq!(b.fetch(current, 1).unwrap(), expected(202, 202));
    for _ in 2..16 {
        b.prepare_additional(QUERY).unwrap();
    }
    assert_eq!(
        b.prepare_additional(QUERY).unwrap_err().code(),
        "STATEMENT_LIMIT"
    );
    assert!(b.close_cursor(current));
    assert_eq!(
        b.prepare_additional(QUERY).unwrap_err().code(),
        "STATEMENT_LIMIT"
    );
    assert!(b.release_stmt(p));
    b.prepare_additional(QUERY).unwrap();
    assert!(b.prepare("select missing from app.t").is_err());
    for stmt in [p, q] {
        assert_eq!(
            b.statement_id(stmt.number()).unwrap_err().code(),
            "NO_STATEMENT"
        );
    }
    assert_eq!(b.cursor_id(dual.number()).unwrap_err().code(), "NO_CURSOR");
}

#[test]
fn filters_ordering_and_nulls() {
    let (mut a, mut b) = sessions();
    a.execute_ddl("create table t (n number, s varchar2(10))")
        .unwrap();
    for row in [
        [Number(2), Text("a'b".into())],
        [Null, Text("ёж".into())],
        [Number(-1), Null],
    ] {
        a.execute_insert("insert into t values (:n, :s)", &row)
            .unwrap();
    }
    for (sql, rows) in [
        (
            "select /* from dual */ s from t order by n asc;",
            vec![Null, Text("a'b".into()), Text("ёж".into())],
        ),
        ("select n from t where s = 'a''b'", vec![Number(2)]),
        (
            "select n from t where n >= -1 order by 1",
            vec![Number(-1), Number(2)],
        ),
        ("select n from t where n <> 2", vec![Number(-1)]),
        ("select n from t where n < 0", vec![Number(-1)]),
        ("select n from t where n <= -1", vec![Number(-1)]),
        ("select n from t where n > 0", vec![Number(2)]),
        ("select n from t where n != -1", vec![Number(2)]),
        ("select n from t where s = ''", vec![]),
    ] {
        let p = b.prepare(sql).unwrap();
        let c = b.execute(p, &[]).unwrap();
        assert_eq!(
            b.fetch(c, 10).unwrap(),
            rows.into_iter().map(|v| vec![v]).collect::<Vec<_>>(),
            "{sql}"
        );
    }
    let p = b.prepare("select * from altora.t order by n desc").unwrap();
    assert_eq!(b.describe(p).unwrap().columns, ["N", "S"]);
    let c = b.execute(p, &[]).unwrap();
    assert_eq!(b.fetch(c, 1).unwrap(), [[Null, Text("ёж".into())]]);
    for (sql, code) in [
        ("select * from absent", "NO_TABLE"),
        ("select n from t where s = :x", "TYPE_MISMATCH"),
        ("select n from t where n = '7'", "TYPE_MISMATCH"),
        ("select n from t order by 2", "ORDER_POSITION"),
        ("select n from t; select * from dual", "SYNTAX"),
        ("select * from t where n > = 2", "SYNTAX"),
        ("select * from t where n == 2", "SYNTAX"),
        ("select * from t where n ! 2", "SYNTAX"),
        ("select * from t where n <= 1 <= 3", "SYNTAX"),
        ("select * from t where n !> 1", "SYNTAX"),
    ] {
        assert_eq!(b.prepare(sql).unwrap_err().code(), code, "{sql}");
    }
}

#[test]
fn projected_bytes_are_reserved_until_cursor_or_plan_is_closed() {
    let (mut a, mut b) = sessions();
    a.execute_ddl("create table wide (grp number, payload varchar2(4000))")
        .unwrap();
    for grp in [1, 2] {
        let row = [Number(grp), Text("x".repeat(4000))];
        for _ in 0..300 {
            a.execute_insert("insert into wide values (:grp,:s)", &row)
                .unwrap();
        }
    }
    let sql = "select payload from wide where grp = :g";
    let p = b.prepare(sql).unwrap();
    let q = b.prepare_additional(sql).unwrap();
    let other = a.prepare(sql).unwrap();
    a.execute(other, &[1]).unwrap();
    b.execute(p, &[1]).unwrap();
    let c = b.execute(p, &[1]).unwrap();
    assert_eq!(b.execute(q, &[2]).unwrap_err().code(), "RESULT_LIMIT");
    assert_eq!(b.current_cursor(q), None);
    assert_eq!(b.fetch(c, 300).unwrap().len(), 300);
    assert!(b.fetch(c, 1).unwrap().is_empty());
    assert_eq!(b.execute(q, &[2]).unwrap_err().code(), "RESULT_LIMIT");
    assert!(b.close_cursor(c));
    b.execute(q, &[2]).unwrap();
    assert_eq!(b.execute(p, &[1]).unwrap_err().code(), "RESULT_LIMIT");
    assert!(b.release_stmt(q));
    b.execute(p, &[1]).unwrap();
    let empty = b.execute(p, &[3]).unwrap();
    assert!(b.fetch(empty, 1).unwrap().is_empty());
    let all = b.prepare("select payload from wide").unwrap();
    assert_eq!(b.execute(all, &[]).unwrap_err().code(), "RESULT_LIMIT");
    let narrow = b.prepare_additional("select grp from wide").unwrap();
    let c = b.execute(narrow, &[]).unwrap();
    assert_eq!(b.fetch(c, 1024).unwrap().len(), 600);
}
