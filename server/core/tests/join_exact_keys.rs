use altora_core::{
    Database, Instance,
    JoinMethod::{Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Operation, Session,
    Value::Number,
};

fn session() -> Session {
    Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

// Входы записаны однозначно, без округления, с одним масштабом или до секунды.
// Идентификатор строки равен её позиции. NULL не равен даже другому NULL.
fn reference([a, b]: [&[Option<&str>]; 2]) -> Vec<(i64, i64)> {
    let mut pairs = vec![];
    for (i, x) in a.iter().enumerate() {
        for (j, y) in b.iter().enumerate() {
            if x.is_some() && x == y {
                pairs.push((i as i64, j as i64));
            }
        }
    }
    pairs
}

fn fixture(types: [&str; 2], keys: [&[Option<&str>]; 2], indexed: [bool; 2]) -> Session {
    let mut s = session();
    for (i, table) in ["a", "b"].into_iter().enumerate() {
        let ty = types[i];
        // Вторичный индекс приходится на первый столбец вне PK.
        let (pad, blank) = if indexed[i] {
            ("", "")
        } else {
            ("spare number,", "null,")
        };
        s.execute_ddl(&format!(
            "create table {table}(id number primary key,{pad}k {ty})"
        ))
        .unwrap();
        for (id, key) in keys[i].iter().enumerate() {
            let expr = match key {
                None => "null".into(),
                Some(t) if ty == "date" => {
                    format!("to_date('{t}','YYYY-MM-DD HH24:MI:SS')")
                }
                Some(n) => format!("cast({n} as {ty})"),
            };
            s.execute_insert(
                &format!("insert into {table} values({id},{blank}{expr})"),
                &[],
            )
            .unwrap();
        }
        s.collect_stats(&s.table(table).unwrap()).unwrap();
    }
    s
}

fn check(types: [&str; 2], a: &[Option<&str>], b: &[Option<&str>]) {
    for keys in [[a, b], [a, &[]], [&[], b], [&[], &[]]] {
        let expected = reference(keys);
        for indexed in [[false, false], [false, true], [true, false], [true, true]] {
            let mut s = fixture(types, keys, indexed);
            check_methods(&mut s, indexed, &expected);
        }
    }
}

fn check_methods(s: &mut Session, indexed: [bool; 2], expected: &[(i64, i64)]) {
    let id = s
        .prepare("select a.id,b.id from a join b on b.k=a.k")
        .unwrap();
    for method in [
        Auto,
        NestedLoops(Left),
        NestedLoops(Right),
        Hash(Left),
        Hash(Right),
        Merge,
    ] {
        let options = JoinOptions {
            method,
            ..Default::default()
        };
        let (cursor, plan) = s.analyze_with_join(id, &[], options).unwrap();
        let mut actual = vec![];
        loop {
            let batch = s.fetch(cursor, 3).unwrap();
            if batch.is_empty() {
                break;
            }
            for row in batch {
                let [Number(x), Number(y)] = row[..] else {
                    panic!("ожидалась пара ID")
                };
                actual.push((x, y));
            }
        }
        assert!(s.close_cursor(cursor));
        actual.sort_unstable();
        assert!(
            actual == expected,
            "Не совпали пары для {indexed:?} {method:?}"
        );
        let (node, d) = plan
            .iter()
            .find_map(|n| match &n.operation {
                Operation::Join(d) => Some((n, d)),
                _ => None,
            })
            .unwrap();
        assert_eq!(node.actual.unwrap().rows, actual.len());
        assert_eq!(d.statistics, indexed);
        if indexed == [true; 2] {
            assert_eq!(d.estimated_rows, actual.len());
            assert_eq!(node.estimated_rows, actual.len());
        }
        if method != Auto {
            assert_eq!(d.method, method);
        }
        if method == Merge {
            assert_eq!(d.merge_ordered, indexed);
            let indices = indexed.iter().filter(|&&v| v).count();
            let scans = plan.iter().filter(
                |n| matches!(&n.operation, Operation::IndexRange { column, .. } if column == "K"),
            );
            assert_eq!(scans.count(), indices);
            assert_eq!(
                plan.iter()
                    .filter(|n| n.operation == Operation::Sort)
                    .count(),
                2 - indices
            );
        }
    }
}

#[test]
fn date_keys_include_seconds() {
    let end = Some("2024-02-29 23:59:59");
    let next = Some("2024-03-01 00:00:00");
    check(
        ["date"; 2],
        &[next, end, None, Some("2024-02-29 23:59:58"), end],
        &[end, next, end, None, end, Some("2024-03-01 00:00:01")],
    );
}

#[test]
fn decimal_keys_share_scale_across_precisions() {
    let low = Some("-99999999999999999999999999999999999.99");
    let high = Some("99999999999999999999999999999999999.99");
    let wide = Some("999999999999999999999999999999999999.99");
    let cent = Some("-0.01");
    let zero = Some("0.00");
    check(
        ["number(37,2)", "number(38,2)"],
        &[high, cent, None, low, zero, cent],
        &[cent, low, cent, None, wide, zero, high, cent],
    );
}

#[test]
fn incompatible_keys_fail_during_prepare_in_both_directions() {
    let mut s = session();
    for table in ["a", "b"] {
        let ddl = format!(
            "create table {table}(id number, x number(5,2), y number(5,3),
                               z number(5,0), d date, v varchar2(8))"
        );
        s.execute_ddl(&ddl).unwrap();
        // x и y имеют один коэффициент 123, но обозначают разные числа.
        let insert = format!(
            "insert into {table} values(1,cast(1.23 as number(5,2)),
                                  cast(0.123 as number(5,3)),null,null,null)"
        );
        s.execute_insert(&insert, &[]).unwrap();
    }
    for (x, y) in [
        ("x", "y"),
        ("x", "id"),
        ("z", "id"),
        ("x", "d"),
        ("x", "v"),
        ("d", "id"),
        ("d", "v"),
    ] {
        for (left, right) in [(x, y), (y, x)] {
            let sql = format!("select a.id,b.id from a join b on a.{left}=b.{right}");
            assert_eq!(
                s.prepare(&sql).unwrap_err().code(),
                "TYPE_MISMATCH",
                "{left} / {right}"
            );
        }
    }
}
