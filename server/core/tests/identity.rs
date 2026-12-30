use altora_core::{
    prepare,
    ColumnType::{Number as Numeric, Varchar2},
    Database, Instance, Operation,
    Outcome::Affected,
    Session, StatementId,
    Value::{self, Number, Text},
};
use std::sync::Arc;

fn instance() -> Arc<Instance> {
    Instance::new(Database::new().unwrap()).unwrap()
}

fn rows(s: &mut Session, plan: StatementId) -> Vec<Vec<Value>> {
    let cursor = s.execute(plan, &[]).unwrap();
    s.fetch(cursor, 10).unwrap()
}

#[test]
fn identities_are_local_to_a_database_and_sessions_choose_schemas_independently() {
    let db = instance();
    let other = instance();
    assert_eq!(
        db.open_session_as("alpha").err().unwrap().code(),
        "NO_PRINCIPAL"
    );
    let alpha = db.create_principal("Alpha").unwrap();
    let beta = db.create_principal("beta").unwrap();
    assert_ne!(alpha, beta);
    assert!(other.open_session_as("alpha").is_err());
    assert_ne!(other.create_principal("alpha").unwrap(), alpha);
    let extra = db.create_schema("Extra_1$", "alpha").unwrap();
    assert!(db.create_principal("ALPHA").is_err());
    assert!(db.create_principal("extra_1$").is_err());
    assert!(db.open_session_as("extra_1$").is_err());
    assert!(db.create_schema("alpha", "beta").is_err());
    assert!(db.create_schema("missing", "unknown").is_err());
    assert!(db.create_principal("sys").is_err());
    assert!(db.create_schema("sys", "alpha").is_err());

    let mut a = db.open_session_as("alpha").unwrap();
    let b = db.open_session_as("ALPHA").unwrap();
    let c = db.open_session_as("Beta").unwrap();
    assert_ne!(a.id(), b.id());
    assert_eq!(a.principal_id(), alpha);
    assert_eq!(b.principal_id(), alpha);
    assert_eq!(c.principal_id(), beta);
    assert_eq!(a.schema_id(), b.schema_id());
    assert_eq!(a.current_schema(), "ALPHA");
    a.set_current_schema("beta").unwrap();
    assert_eq!(a.schema_id(), c.schema_id());
    assert_eq!(a.current_schema(), "BETA");
    assert_eq!(a.principal_id(), alpha);
    assert_eq!(a.user(), "ALPHA");
    assert_eq!(b.current_schema(), "ALPHA");
    a.set_current_schema("extra_1$").unwrap();
    assert_eq!(
        a.set_current_schema("missing").unwrap_err().code(),
        "NO_SCHEMA"
    );
    for invalid in [
        "",
        "x.y",
        " beta",
        "beta/**/",
        "β",
        "1alpha",
        "select",
        &"x".repeat(31),
    ] {
        assert!(a.set_current_schema(invalid).is_err());
        assert!(db.create_principal(invalid).is_err());
        assert!(db.create_schema(invalid, "alpha").is_err());
        assert!(db.open_session_as(invalid).is_err());
    }
    assert_eq!(a.schema_id(), extra);
    assert_eq!(a.current_schema(), "EXTRA_1$");
}

#[test]
fn user_is_a_projection_in_every_builtin_branch() {
    let db = instance();
    db.create_principal("long_name").unwrap();
    let mut s = db.open_session_as("long_name").unwrap();
    let sql = "select user, 'USER', :user from dual /* USER */
        union all select 'x', USER, :USER from sys.v$version
        union all select user, 'longer text', :user from sys.dual";
    let old = s.prepare_builtin(sql).unwrap();
    s.set_current_schema("app").unwrap();
    for id in [
        old,
        s.prepare_additional(sql).unwrap(),
        s.prepare_statement(sql).unwrap().0,
    ] {
        let desc = s.describe(id).unwrap();
        assert_eq!(desc.columns[0], "USER");
        assert_eq!(desc.params, ["USER"]);
        assert_eq!(desc.column_types, [Varchar2(9), Varchar2(11), Numeric]);
        let cursor = s.execute(id, &[7]).unwrap();
        assert_eq!(
            s.fetch(cursor, 10).unwrap(),
            [
                [Text("LONG_NAME".into()), Text("USER".into()), Number(7)],
                [Text("x".into()), Text("LONG_NAME".into()), Number(7)],
                [
                    Text("LONG_NAME".into()),
                    Text("longer text".into()),
                    Number(7)
                ],
            ]
        );
    }
    let last = s
        .prepare("select 'x' from dual union all select user from dual")
        .unwrap();
    assert_eq!(s.describe(last).unwrap().column_types, [Varchar2(9)]);
    let sql = "select user from dual";
    let mut local = db.open_session().unwrap();
    let id = local.prepare(sql).unwrap();
    assert_eq!(rows(&mut local, id), [[Text("ALTORA".into())]]);
    assert_eq!(prepare(sql).unwrap().column_types(), [Varchar2(6)]);
}

#[test]
fn only_new_unqualified_names_follow_the_current_schema() {
    let db = instance();
    let mut s = db.open_session().unwrap();
    let peer = db.open_session().unwrap();
    s.execute_ddl("create table t (n number)").unwrap();
    s.execute_insert("insert into t values (1)", &[]).unwrap();
    let old = s.prepare("select n from t order by n").unwrap();
    let cursor = s.execute(old, &[]).unwrap();
    let insert = s.prepare_statement("insert into t values (2)").unwrap().0;
    let update = s.prepare_dml("update t set n=3 where n=1").unwrap();
    let delete = s.prepare_statement("delete from t where n=2").unwrap().0;
    s.set_current_schema("app").unwrap();
    assert_eq!(s.fetch(cursor, 1).unwrap(), [[Number(1)]]);
    assert_eq!(s.table("t").unwrap_err().code(), "NO_TABLE");
    s.execute_ddl("create table t (n number)").unwrap();
    assert_eq!(peer.table("t").unwrap(), s.table("altora.t").unwrap());
    assert_ne!(peer.table("t").unwrap(), s.table("t").unwrap());
    assert_eq!(s.table("t").unwrap(), peer.table("app.t").unwrap());
    s.execute_insert("insert into t values (4)", &[]).unwrap();
    assert_eq!(s.execute_prepared(insert, &[]), Ok(Affected(1)));
    assert_eq!(s.execute_dml(&update, &[]), Ok(1));
    assert_eq!(rows(&mut s, old), [[Number(2)], [Number(3)]]);
    assert_eq!(s.execute_prepared(delete, &[]), Ok(Affected(1)));
    let new = s.prepare_additional("select n from t").unwrap();
    assert_eq!(rows(&mut s, new), [[Number(4)]]);
    assert_eq!(rows(&mut s, old), [[Number(3)]]);
    assert_eq!(
        s.explain("select * from t").unwrap()[0].operation,
        Operation::TableScan("APP.T".into())
    );
    assert_eq!(
        s.explain("insert into t values (5)").unwrap()[1].operation,
        Operation::Insert("APP.T".into())
    );
    let update = s.prepare_statement("update t set n=5 where n=4").unwrap().0;
    assert_eq!(s.execute_prepared(update, &[]), Ok(Affected(1)));
    let delete = s.prepare_dml("delete from t where n=5").unwrap();
    assert_eq!(s.execute_dml(&delete, &[]), Ok(1));
    assert!(rows(&mut s, new).is_empty());
    s.execute_ddl("drop table t").unwrap();
    assert_eq!(s.execute(new, &[]).unwrap_err().code(), "STALE_TABLE");
    assert_eq!(rows(&mut s, old), [[Number(3)]]);
    assert!(s.execute_ddl("create table sys.t (n number)").is_err());
    assert!(s.execute_ddl("create table missing.t (n number)").is_err());
    assert_eq!(
        s.execute_ddl("create table sys.dual (n number)")
            .unwrap_err()
            .code(),
        "BUILTIN_TABLE"
    );
}

#[test]
fn switching_schema_preserves_pending_changes_and_savepoints() {
    let db = instance();
    let mut s = db.open_session().unwrap();
    s.execute_ddl("create table t (n number)").unwrap();
    s.enable_transactions();
    s.savepoint("start_here").unwrap();
    s.execute_insert("insert into t values (1)", &[]).unwrap();
    s.set_current_schema("app").unwrap();
    assert!(s.set_current_schema("unknown").is_err());
    let plan = s.prepare("select n from altora.t").unwrap();
    assert_eq!(rows(&mut s, plan), [[Number(1)]]);
    assert!(s.has_pending_writes().unwrap());
    s.rollback_to("start_here").unwrap();
    assert!(rows(&mut s, plan).is_empty());
    assert_eq!(s.current_schema(), "APP");
}
