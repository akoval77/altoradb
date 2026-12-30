use altora_core::{Database, Instance, RowId, RowSnapshot, Session, Value, Value::*};

const CREATE: &str =
    "create table app.t (id number primary key, label varchar2(8), grp number not null)";
const UPDATE: &str = "update app.t set label = :v where grp = :g";
const DELETE: &str = "delete from app.t where id = :id";

fn sessions() -> (Session, Session) {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = instance.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    (a, instance.open_session().unwrap())
}

fn text(s: &str) -> Value {
    Text(s.into())
}

fn data() -> Vec<Vec<Value>> {
    vec![
        vec![Number(1), text("ёж"), Number(7)],
        vec![Number(2), Null, Number(7)],
        vec![Number(3), text("x"), Number(8)],
    ]
}

fn check_original(snapshot: &RowSnapshot) {
    let mut rows: Vec<_> = snapshot.scan().collect();
    rows.sort();
    assert_eq!(rows, data());
}

fn populate(s: &mut Session) -> Vec<RowId> {
    data()
        .iter()
        .map(|row| {
            s.execute_insert("insert into app.t values (:id, :label, :grp)", row)
                .unwrap()
        })
        .collect()
}

#[test]
fn plans_see_new_rows_and_old_cursors_keep_their_results() {
    let (mut a, mut b) = sessions();
    let update = a
        .prepare_dml("/* :skip */ UPDATE app.t SET label=:v WHERE grp=:G; -- :skip")
        .unwrap();
    assert_eq!(update.params(), ["V", "G"]);
    let delete = a.prepare_dml(DELETE).unwrap();
    assert_eq!(delete.params(), ["ID"]);
    let ids = populate(&mut a);
    let t = b.table("app.t").unwrap();
    let select = b.prepare("select * from app.t order by id").unwrap();
    let before = b.execute(select, &[]).unwrap();
    let own = a.prepare("select * from app.t order by id").unwrap();
    let cursor = a.execute(own, &[]).unwrap();
    let snapshot = b.row_snapshot(&t).unwrap();
    assert_eq!(a.execute_dml(&update, &[text("y"), Number(9)]), Ok(0));
    for _ in 0..2 {
        assert_eq!(a.execute_dml(&update, &[text("y"), Number(7)]), Ok(2));
    }
    for (i, key) in [Number(1), Number(2)].into_iter().enumerate() {
        assert_eq!(
            b.row_by_key(&t, &key).unwrap(),
            Some((ids[i], vec![key, text("y"), Number(7)]))
        );
    }
    assert_eq!(a.execute_dml(&delete, &[Number(2)]), Ok(1));
    assert_eq!(a.execute_dml(&delete, &[Number(2)]), Ok(0));
    assert_eq!(b.row_by_key(&t, &Number(2)).unwrap(), None);
    assert_eq!(
        b.row_by_key(&t, &Number(3)).unwrap(),
        Some((ids[2], data()[2].clone()))
    );
    check_original(&snapshot);
    assert_eq!(b.fetch(before, 10).unwrap(), data());
    assert_eq!(a.fetch(cursor, 10).unwrap(), data());
    let after = b.execute(select, &[]).unwrap();
    assert_eq!(
        b.fetch(after, 10).unwrap(),
        [vec![Number(1), text("y"), Number(7)], data()[2].clone()]
    );
    let new = a
        .execute_insert("insert into app.t values (2,null,8)", &[])
        .unwrap();
    assert!(!ids.contains(&new));
}

#[test]
fn conflicts_keep_all_rows_and_keys_then_same_plan_can_succeed() {
    let (mut a, b) = sessions();
    let ids = populate(&mut a);
    let t = b.table("app.t").unwrap();
    let before = b.row_snapshot(&t).unwrap();
    let update = a
        .prepare_dml("update app.t set id=:new where grp=:group")
        .unwrap();
    for (key, group, code) in [
        (Number(1), 8, "DUPLICATE_KEY"),
        (Number(9), 7, "DUPLICATE_KEY"),
        (Number(2), 7, "DUPLICATE_KEY"),
        (Null, 7, "NOT_NULL"),
        (text("9"), 7, "TYPE_MISMATCH"),
    ] {
        assert_eq!(
            a.execute_dml(&update, &[key, Number(group)])
                .unwrap_err()
                .code(),
            code
        );
        check_original(&b.row_snapshot(&t).unwrap());
        for (row, &id) in data().iter().zip(&ids) {
            assert_eq!(b.row_by_key(&t, &row[0]).unwrap(), Some((id, row.clone())));
        }
        assert_eq!(b.row_by_key(&t, &Number(9)).unwrap(), None);
    }
    assert_eq!(a.execute_dml(&update, &[Number(9), Number(8)]), Ok(1));
    assert_eq!(
        b.row_by_key(&t, &Number(9)).unwrap(),
        Some((ids[2], vec![Number(9), text("x"), Number(8)]))
    );
    assert_eq!(b.row_by_key(&t, &Number(3)).unwrap(), None);
    a.execute_insert("insert into app.t values(3,null,7)", &[])
        .unwrap();
    check_original(&before);
}

#[test]
fn validates_all_binds_before_scanning_an_empty_table() {
    let (mut a, _) = sessions();
    let p = a.prepare_dml(UPDATE).unwrap();
    for (values, code) in [
        (vec![Null], "BIND_COUNT"),
        (vec![Null, Null, Null], "BIND_COUNT"),
        (vec![Number(5), Number(7)], "TYPE_MISMATCH"),
        (vec![text("яяяяя"), Number(7)], "STRING_LENGTH"),
        (vec![Null, text("7")], "TYPE_MISMATCH"),
    ] {
        assert_eq!(a.execute_dml(&p, &values).unwrap_err().code(), code);
    }
    assert_eq!(a.execute_dml(&p, &[text("яяяя"), Number(7)]), Ok(0));
    let p = a
        .prepare_dml("update app.t set grp = :v where label = :x")
        .unwrap();
    assert_eq!(
        a.execute_dml(&p, &[Null, Null]).unwrap_err().code(),
        "NOT_NULL"
    );
    assert_eq!(
        a.execute_dml(&p, &[Number(1), Number(2)])
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
    let p = a
        .prepare_dml("delete from app.t where id = :a / :b")
        .unwrap();
    assert_eq!(
        a.execute_dml(&p, &[Number(1), Number(0)])
            .unwrap_err()
            .code(),
        "DIVISION_BY_ZERO"
    );
}

#[test]
fn nulls_repeated_names_and_heap_duplicates() {
    let (mut a, b) = sessions();
    a.execute_ddl("create table heap (x number, y varchar2(5))")
        .unwrap();
    for _ in 0..2 {
        a.execute_insert("insert into heap values (3, 'ёж')", &[])
            .unwrap();
    }
    a.execute_insert("insert into heap values (null, '')", &[])
        .unwrap();
    let p = a
        .prepare_dml("update heap set x=:n where x <= :N + 1")
        .unwrap();
    assert_eq!(p.params(), ["N"]);
    assert_eq!(a.execute_dml(&p, &[Number(2)]), Ok(2));
    let p = a
        .prepare_dml("update heap set y='a''b' where y >= :s")
        .unwrap();
    for v in [Null, text("")] {
        assert_eq!(a.execute_dml(&p, &[v]), Ok(0));
    }
    assert_eq!(a.execute_dml(&p, &[text("ёж")]), Ok(2));
    let p = a
        .prepare_dml("update heap set y = :v where y = 'a''b'")
        .unwrap();
    assert_eq!(a.execute_dml(&p, &[text("")]), Ok(2));
    for sql in [
        "delete from heap where y <> 'x'",
        "delete from heap where x != null",
        "delete from heap where x < 2",
        "delete from heap where y = ''",
    ] {
        let p = a.prepare_dml(sql).unwrap();
        assert_eq!(a.execute_dml(&p, &[]), Ok(0));
    }
    let p = a.prepare_dml("delete from heap where x > :p").unwrap();
    assert_eq!(a.execute_dml(&p, &[Null]), Ok(0));
    assert_eq!(a.execute_dml(&p, &[Number(1)]), Ok(2));
    let t = b.table("heap").unwrap();
    assert_eq!(
        b.row_snapshot(&t).unwrap().scan().collect::<Vec<_>>(),
        [[Null, Null]]
    );
}

#[test]
fn requires_one_predicate_and_a_current_table_definition() {
    let (mut a, mut b) = sessions();
    for (sql, code) in [
        ("update app.t set id=1", "SYNTAX"),
        ("delete from app.t;", "SYNTAX"),
        ("update app.t set id=1, grp=2 where id=1", "SYNTAX"),
        ("update app.t set id<>1 where id=1", "SYNTAX"),
        ("delete from app.t where id=1; drop table app.t", "SYNTAX"),
        ("update app.t set no_such=1 where id=1", "UNKNOWN_NAME"),
        ("delete from app.t where no_such=1", "UNKNOWN_NAME"),
        ("delete from missing where id=1", "NO_TABLE"),
    ] {
        assert_eq!(a.prepare_dml(sql).unwrap_err().code(), code, "{sql}");
    }
    let update = a
        .prepare_dml("update app.t set label=null where id=1")
        .unwrap();
    let delete = a.prepare_dml("delete from app.t where id=1").unwrap();
    b.execute_ddl("drop table app.t").unwrap();
    assert_eq!(a.prepare_dml(UPDATE).unwrap_err().code(), "NO_TABLE");
    assert_eq!(
        a.execute_dml(&delete, &[]).unwrap_err().code(),
        "STALE_TABLE"
    );
    b.execute_ddl(CREATE).unwrap();
    populate(&mut b);
    for p in [&update, &delete] {
        assert_eq!(a.execute_dml(p, &[]).unwrap_err().code(), "STALE_TABLE");
    }
    check_original(&b.row_snapshot(&b.table("app.t").unwrap()).unwrap());
}

#[test]
fn competing_writers_only_match_the_original_text_key_once() {
    let (mut a, mut b) = sessions();
    a.execute_ddl("create table codes(n number, code varchar2(4) primary key)")
        .unwrap();
    let id = a
        .execute_insert("insert into codes values(1, 'ёж')", &[])
        .unwrap();
    let table = b.table("codes").unwrap();
    let barrier = std::sync::Barrier::new(2);
    let run = |s: &mut Session, key: &str| {
        let p = s
            .prepare_dml("update codes set code=:v where code='ёж'")
            .unwrap();
        barrier.wait();
        s.execute_dml(&p, &[text(key)]).unwrap()
    };
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| run(&mut a, "a"));
        let second = run(&mut b, "b");
        (first.join().unwrap(), second)
    });
    let (winner, loser) = match results {
        (1, 0) => ("a", "b"),
        (0, 1) => ("b", "a"),
        _ => panic!("unexpected counts {results:?}"),
    };
    assert_eq!(b.row_by_key(&table, &text("ёж")).unwrap(), None);
    assert_eq!(b.row_by_key(&table, &text(loser)).unwrap(), None);
    assert_eq!(
        b.row_by_key(&table, &text(winner)).unwrap(),
        Some((id, vec![Number(1), text(winner)]))
    );
}
