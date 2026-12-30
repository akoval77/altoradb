use altora_core::{
    Database, Instance,
    Privilege::{self, *},
    Session, Table,
};
use std::sync::Arc;

const ALL: [Privilege; 5] = [Select, Insert, Update, Delete, Metadata];
const CREATE: &str = "create table shared.t (id number)";

fn setup() -> (Arc<Instance>, Session, Session, Arc<Table>) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("alpha").unwrap();
    db.create_principal("beta").unwrap();
    db.create_schema("shared", "alpha").unwrap();
    let mut owner = db.open_session_as("alpha").unwrap();
    let recipient = db.open_session_as("beta").unwrap();
    owner.execute_ddl(CREATE).unwrap();
    let table = owner.table("shared.t").unwrap();
    (db, owner, recipient, table)
}

fn expect(s: &Session, t: &Table, actions: &[Privilege]) {
    for action in ALL {
        assert_eq!(
            s.has_privilege(t, action),
            Ok(actions.contains(&action)),
            "{action:?}"
        );
    }
}

#[test]
fn permissions_are_independent_and_shared_by_principal() {
    let (db, mut owner, beta, t) = setup();
    let peer = db.open_session_as("beta").unwrap();
    let mut another_owner = db.open_session_as("alpha").unwrap();
    owner.execute_ddl("create table t (id number)").unwrap();
    let other = owner.table("t").unwrap();
    expect(&owner, &t, &ALL);
    expect(&beta, &t, &[]);
    owner.grant(&t, "BeTa", &[Metadata]).unwrap();
    expect(&beta, &t, &[Metadata]);
    owner
        .grant(&t, "beta", &[Select, Metadata, Select])
        .unwrap();
    expect(&peer, &t, &[Select, Metadata]);
    another_owner.revoke(&t, "beta", &[Metadata]).unwrap();
    expect(&beta, &t, &[Select]);
    for action in [Insert, Update, Delete] {
        owner.grant(&t, "beta", &[action]).unwrap();
        expect(&beta, &t, &[Select, action]);
        expect(&peer, &other, &[]);
        expect(&db.open_session().unwrap(), &t, &[]);
        another_owner.revoke(&t, "beta", &[action]).unwrap();
        expect(&peer, &t, &[Select]);
    }
    owner.revoke(&t, "beta", &ALL).unwrap();
    expect(&db.open_session_as("beta").unwrap(), &t, &[]);
    expect(&another_owner, &t, &ALL);
    assert_eq!(owner.table("shared.t").unwrap(), t);
}

#[test]
fn only_owner_can_manage_objects_even_after_switching_schema() {
    let (db, mut owner, mut beta, t) = setup();
    beta.set_current_schema("shared").unwrap();
    owner.set_current_schema("beta").unwrap();
    owner.grant(&t, "beta", &ALL).unwrap();
    expect(&beta, &t, &ALL);
    assert_eq!(
        beta.grant(&t, "altora", &ALL).unwrap_err().code(),
        "ACCESS_DENIED"
    );
    assert_eq!(
        beta.revoke(&t, "beta", &[Select]).unwrap_err().code(),
        "ACCESS_DENIED"
    );
    for sql in [
        "create table t (x number)",
        "create table u (x number)",
        "drop table shared.t",
        "drop table u",
    ] {
        assert_eq!(beta.execute_ddl(sql).unwrap_err().code(), "ACCESS_DENIED");
    }
    expect(&beta, &t, &ALL);
    expect(&db.open_session().unwrap(), &t, &[]);
    assert_eq!(
        owner.grant(&t, "missing", &ALL).unwrap_err().code(),
        "NO_PRINCIPAL"
    );
    assert_eq!(
        owner.revoke(&t, "shared", &ALL).unwrap_err().code(),
        "NO_PRINCIPAL"
    );
    assert_eq!(
        owner.revoke(&t, "beta", &[]).unwrap_err().code(),
        "EMPTY_PRIVILEGES"
    );
    expect(&beta, &t, &ALL);
}

#[test]
fn checks_use_the_current_definition_and_drop_clears_only_its_grants() {
    let (_, mut owner, beta, t) = setup();
    let (_, _, other_beta, foreign) = setup();
    assert_eq!(foreign.version, t.version);
    assert_eq!(
        owner.grant(&foreign, "beta", &ALL).unwrap_err().code(),
        "STALE_TABLE"
    );
    expect(&beta, &t, &[]);
    owner.execute_ddl("create table t (id number)").unwrap();
    let second = owner.table("t").unwrap();
    owner.grant(&second, "beta", &[Metadata]).unwrap();
    owner.grant(&t, "beta", &ALL).unwrap();
    expect(&other_beta, &foreign, &[]);
    let forged = Table {
        id: t.id,
        version: second.version,
        schema: t.schema.clone(),
        name: t.name.clone(),
        columns: vec![],
    };
    assert_eq!(
        owner.revoke(&forged, "beta", &ALL).unwrap_err().code(),
        "STALE_TABLE"
    );
    expect(&beta, &t, &ALL);
    owner.execute_ddl("drop table shared.t").unwrap();
    owner.execute_ddl(CREATE).unwrap();
    let new = owner.table("shared.t").unwrap();
    assert_ne!(new.version, t.version);
    assert_eq!(
        beta.has_privilege(&t, Select).unwrap_err().code(),
        "STALE_TABLE"
    );
    assert_eq!(
        owner.grant(&t, "beta", &ALL).unwrap_err().code(),
        "STALE_TABLE"
    );
    expect(&beta, &new, &[]);
    expect(&beta, &second, &[Metadata]);
}

#[test]
fn grant_and_revoke_never_commit_the_callers_transaction() {
    let (db, mut owner, beta, t) = setup();
    let mut peer = db.open_session_as("alpha").unwrap();
    owner.enable_transactions();
    owner.grant(&t, "beta", &[Select]).unwrap();
    owner.savepoint("p").unwrap();
    assert_eq!(
        owner.revoke(&t, "beta", &[Select]).unwrap_err().code(),
        "TX_ACTIVE"
    );
    owner
        .execute_insert("insert into shared.t values (1)", &[])
        .unwrap();
    assert_eq!(
        owner.grant(&t, "beta", &ALL).unwrap_err().code(),
        "TX_ACTIVE"
    );
    expect(&beta, &t, &[Select]);
    peer.revoke(&t, "beta", &[Select]).unwrap();
    expect(&beta, &t, &[]);
    assert_eq!(peer.row_snapshot(&t).unwrap().scan().count(), 0);
    owner.rollback_to("p").unwrap();
    assert!(!owner.has_pending_writes().unwrap());
    owner.rollback().unwrap();
    owner.grant(&t, "beta", &[Metadata]).unwrap();
    expect(&beta, &t, &[Metadata]);
}
