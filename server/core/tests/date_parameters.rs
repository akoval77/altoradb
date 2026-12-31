use altora_core::{
    Database, Date, Instance, Outcome, Session,
    Value::{self, Null, Number, Text},
};

const INSERT: &str = "insert into events values (:id, :stamp)";
const UPDATE: &str = "update events set stamp = :stamp where id = :id";

fn sessions() -> (Session, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut writer = db.open_session().unwrap();
    writer
        .execute_ddl("create table events (id number primary key, stamp date)")
        .unwrap();
    writer.enable_transactions();
    (writer, db.open_session().unwrap())
}

fn stamp(second: u8) -> Value {
    Value::Date(Date::new(2024, 2, 29, 23, 59, second).unwrap())
}

fn check_row(session: &mut Session, key: i64, expected: Option<Value>) {
    let (id, _) = session
        .prepare_v7("select id, stamp from events where id = :id")
        .unwrap();
    let Outcome::Cursor(cursor) = session.execute_prepared(id, &[Number(key)]).unwrap() else {
        panic!("expected a cursor");
    };
    let rows = session.fetch(cursor, 2).unwrap();
    match expected {
        Some(value) => assert!(rows == [[Number(key), value]]),
        None => assert!(rows.is_empty()),
    }
    assert!(session.release_stmt(id));
}

#[test]
fn insert_rebinds_date_and_null_and_publishes_only_on_commit() {
    let (mut writer, mut reader) = sessions();
    let (insert, _) = writer.prepare_v7(INSERT).unwrap();
    for (key, value) in [(1, stamp(58)), (2, Null), (3, stamp(59))] {
        assert_eq!(
            writer.execute_prepared(insert, &[Number(key), value.clone()]),
            Ok(Outcome::Affected(1))
        );
        check_row(&mut writer, key, Some(value));
        check_row(&mut reader, key, None);
    }
    writer.commit().unwrap();
    check_row(&mut reader, 1, Some(stamp(58)));
    check_row(&mut reader, 2, Some(Null));
    check_row(&mut reader, 3, Some(stamp(59)));
}

#[test]
fn update_rebinds_by_key_across_commit_and_rollback() {
    let (mut writer, mut reader) = sessions();
    let (insert, _) = writer.prepare_v7(INSERT).unwrap();
    for key in [1, 2] {
        assert_eq!(
            writer.execute_prepared(insert, &[Number(key), Null]),
            Ok(Outcome::Affected(1))
        );
    }
    writer.commit().unwrap();
    let (update, _) = writer.prepare_v7(UPDATE).unwrap();
    assert_eq!(
        writer.execute_prepared(update, &[stamp(58), Number(1)]),
        Ok(Outcome::Affected(1))
    );
    check_row(&mut reader, 1, Some(Null));
    writer.commit().unwrap();
    check_row(&mut reader, 1, Some(stamp(58)));
    for (key, value) in [(2, stamp(59)), (1, Null)] {
        assert_eq!(
            writer.execute_prepared(update, &[value.clone(), Number(key)]),
            Ok(Outcome::Affected(1))
        );
        check_row(&mut writer, key, Some(value));
    }
    check_row(&mut reader, 1, Some(stamp(58)));
    check_row(&mut reader, 2, Some(Null));
    writer.rollback().unwrap();
    check_row(&mut writer, 1, Some(stamp(58)));
    check_row(&mut writer, 2, Some(Null));
}

#[test]
fn invalid_parameters_leave_pending_rows_intact() {
    let (mut writer, mut reader) = sessions();
    let (insert, _) = writer.prepare_v7(INSERT).unwrap();
    let (update, _) = writer.prepare_v7(UPDATE).unwrap();
    assert_eq!(
        writer.execute_prepared(insert, &[Number(1), stamp(59)]),
        Ok(Outcome::Affected(1))
    );
    for (plan, args, code) in [
        (insert, vec![Number(2)], "BIND_COUNT"),
        (insert, vec![Number(2), stamp(58), Null], "BIND_COUNT"),
        (update, vec![stamp(58)], "BIND_COUNT"),
        (update, vec![stamp(58), Number(1), Null], "BIND_COUNT"),
        (insert, vec![Number(2), Number(3)], "TYPE_MISMATCH"),
        (
            update,
            vec![Text("2024-02-29".into()), Number(1)],
            "TYPE_MISMATCH",
        ),
        (insert, vec![stamp(58), Null], "TYPE_MISMATCH"),
        (update, vec![stamp(58), stamp(59)], "TYPE_MISMATCH"),
    ] {
        assert_eq!(
            writer.execute_prepared(plan, &args).unwrap_err().code(),
            code
        );
        check_row(&mut writer, 1, Some(stamp(59)));
        check_row(&mut writer, 2, None);
    }
    assert_eq!(
        writer.execute_prepared(insert, &[Number(2), stamp(58)]),
        Ok(Outcome::Affected(1))
    );
    assert_eq!(
        writer.execute_prepared(update, &[stamp(59), Number(2)]),
        Ok(Outcome::Affected(1))
    );
    writer.commit().unwrap();
    check_row(&mut reader, 1, Some(stamp(59)));
    check_row(&mut reader, 2, Some(stamp(59)));
}

#[test]
fn direct_insert_and_prepared_writes_enforce_the_target_type() {
    let (mut writer, mut reader) = sessions();
    writer
        .execute_ddl("create table required (d date not null)")
        .unwrap();
    let sql = "insert into required values (:d)";
    let (insert, _) = writer.prepare_v7(sql).unwrap();
    assert_eq!(
        writer.execute_prepared(insert, &[Null]).unwrap_err().code(),
        "NOT_NULL"
    );
    assert_eq!(
        writer.execute_prepared(insert, &[stamp(59)]),
        Ok(Outcome::Affected(1))
    );
    writer.rollback().unwrap();
    assert_eq!(
        writer
            .execute_insert(INSERT, &[stamp(59), Null])
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
    writer
        .execute_insert(INSERT, &[Number(2), stamp(58)])
        .unwrap();
    check_row(&mut writer, 2, Some(stamp(58)));
    writer.rollback().unwrap();
    check_row(&mut writer, 2, None);
    check_row(&mut reader, 2, None);
}
