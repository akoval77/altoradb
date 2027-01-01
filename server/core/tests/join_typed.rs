use altora_core::{
    Checkpoint, Database, Date, Descriptor, Execution, Instance,
    JoinMethod::{self, Auto, Hash, Merge, NestedLoops},
    JoinOptions,
    JoinSide::{Left, Right},
    Nullability::{NotNull, Nullable},
    Privilege::Select,
    ResultType,
    ResultValue::{Date as Time, Decimal, Null, Number},
    Session, Value,
};

const SQL: &str = "select b.d,a.amount,a.id,b.d from a join b on a.id=b.id";
const METHODS: [JoinMethod; 6] = [
    Auto,
    Hash(Left),
    Hash(Right),
    NestedLoops(Left),
    NestedLoops(Right),
    Merge,
];
fn change(s: &mut Session, sql: &str) {
    let (stmt, _) = s.prepare_v7(sql).unwrap();
    s.execute_prepared(stmt, &[]).unwrap();
    assert!(s.release_stmt(stmt));
}
fn fixture() -> (std::sync::Arc<Instance>, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table a(id number primary key,amount number(9,3) not null)")
        .unwrap();
    s.execute_ddl("create table b(id number primary key,d date)")
        .unwrap();
    change(
        &mut s,
        "insert into a values(1,cast(-10.120 as number(9,3)))",
    );
    change(&mut s, "insert into a values(2,cast(0 as number(9,3)))");
    change(
        &mut s,
        "insert into b values(1,to_date('2028-02-29 23:59:58','YYYY-MM-DD HH24:MI:SS'))",
    );
    change(&mut s, "insert into b values(2,null)");
    (db, s)
}
#[test]
fn descriptors_and_batches_follow_projection_in_both_orders() {
    let (_, mut s) = fixture();
    let date = Descriptor {
        data_type: ResultType::Date,
        nullability: Nullable,
    };
    let amount = Descriptor {
        data_type: ResultType::Decimal {
            precision: 9,
            scale: 3,
        },
        nullability: NotNull,
    };
    let key = Descriptor {
        data_type: ResultType::Number,
        nullability: NotNull,
    };
    let time = Time(Date::new(2028, 2, 29, 23, 59, 58).unwrap());
    for sql in [
        SQL,
        "select b.d,a.amount,a.id,b.d from b inner join a on b.id=a.id",
    ] {
        let id = s.prepare(sql).unwrap();
        let d = s.describe_result(id).unwrap();
        assert_eq!(d.columns, ["D", "AMOUNT", "ID", "D"]);
        assert_eq!(d.descriptors, [date, amount, key, date]);
        for method in METHODS {
            let (c, _) = s
                .analyze_with_join(
                    id,
                    &[],
                    JoinOptions {
                        method,
                        ..Default::default()
                    },
                )
                .unwrap();
            // analyze_with_join открывает обычный курсор. Проверяем его
            // порции и отдельно сверяем расширенную выдачу execute_result.
            let mut got = Vec::new();
            for _ in 0..2 {
                let batch = s.fetch(c, 1).unwrap();
                assert_eq!(batch.len(), 1);
                got.push(
                    batch
                        .into_iter()
                        .next()
                        .unwrap()
                        .into_iter()
                        .map(altora_core::ResultValue::from)
                        .collect::<Vec<_>>(),
                );
            }
            assert!(s.fetch(c, 1).unwrap().is_empty());
            assert!(got.contains(&vec![
                time.clone(),
                Decimal(-10120),
                Number(1),
                time.clone()
            ]));
            assert!(got.contains(&vec![Null, Decimal(0), Number(2), Null]));
            assert!(s.close_cursor(c));
            let c = s.execute_result(id, &[]).unwrap();
            for _ in 0..2 {
                let batch = s.fetch_result(c, 1).unwrap();
                assert_eq!(batch.len(), 1);
                assert!(got.contains(&batch[0]));
                got.retain(|r| r != &batch[0]);
            }
            assert!(got.is_empty());
            assert!(s.fetch_result(c, 1).unwrap().is_empty());
            assert!(s.close_cursor(c));
        }
    }
    for key in ["a.amount=b.id", "a.id=b.d", "b.d=a.amount"] {
        let sql = format!("select a.id from a join b on {key}");
        assert_eq!(s.prepare(&sql).unwrap_err().code(), "TYPE_MISMATCH");
    }
}

#[test]
fn snapshots_permissions_and_cancellation_cover_both_tables() {
    let (db, mut writer) = fixture();
    db.create_principal("reader").unwrap();
    let mut s = db.open_session_as("reader").unwrap();
    s.set_current_schema("altora").unwrap();
    for t in ["a", "b"] {
        assert_eq!(s.prepare(SQL).unwrap_err().code(), "NO_TABLE");
        writer
            .grant(&writer.table(t).unwrap(), "reader", &[Select])
            .unwrap();
    }
    let id = s.prepare(SQL).unwrap();
    writer.enable_transactions();
    let c = s.execute_result(id, &[]).unwrap();
    change(
        &mut writer,
        "update a set amount=cast(1 as number(9,3)) where id=1",
    );
    change(&mut writer, "update b set d=null where id=1");
    writer.commit().unwrap();
    let old = s.fetch_result(c, 2).unwrap();
    let time = Time(Date::new(2028, 2, 29, 23, 59, 58).unwrap());
    assert!(old.contains(&vec![time.clone(), Decimal(-10120), Number(1), time]));
    let c = s.execute_result(id, &[]).unwrap();
    assert!(s
        .fetch_result(c, 2)
        .unwrap()
        .contains(&vec![Null, Decimal(1000), Number(1), Null]));
    let stop = |p| p == Checkpoint::Publish;
    assert_eq!(
        s.execute_result_with(id, &[], &Execution::new(&stop, &|| false))
            .unwrap_err()
            .code(),
        "CANCELLED"
    );
    assert!(s.current_cursor(id).is_none());
    for t in ["a", "b"] {
        let table = writer.table(t).unwrap();
        writer.revoke(&table, "reader", &[Select]).unwrap();
        assert_eq!(
            s.execute_result(id, &[]).unwrap_err().code(),
            "ACCESS_DENIED"
        );
        writer.grant(&table, "reader", &[Select]).unwrap();
    }
}

#[test]
fn exact_projection_is_reserved_for_every_matching_pair() {
    let (_, mut s) = fixture();
    s.execute_ddl("create table copies(k number, label varchar2(4000))")
        .unwrap();
    let label = Value::Text("x".repeat(4000));
    for _ in 0..300 {
        s.execute_insert(
            "insert into copies values(1,:s)",
            std::slice::from_ref(&label),
        )
        .unwrap();
    }
    let id=s.prepare("select a.amount,copies.label,a.amount,copies.label from a join copies on a.id=copies.k").unwrap();
    for method in METHODS {
        assert_eq!(
            s.analyze_with_join(
                id,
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
        assert!(s.current_cursor(id).is_none());
    }
}
