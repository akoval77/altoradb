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

#[test]
fn both_roles_read_own_changes_and_keep_an_open_snapshot() {
    let (db, mut writer) = staff();
    let mut reader = db.open_session().unwrap();
    writer.enable_transactions();
    let sql = "select e.id,e.manager_id,m.manager_id from app.staff e
               left join app.staff m on e.manager_id=m.id order by e.id";
    let own = writer.prepare(sql).unwrap();
    let other = reader.prepare(sql).unwrap();
    let change = writer
        .prepare_dml("update staff set manager_id=4 where id=1")
        .unwrap();
    let old = [
        [Number(1), Null, Null],
        [Number(2), Number(1), Null],
        [Number(3), Number(1), Null],
        [Number(4), Number(9), Null],
    ];
    let new = [
        [Number(1), Number(4), Number(9)],
        [Number(2), Number(1), Number(4)],
        [Number(3), Number(1), Number(4)],
        [Number(4), Number(9), Null],
    ];
    writer.execute_dml(&change, &[]).unwrap();
    let pending = writer.execute(own, &[]).unwrap();
    let outside = reader.execute(other, &[]).unwrap();
    assert_eq!(reader.fetch(outside, 4).unwrap(), old);
    writer.rollback().unwrap();
    assert_eq!(writer.fetch(pending, 4).unwrap(), new);
    let restored = writer.execute(own, &[]).unwrap();
    assert_eq!(writer.fetch(restored, 4).unwrap(), old);

    let open = reader.execute(other, &[]).unwrap();
    assert_eq!(reader.fetch(open, 1).unwrap(), old[..1]);
    writer.execute_dml(&change, &[]).unwrap();
    writer.commit().unwrap();
    assert_eq!(reader.fetch(open, 3).unwrap(), old[1..]);
    let fresh = reader.execute(other, &[]).unwrap();
    assert_eq!(reader.fetch(fresh, 4).unwrap(), new);
}

#[test]
fn each_role_rechecks_its_grant_and_original_table_id() {
    const CREATE: &str = "create table staff(id number primary key)";
    for (right, target) in [("alpha", "alpha"), ("beta", "alpha"), ("beta", "beta")] {
        let db = Instance::new(Database::new_typed().unwrap()).unwrap();
        for who in ["alpha", "beta", "reader"] {
            db.create_principal(who).unwrap();
        }
        let mut owner = db.open_session_as(target).unwrap();
        let mut s = db.open_session_as("reader").unwrap();
        for who in ["alpha", "beta"] {
            let mut o = db.open_session_as(who).unwrap();
            o.execute_ddl(CREATE).unwrap();
            for n in [1, 2] {
                o.execute_insert("insert into staff values(:n)", &[Number(n)])
                    .unwrap();
            }
            o.grant(&o.table("staff").unwrap(), "reader", &[Privilege::Select])
                .unwrap();
        }
        let sql = format!(
            "select a.id,b.id from alpha.staff a join {right}.staff b on b.id=a.id order by a.id"
        );
        let id = s.prepare(&sql).unwrap();
        let table = owner.table("staff").unwrap();
        let c = s.execute(id, &[]).unwrap();
        assert_eq!(s.fetch(c, 1).unwrap(), [[Number(1), Number(1)]]);
        owner
            .revoke(&table, "reader", &[Privilege::Select])
            .unwrap();
        assert_eq!(s.prepare_additional(&sql).unwrap_err().code(), "NO_TABLE");
        assert_eq!(s.explain(&sql).unwrap_err().code(), "NO_TABLE");
        assert_eq!(s.describe(id).unwrap_err().code(), "ACCESS_DENIED");
        assert_eq!(s.describe_result(id).unwrap_err().code(), "ACCESS_DENIED");
        assert_eq!(s.fetch(c, 1).unwrap(), [[Number(2), Number(2)]]);
        assert_eq!(s.execute(id, &[]).unwrap_err().code(), "ACCESS_DENIED");
        owner.grant(&table, "reader", &[Privilege::Select]).unwrap();
        let c = s.execute(id, &[]).unwrap();
        assert_eq!(s.fetch(c, 1).unwrap(), [[Number(1), Number(1)]]);
        owner.execute_ddl("drop table staff").unwrap();
        owner.execute_ddl(CREATE).unwrap();
        owner
            .grant(
                &owner.table("staff").unwrap(),
                "reader",
                &[Privilege::Select],
            )
            .unwrap();
        assert_eq!(s.describe(id).unwrap_err().code(), "STALE_TABLE");
        assert_eq!(s.describe_result(id).unwrap_err().code(), "STALE_TABLE");
        assert_eq!(s.fetch(c, 1).unwrap(), [[Number(2), Number(2)]]);
        assert_eq!(s.execute(id, &[]).unwrap_err().code(), "STALE_TABLE");
        let fresh = s.prepare(&sql).unwrap();
        let c = s.execute(fresh, &[]).unwrap();
        assert!(s.fetch(c, 1).unwrap().is_empty());
    }
}

#[test]
fn aliases_change_only_the_projected_names() {
    use altora_core::{
        Nullability::{NotNull, Nullable, Unknown},
        ResultType,
    };
    let (_, mut s) = staff();
    let source = "from app.staff e left join app.staff m on e.manager_id=m.id";
    let sql = format!("select e.id as employee_id,m.id as manager_id {source} order by e.id");
    let id = s.prepare(&sql).unwrap();
    let d = s.describe(id).unwrap();
    assert_eq!(d.columns, ["EMPLOYEE_ID", "MANAGER_ID"]);
    assert_eq!(d.descriptors[0].nullability, NotNull);
    assert_eq!(d.descriptors[1].nullability, Nullable);
    let r = s.describe_result(id).unwrap();
    assert_eq!(r.columns, d.columns);
    assert_eq!(r.descriptors, d.descriptors);
    let c = s.execute(id, &[]).unwrap();
    assert_eq!(
        s.fetch(c, 4).unwrap(),
        [
            [Number(1), Null],
            [Number(2), Number(1)],
            [Number(3), Number(1)],
            [Number(4), Null]
        ]
    );
    let id = s
        .prepare(&format!(
            "select e.id,m.id,m.pay as rate,e.pay as rate {source}"
        ))
        .unwrap();
    let d = s.describe_result(id).unwrap();
    assert_eq!(d.columns, ["ID", "ID", "RATE", "RATE"]);
    for field in &d.descriptors[2..] {
        assert_eq!(
            field.data_type,
            ResultType::Decimal {
                precision: 12,
                scale: 2
            }
        );
        assert_eq!(field.nullability, Nullable);
    }
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table staff(id number primary key,manager_id number)")
        .unwrap();
    let id = s.prepare(&sql.replace("app.staff", "staff")).unwrap();
    let d = s.describe_result(id).unwrap();
    assert_eq!(d.columns, ["EMPLOYEE_ID", "MANAGER_ID"]);
    assert!(d.descriptors.iter().all(|f| f.nullability == Unknown));
}

#[test]
fn result_names_are_not_source_names() {
    let (_, mut s) = staff();
    let source = "from staff e join staff m on e.manager_id=m.id";
    for tail in [
        source.replace("m.id", "m.boss"),
        format!("{source} where m.boss is null"),
        format!("{source} order by m.boss"),
    ] {
        assert_eq!(
            s.prepare(&format!("select m.id as boss {tail}"))
                .unwrap_err()
                .code(),
            "UNKNOWN_NAME"
        );
    }
    for sql in [
        format!("select m.id as boss {source} order by boss"),
        format!("select m.id boss {source}"),
        format!("select id as boss {source}"),
        format!("select m.dept as division,count(*) {source} group by m.dept"),
        "select id as boss from staff".into(),
        "select staff.id as boss from staff".into(),
    ] {
        assert!(s.prepare(&sql).is_err());
    }
    let fields = vec!["e.id as employee"; 32].join(",");
    let id = s.prepare(&format!("select {fields} {source}")).unwrap();
    assert_eq!(s.describe(id).unwrap().columns.len(), 32);
    assert_eq!(
        s.prepare(&format!("select {fields},e.id as lastcol {source}"))
            .unwrap_err()
            .code(),
        "COLUMN_LIMIT"
    );
}
