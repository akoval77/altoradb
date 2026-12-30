use altora_core::{ColumnType, Database, Instance, Value};
use Value::{Null, Number, Text};

const QUERY: &str = "select 1 as k, :delta + 10 as amount from dual
union all select 2, 20 from dual
union all select 3, 30 from dual
union all select 4, 40 from dual
union all select 5, 50 from dual
order by 1";

#[test]
fn sessions_read_independently() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = instance.open_session().unwrap();
    let mut b = instance.open_session().unwrap();
    assert_ne!(a.id(), b.id());
    assert_eq!(a.instance_id(), b.instance_id());
    assert_eq!(a.database_id(), b.database_id());

    let stmt_a = a.prepare(QUERY).unwrap();
    let stmt_b = b.prepare(QUERY).unwrap();
    for desc in [a.describe(stmt_a).unwrap(), b.describe(stmt_b).unwrap()] {
        assert_eq!(desc.columns, ["K", "AMOUNT"]);
        assert_eq!(desc.column_types, [ColumnType::Number, ColumnType::Number]);
        assert_eq!(desc.params, ["DELTA"]);
    }
    let cursor_a = a.execute(stmt_a, &[7]).unwrap();
    let cursor_b = b.execute(stmt_b, &[-3]).unwrap();
    assert_eq!(
        a.fetch(cursor_a, 2).unwrap(),
        [[Number(1), Number(17)], [Number(2), Number(20)]]
    );
    assert_eq!(
        b.fetch(cursor_b, 2).unwrap(),
        [[Number(1), Number(7)], [Number(2), Number(20)]]
    );

    assert_eq!(b.fetch(cursor_a, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(b.describe(stmt_a).unwrap_err().code(), "NO_STATEMENT");
    assert_eq!(b.execute(stmt_a, &[7]).unwrap_err().code(), "NO_STATEMENT");
    assert!(!b.close_cursor(cursor_a));
    assert!(!b.release_stmt(stmt_a));
    drop(a);

    assert_eq!(
        b.fetch(cursor_b, 2).unwrap(),
        [[Number(3), Number(30)], [Number(4), Number(40)]]
    );
    assert_eq!(b.fetch(cursor_b, 2).unwrap(), [[Number(5), Number(50)]]);
    assert!(b.fetch(cursor_b, 2).unwrap().is_empty());
    assert!(b.fetch(cursor_b, 1).unwrap().is_empty());
}

#[test]
fn replacement_and_failure_invalidate_only_owned_state() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut session = instance.open_session().unwrap();
    let stmt = session.prepare(QUERY).unwrap();
    let first = session.execute(stmt, &[7]).unwrap();
    let second = session.execute(stmt, &[-3]).unwrap();
    assert_eq!(session.fetch(first, 1).unwrap_err().code(), "NO_CURSOR");
    assert!(!session.close_cursor(first));
    for limit in [0, 1025] {
        assert_eq!(
            session.fetch(second, limit).unwrap_err().code(),
            "FETCH_LIMIT"
        );
    }
    assert_eq!(session.fetch(second, 1).unwrap(), [[Number(1), Number(7)]]);

    assert_eq!(session.execute(stmt, &[]).unwrap_err().code(), "BIND_COUNT");
    assert_eq!(session.fetch(second, 1).unwrap_err().code(), "NO_CURSOR");
    let retry = session.execute(stmt, &[7]).unwrap();
    assert_eq!(session.fetch(retry, 1).unwrap(), [[Number(1), Number(17)]]);

    let division = session.prepare("select 10 / :d from dual").unwrap();
    assert_eq!(session.fetch(retry, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(session.describe(stmt).unwrap_err().code(), "NO_STATEMENT");
    let previous = session.execute(division, &[1]).unwrap();
    assert_eq!(
        session.execute(division, &[0]).unwrap_err().code(),
        "DIVISION_BY_ZERO"
    );
    assert_eq!(session.fetch(previous, 1).unwrap_err().code(), "NO_CURSOR");
    let current = session.execute(division, &[2]).unwrap();
    assert_eq!(session.fetch(current, 1024).unwrap(), [[Number(5)]]);

    assert_eq!(session.prepare("select )").unwrap_err().code(), "SYNTAX");
    assert_eq!(
        session.describe(division).unwrap_err().code(),
        "NO_STATEMENT"
    );
    assert_eq!(session.fetch(current, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(
        session.execute(division, &[2]).unwrap_err().code(),
        "NO_STATEMENT"
    );

    let replacement = session.prepare(QUERY).unwrap();
    assert_ne!(replacement, stmt);
    let cursor = session.execute(replacement, &[7]).unwrap();
    for _ in 0..2 {
        assert!(!session.release_stmt(division));
    }
    assert_eq!(session.describe(replacement).unwrap().params, ["DELTA"]);
    assert_eq!(session.fetch(cursor, 1).unwrap(), [[Number(1), Number(17)]]);
    assert!(session.close_cursor(cursor));
    assert!(!session.close_cursor(cursor));
    assert_eq!(session.fetch(cursor, 1).unwrap_err().code(), "NO_CURSOR");
    let reopened = session.execute(replacement, &[-3]).unwrap();
    assert!(!session.close_cursor(cursor));
    assert_eq!(
        session.fetch(reopened, 1).unwrap(),
        [[Number(1), Number(7)]]
    );
    assert!(session.release_stmt(replacement));
    assert!(!session.release_stmt(replacement));
    assert_eq!(session.fetch(reopened, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(
        session.describe(replacement).unwrap_err().code(),
        "NO_STATEMENT"
    );
}

#[test]
fn typed_session_preserves_utf8_and_null() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut session = instance.open_session().unwrap();
    let sql = "select :v as n, '' as s from dual union all select 2, 'Я''🌍' from dual";
    let stmt = session.prepare(sql).unwrap();
    let desc = session.describe(stmt).unwrap();
    assert_eq!(desc.columns, ["N", "S"]);
    assert_eq!(
        desc.column_types,
        [ColumnType::Number, ColumnType::Varchar2(7)]
    );
    assert_eq!(desc.params, ["V"]);

    for n in [i64::MIN, i64::MAX] {
        let cursor = session.execute(stmt, &[n]).unwrap();
        assert_eq!(session.fetch(cursor, 1).unwrap(), [[Number(n), Null]]);
        assert_eq!(
            session.fetch(cursor, 2).unwrap(),
            [[Number(2), Text("Я'🌍".into())]]
        );
        assert!(session.fetch(cursor, 1).unwrap().is_empty());
    }
}

#[test]
fn concurrent_sessions_keep_distinct_handles_and_results() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let read = |delta| {
        let mut session = instance.open_session().unwrap();
        let stmt = session.prepare(QUERY).unwrap();
        let cursor = session.execute(stmt, &[delta]).unwrap();
        assert_eq!(
            session.fetch(cursor, 1).unwrap(),
            [[Number(1), Number(10 + delta)]]
        );
        (session.id(), stmt, cursor)
    };
    std::thread::scope(|scope| {
        let other = scope.spawn(|| read(7));
        let (a, stmt_a, cursor_a) = read(-3);
        let (b, stmt_b, cursor_b) = other.join().unwrap();
        assert_ne!(a, b);
        assert_ne!(stmt_a, stmt_b);
        assert_ne!(cursor_a, cursor_b);
    });
}
