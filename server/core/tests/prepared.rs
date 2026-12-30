use altora_core::{
    ColumnType, CursorId, Database, Instance, Outcome, Session, StatementId, StatementKind,
    Value::{self, Null, Number, Text},
};
use Outcome::{Affected, Cursor};
use StatementKind::{Delete, Insert, Select, Update};

const CREATE: &str = "create table app.t (id number primary key, label varchar2(8), grp number)";
const INSERT: &str = "/* :skip */ InSeRt into app.t values (:id, :label, :ID)";
const UPDATE: &str = "update app.t set label=:v where grp=:g";
const DELETE: &str = "delete from app.t where id=:id";
const SELECT: &str = "select * from app.t order by id";

fn sessions() -> (Session, Session) {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = instance.open_session().unwrap();
    a.execute_ddl(CREATE).unwrap();
    (a, instance.open_session().unwrap())
}

fn prepare(s: &mut Session, sql: &str, expected: StatementKind, params: &[&str]) -> StatementId {
    let (id, kind) = s.prepare_statement(sql).unwrap();
    assert_eq!(kind, expected);
    assert_eq!(s.statement_id(id.number()), Ok(id));
    let desc = s.describe(id).unwrap();
    assert_eq!(desc.params, params);
    if kind != Select {
        assert!(desc.columns.is_empty() && desc.column_types.is_empty());
    }
    id
}

fn cursor(s: &mut Session, id: StatementId, values: &[Value]) -> CursorId {
    let Cursor(c) = s.execute_prepared(id, values).unwrap() else {
        panic!()
    };
    assert_eq!(s.current_cursor(id), Some(c));
    c
}

#[test]
fn typed_writes_and_reads_share_registry_but_only_select_opens_cursors() {
    let (mut a, mut b) = sessions();
    let ins = prepare(&mut a, INSERT, Insert, &["ID", "LABEL"]);
    let upd = prepare(&mut a, UPDATE, Update, &["V", "G"]);
    let del = prepare(&mut a, DELETE, Delete, &["ID"]);
    let sel = prepare(&mut a, SELECT, Select, &[]);
    let desc = a.describe(sel).unwrap();
    assert_eq!(desc.columns, ["ID", "LABEL", "GRP"]);
    assert_eq!(
        desc.column_types,
        [
            ColumnType::Number,
            ColumnType::Varchar2(8),
            ColumnType::Number
        ]
    );

    let values = [Number(1), Text("ёж".into())];
    assert_eq!(
        b.execute_prepared(ins, &values).unwrap_err().code(),
        "NO_STATEMENT"
    );
    assert_eq!(a.execute_prepared(ins, &values), Ok(Affected(1)));
    let live = cursor(&mut a, sel, &[]);
    for (binds, code) in [
        (&values[..], "DUPLICATE_KEY"),
        (&values[..1], "BIND_COUNT"),
        (&[Number(2), Number(4)][..], "TYPE_MISMATCH"),
        (&[Null, Null][..], "NOT_NULL"),
        (&[Number(2), Text("яяяяя".into())][..], "STRING_LENGTH"),
    ] {
        assert_eq!(a.execute_prepared(ins, binds).unwrap_err().code(), code);
    }
    assert_eq!(a.execute_prepared(ins, &[Number(2), Null]), Ok(Affected(1)));
    assert_eq!(a.execute_prepared(upd, &[Null, Number(1)]), Ok(Affected(1)));
    assert_eq!(a.execute_prepared(del, &[Number(2)]), Ok(Affected(1)));
    assert_eq!(a.execute_prepared(del, &[Number(2)]), Ok(Affected(0)));
    for id in [ins, upd, del] {
        assert_eq!(a.current_cursor(id), None);
    }
    assert_eq!(
        a.fetch(live, 10).unwrap(),
        [[Number(1), Text("ёж".into()), Number(1)]]
    );
    let (new, report) = a.analyze(sel, &[]).unwrap();
    assert_eq!(report[0].actual.unwrap().rows, 1);
    assert_eq!(a.fetch(new, 10).unwrap(), [[Number(1), Null, Number(1)]]);
}

#[test]
fn select_only_entry_points_never_execute_writes() {
    let (mut a, _) = sessions();
    a.execute_insert("insert into app.t values (1, 'a', 7)", &[])
        .unwrap();
    for sql in [
        "insert into app.t values (2, null, 7)",
        "update app.t set id=3 where id=1",
        "delete from app.t where id=1",
    ] {
        let (id, _) = a.prepare_statement(sql).unwrap();
        assert_eq!(a.execute(id, &[]).unwrap_err().code(), "NOT_SELECT");
        assert_eq!(a.analyze(id, &[]).unwrap_err().code(), "NOT_SELECT");
        assert!(a.prepare_additional(sql).is_err());
        assert!(a.prepare_additional_builtin(sql).is_err());
        assert!(a.release_stmt(id));
        assert_eq!(
            a.execute_prepared(id, &[]).unwrap_err().code(),
            "NO_STATEMENT"
        );
    }
    let t = a.table("app.t").unwrap();
    assert_eq!(
        a.row_snapshot(&t).unwrap().scan().collect::<Vec<_>>(),
        [[Number(1), Text("a".into()), Number(7)]]
    );
}

#[test]
fn stale_statements_do_not_retarget_a_replacement_table() {
    let (mut a, mut b) = sessions();
    let ins = prepare(&mut a, INSERT, Insert, &["ID", "LABEL"]);
    let upd = prepare(&mut a, UPDATE, Update, &["V", "G"]);
    let del = prepare(&mut a, DELETE, Delete, &["ID"]);
    let sel = prepare(&mut a, SELECT, Select, &[]);
    let other = a.prepare_additional(SELECT).unwrap();
    a.execute_prepared(ins, &[Number(1), Null]).unwrap();
    let live = cursor(&mut a, other, &[]);
    b.execute_ddl("drop table app.t").unwrap();
    assert_eq!(a.prepare_statement(INSERT).unwrap_err().code(), "NO_TABLE");
    assert_eq!(
        a.execute_prepared(ins, &[Number(2), Null])
            .unwrap_err()
            .code(),
        "STALE_TABLE"
    );
    b.execute_ddl(&CREATE.replace("(8)", "(16)")).unwrap();
    b.execute_insert("insert into app.t values (1, 'new', 7)", &[])
        .unwrap();
    for (id, values) in [
        (ins, vec![Number(2), Null]),
        (upd, vec![Null, Number(7)]),
        (del, vec![Number(1)]),
        (sel, vec![]),
    ] {
        assert_eq!(
            a.execute_prepared(id, &values).unwrap_err().code(),
            "STALE_TABLE"
        );
    }
    assert_eq!(a.fetch(live, 10).unwrap(), [[Number(1), Null, Number(1)]]);
    let current = prepare(&mut a, SELECT, Select, &[]);
    assert_eq!(
        a.describe(current).unwrap().column_types[1],
        ColumnType::Varchar2(16)
    );
    let c = cursor(&mut a, current, &[]);
    assert_eq!(
        a.fetch(c, 10).unwrap(),
        [[Number(1), Text("new".into()), Number(7)]]
    );
}

#[test]
fn failed_preparations_share_no_slots_and_bind_errors_close_only_the_target_cursor() {
    let (mut s, _) = sessions();
    let first = s.prepare_additional_builtin("select 1 from dual").unwrap();
    let live = cursor(&mut s, first, &[]);
    for sql in [
        "create table x (n number)",
        "insert into app.t values (1)",
        "delete from app.t",
        "select 1 from dual; drop table app.t",
    ] {
        assert!(s.prepare_statement(sql).is_err());
    }
    for sql in ["select :x from dual", "select id from app.t where grp=:x"] {
        let id = prepare(&mut s, sql, Select, &["X"]);
        for (values, code) in [
            (vec![Text("1".into())], "TYPE_MISMATCH"),
            (vec![Null], "TYPE_MISMATCH"),
            (vec![], "BIND_COUNT"),
        ] {
            let c = cursor(&mut s, id, &[Number(1)]);
            assert_eq!(s.execute_prepared(id, &values).unwrap_err().code(), code);
            assert_eq!(s.current_cursor(id), None);
            assert_eq!(s.fetch(c, 1).unwrap_err().code(), "NO_CURSOR");
        }
    }
    for _ in 0..13 {
        s.prepare_statement(INSERT).unwrap();
    }
    assert_eq!(
        s.prepare_statement(DELETE).unwrap_err().code(),
        "STATEMENT_LIMIT"
    );
    assert_eq!(
        s.prepare_additional(SELECT).unwrap_err().code(),
        "STATEMENT_LIMIT"
    );
    assert_eq!(s.fetch(live, 1).unwrap(), [[Number(1)]]);
    assert!(s.release_stmt(first));
    let (id, _) = s.prepare_statement(UPDATE).unwrap();
    s.prepare("select 1 from dual").unwrap();
    assert_eq!(s.describe(id).unwrap_err().code(), "NO_STATEMENT");
}

#[test]
fn cast_text_reuses_typed_slots_without_affecting_numeric_selects() {
    let (mut s, _) = sessions();
    let sql = "select cast(:p as varchar2(16)) as v, :k+2 as n,
               CAST(:P AS VARCHAR2(20)) as w from sys.dual";
    assert!(s.prepare_statement(sql).is_err());
    let (plan, kind) = s.prepare_with_output(sql).unwrap();
    assert_eq!(kind, Select);
    let desc = s.describe(plan).unwrap();
    assert_eq!(desc.params, ["P", "K"]);
    assert_eq!(desc.columns, ["V", "N", "W"]);
    assert_eq!(
        desc.column_types,
        [
            ColumnType::Varchar2(16),
            ColumnType::Number,
            ColumnType::Varchar2(20)
        ]
    );
    let other = s.prepare_additional("select 42 from dual").unwrap();
    let kept = cursor(&mut s, other, &[]);
    for value in [
        Null,
        Text("Привет".into()),
        Text("Я".repeat(8)),
        Text(" ".into()),
        Text(String::new()),
        Text("ёж".into()),
    ] {
        let c = cursor(&mut s, plan, &[value.clone(), Number(3)]);
        let want = if value == Text(String::new()) {
            Null
        } else {
            value
        };
        assert_eq!(s.fetch(c, 2).unwrap(), [[want.clone(), Number(5), want]]);
    }
    for (values, code) in [
        (vec![Number(1), Number(3)], "TYPE_MISMATCH"),
        (vec![Null, Null], "TYPE_MISMATCH"),
        (vec![Null], "BIND_COUNT"),
        (vec![Text("Я".repeat(8) + "1"), Number(3)], "STRING_LENGTH"),
        (vec![Text("a\0b".into()), Number(3)], "BAD_ENCODING"),
    ] {
        let c = cursor(&mut s, plan, &[Text("ok".into()), Number(0)]);
        assert_eq!(s.execute_prepared(plan, &values).unwrap_err().code(), code);
        assert_eq!(s.current_cursor(plan), None);
        assert_eq!(s.fetch(c, 1).unwrap_err().code(), "NO_CURSOR");
    }
    assert_eq!(
        s.execute(plan, &[0, 1]).unwrap_err().code(),
        "TYPE_MISMATCH"
    );
    assert_eq!(s.fetch(kept, 1).unwrap(), [[Number(42)]]);
}

#[test]
fn cast_rejects_unsupported_forms_and_conflicts_at_prepare() {
    let (mut s, _) = sessions();
    for projection in [
        "cast(:p as varchar2(0))",
        "cast(:p as varchar2(4001))",
        "cast('x' as varchar2(1))",
        "cast(:p as number)",
        "cast(:p as varchar2(4)) + 1",
        "cast(:p as varchar2)",
        "cast(:p as varchar2(4 char))",
    ] {
        assert!(s
            .prepare_with_output(&format!("select {projection} from dual"))
            .is_err());
    }
    for projection in [
        "cast(:p as varchar2(4)), 1+:P",
        ":P, cast(:p as varchar2(4))",
        "cast(:p as varchar2(4)), 1 from dual union all select 'x', :p",
    ] {
        assert_eq!(
            s.prepare_with_output(&format!("select {projection} from dual"))
                .unwrap_err()
                .code(),
            "TYPE_MISMATCH"
        );
    }
    assert!(s
        .prepare_with_output("begin select cast(:p as varchar2(8)) into :x from dual; end;")
        .is_err());
    let (plan,_) = s.prepare_with_output("select cast(:p as varchar2(9)) from dual union all select cast(:P as varchar2(1)) from dual").unwrap();
    assert_eq!(
        s.describe(plan).unwrap().column_types,
        [ColumnType::Varchar2(9)]
    );
    assert_eq!(
        s.execute_prepared(plan, &[Text("ё".into())])
            .unwrap_err()
            .code(),
        "STRING_LENGTH"
    );
    let c = cursor(&mut s, plan, &[Text("x".into())]);
    assert_eq!(
        s.fetch(c, 2).unwrap(),
        [[Text("x".into())], [Text("x".into())]]
    );
}

#[test]
fn repeated_cast_obeys_session_results_limit() {
    let (mut s, _) = sessions();
    let sql = vec!["select cast(:p as varchar2(4000)) from dual"; 600].join(" union all ");
    let (plan, _) = s.prepare_with_output(&sql).unwrap();
    assert_eq!(
        s.execute_prepared(plan, &[Text("я".repeat(2000))])
            .unwrap_err()
            .code(),
        "RESULT_LIMIT"
    );
    let c = cursor(&mut s, plan, &[Null]);
    assert_eq!(s.fetch(c, 1).unwrap(), [[Null]]);
}
