use super::*;
use crate::{
    parameter::Binds, select::Predicate, Database, Date, DecimalInput, DecimalType, Instance,
    Parameter, PredicateOptions,
};

const BOTH: PredicateOptions = PredicateOptions {
    date: true,
    number: true,
};

fn session() -> Session {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t(d date, n number(8,2))")
        .unwrap();
    s
}

// Два независимых вызова парсера сравнения с общей нумерацией слотов.
// Запятая здесь отделяет вызовы в тесте, в SELECT разделитель — AND.
fn comparisons<'a>(
    input: &'a str,
    fields: &[TableColumn],
    options: PredicateOptions,
) -> Result<(Parser<'a>, [Condition; 2]), Error> {
    let mut p = parser(input)?;
    p.predicates = options;
    p.bind_types = Some(Vec::new());
    let first = p.table_comparison(fields)?;
    p.expect(Symbol(b','))?;
    let second = p.table_comparison(fields)?;
    p.expect(Token::End)?;
    Ok((p, [first, second]))
}

fn predicate(filter: &Condition, binds: Binds<'_>) -> Result<Predicate, Error> {
    let Operand::ExactParam(param) = &filter.rhs else {
        panic!()
    };
    param.bind(binds, filter.op)
}

#[test]
fn exact_slots_keep_input_order_seconds_and_fractional_cut() {
    let table = session().table("t").unwrap();
    let ty = DecimalType::new(8, 2).unwrap();
    let date = Value::Date(Date::new(2024, 2, 29, 23, 59, 58).unwrap());
    let next = Value::Date(Date::new(2024, 2, 29, 23, 59, 59).unwrap());
    let amount = Parameter::Decimal(DecimalInput::new(1231, 3).unwrap());
    for (input, d) in [
        ("d <= :deadline, n >= :amount", 0),
        ("n >= :amount, d <= :deadline", 1),
    ] {
        let (mut p, filters) = comparisons(input, &table.columns, BOTH).unwrap();
        let n = 1 - d;
        // Обычное выражение сохраняет позицию и после двух точных параметров.
        assert_eq!(p.param("id").unwrap(), 2);
        let types = p.bind_types.unwrap();
        assert_eq!(p.params[d], "DEADLINE");
        assert_eq!(p.params[n], "AMOUNT");
        assert_eq!(types[d], ColumnType::Date);
        assert_eq!(types[n], ColumnType::Decimal(ty));
        let mut values = [
            Parameter::Value(date.clone()),
            amount.clone(),
            Parameter::Value(Value::Number(7)),
        ];
        values.swap(0, d);
        let bind = |values: &[Parameter]| {
            let binds = Binds::Typed(values);
            let numbers = binds.select_numbers(p.params.len(), &types)?;
            assert_eq!(numbers[2], 7);
            Ok((
                predicate(&filters[d], binds)?,
                predicate(&filters[n], binds)?,
            ))
        };
        assert_eq!(bind(&values[..2]).err(), Some(Error("BIND_COUNT")));
        for bad in [d, n] {
            let mut wrong = values.clone();
            wrong[bad] = values[1 - bad].clone();
            assert_eq!(bind(&wrong).err(), Some(TYPE_MISMATCH));
        }
        let (deadline, threshold) = bind(&values).unwrap();
        assert!(deadline.matches(&date));
        assert!(!deadline.matches(&next));
        assert!(!threshold.matches(&Value::Decimal(ty.coefficient(123).unwrap())));
        assert!(threshold.matches(&Value::Decimal(ty.coefficient(124).unwrap())));
        values[d] = Parameter::Value(Value::Null);
        values[n] = Parameter::Value(Value::Null);
        let (deadline, threshold) = bind(&values).unwrap();
        assert!(!deadline.matches(&date));
        assert!(!threshold.matches(&Value::Decimal(ty.coefficient(124).unwrap())));
    }
}

#[test]
fn comparison_slots_check_each_extension_and_reused_name() {
    let table = session().table("t").unwrap();
    for input in ["d = :a, n = :b", "n = :b, d = :a"] {
        for options in [
            PredicateOptions::default(),
            PredicateOptions {
                date: false,
                ..BOTH
            },
            PredicateOptions {
                number: false,
                ..BOTH
            },
        ] {
            assert_eq!(
                comparisons(input, &table.columns, options).err(),
                Some(TYPE_MISMATCH)
            );
        }
    }
    for input in ["d = :a, n = :A", "n = :A, d = :a"] {
        assert_eq!(
            comparisons(input, &table.columns, BOTH).err(),
            Some(TYPE_MISMATCH)
        );
    }
    let (p, _) = comparisons("d <= :a, d >= :A", &table.columns, BOTH).unwrap();
    assert_eq!(p.params, ["A"]);
    assert_eq!(p.bind_types.unwrap(), [ColumnType::Date]);
}

#[test]
fn second_condition_requires_select_and_both_extensions() {
    let mut s = session();
    for source in [
        "select d from t",
        "select count(*), sum(n) from t",
        "delete from t",
        "update t set n = :next",
    ] {
        for filters in ["d <= :d and n >= :n", "n >= :n and d <= :d"] {
            let sql = format!("{source} where {filters}");
            if source.starts_with("select") {
                assert!(s.prepare_with_predicates(&sql, BOTH).is_ok());
            } else {
                assert_eq!(s.prepare_with_predicates(&sql, BOTH).err(), Some(SYNTAX));
            }
            assert_eq!(s.prepare_v7(&sql).err(), Some(TYPE_MISMATCH));
        }
    }
}
