use altora_core::{
    Database, DecimalInput, DecimalType, Instance, Outcome, Parameter, ResultType,
    ResultValue::{Decimal, Null, Number},
    Session, Value,
};

fn number(c: i128, scale: i32) -> Parameter {
    Parameter::Decimal(DecimalInput::new(c, scale).unwrap())
}

fn sessions() -> (Session, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    a.execute_ddl(
        "create table nums (id number primary key, a number(4,1) not null, b number(5,2))",
    )
    .unwrap();
    a.enable_transactions();
    (a, db.open_session().unwrap())
}

const INSERT: &str = "insert into nums values (:id, :x, :x)";
const SELECT: &str = "select id,a,b from nums where id=:id";

fn check(s: &mut Session, key: i64, row: Option<(i128, Option<i128>)>) {
    let (stmt, _) = s.prepare_v7(SELECT).unwrap();
    let desc = s.describe_result(stmt).unwrap();
    assert!(
        desc.descriptors[1].data_type
            == ResultType::Decimal {
                precision: 4,
                scale: 1
            }
    );
    assert!(
        desc.descriptors[2].data_type
            == ResultType::Decimal {
                precision: 5,
                scale: 2
            }
    );
    let Outcome::Cursor(c) = s
        .execute_parameters(stmt, &[number(i128::from(key) * 10, 1)])
        .unwrap()
    else {
        panic!()
    };
    let result = s.fetch_result(c, 2).unwrap();
    match row {
        None => assert!(result.is_empty()),
        Some((a, b)) => assert!(result == [[Number(key), Decimal(a), b.map_or(Null, Decimal)]]),
    }
    assert!(s.release_stmt(stmt));
}

#[test]
fn one_source_per_name_rounds_independently_and_rebinds_across_sessions() {
    let (mut a, mut b) = sessions();
    let (insert, _) = a.prepare_v7(INSERT).unwrap();
    // A two-step conversion through the hundredths would change the tenths.
    for (key, input, expected) in [
        (1, number(1249, 3), (12, Some(125))),
        (2, number(-125, 2), (-13, Some(-125))),
        (3, number(1, -2), (1000, Some(10000))),
        (4, number(1, i32::MAX), (0, Some(0))),
        (5, Parameter::Value(Value::Number(9)), (90, Some(900))),
    ] {
        assert_eq!(
            a.execute_parameters(insert, &[number(key.into(), 0), input]),
            Ok(Outcome::Affected(1))
        );
        check(&mut a, key, Some(expected));
        check(&mut b, key, None);
    }
    a.commit().unwrap();
    check(&mut b, 1, Some((12, Some(125))));
    let (update, _) = a.prepare_v7("update nums set b=:x where id=:id").unwrap();
    assert_eq!(
        a.execute_parameters(update, &[Parameter::Value(Value::Null), number(1, 0)]),
        Ok(Outcome::Affected(1))
    );
    check(&mut a, 1, Some((12, None)));
    check(&mut b, 1, Some((12, Some(125))));
    a.rollback().unwrap();
    check(&mut a, 1, Some((12, Some(125))));
    assert_eq!(
        a.execute_parameters(update, &[number(-25, 3), number(100, 2)]),
        Ok(Outcome::Affected(1))
    );
    a.commit().unwrap();
    check(&mut b, 1, Some((12, Some(-3))));
}

#[test]
fn rejected_inputs_leave_no_partial_write_or_loss_of_pending_changes() {
    let (mut a, mut b) = sessions();
    let (insert, _) = a.prepare_v7(INSERT).unwrap();
    let raw = DecimalType::new(3, 1).unwrap().coefficient(5).unwrap();
    for value in [Value::Decimal(raw.clone()), Value::Number(5)] {
        assert_eq!(
            a.execute_prepared(insert, &[Value::Number(1), value])
                .unwrap_err()
                .code(),
            "TYPE_MISMATCH"
        );
    }
    a.execute_parameters(insert, &[number(1, 0), number(1, 0)])
        .unwrap();
    for (args, error) in [
        (vec![number(2, 0)], "BIND_COUNT"),
        (vec![number(2, 0), number(99995, 2)], "NUMERIC_OVERFLOW"),
        (vec![number(2, 0), number(-1, i32::MIN)], "NUMERIC_OVERFLOW"),
        (
            vec![number(2, 0), Parameter::Value(Value::Null)],
            "NOT_NULL",
        ),
        (
            vec![number(2, 0), Parameter::Value(Value::Decimal(raw))],
            "TYPE_MISMATCH",
        ),
    ] {
        assert_eq!(
            a.execute_parameters(insert, &args).unwrap_err().code(),
            error
        );
        check(&mut a, 2, None);
        check(&mut a, 1, Some((10, Some(100))));
        check(&mut b, 1, None);
    }
    a.execute_parameters(insert, &[number(2, 0), number(5, 1)])
        .unwrap();
    let (update, _) = a.prepare_v7("update nums set a=:x where id=:x").unwrap();
    for input in [number(119, 2), number(1, i32::MAX), number(1, i32::MIN)] {
        assert_eq!(
            a.execute_parameters(update, &[input]).unwrap_err().code(),
            "NUMERIC_OVERFLOW"
        );
    }
    check(&mut a, 2, Some((5, Some(50))));
    assert_eq!(
        a.execute_parameters(update, &[number(20, 1)]),
        Ok(Outcome::Affected(1))
    );
    a.commit().unwrap();
    check(&mut b, 2, Some((20, Some(50))));
}

#[test]
fn integral_keys_are_exact_in_filters_and_the_new_api_is_typed_only() {
    let (mut a, _) = sessions();
    let (insert, _) = a.prepare_v7(INSERT).unwrap();
    a.execute_parameters(insert, &[number(1, 0), number(1, 0)])
        .unwrap();
    let (query, _) = a.prepare_v7(SELECT).unwrap();
    let (delete, _) = a.prepare_v7("delete from nums where id=:n + :m").unwrap();
    assert_eq!(
        a.execute_parameters(query, &[number(11, 1)])
            .unwrap_err()
            .code(),
        "NUMERIC_OVERFLOW"
    );
    assert_eq!(
        a.execute_parameters(delete, &[number(5, 1), number(5, 1)])
            .unwrap_err()
            .code(),
        "NUMERIC_OVERFLOW"
    );
    check(&mut a, 1, Some((10, Some(100))));
    assert_eq!(
        a.execute_parameters(delete, &[number(20, 1), number(-1, 0)]),
        Ok(Outcome::Affected(1))
    );
    check(&mut a, 1, None);
    let mut plain = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    let (plan, _) = plain.prepare_v7("select :n from dual").unwrap();
    assert_eq!(
        plain
            .execute_parameters(plan, &[number(1, 0)])
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
}
