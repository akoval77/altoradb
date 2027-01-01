use altora_core::{
    AccessPath::{IndexRange, TableScan},
    Counters, Database, DecimalInput, DecimalType, Descriptor, Instance, Nullability, Operation,
    Outcome, Parameter, PredicateOptions, ResultType,
    ResultValue::{Decimal, Null, Number},
    Session, Value,
};

fn session() -> Session {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl(
        "create table t (id number primary key, amount number(5,2), stamp date, label varchar2(5))",
    )
    .unwrap();
    s
}

#[test]
fn sum_empty_null_and_zero() {
    let mut s = session();
    let (id, _) = s.prepare_v7("select sum(amount) from t").unwrap();
    let desc = s.describe_result(id).unwrap();
    assert_eq!(desc.columns, ["SUM"]);
    assert_eq!(
        desc.descriptors,
        [Descriptor {
            data_type: ResultType::Decimal {
                precision: 38,
                scale: 2
            },
            nullability: Nullability::Nullable,
        }]
    );
    for (insert, value) in [
        (None, Null),
        (Some("1,null"), Null),
        (Some("2,cast(0 as number(5,2))"), Decimal(0)),
    ] {
        if let Some(row) = insert {
            s.execute_insert(&format!("insert into t values ({row}, null, null)"), &[])
                .unwrap();
        }
        let c = s.execute_result(id, &[]).unwrap();
        assert_eq!(s.fetch_result(c, 2).unwrap(), [[value]]);
        assert!(s.fetch_result(c, 1).unwrap().is_empty());
    }
}

#[test]
fn pair_in_select_order() {
    let mut s = session();
    for (sql, values) in [
        ("select sum(amount), count(*) from t", [Null, Number(0)]),
        ("select count(*), sum(amount) from t", [Number(0), Null]),
    ] {
        let (id, _) = s.prepare_v7(sql).unwrap();
        let c = s.execute_result(id, &[]).unwrap();
        assert_eq!(s.fetch_result(c, 2).unwrap(), [values]);
    }
}

#[test]
fn type_and_grammar_checks_run_before_execution() {
    let mut s = session();
    for (arg, code) in [
        ("id", "TYPE_MISMATCH"),
        ("stamp", "TYPE_MISMATCH"),
        ("label", "TYPE_MISMATCH"),
        ("missing", "UNKNOWN_NAME"),
    ] {
        for list in [format!("sum({arg})"), format!("count(*), sum({arg})")] {
            assert_eq!(
                s.prepare_v7(&format!("select {list} from t"))
                    .unwrap_err()
                    .code(),
                code
            );
        }
    }
    for sql in [
        "select sum(*) from t",
        "select sum() from t",
        "select sum(amount+1) from t",
        "select sum(:p) from t",
        "select sum(t.amount) from t",
        "select sum(amount) n from t",
        "select sum(amount), sum(amount) from t",
        "select count(*), sum(amount), count(*) from t",
        "select sum(amount), id from t",
        "select id, sum(amount) from t",
        "select sum(amount) from t order by 1",
        "select sum(amount) from t group by amount",
        "select sum(amount) from t join t on t.id=t.id",
        "select sum(column_id) from user_tab_columns",
        "select sum(dummy) from dual",
        "select sum(amount) from t union all select count(*) from dual",
    ] {
        assert!(s.prepare_v7(sql).is_err());
    }
    assert!(s
        .prepare_output("begin select sum(amount) into :s from t; end;")
        .is_err());
    s.execute_ddl("create table names (sum number(3,0), count number(2,1))")
        .unwrap();
    s.execute_insert(
        "insert into names values (cast(9 as number(3,0)), null)",
        &[],
    )
    .unwrap();
    let stmt = s.prepare("select sum(sum), count(*) from names").unwrap();
    let c = s.execute_result(stmt, &[]).unwrap();
    assert_eq!(s.fetch_result(c, 1).unwrap(), [[Decimal(9), Number(1)]]);
}

fn input(n: i128, scale: i32) -> Parameter {
    Parameter::Decimal(DecimalInput::new(n, scale).unwrap())
}

#[test]
fn pair_has_independent_metadata_and_rebinds_a_fractional_boundary() {
    let mut s = session();
    let (insert, _) = s
        .prepare_v7("insert into t values (:i, :n, null, null)")
        .unwrap();
    for (i, n) in [None, Some(99999), Some(-122), Some(124), Some(123)]
        .into_iter()
        .enumerate()
    {
        let amount = n.map_or(Parameter::Value(Value::Null), |v| input(v, 2));
        s.execute_parameters(insert, &[Parameter::Value(Value::Number(i as i64)), amount])
            .unwrap();
    }
    let sql = "select SuM(amount) as total, count(*) as rows_n from t where amount >= :n";
    assert_eq!(s.prepare_v7(sql).unwrap_err().code(), "TYPE_MISMATCH");
    let options = PredicateOptions {
        date: false,
        number: true,
    };
    let (id, _) = s.prepare_with_predicates(sql, options).unwrap();
    let desc = s.describe_result(id).unwrap();
    assert_eq!(desc.columns, ["TOTAL", "ROWS_N"]);
    assert_eq!(desc.params, ["N"]);
    assert_eq!(
        desc.descriptors,
        [
            Descriptor {
                data_type: ResultType::Decimal {
                    precision: 38,
                    scale: 2
                },
                nullability: Nullability::Nullable
            },
            Descriptor {
                data_type: ResultType::Number,
                nullability: Nullability::NotNull
            },
        ]
    );
    for (arg, expected) in [
        (input(1231, 3), [Decimal(100123), Number(2)]),
        (input(-122, 2), [Decimal(100124), Number(4)]),
        (Parameter::Value(Value::Null), [Null, Number(0)]),
    ] {
        let Outcome::Cursor(c) = s.execute_parameters(id, &[arg]).unwrap() else {
            panic!()
        };
        assert_eq!(s.fetch_result(c, 3).unwrap(), [expected]);
    }
    let all = s.prepare("select count(*), sum(amount) from t").unwrap();
    assert_eq!(s.describe(all).unwrap().columns, ["COUNT", "SUM"]);
    let c = s.execute_result(all, &[]).unwrap();
    assert_eq!(
        s.fetch_result(c, 2).unwrap(),
        [[Number(5), Decimal(100124)]]
    );
}

const MAX: i128 = 10i128.pow(38) - 1;

#[test]
fn full_and_index_scans_share_a_single_aggregate_and_cancel_beyond_i128() {
    for sign in [1, -1] {
        let mut s = session();
        s.execute_ddl("create table ledger (amount number(38,38) not null)")
            .unwrap();
        let (insert, _) = s.prepare_v7("insert into ledger values (:v)").unwrap();
        for n in [sign * MAX, sign * MAX, -sign * MAX] {
            s.execute_parameters(insert, &[input(n, 38)]).unwrap();
        }
        let sql = "select count(*), sum(amount) from ledger where amount >= cast(-0.99999999999999999999999999999999999999 as number(38,38))";
        let id = s.prepare(sql).unwrap();
        assert_eq!(
            s.describe_result(id).unwrap().descriptors[1],
            Descriptor {
                data_type: ResultType::Decimal {
                    precision: 38,
                    scale: 38
                },
                nullability: Nullability::Nullable,
            }
        );
        for access in [TableScan, IndexRange] {
            let (c, nodes) = s.analyze_with_access(id, &[], access).unwrap();
            assert_eq!(nodes.len(), 3);
            assert_eq!(nodes[1].operation, Operation::Filter);
            assert_eq!(nodes[2].operation, Operation::Aggregate);
            assert_eq!(nodes[2].estimated_rows, 1);
            for (node, rows) in nodes.iter().zip([3, 3, 1]) {
                assert_eq!(
                    node.actual,
                    Some(Counters {
                        starts: 1,
                        reads: 3,
                        rows
                    })
                );
            }
            let expected = DecimalType::new(38, 38)
                .unwrap()
                .coefficient(sign * MAX)
                .unwrap();
            assert_eq!(
                s.fetch(c, 2).unwrap(),
                [[Value::Number(3), Value::Decimal(expected)]]
            );
        }
    }
}

#[test]
fn final_overflow_drops_the_cursor_but_keeps_the_plan_and_transaction() {
    for sign in [1, -1] {
        let mut s = session();
        s.execute_ddl("create table ledger (id number primary key, amount number(38,0))")
            .unwrap();
        s.enable_transactions();
        let (insert, _) = s.prepare_v7("insert into ledger values (:i,:n)").unwrap();
        let id = s
            .prepare_additional("select count(*), sum(amount) from ledger where id <= :n")
            .unwrap();
        let add = |s: &mut Session, i, n| {
            assert_eq!(
                s.execute_parameters(insert, &[Parameter::Value(Value::Number(i)), input(n, 0)]),
                Ok(Outcome::Affected(1))
            );
        };
        add(&mut s, 1, sign * MAX);
        add(&mut s, 2, sign);
        let old = s.execute_result(id, &[Value::Number(1)]).unwrap();
        assert_eq!(
            s.execute_result(id, &[Value::Number(2)])
                .unwrap_err()
                .code(),
            "NUMERIC_OVERFLOW"
        );
        assert_eq!(s.current_cursor(id), None);
        assert!(s.fetch_result(old, 1).is_err());
        let c = s.execute_result(id, &[Value::Number(1)]).unwrap();
        assert_eq!(
            s.fetch_result(c, 1).unwrap(),
            [[Number(1), Decimal(sign * MAX)]]
        );
        add(&mut s, 3, -sign);
        let c = s.execute_result(id, &[Value::Number(3)]).unwrap();
        s.rollback().unwrap();
        assert_eq!(
            s.fetch_result(c, 1).unwrap(),
            [[Number(3), Decimal(sign * MAX)]]
        );
        let c = s.execute_result(id, &[Value::Number(3)]).unwrap();
        assert_eq!(s.fetch_result(c, 1).unwrap(), [[Number(0), Null]]);
    }
}

#[test]
fn date_filter_counts_null_amounts_and_uses_the_same_boundary_for_both_results() {
    let mut s = session();
    let (insert, _) = s
        .prepare_v7("insert into t values (:i, :a, :d, null)")
        .unwrap();
    let stamp = |second| Value::Date(altora_core::Date::new(2024, 2, 29, 23, 59, second).unwrap());
    for (second, n) in [(57, None), (58, Some(-1)), (59, Some(1))] {
        let amount = n.map_or(Parameter::Value(Value::Null), |v| input(v, 2));
        s.execute_parameters(
            insert,
            &[
                Parameter::Value(Value::Number(second.into())),
                amount,
                Parameter::Value(stamp(second)),
            ],
        )
        .unwrap();
    }
    let sql = "select count(*), sum(amount) from t where stamp <= :cutoff";
    assert_eq!(s.prepare_v7(sql).unwrap_err().code(), "TYPE_MISMATCH");
    let (id, _) = s.prepare_with_date_predicates(sql).unwrap();
    for (second, expected) in [
        (57, [Number(1), Null]),
        (58, [Number(2), Decimal(-1)]),
        (59, [Number(3), Decimal(0)]),
        (56, [Number(0), Null]),
    ] {
        let c = s.execute_result(id, &[stamp(second)]).unwrap();
        assert_eq!(s.fetch_result(c, 2).unwrap(), [expected]);
    }
}
