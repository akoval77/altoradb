use altora_core::{
    Counters, Database, Instance,
    Operation::*,
    PlanNode, Session,
    Value::{Null, Number, Text},
};

fn session() -> Session {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    s.execute_ddl("create table app.t (id number primary key, label varchar2(4))")
        .unwrap();
    s
}

fn node(operation: altora_core::Operation, estimated_rows: usize) -> PlanNode {
    PlanNode {
        operation,
        estimated_rows,
        actual: None,
        access: None,
    }
}

fn actual(rows: usize, reads: usize) -> Option<Counters> {
    Some(Counters {
        starts: 1,
        rows,
        reads,
    })
}

#[test]
fn explain_parses_without_writes_binding_or_execution() {
    let mut s = session();
    let table = s.table("app.t").unwrap();
    let p = s.prepare("select 5 from dual").unwrap();
    let c = s.execute(p, &[]).unwrap();
    let insert = "insert into app.t values (1, 'x')";
    let expected = [node(Values, 1), node(Insert("APP.T".into()), 1)];
    assert_eq!(s.explain(insert).unwrap(), expected);
    assert_eq!(s.row_snapshot(&table).unwrap().scan().count(), 0);
    assert_eq!(s.row_by_key(&table, &Number(1)).unwrap(), None);
    let id = s.execute_insert(insert, &[]).unwrap();
    assert_eq!(s.explain(insert).unwrap(), expected);
    assert_eq!(
        s.explain("/* hint */ InSeRt into app.t values (:a, :b);")
            .unwrap(),
        expected
    );
    assert_eq!(
        s.explain("insert into app.t values (2, null)").unwrap(),
        expected
    );
    for (sql, code) in [
        ("insert into missing values (1)", "NO_TABLE"),
        ("insert into app.t values (2)", "COLUMN_COUNT"),
        (
            "insert into app.t values (2,null); drop table app.t",
            "SYNTAX",
        ),
        ("drop table app.t", "SYNTAX"),
        ("select x from app.t", "UNKNOWN_NAME"),
    ] {
        assert_eq!(s.explain(sql).unwrap_err().code(), code);
    }
    assert_eq!(s.row_snapshot(&table).unwrap().scan().count(), 1);
    assert_eq!(
        s.row_by_key(&table, &Number(1)).unwrap(),
        Some((id, vec![Number(1), Text("x".into())]))
    );
    assert_eq!(s.row_by_key(&table, &Number(2)).unwrap(), None);
    assert!(s.explain("select 1 / 0 from dual").is_ok());
    assert_eq!(s.fetch(c, 1).unwrap(), [[Number(5)]]);
}

#[test]
fn estimates_and_actuals_are_per_operator_and_per_execution() {
    let mut s = session();
    let sql = "select label from app.t where id >= :n order by id desc";
    let p = s.prepare(sql).unwrap();
    let (_, empty) = s.analyze(p, &[0]).unwrap();
    assert_eq!(empty.len(), 4);
    assert!(empty
        .iter()
        .all(|n| n.estimated_rows == 0 && n.actual == actual(0, 0)));
    for (id, label) in [
        (3, Null),
        (1, Text("a".into())),
        (4, Text("b".into())),
        (2, Text("c".into())),
    ] {
        s.execute_insert(
            "insert into app.t values (:id,:label)",
            &[Number(id), label],
        )
        .unwrap();
    }
    let mut expected = vec![
        node(TableScan("APP.T".into()), 4),
        node(Filter, 2),
        node(Sort, 2),
        node(Project, 2),
    ];
    assert_eq!(s.explain(sql).unwrap(), expected);
    let ordinary = s.execute(p, &[2]).unwrap();
    let rows = s.fetch(ordinary, 10).unwrap();
    assert_eq!(rows, [[Text("b".into())], [Null], [Text("c".into())]]);
    for (n, count) in [(2, 3), (5, 0), (1, 4)] {
        let (cursor, report) = s.analyze(p, &[n]).unwrap();
        assert_eq!(s.current_cursor(p), Some(cursor));
        expected[0].actual = actual(4, 4);
        expected[1].actual = actual(count, 4);
        expected[2].actual = actual(count, count);
        expected[3].actual = actual(count, count);
        assert_eq!(report, expected);
        let mut result = s.fetch(cursor, 2).unwrap();
        result.extend(s.fetch(cursor, 2).unwrap());
        assert!(s.fetch(cursor, 1).unwrap().is_empty());
        let ordinary = s.execute(p, &[n]).unwrap();
        assert_eq!(s.fetch(ordinary, 10).unwrap(), result);
    }
    assert_eq!(
        s.explain("select * from app.t where id = :id").unwrap(),
        [
            node(TableScan("APP.T".into()), 4),
            node(Filter, 1),
            node(Project, 1)
        ]
    );
    assert_eq!(s.analyze(p, &[]).unwrap_err().code(), "BIND_COUNT");
    assert_eq!(s.current_cursor(p), None);
    s.execute_ddl("drop table app.t").unwrap();
    s.execute_ddl("create table app.t (id number primary key, label varchar2(4))")
        .unwrap();
    assert_eq!(s.analyze(p, &[1]).unwrap_err().code(), "STALE_TABLE");
}

#[test]
fn builtins_include_all_branches_and_metadata_access() {
    let mut s = session();
    let sql = "select :x from dual union all select count(*) from sys.v$version order by 1";
    let mut expected = vec![
        node(BuiltinScan("SYS.DUAL"), 1),
        node(Project, 1),
        node(MetadataCount("SYS.V$VERSION"), 1),
        node(UnionAll(2), 2),
        node(Sort, 2),
    ];
    assert_eq!(s.explain(sql).unwrap(), expected);
    let p = s.prepare_builtin(sql).unwrap();
    let (cursor, report) = s.analyze(p, &[2]).unwrap();
    for (node, reads) in expected.iter_mut().zip([1, 1, 0, 2, 2]) {
        node.actual = actual(node.estimated_rows, reads);
    }
    assert_eq!(report, expected);
    let rows = s.fetch(cursor, 10).unwrap();
    assert_eq!(rows, [[Number(1)], [Number(2)]]);
    let ordinary = s.execute(p, &[2]).unwrap();
    assert_eq!(s.fetch(ordinary, 10).unwrap(), rows);
}

#[test]
fn explain_counts_live_rows_after_delete() {
    let mut s = session();
    let sql = "select id from app.t";
    for id in 1..=3 {
        s.execute_insert("insert into app.t values (:k, null)", &[Number(id)])
            .unwrap();
    }
    let prepared = s.prepare(sql).unwrap();
    let delete = s.prepare_dml("delete from app.t where id = 2").unwrap();
    assert_eq!(s.execute_dml(&delete, &[]).unwrap(), 1);
    let scan = node(TableScan("APP.T".into()), 2);
    assert_eq!(s.explain(sql).unwrap()[0], scan);
    let (cursor, plan) = s.analyze(prepared, &[]).unwrap();
    assert_eq!(plan[0].estimated_rows, 2);
    assert_eq!(plan[0].actual, actual(2, 2));
    assert_eq!(s.fetch(cursor, 3).unwrap(), [[Number(1)], [Number(3)]]);
}
