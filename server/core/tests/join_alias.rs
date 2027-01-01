#[path = "common/left_pairs.rs"]
mod left_pairs;

use altora_core::{
    Database, Instance,
    JoinMethod::{Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Operation, Privilege, Session,
    Value::{Null, Number},
};
use left_pairs::{pairs, Key};
use std::sync::Arc;

type Pair = (i64, Key);

fn check(s: &mut Session, sql: &str, expected: &[Pair], indexed: [bool; 2]) {
    let id = s.prepare(sql).unwrap();
    for method in [
        Auto,
        Merge,
        NestedLoops(Left),
        NestedLoops(Right),
        Hash(Left),
        Hash(Right),
    ] {
        let options = JoinOptions {
            method,
            ..Default::default()
        };
        let (cursor, plan) = s.analyze_with_join(id, &[], options).unwrap();
        let decision = plan
            .iter()
            .find_map(|n| match &n.operation {
                Operation::Join(d) => Some(d),
                _ => None,
            })
            .unwrap();
        assert!(method == Auto || decision.method == method);
        if decision.method == Merge {
            assert!(decision.merge_ordered == indexed);
        }
        let mut actual = vec![];
        loop {
            let batch = s.fetch(cursor, 2).unwrap();
            if batch.is_empty() {
                break;
            }
            for row in batch {
                actual.push(match row[..] {
                    [Number(x), Number(y)] => (x, Some(y)),
                    [Number(x), Null] => (x, None),
                    _ => panic!("ожидалась пара идентификаторов"),
                });
            }
        }
        assert!(s.close_cursor(cursor));
        assert!(actual == expected, "неверный результат для {method:?}");
    }
}

const MANAGERS: [Key; 4] = [None, Some(1), Some(1), Some(9)];

fn staff() -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.set_current_schema("app").unwrap();
    s.execute_ddl(
        "create table staff(id number primary key, manager_id number,
                   dept varchar2(12), pay number(12,2), hired date)",
    )
    .unwrap();
    for (i, manager) in MANAGERS.into_iter().enumerate() {
        s.execute_insert(
            "insert into staff values(:i,:m,null,null,null)",
            &[Number(i as i64 + 1), manager.map_or(Null, Number)],
        )
        .unwrap();
    }
    (db, s)
}

// Номера сотрудников идут с единицы. Эталон перечисляет позиции исходных
// строк, включая диагональ. Для строки без совпадений справа остаётся NULL.
fn reference(left: &[Key], right: &[Key]) -> Vec<Pair> {
    pairs(left, right)
        .into_iter()
        .map(|(i, j)| (i as i64 + 1, j.map(|k| k as i64 + 1)))
        .collect()
}

#[test]
fn employee_and_manager_keep_from_positions_in_both_operand_orders() {
    let (_, mut s) = staff();
    let ids = [Some(1), Some(2), Some(3), Some(4)];
    let left = reference(&MANAGERS, &ids);
    let inner: Vec<_> = left.iter().copied().filter(|p| p.1.is_some()).collect();
    let missing: Vec<_> = left.iter().copied().filter(|p| p.1.is_none()).collect();
    for on in ["e.manager_id=m.id", "m.id=e.manager_id"] {
        for (join, filter, expected, indexed) in [
            ("left join", "", &left, [false, false]),
            ("inner join", "", &inner, [true, false]),
            ("left join", "where m.id is null", &missing, [false, false]),
        ] {
            let sql = format!(
                "select e.id,m.id from app.staff e {join} app.staff m on {on}
                               {filter} order by e.id"
            );
            check(&mut s, &sql, expected, indexed);
        }
    }
    // После перестановки ролей Merge использует индекс правого входа.
    let reports = reference(&ids, &MANAGERS);
    check(
        &mut s,
        "select m.id,e.id from staff m left join staff e
                   on e.manager_id=m.id order by m.id,e.id",
        &reports,
        [false, true],
    );
}

#[test]
fn equal_manager_keys_include_self_pairs_and_exclude_nulls() {
    let (_, mut s) = staff();
    let mut expected = reference(&MANAGERS, &MANAGERS);
    check(
        &mut s,
        "select e.id,m.id from staff e left join staff m
         on m.manager_id=e.manager_id order by e.id,m.id",
        &expected,
        [false, true],
    );
    expected.retain(|p| p.1.is_some());
    assert!(expected.len() == 5);
    check(
        &mut s,
        "select e.id,m.id from staff e join staff m
                   on e.manager_id=m.manager_id order by e.id,m.id",
        &expected,
        [true, true],
    );
}

#[test]
fn same_table_names_require_two_distinct_aliases_even_across_schemas() {
    let (db, mut s) = staff();
    db.create_principal("second").unwrap();
    let mut other = db.open_session_as("second").unwrap();
    other
        .execute_ddl("create table staff(id number primary key)")
        .unwrap();
    other
        .execute_insert("insert into staff values(9)", &[])
        .unwrap();
    other
        .grant(
            &other.table("staff").unwrap(),
            s.user(),
            &[Privilege::Select],
        )
        .unwrap();
    for table in ["app.staff", "second.staff"] {
        for tail in [
            format!("app.staff join {table} on staff.manager_id=staff.id"),
            format!("app.staff e join {table} on e.manager_id=staff.id"),
            format!("app.staff join {table} m on staff.manager_id=m.id"),
            format!("app.staff e join {table} E on e.manager_id=E.id"),
        ] {
            let sql = format!("select count(*) from {tail}");
            assert!(s.prepare(&sql).unwrap_err().code() == "SYNTAX");
        }
    }
    for on in ["e.manager_id=m.id", "m.id=e.manager_id"] {
        let sql =
            format!("select e.id,m.id from app.staff e join second.staff m on {on} order by e.id");
        check(&mut s, &sql, &[(4, Some(9))], [true, false]);
    }
}

#[test]
fn exact_keys_keep_seconds_and_decimal_scale() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(
        "create table events(id number primary key, d1 date, d2 date,
                    x number(37,2), y number(38,2), z number(38,3))",
    )
    .unwrap();
    for (id, a, b) in [(1, 1, 2), (2, 3, 1), (3, 2, 4)] {
        s.execute_insert(
            &format!(
                "insert into events values({id},
             to_date('2024-03-01 00:00:0{a}','YYYY-MM-DD HH24:MI:SS'),
             to_date('2024-03-01 00:00:0{b}','YYYY-MM-DD HH24:MI:SS'),
             cast(12345678901234567890.0{a} as number(37,2)),
             cast(12345678901234567890.0{b} as number(38,2)),null)"
            ),
            &[],
        )
        .unwrap();
    }
    for (on, indexed) in [
        ("a.d1=b.d2", [true, false]),
        ("b.d2=a.d1", [true, false]),
        ("a.x=b.y", [false, false]),
        ("b.y=a.x", [false, false]),
    ] {
        let sql = format!("select a.id,b.id from events a join events b on {on} order by a.id");
        check(&mut s, &sql, &[(1, Some(2)), (3, Some(1))], indexed);
    }
    for on in ["a.x=b.z", "b.z=a.x"] {
        let sql = format!("select a.id,b.id from events a join events b on {on}");
        assert!(s.prepare(&sql).unwrap_err().code() == "TYPE_MISMATCH");
    }
}
