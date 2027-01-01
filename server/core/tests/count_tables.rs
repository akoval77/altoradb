use altora_core::{
    AccessPath::{IndexRange, TableScan},
    Checkpoint, Counters, Database, Date, DecimalInput, Descriptor, Execution, Instance,
    Nullability, Operation, Outcome, Parameter, PredicateOptions, Privilege, ResultType,
    ResultValue, Session, Value,
    Value::{Null, Number},
};

fn sessions() -> (Session, Session) {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut owner = db.open_session().unwrap();
    owner
        .execute_ddl("create table t (id number primary key, amount number(8,2))")
        .unwrap();
    (owner, db.open_session().unwrap())
}

#[test]
fn count_empty_and_null_rows() {
    let (mut s, _) = sessions();
    let stmt = s.prepare("select count(*) from t").unwrap();
    assert_eq!(s.describe(stmt).unwrap().columns, ["COUNT"]);
    let cursor = s.execute(stmt, &[]).unwrap();
    assert_eq!(s.fetch(cursor, 2).unwrap(), [[Number(0)]]);
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
    s.execute_insert("insert into t values (:id, :amount)", &[Number(1), Null])
        .unwrap();
    let cursor = s.execute(stmt, &[]).unwrap();
    assert_eq!(s.fetch(cursor, 2).unwrap(), [[Number(1)]]);
}

#[test]
fn count_matching_rows() {
    let (mut s, _) = sessions();
    let stmt = s.prepare("select count(*) from t where id = :key").unwrap();
    s.execute_insert("insert into t values (:id, :amount)", &[Number(1), Null])
        .unwrap();
    for (key, count) in [(1, 1), (2, 0)] {
        let cursor = s.execute(stmt, &[key]).unwrap();
        assert_eq!(s.fetch(cursor, 2).unwrap(), [[Number(count)]]);
    }
}

#[test]
fn aggregate_is_exclusive_to_top_level_typed_user_tables() {
    for db in [Database::new().unwrap(), Database::new_typed().unwrap()] {
        let mut s = Instance::new(db).unwrap().open_session().unwrap();
        s.execute_ddl("create table names (count number, sum number)")
            .unwrap();
        s.execute_insert("insert into names values (7, 8)", &[])
            .unwrap();
        let id = s
            .prepare("select count, sum from names where count = 7 order by sum")
            .unwrap();
        let c = s.execute(id, &[]).unwrap();
        assert_eq!(s.fetch(c, 2).unwrap(), [[Number(7), Number(8)]]);
        let sql = "select count(*) from names";
        assert!(s.prepare_builtin(sql).is_err());
        assert_eq!(s.prepare(sql).is_ok(), s.typed_columns());
        assert!(s
            .prepare_output("begin select count(*) into :n from names; end;")
            .is_err());
        assert!(s
            .prepare_output("begin select count into :n from names; end;")
            .is_ok());
        for source in ["dual", "sys.v$version"] {
            let id = s
                .prepare(&format!("select count(*) from {source}"))
                .unwrap();
            assert_eq!(s.describe(id).unwrap().columns, ["EXPR_1"]);
            let (_, plan) = s.analyze(id, &[]).unwrap();
            assert!(matches!(plan[0].operation, Operation::MetadataCount(_)));
            assert_eq!(plan[0].actual.unwrap().reads, 0);
        }
    }
}

#[test]
fn unsupported_forms_fail_at_prepare() {
    let (mut s, _) = sessions();
    for sql in [
        "select count(id) from t",
        "select count() from t",
        "select count(distinct id) from t",
        "select count(1) from t",
        "select count(*) + 1 from t",
        "select count(*), count(*) from t",
        "select count(*), id from t",
        "select id, count(*) from t",
        "select count(*) n from t",
        "select count(*) as x$ from t",
        "select count(*) as :n from t",
        "select count(*) from t order by 1",
        "select count(*) from t group by id",
        "select count(*) from t join t on t.id=t.id",
        "select count(*) from t union all select count(*) from dual",
        "select count(*) from t where id > 0 and id < 5",
        "select count(*) from sys.user_tables",
        "select count(*) from all_tab_columns",
        "select sum(amount) from t",
    ] {
        assert!(s.prepare_v7(sql).is_err());
    }
    assert_eq!(
        s.prepare("select count(*) from t where missing=1")
            .unwrap_err()
            .code(),
        "UNKNOWN_NAME"
    );
    assert_eq!(
        s.prepare("select count(*) from missing")
            .unwrap_err()
            .code(),
        "NO_TABLE"
    );
}

#[test]
fn count_range_stats_match_filter_and_do_not_sort_or_retain_rows() {
    let (mut s, _) = sessions();
    s.execute_insert("insert into t values (9, null)", &[])
        .unwrap();
    for (id, amount) in [2, 1, 2, -1, 3].iter().enumerate() {
        s.execute_insert(
            &format!("insert into t values ({id},cast({amount} as number(8,2)))"),
            &[],
        )
        .unwrap();
    }
    let t = s.table("t").unwrap();
    s.collect_stats(&t).unwrap();
    for (bound, n) in [(2, 3), (4, 0)] {
        let sql =
            format!("select count(*) from altora.t where amount >= cast({bound} as number(8,2))");
        let id = s.prepare(&sql).unwrap();
        for (access, reads) in [(TableScan, 6), (IndexRange, n)] {
            let estimate = s.explain_with_access(&sql, access).unwrap();
            assert_eq!(estimate.len(), 3);
            assert_eq!(estimate[2].operation, Operation::Aggregate);
            assert_eq!(estimate[2].estimated_rows, 1);
            assert!(estimate.iter().all(|node| node.actual.is_none()));
            let (cursor, plan) = s.analyze_with_access(id, &[], access).unwrap();
            assert_eq!(plan[0].access.unwrap().index_cost, 3 + 2 * n);
            assert_eq!(plan[1].operation, Operation::Filter);
            assert_eq!(plan[2].operation, Operation::Aggregate);
            let stats = |reads, rows| {
                Some(Counters {
                    starts: 1,
                    reads,
                    rows,
                })
            };
            assert_eq!(plan[0].actual, stats(reads, reads));
            assert_eq!(plan[1].actual, stats(reads, n));
            assert_eq!(plan[2].actual, stats(n, 1));
            assert_eq!(s.fetch(cursor, 2).unwrap(), [[Number(n as i64)]]);
        }
    }
}

#[test]
fn exact_filters_keep_their_own_extensions_and_rebind_without_rounding() {
    let (mut s, _) = sessions();
    s.execute_ddl("create table events (stamp date, amount number(5,2))")
        .unwrap();
    for (second, amount) in [(10, "1.23"), (11, "1.24")] {
        s.execute_insert(&format!(
            "insert into events values (to_date('2024-02-29 00:00:{second}', 'YYYY-MM-DD HH24:MI:SS'), cast({amount} as number(5,2)))"
        ), &[]).unwrap();
    }
    let date =
        |second| Parameter::Value(Value::Date(Date::new(2024, 2, 29, 0, 0, second).unwrap()));
    let decimal = |n| Parameter::Decimal(DecimalInput::new(n, 3).unwrap());
    for (column, bound, both) in [
        ("stamp", date(10), date(11)),
        ("amount", decimal(1239), decimal(1240)),
    ] {
        let sql =
            format!("select CoUnT /* alias */ ( * ) AS n_rows from events where {column} <= :p;");
        let options = PredicateOptions {
            date: column == "stamp",
            number: column == "amount",
        };
        let wrong = PredicateOptions {
            date: !options.date,
            number: !options.number,
        };
        assert_eq!(
            s.prepare_with_predicates(&sql, wrong).unwrap_err().code(),
            "TYPE_MISMATCH"
        );
        let (id, _) = s.prepare_with_predicates(&sql, options).unwrap();
        let desc = s.describe_result(id).unwrap();
        assert_eq!(desc.columns, ["N_ROWS"]);
        assert_eq!(desc.params, ["P"]);
        assert_eq!(
            desc.descriptors,
            [Descriptor {
                data_type: ResultType::Number,
                nullability: Nullability::NotNull
            }]
        );
        for (arg, n) in [(bound, 1), (Parameter::Value(Null), 0), (both, 2)] {
            let Outcome::Cursor(c) = s.execute_parameters(id, &[arg]).unwrap() else {
                panic!()
            };
            assert_eq!(s.fetch_result(c, 2).unwrap(), [[ResultValue::Number(n)]]);
            assert!(s.fetch_result(c, 1).unwrap().is_empty());
        }
    }
}

#[test]
fn snapshots_survive_publication_and_rollback_but_each_execution_reads_again() {
    let (mut a, mut b) = sessions();
    a.enable_transactions();
    let sql = "select count(*) from t where id > 0";
    let writer = a.prepare(sql).unwrap();
    let reader = b.prepare(sql).unwrap();
    a.execute_insert("insert into t values (1,null)", &[])
        .unwrap();
    let own = a.execute(writer, &[]).unwrap();
    assert_eq!(a.fetch(own, 1).unwrap(), [[Number(1)]]);
    let old = b.execute(reader, &[]).unwrap();
    a.commit().unwrap();
    assert_eq!(b.fetch(old, 1).unwrap(), [[Number(0)]]);
    let published = b.execute(reader, &[]).unwrap();
    assert_eq!(b.fetch(published, 1).unwrap(), [[Number(1)]]);

    let delete = a.prepare_dml("delete from t where id = 1").unwrap();
    a.execute_dml(&delete, &[]).unwrap();
    let removed = a.execute(writer, &[]).unwrap();
    a.rollback().unwrap();
    assert_eq!(a.fetch(removed, 1).unwrap(), [[Number(0)]]);
    let restored = a.execute(writer, &[]).unwrap();
    assert_eq!(a.fetch(restored, 1).unwrap(), [[Number(1)]]);
}

#[test]
fn privileges_and_table_identity_precede_filter_evaluation() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    let ddl = "create table visible (v number)";
    a.execute_ddl(ddl).unwrap();
    db.create_principal("guest").unwrap();
    let mut b = db.open_session_as("guest").unwrap();
    let table = a.table("visible").unwrap();
    let sql = "select count(*) from altora.visible where v = 1 / :n";
    assert_eq!(b.prepare(sql).unwrap_err().code(), "NO_TABLE");
    a.grant(&table, "guest", &[Privilege::Select]).unwrap();
    let id = b.prepare(sql).unwrap();
    let old = b.execute(id, &[1]).unwrap();
    a.revoke(&table, "guest", &[Privilege::Select]).unwrap();
    assert_eq!(b.describe_result(id).unwrap_err().code(), "ACCESS_DENIED");
    assert_eq!(b.fetch(old, 1).unwrap(), [[Number(0)]]);
    assert_eq!(b.execute(id, &[0]).unwrap_err().code(), "ACCESS_DENIED");
    a.execute_ddl("drop table visible").unwrap();
    a.execute_ddl(ddl).unwrap();
    assert_eq!(b.execute(id, &[0]).unwrap_err().code(), "STALE_TABLE");
}

#[test]
fn cancellation_closes_the_previous_cursor_and_preserves_pending_rows() {
    let (mut s, _) = sessions();
    s.enable_transactions();
    for i in 0..300 {
        s.execute_insert(
            "insert into t values (:id, cast(1 as number(8,2)))",
            &[Number(i)],
        )
        .unwrap();
    }
    let id = s
        .prepare("select count(*) from t where amount >= cast(1 as number(8,2))")
        .unwrap();
    for target in [Checkpoint::Pin, Checkpoint::Scan, Checkpoint::Publish] {
        let cursor = s.execute(id, &[]).unwrap();
        let stop = |point| point == target;
        assert_eq!(
            s.execute_with(id, &[], &Execution::new(&stop, &|| false))
                .unwrap_err()
                .code(),
            "CANCELLED"
        );
        assert_eq!(s.current_cursor(id), None);
        assert!(s.fetch(cursor, 1).is_err());
    }
    let no_sort = |point| matches!(point, Checkpoint::Sort | Checkpoint::Merge);
    let cursor = s
        .execute_with(id, &[], &Execution::new(&no_sort, &|| false))
        .unwrap();
    assert_eq!(s.fetch(cursor, 2).unwrap(), [[Number(300)]]);
    s.rollback().unwrap();
    let empty = s.execute(id, &[]).unwrap();
    assert_eq!(s.fetch(empty, 2).unwrap(), [[Number(0)]]);
}
