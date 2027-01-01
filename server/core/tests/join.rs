use altora_core::{
    AccessPath, Checkpoint, ColumnType, Database, Execution, Instance, JoinDecision,
    JoinMethod::{Auto, Hash, NestedLoops},
    JoinOptions, JoinReason,
    JoinSide::{Left, Right},
    Operation, Outcome, PlanNode,
    Privilege::Select,
    Session, Value,
    Value::{Number, Text},
};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

const SQL: &str = "select a.k,b.k from a join b on a.k=b.k";

fn fixture(a: i64, b: i64) -> (Arc<Instance>, Session) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    for (table, count) in [("a", a), ("b", b)] {
        s.execute_ddl(&format!(
            "create table {table}(id number primary key, k number)"
        ))
        .unwrap();
        for i in 1..=count {
            s.execute_insert(&format!("insert into {table} values(:n,:n)"), &[Number(i)])
                .unwrap();
        }
    }
    (db, s)
}

fn decision(plan: &[PlanNode]) -> &JoinDecision {
    let Operation::Join(d) = &plan[2].operation else {
        panic!("{plan:?}")
    };
    d
}

#[test]
fn qualified_projection_and_diagnostics() {
    let (_, mut s) = fixture(1, 0);
    s.execute_ddl("create table c (name varchar2(4))").unwrap();
    let sql = "select b.id,a.k,b.id from altora.a INNER JOIN b ON b.id = a.k;";
    let id = s.prepare(sql).unwrap();
    let description = s.describe(id).unwrap();
    assert_eq!(description.columns, ["ID", "K", "ID"]);
    assert_eq!(description.column_types, [ColumnType::Number; 3]);
    assert!(description.params.is_empty());
    let Outcome::Cursor(c) = s.execute_prepared(id, &[]).unwrap() else {
        panic!()
    };
    assert!(s.fetch(c, 1).unwrap().is_empty());
    assert_eq!(s.execute(id, &[1]).unwrap_err().code(), "BIND_COUNT");
    assert_eq!(s.fetch(c, 1).unwrap_err().code(), "NO_CURSOR");
    for path in [AccessPath::IndexRange, AccessPath::TableScan] {
        assert_eq!(
            s.explain_with_access(sql, path).unwrap_err().code(),
            "NO_TABLE_ACCESS"
        );
        assert_eq!(
            s.analyze_with_access(id, &[], path).unwrap_err().code(),
            "NO_TABLE_ACCESS"
        );
    }
    for (bad, code) in [
        ("select q.id from a join b on a.k=b.k", "UNKNOWN_NAME"),
        ("select a.x from a join b on a.k=b.k", "UNKNOWN_NAME"),
        ("select a.k from a join b on b.x=a.k", "UNKNOWN_NAME"),
        (
            "select a.k from a join missing on a.k=missing.k",
            "NO_TABLE",
        ),
        ("select a.k from a join c on a.k=c.name", "TYPE_MISMATCH"),
        ("select a.k from a join b on b.k=b.id", "SYNTAX"),
        ("select a.k from a join b on a.k<>b.k", "SYNTAX"),
        ("select a.k from a join a on a.k=a.id", "SYNTAX"),
        ("select * from a join b on a.k=b.k", "SYNTAX"),
        ("select k from a join b on a.k=b.k", "SYNTAX"),
        ("select a.id from a", "SYNTAX"),
        ("select a.id from a join b on a.id=k", "SYNTAX"),
        ("select a.id from a join b on a.id=:v", "SYNTAX"),
        ("select a.id from a left inner join b on a.k=b.k", "SYNTAX"),
        (
            "select a.id from a join b on a.k=b.k where a.id=1",
            "SYNTAX",
        ),
        ("select a.id from a join b on a.k=b.k order by 1", "SYNTAX"),
        (
            "select a.id from a join b on a.k=b.k join c on b.id=c.name",
            "SYNTAX",
        ),
        (
            "select a.id from a join user_tables on a.k=user_tables.id",
            "SYNTAX",
        ),
        ("select a.id from a join dual on a.k=dual.k", "NO_TABLE"),
    ] {
        assert_eq!(s.prepare(bad).unwrap_err().code(), code, "{bad}");
    }
    let many = |n| {
        format!(
            "select {} from a join b on a.id=b.id",
            vec!["a.id"; n].join(",")
        )
    };
    assert!(s.prepare(&many(32)).is_ok());
    assert_eq!(s.prepare(&many(33)).unwrap_err().code(), "COLUMN_LIMIT");
    let single = s.prepare("select k from a").unwrap();
    assert_eq!(
        s.analyze_with_join(single, &[], Default::default())
            .unwrap_err()
            .code(),
        "NO_JOIN"
    );
}

#[test]
fn source_aliases_preserve_inner_join_rows_and_order() {
    let (_, mut s) = fixture(3, 0);
    for sql in ["insert into b values(4,1)", "insert into b values(5,2)"] {
        s.execute_insert(sql, &[]).unwrap();
    }
    let mut rows = |sql: &str| {
        let id = s.prepare(sql).unwrap();
        let cursor = s.execute(id, &[]).unwrap();
        let result = s.fetch(cursor, 4).unwrap();
        assert!(s.close_cursor(cursor));
        result
    };
    let expected = rows("select a.id,b.id from a join b on a.k=b.k order by a.id desc,b.id");
    assert!(expected.len() == 2);
    for sql in [
        "select x.id,b.id from altora.a X join b on x.k=b.k order by X.id desc,b.id",
        "select a.id,y.id from a inner join altora.b Y on y.k=a.k order by a.id desc,Y.id",
        "select b.id,a.id from a B join b A on A.k=B.k order by b.id desc,a.id",
    ] {
        assert!(rows(sql) == expected);
    }
}

#[test]
fn only_distinct_visible_source_names_can_qualify_join_columns() {
    let (_, mut s) = fixture(1, 1);
    for sql in [
        "select a.id from a x join b on x.k=b.k",
        "select x.id from a x join b y on x.k=b.k",
        "select x.id from a x join b y on x.k=y.k order by x.id,b.k",
    ] {
        assert!(s.prepare(sql).unwrap_err().code() == "UNKNOWN_NAME");
    }
    for sql in [
        "select x.id from a x join b X on x.k=X.k",
        "select b.id from a B join b on b.k=b.id",
        "select x.id from a x join b y on x.k=X.id",
        "select id from a x join b y on x.k=y.k",
        "select altora.x.id from altora.a x join b y on x.k=y.k",
        "select x.id from a as x join b on x.k=b.k",
        "select y.id from a join b as y on a.k=y.k",
        "select id from a x",
        "select x.id from a x",
    ] {
        assert!(s.prepare(sql).unwrap_err().code() == "SYNTAX");
    }
    // Слева INNER и LEFT начинают допустимое соединение без псевдонима,
    // поэтому ошибка может возникнуть уже при разрешении имён.
    for word in [
        "join", "inner", "left", "right", "full", "cross", "outer", "on", "as",
    ] {
        for sql in [
            format!("select {word}.id from a {word} join b on {word}.k=b.k"),
            format!("select {word}.id from a join b {word} on a.k={word}.k"),
        ] {
            assert!(s.prepare(&sql).is_err());
        }
    }
}

#[test]
fn hash_budget_and_auto_fallback() {
    let (_, mut s) = fixture(24, 8);
    let id = s.prepare(SQL).unwrap();
    let bytes = 2 * 8 * size_of::<usize>();
    for limit in [0, bytes - 1, bytes, bytes + 1] {
        let options = JoinOptions {
            method: Auto,
            memory_limit: limit,
        };
        let (c, report) = s.analyze_with_join(id, &[], options).unwrap();
        let d = decision(&report);
        assert_eq!(d.hash_bytes, [Some(3 * bytes), Some(bytes)]);
        assert_eq!(d.memory_limit, limit);
        assert_eq!(
            d.method,
            if limit < bytes {
                NestedLoops(Right)
            } else {
                Hash(Right)
            }
        );
        assert_eq!(
            d.reason,
            if limit < bytes {
                JoinReason::MemoryLimit
            } else {
                JoinReason::Cost
            }
        );
        let mut expected: Vec<_> = (1..=8).map(|i| vec![Number(i); 2]).collect();
        let mut found = s.fetch(c, 10).unwrap();
        expected.sort();
        found.sort();
        assert_eq!(found, expected);
        for side in [Left, Right] {
            let forced = JoinOptions {
                method: Hash(side),
                ..options
            };
            if side == Left || limit < bytes {
                assert_eq!(
                    s.explain_with_join(SQL, forced).unwrap_err().code(),
                    "JOIN_MEMORY_LIMIT"
                );
                assert_eq!(
                    s.analyze_with_join(id, &[], forced).unwrap_err().code(),
                    "JOIN_MEMORY_LIMIT"
                );
                assert!(s.current_cursor(id).is_none());
            } else {
                let (cursor, _) = s.analyze_with_join(id, &[], forced).unwrap();
                assert_eq!(s.fetch(cursor, 10).unwrap().len(), 8);
            }
        }
    }
    let (_, mut empty) = fixture(0, 2);
    let id = empty.prepare(SQL).unwrap();
    let (cursor, _) = empty
        .analyze_with_join(
            id,
            &[],
            JoinOptions {
                method: Hash(Left),
                memory_limit: 0,
            },
        )
        .unwrap();
    assert!(empty.fetch(cursor, 1).unwrap().is_empty());
}

#[test]
fn repeated_text_is_reserved_before_each_pair_and_released() {
    let (_, mut s) = fixture(0, 0);
    s.execute_ddl("create table texts(k number, label varchar2(4000))")
        .unwrap();
    let text = Text("ю".repeat(2000));
    for i in 1..=12 {
        s.execute_insert("insert into a values(:n,1)", &[Number(i)])
            .unwrap();
        s.execute_insert(
            "insert into texts values(1,:v)",
            std::slice::from_ref(&text),
        )
        .unwrap();
    }
    let sql = "select texts.label,texts.label from a join texts on texts.k=a.k";
    let first = s.prepare(sql).unwrap();
    let second = s.prepare_additional(sql).unwrap();
    let (cursor, plan) = s.analyze(first, &[]).unwrap();
    let bytes = 144 * (size_of::<Vec<Value>>() + 2 * size_of::<Value>() + 8000);
    assert_eq!(decision(&plan).result_bytes, Some(bytes));
    assert_eq!(
        s.fetch(cursor, 144).unwrap(),
        vec![vec![text.clone(); 2]; 144]
    );
    assert_eq!(s.execute(second, &[]).unwrap_err().code(), "RESULT_LIMIT");
    assert!(s.current_cursor(second).is_none());
    assert!(s.close_cursor(cursor));
    s.execute(second, &[]).unwrap();
    s.enable_transactions();
    for _ in 0..12 {
        s.execute_insert(
            "insert into texts values(1,:v)",
            std::slice::from_ref(&text),
        )
        .unwrap();
    }
    for method in [
        NestedLoops(Left),
        Hash(Right),
        altora_core::JoinMethod::Merge,
    ] {
        assert_eq!(
            s.analyze_with_join(
                second,
                &[],
                JoinOptions {
                    method,
                    ..Default::default()
                }
            )
            .unwrap_err()
            .code(),
            "RESULT_LIMIT"
        );
        assert!(s.current_cursor(second).is_none());
    }
    s.rollback().unwrap();
    s.execute(second, &[]).unwrap();
}

#[test]
fn cancel_during_pin_long_chain_empty_loop_and_publish() {
    let (_, mut s) = fixture(100, 100);
    for table in ["a", "b"] {
        let change = s
            .prepare_dml(&format!("update {table} set k=1 where id>0"))
            .unwrap();
        s.execute_dml(&change, &[]).unwrap();
    }
    let id = s.prepare(SQL).unwrap();
    assert_eq!(decision(&s.explain(SQL).unwrap()).method, Hash(Left));
    for (point, after) in [
        (Checkpoint::Pin, 1),
        (Checkpoint::Scan, 5),
        (Checkpoint::Publish, 1),
    ] {
        let old = s.execute(id, &[]).unwrap();
        let checks = Cell::new(0);
        let stop = |p| {
            if p != point {
                return false;
            }
            checks.set(checks.get() + 1);
            checks.get() == after
        };
        assert_eq!(
            s.execute_with(id, &[], &Execution::new(&stop, &|| false))
                .unwrap_err()
                .code(),
            "CANCELLED"
        );
        assert!(s.current_cursor(id).is_none());
        assert_eq!(s.fetch(old, 1).unwrap_err().code(), "NO_CURSOR");
    }
    s.execute(id, &[]).unwrap();
    let (_, mut s) = fixture(1, 700);
    let id = s.prepare("select a.id from a join b on a.id=b.k").unwrap();
    let update = s.prepare_dml("update a set id=800 where id=1").unwrap();
    s.execute_dml(&update, &[]).unwrap();
    let scans = Cell::new(0);
    let stop = |p| {
        if p == Checkpoint::Scan {
            scans.set(scans.get() + 1);
        }
        scans.get() == 3
    };
    assert_eq!(
        s.execute_with(id, &[], &Execution::new(&stop, &|| false))
            .unwrap_err()
            .code(),
        "CANCELLED"
    );
    let cursor = s.execute(id, &[]).unwrap();
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
}

#[test]
fn paired_snapshot_survives_commit_and_rollback() {
    let (db, mut writer) = fixture(1, 1);
    let mut reader = db.open_session().unwrap();
    for table in ["a", "b"] {
        writer.collect_stats(&writer.table(table).unwrap()).unwrap();
    }
    writer.enable_transactions();
    let id = reader.prepare(SQL).unwrap();
    let own = writer.prepare(SQL).unwrap();
    let update = |s: &mut Session, table: &str| {
        let change = s
            .prepare_dml(&format!("update {table} set k=2 where id=1"))
            .unwrap();
        s.execute_dml(&change, &[]).unwrap();
    };
    update(&mut writer, "a");
    let (c, report) = writer.analyze(own, &[]).unwrap();
    assert_eq!(decision(&report).statistics, [false, true]);
    assert!(writer.fetch(c, 1).unwrap().is_empty());
    writer.savepoint("one").unwrap();
    update(&mut writer, "b");
    let before = writer.execute(own, &[]).unwrap();
    writer.rollback_to("one").unwrap();
    assert_eq!(writer.fetch(before, 1).unwrap(), [[Number(2), Number(2)]]);
    let after = writer.execute(own, &[]).unwrap();
    assert!(writer.fetch(after, 1).unwrap().is_empty());
    writer.rollback().unwrap();
    assert_eq!(
        decision(&writer.explain(SQL).unwrap()).statistics,
        [true, true]
    );
    for table in ["a", "b"] {
        update(&mut writer, table);
    }
    assert_eq!(
        decision(&reader.explain(SQL).unwrap()).statistics,
        [true, true]
    );
    // COMMIT после снятия блокировки каталога, до первого шага алгоритма.
    let pending = RefCell::new(Some(&mut writer));
    let publish = |p| {
        if p == Checkpoint::Scan {
            if let Some(w) = pending.borrow_mut().take() {
                w.commit().unwrap();
            }
        }
        false
    };
    let old = reader
        .execute_with(id, &[], &Execution::new(&publish, &|| false))
        .unwrap();
    assert!(pending.borrow().is_none());
    assert_eq!(reader.fetch(old, 1).unwrap(), [[Number(1), Number(1)]]);
    let new = reader.execute(id, &[]).unwrap();
    assert_eq!(reader.fetch(new, 1).unwrap(), [[Number(2), Number(2)]]);
}

#[test]
fn revalidate_both_tables_on_each_execution() {
    for side in ["a", "b"] {
        let (db, mut owner) = fixture(1, 1);
        db.create_principal("reader").unwrap();
        let mut s = db.open_session_as("reader").unwrap();
        s.set_current_schema("altora").unwrap();
        for table in ["a", "b"] {
            owner
                .grant(&owner.table(table).unwrap(), "reader", &[Select])
                .unwrap();
        }
        let id = s.prepare(SQL).unwrap();
        let table = owner.table(side).unwrap();
        let c = s.execute(id, &[]).unwrap();
        owner.revoke(&table, "reader", &[Select]).unwrap();
        assert_eq!(s.describe(id).unwrap_err().code(), "ACCESS_DENIED");
        assert_eq!(s.explain(SQL).unwrap_err().code(), "NO_TABLE");
        assert_eq!(s.fetch(c, 1).unwrap(), [[Number(1), Number(1)]]);
        assert_eq!(s.execute(id, &[]).unwrap_err().code(), "ACCESS_DENIED");
        owner.grant(&table, "reader", &[Select]).unwrap();
        let c = s.execute(id, &[]).unwrap();
        owner.execute_ddl(&format!("drop table {side}")).unwrap();
        owner
            .execute_ddl(&format!(
                "create table {side}(id number primary key,k number)"
            ))
            .unwrap();
        assert_eq!(s.describe(id).unwrap_err().code(), "STALE_TABLE");
        assert_eq!(s.fetch(c, 1).unwrap(), [[Number(1), Number(1)]]);
        assert_eq!(s.analyze(id, &[]).unwrap_err().code(), "STALE_TABLE");
    }
}

#[test]
fn estimate_counts_only_common_keys_and_ignores_statistics_of_other_columns() {
    let (_, mut s) = fixture(4, 4);
    // Для четырёх строк у всех четырёх вариантов одна цена.
    let tie = s.explain(SQL).unwrap();
    assert_eq!(decision(&tie).nested_cost, [32, 32]);
    assert_eq!(decision(&tie).hash_cost, [32, 32]);
    assert_eq!(decision(&tie).method, NestedLoops(Left));
    // У A частоты 1:1, 2:2, 4:1. У B частоты 1:1, 3:1, 4:2.
    for sql in ["update a set k=2 where id=3", "update b set k=4 where id=2"] {
        let dml = s.prepare_dml(sql).unwrap();
        s.execute_dml(&dml, &[]).unwrap();
    }
    for name in ["a", "b"] {
        s.collect_stats(&s.table(name).unwrap()).unwrap();
    }
    let plan = s.explain(SQL).unwrap();
    assert_eq!(decision(&plan).estimated_rows, 3);
    let mixed = s.explain("select b.id from a join b on a.id=b.k").unwrap();
    assert_eq!(decision(&mixed).statistics, [false, true]);
    assert_eq!(decision(&mixed).estimated_rows, 4);
}
