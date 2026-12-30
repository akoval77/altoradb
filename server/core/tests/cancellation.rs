use altora_core::{
    Checkpoint, Database, Execution, Instance, Operation, Outcome,
    OutputBind::Out,
    Session,
    Value::{Null, Number, Text},
};
use std::cell::Cell;

fn fixture() -> Session {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    s.execute_ddl("create table t (id number primary key, v number)")
        .unwrap();
    for i in 0..1031 {
        let v = if i % 4 == 3 { Null } else { Number(i % 4) };
        s.execute_insert("insert into t values (:n,:v)", &[Number(i), v])
            .unwrap();
    }
    s
}

#[test]
fn abort_pin_scan_merge_or_publication_and_reuse_the_plan() {
    let mut s = fixture();
    let long = s
        .prepare("select id,v from t where id >= 0 order by v")
        .unwrap();
    let short = s.prepare_additional("select 7 from dual").unwrap();
    let live = s.execute(short, &[]).unwrap();
    for step in [
        Checkpoint::Pin,
        Checkpoint::Scan,
        Checkpoint::Merge,
        Checkpoint::Publish,
    ] {
        let old = s.execute(long, &[]).unwrap();
        let stop = |point| point == step;
        let execution = Execution::new(&stop, &|| false);
        let error = s.execute_prepared_with(long, &[], &execution).unwrap_err();
        assert_eq!(error.code(), "CANCELLED");
        assert_eq!(s.current_cursor(long), None);
        assert_eq!(s.fetch(old, 1).unwrap_err().code(), "NO_CURSOR");
    }
    assert_eq!(s.fetch(live, 1).unwrap(), [[Number(7)]]);
    let next = s.execute(short, &[]).unwrap();
    assert_eq!(s.fetch(next, 1).unwrap(), [[Number(7)]]);
}

#[test]
fn stable_merge_preserves_null_order_equal_rows_and_analyze() {
    let mut s = fixture();
    for direction in ["asc", "desc"] {
        let sql = format!("select id,v from t order by v {direction}");
        let plan = s.prepare(&sql).unwrap();
        let (cursor, report) = s.analyze(plan, &[]).unwrap();
        let sort = report
            .iter()
            .find(|node| node.operation == Operation::Sort)
            .unwrap();
        let counts = sort.actual.unwrap();
        assert_eq!((counts.starts, counts.reads, counts.rows), (1, 1031, 1031));
        let mut rows = s.fetch(cursor, 1024).unwrap();
        rows.extend(s.fetch(cursor, 1024).unwrap());
        let mut ids: Vec<_> = (0..1031).collect();
        ids.sort_by_key(|id| {
            if direction == "asc" {
                id % 4
            } else {
                3 - id % 4
            }
        });
        assert_eq!(rows.len(), ids.len());
        for (row, id) in rows.iter().zip(ids) {
            assert_eq!(row[0], Number(id));
        }
    }
}

#[test]
fn cancel_dml_during_preparation_and_before_application() {
    for manual in [false, true] {
        let mut s = fixture();
        let table = s.table("t").unwrap();
        if manual {
            s.enable_transactions();
            s.execute_insert("insert into t values (-1,42)", &[])
                .unwrap();
            s.savepoint("keep").unwrap();
        }
        for (sql, step) in [
            ("update t set v = 12 where id >= 0", Checkpoint::Change),
            ("delete from t where id >= 0", Checkpoint::Apply),
            ("insert into t values (2000,7)", Checkpoint::Apply),
        ] {
            let (plan, _) = s.prepare_statement(sql).unwrap();
            let stop = |point| point == step;
            let execution = Execution::new(&stop, &|| false);
            let err = s.execute_prepared_with(plan, &[], &execution).unwrap_err();
            assert_eq!(err.code(), "CANCELLED");
            let snapshot = s.row_snapshot(&table).unwrap();
            assert_eq!(snapshot.scan().len(), 1031 + usize::from(manual));
            assert!(snapshot.scan().all(|r| r[1] != Number(12)));
        }
        if manual {
            s.rollback_to("keep").unwrap();
            assert!(s.row_by_key(&table, &Number(-1)).unwrap().is_some());
        }
        let (plan, _) = s.prepare_statement("delete from t where id = 1").unwrap();
        assert_eq!(s.execute_prepared(plan, &[]), Ok(Outcome::Affected(1)));
    }
}

#[test]
fn staged_get_line_is_discarded_and_single_get_line_is_checked_before_pop() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    s.dbms_output().enable();
    s.dbms_output().put_line("line").unwrap();
    let (block, _) = s
        .prepare_with_output("begin dbms_output.get_line(:s,:n); dbms_output.disable; end;")
        .unwrap();
    let (single, _) = s
        .prepare_with_output("begin dbms_output.get_line(:s,:n); end;")
        .unwrap();
    let args = [Out(8), Out(4)];
    let seen = Cell::new(false);
    let stop = |point| point == Checkpoint::Output && seen.replace(true);
    assert_eq!(
        s.execute_output_prepared_with(block, &args, &Execution::new(&stop, &|| false))
            .unwrap_err()
            .code(),
        "CANCELLED"
    );
    assert_eq!(
        s.execute_output_prepared_with(
            single,
            &args,
            &Execution::new(&|point| point == Checkpoint::Output, &|| false)
        )
        .unwrap_err()
        .code(),
        "CANCELLED"
    );
    assert_eq!(
        s.execute_output_prepared(single, &args).unwrap(),
        [Text("line".into()), Number(0)]
    );
    assert_eq!(
        s.execute_output_prepared(single, &args).unwrap(),
        [Null, Number(1)]
    );
}

#[test]
fn cancelled_merge_releases_the_result_budget() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    s.execute_ddl("create table t (v varchar2(4000))").unwrap();
    let value = Text("x".repeat(4000));
    for _ in 0..512 {
        s.execute_insert("insert into t values (:v)", std::slice::from_ref(&value))
            .unwrap();
    }
    let first = s.prepare("select v from t order by v").unwrap();
    let second = s.prepare_additional("select v from t").unwrap();
    let execution = Execution::new(&|point| point == Checkpoint::Merge, &|| false);
    assert_eq!(
        s.execute_with(first, &[], &execution).unwrap_err().code(),
        "CANCELLED"
    );
    let cursor = s.execute(second, &[]).unwrap();
    assert_eq!(s.fetch(cursor, 1).unwrap(), [[value]]);
    // Резерва хватает на один такой результат, но не на два.
    assert_eq!(s.execute(first, &[]).unwrap_err().code(), "RESULT_LIMIT");
    assert!(s.close_cursor(cursor));
    s.execute(first, &[]).unwrap();
}
