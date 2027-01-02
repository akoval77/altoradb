//! Жизненный цикл пакета через публичный API. Две сессии ADA, второй
//! владелец BEN и общая таблица APP.T с отдельными правами для каждого.
mod common;
#[path = "common/wal_v1.rs"]
mod wal_v1;

use altora_core::{
    Database, Error, Instance, OutputBind, PackageInfo,
    PackageInvalidation::{self, SelectRevoked, SpecificationChanged, TableDropped},
    PackagePart::{Body, Specification},
    PackageStatus::{Invalid, Valid},
    Privilege::{Metadata, Select},
    Session,
    Value::Number,
};
use std::{collections::BTreeMap, env, ffi::OsString, fs, path::PathBuf, sync::Arc};

const TABLE: &str = "CREATE TABLE app.t(n NUMBER)";
const DROP: &str = "DROP TABLE app.t";
const SPEC: &str = "CREATE PACKAGE p AS\r\n  PROCEDURE read_n(v OUT NUMBER);\r\nEND p;";
const BODY: &str = concat!(
    "CREATE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "  BEGIN\r\n",
    "    SELECT n INTO v FROM ada.u;\r\n",
    "    DBMS_OUTPUT.PUT_LINE('ёж'); SELECT n INTO v FROM app.t;\r\n",
    "    IF 0 = 1 THEN SELECT n INTO v FROM APP.T; END IF;\r\n",
    "  END read_n;\r\n",
    "END p;"
);
const EMPTY_RANGE: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "  BEGIN v := 7;\r\n",
    "    FOR i IN REVERSE 2..1 LOOP\r\n",
    "      /*ёж*/ SELECT n INTO v FROM app.t WHERE n = i;\r\n",
    "    END LOOP;\r\n",
    "  END read_n;\r\n",
    "END p;"
);
const HANDLER: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "  BEGIN SELECT n INTO v FROM ada.u;\r\n",
    "  EXCEPTION WHEN NO_DATA_FOUND THEN\r\n",
    "    /*ёж*/ SELECT n INTO v FROM app.t;\r\n",
    "  END read_n;\r\n",
    "END p;"
);
const COMPILE_SPEC: &str = "ALTER PACKAGE ada.p COMPILE SPECIFICATION";
const COMPILE: &str = "ALTER PACKAGE ada.p COMPILE BODY";

fn replace(sql: &str) -> String {
    sql.replace("CREATE", "CREATE OR REPLACE")
}

fn bad_column() -> String {
    replace(BODY).replace(
        "SELECT n INTO v FROM app.t",
        "SELECT missing INTO v FROM app.t",
    )
}

fn local(sql: &str) -> String {
    sql.replace("app.t", "ada.u").replace("APP.T", "ADA.U")
}

struct Setup {
    db: Arc<Instance>,
    admin: Session,
    ada: Session,
    peer: Session,
    ben: Session,
}

fn setup() -> Setup {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("ADA").unwrap();
    db.create_principal("BEN").unwrap();
    let mut admin = db.open_session().unwrap();
    let mut ada = db.open_session_as("ADA").unwrap();
    let peer = db.open_session_as("ADA").unwrap();
    let mut ben = db.open_session_as("BEN").unwrap();
    admin.execute_ddl(TABLE).unwrap();
    ada.execute_ddl("CREATE TABLE ada.u(n NUMBER)").unwrap();
    let t = admin.table("app.t").unwrap();
    admin.grant(&t, "ADA", &[Metadata]).unwrap();
    admin.grant(&t, "BEN", &[Select]).unwrap();
    ada.execute_package_ddl(&SPEC.replace(" p", " q")).unwrap();
    ada.execute_package_ddl(&local(BODY).replace(" p", " q"))
        .unwrap();
    ben.execute_package_ddl(SPEC).unwrap();
    ben.execute_package_ddl(&BODY.replace("ada.u", "app.t"))
        .unwrap();
    Setup {
        db,
        admin,
        ada,
        peer,
        ben,
    }
}

fn installed() -> Setup {
    let mut f = setup();
    f.ada.execute_package_ddl(SPEC).unwrap();
    f.ada.execute_package_ddl(BODY).unwrap();
    let t = f.admin.table("app.t").unwrap();
    f.admin.grant(&t, "ADA", &[Select]).unwrap();
    let p = f.ada.execute_package_ddl(COMPILE).unwrap();
    assert_eq!(p.body.as_ref().unwrap().status, Valid);
    f
}

#[track_caller]
fn rejected<T>(result: Result<T, Error>, code: &str) {
    assert_eq!(result.err().map(|e| e.code()), Some(code));
}

#[track_caller]
fn failed_body(p: &PackageInfo, source: &str, generation: u64, code: &str, column: usize) {
    let b = p.body.as_ref().unwrap();
    assert_eq!(b.source.as_bytes(), source.as_bytes());
    assert_eq!(b.generation, generation);
    assert_eq!(b.status, Invalid);
    assert_eq!(b.invalidation, None);
    assert_eq!(b.specification_generation, None);
    assert!(b.dependencies.is_empty());
    let d = b.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (Body, code, 5, column)
    );
}

#[track_caller]
fn bound_body(
    p: &PackageInfo,
    source: &str,
    generation: u64,
    bound: u64,
    dependencies: &[(&str, &str, u64)],
    cause: Option<PackageInvalidation>,
) {
    let b = p.body.as_ref().unwrap();
    assert_eq!(b.source.as_bytes(), source.as_bytes());
    assert_eq!(b.generation, generation);
    assert_eq!(b.status, if cause.is_some() { Invalid } else { Valid });
    assert_eq!(b.invalidation, cause);
    assert_eq!(b.diagnostic, None);
    assert_eq!(b.specification_generation, Some(bound));
    let actual: Vec<_> = b
        .dependencies
        .iter()
        .map(|d| (d.schema.as_str(), d.name.as_str(), d.version))
        .collect();
    assert_eq!(actual, dependencies);
}

#[test]
fn published_versions_are_shared_and_only_explicit_compilation_repairs_a_body() {
    let Setup {
        db,
        mut admin,
        mut ada,
        peer,
        ben,
    } = setup();
    let t = admin.table("app.t").unwrap();
    let q = peer.package_info("q").unwrap();
    let other = ben.package_info("p").unwrap();
    let base = other.body.as_ref().unwrap().generation;
    let old = &[("ADA", "U", 2), ("APP", "T", 1)];
    let spec2 = replace(SPEC);
    let body2 = replace(BODY);

    // Поколения считаем от последней публикации BEN.P до начала сценария.
    let check = |seq: u64, spec: u64, p: &Arc<PackageInfo>| {
        #[cfg(feature = "journal-test")]
        assert_eq!(peer.journal_position().unwrap().0, base + seq);
        assert_eq!(peer.package_info("aDa.P").unwrap(), *p);
        assert_eq!((p.schema.as_str(), p.name.as_str()), ("ADA", "P"));
        let s = &p.specification;
        assert_eq!(s.generation, base + spec);
        assert_eq!(s.source.as_ref(), if spec == 11 { &spec2 } else { SPEC });
        assert_eq!(s.status, Valid);
        assert_eq!(s.diagnostic, None);
        assert_eq!(s.invalidation, None);
        assert_eq!(peer.package_info("ada.q").unwrap(), q);
        let r = ben.package_info("ben.p").unwrap();
        if seq < 18 {
            assert_eq!(r, other);
        } else {
            assert_eq!(r.specification, other.specification);
            bound_body(
                &r,
                &BODY.replace("ada.u", "app.t"),
                base,
                base - 1,
                &[("APP", "T", 1)],
                Some(TableDropped),
            );
        }
    };

    let first = ada.execute_package_ddl(SPEC).unwrap();
    check(1, 1, &first);
    assert!(first.body.is_none());
    let denied = ada.execute_package_ddl(BODY).unwrap();
    check(2, 1, &denied);
    failed_body(&denied, BODY, base + 2, "NO_TABLE", 54);
    rejected(ada.execute_package_ddl(BODY), "PACKAGE_EXISTS");
    check(2, 1, &denied);
    admin.grant(&t, "ADA", &[Select]).unwrap();
    check(3, 1, &denied);
    let fixed = ada.execute_package_ddl(COMPILE).unwrap();
    check(4, 1, &fixed);
    bound_body(&fixed, BODY, base + 4, base + 1, old, None);
    let bad = ada.execute_package_ddl(&bad_column()).unwrap();
    check(5, 1, &bad);
    failed_body(&bad, &bad_column(), base + 5, "UNKNOWN_NAME", 40);
    for seq in [6, 7] {
        let p = ada.execute_package_ddl(&body2).unwrap();
        check(seq, 1, &p);
        bound_body(&p, &body2, base + seq, base + 1, old, None);
    }
    let previous = peer.package_info("p").unwrap();
    ada.set_current_schema("APP").unwrap();
    check(7, 1, &previous);
    let p = ada.execute_package_ddl(COMPILE).unwrap();
    check(8, 1, &p);
    bound_body(&p, &body2, base + 8, base + 1, old, None);
    let p = ada.execute_package_ddl(COMPILE_SPEC).unwrap();
    check(9, 9, &p);
    bound_body(
        &p,
        &body2,
        base + 8,
        base + 1,
        old,
        Some(SpecificationChanged),
    );
    let p = ada.execute_package_ddl(COMPILE).unwrap();
    check(10, 9, &p);
    bound_body(&p, &body2, base + 10, base + 9, old, None);
    assert_eq!(ada.current_schema(), "APP");
    ada.set_current_schema("ADA").unwrap();
    check(10, 9, &p);
    let p = ada.execute_package_ddl(&spec2).unwrap();
    check(11, 11, &p);
    bound_body(
        &p,
        &body2,
        base + 10,
        base + 9,
        old,
        Some(SpecificationChanged),
    );
    let p = ada.execute_package_ddl(COMPILE).unwrap();
    check(12, 11, &p);
    bound_body(&p, &body2, base + 12, base + 11, old, None);
    admin
        .execute_insert("INSERT INTO app.t VALUES (19)", &[])
        .unwrap();
    check(13, 11, &p);
    admin.revoke(&t, "ADA", &[Metadata]).unwrap();
    check(14, 11, &p);
    admin.revoke(&t, "ADA", &[Select]).unwrap();
    let revoked = ada.package_info("p").unwrap();
    check(15, 11, &revoked);
    bound_body(
        &revoked,
        &body2,
        base + 12,
        base + 11,
        old,
        Some(SelectRevoked),
    );
    admin.revoke(&t, "ADA", &[Select]).unwrap();
    check(15, 11, &revoked);
    admin.grant(&t, "ADA", &[Select]).unwrap();
    check(16, 11, &revoked);
    let p = ada.execute_package_ddl(COMPILE).unwrap();
    check(17, 11, &p);
    bound_body(&p, &body2, base + 17, base + 11, old, None);
    admin.execute_ddl(DROP).unwrap();
    let dropped = ada.package_info("p").unwrap();
    check(18, 11, &dropped);
    bound_body(
        &dropped,
        &body2,
        base + 17,
        base + 11,
        old,
        Some(TableDropped),
    );
    admin.execute_ddl(TABLE).unwrap();
    check(19, 11, &dropped);
    let new = admin.table("app.t").unwrap();
    assert_eq!(new.version, 4);
    for user in [&ada, &ben] {
        assert!(!user.has_privilege(&new, Select).unwrap());
    }
    admin.grant(&new, "ADA", &[Select]).unwrap();
    check(20, 11, &dropped);
    let p = ada.execute_package_ddl(COMPILE).unwrap();
    check(21, 11, &p);
    bound_body(
        &p,
        &body2,
        base + 21,
        base + 11,
        &[("ADA", "U", 2), ("APP", "T", 4)],
        None,
    );
    let p = ada.execute_package_ddl(&local(&body2)).unwrap();
    check(22, 11, &p);
    bound_body(&p, &local(&body2), base + 22, base + 11, &old[..1], None);
    admin.revoke(&new, "ADA", &[Select]).unwrap();
    check(23, 11, &p);
    ada.execute_ddl("CREATE TABLE ada.after_pkg(n NUMBER)")
        .unwrap();
    check(24, 11, &p);
    assert_eq!(ada.table("after_pkg").unwrap().version, 5);
    rejected(db.checkpoint(), "CHECKPOINT_UNSUPPORTED");

    assert!(first.body.is_none());
    failed_body(&denied, BODY, base + 2, "NO_TABLE", 54);
    bound_body(&fixed, BODY, base + 4, base + 1, old, None);
    for snapshot in [denied, fixed] {
        let debug = format!("{snapshot:?}");
        assert!(!debug.contains("CREATE") && !debug.contains("ёж"));
    }
}

#[test]
fn switching_schema_neither_reveals_nor_authorizes_another_owners_package() {
    let mut f = installed();
    let own = f.ben.package_info("p").unwrap();
    let other = f.ada.package_info("p").unwrap();
    f.ben.set_current_schema("ADA").unwrap();
    for name in ["p", "ADA.p", "ada.none", "none.p", "ben.none"] {
        rejected(f.ben.package_info(name), "NO_PACKAGE");
    }
    for sql in [
        SPEC,
        &replace(SPEC),
        &replace(BODY),
        COMPILE,
        &SPEC.replace(" p", " absent"),
    ] {
        rejected(f.ben.execute_package_ddl(sql), "ACCESS_DENIED");
        assert_eq!(f.ada.package_info("p").unwrap(), other);
        assert_eq!(f.ben.package_info("BeN.P").unwrap(), own);
    }
    rejected(f.ada.package_info("absent"), "NO_PACKAGE");
}

#[test]
fn same_owner_can_keep_distinct_packages_in_two_schemas() {
    let mut f = installed();
    let first = f.peer.package_info("p").unwrap();
    f.db.create_schema("extra", "ada").unwrap();
    let spec = SPEC.replace("PACKAGE p", "PACKAGE ExTrA.p");
    let body = local(BODY).replace("BODY p", "BODY extra.P");
    rejected(f.ada.execute_ddl(&spec), "SYNTAX");
    f.ada.execute_package_ddl(&spec).unwrap();
    let second = f.ada.execute_package_ddl(&body).unwrap();
    assert_eq!(second.schema, "EXTRA");
    assert_eq!(second.body.as_ref().unwrap().status, Valid);
    f.ada.set_current_schema("extra").unwrap();
    assert_eq!(f.ada.package_info("p").unwrap(), second);
    assert_eq!(f.ada.package_info("ada.p").unwrap(), first);
    let t = f.admin.table("app.t").unwrap();
    f.admin.revoke(&t, "ADA", &[Select]).unwrap();
    assert_eq!(f.ada.package_info("p").unwrap(), second);
    let changed = f.peer.package_info("p").unwrap();
    assert_eq!(
        changed.body.as_ref().unwrap().invalidation,
        Some(SelectRevoked)
    );
}

#[test]
fn parts_must_exist_for_alter_and_an_invalid_specification_blocks_a_body() {
    let mut f = setup();
    for sql in [BODY, COMPILE_SPEC, COMPILE] {
        rejected(f.ada.execute_package_ddl(sql), "NO_PACKAGE");
        rejected(f.peer.package_info("ada.p"), "NO_PACKAGE");
    }
    let duplicate = SPEC.replace("END p;", "  PROCEDURE read_n;\r\nEND p;");
    let invalid = f.ada.execute_package_ddl(&duplicate).unwrap();
    assert_eq!(invalid.specification.source.as_ref(), duplicate);
    assert_eq!(invalid.specification.status, Invalid);
    let d = invalid.specification.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error.code(), d.line, d.column),
        (Specification, "DUPLICATE_PROCEDURE", 3, 13)
    );
    assert!(invalid.body.is_none());
    rejected(f.ada.execute_package_ddl(SPEC), "PACKAGE_EXISTS");
    rejected(f.ada.execute_package_ddl(BODY), "INVALID_SPECIFICATION");
    assert_eq!(f.peer.package_info("p").unwrap(), invalid);
    let retry = f.ada.execute_package_ddl(COMPILE_SPEC).unwrap();
    assert_eq!(retry.specification.diagnostic, Some(d));
    assert_eq!(
        retry.specification.generation,
        invalid.specification.generation + 1
    );
    let fixed = f.ada.execute_package_ddl(&replace(SPEC)).unwrap();
    assert_eq!(fixed.specification.status, Valid);
    assert_eq!(fixed.specification.diagnostic, None);
    rejected(f.ada.execute_package_ddl(COMPILE), "NO_PACKAGE");
    assert_eq!(f.peer.package_info("p").unwrap(), fixed);
}

#[test]
fn drop_does_not_overwrite_an_earlier_revocation() {
    let mut f = installed();
    let t = f.admin.table("app.t").unwrap();
    f.admin.revoke(&t, "ADA", &[Select]).unwrap();
    let revoked = f.ada.package_info("p").unwrap();
    assert_eq!(
        revoked.body.as_ref().unwrap().invalidation,
        Some(SelectRevoked)
    );
    f.admin.execute_ddl(DROP).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), revoked);
    let other = f.ben.package_info("p").unwrap();
    assert_eq!(
        other.body.as_ref().unwrap().invalidation,
        Some(TableDropped)
    );
}

fn pending(s: &mut Session, name: &str) {
    s.enable_transactions();
    s.execute_insert(&format!("INSERT INTO {name} VALUES (17)"), &[])
        .unwrap();
    s.savepoint("S").unwrap();
}

fn visible(s: &Session, name: &str) -> bool {
    let table = s.table(name).unwrap();
    s.row_snapshot(&table)
        .unwrap()
        .scan()
        .any(|row| row == [Number(17)])
}

fn still_pending(s: &mut Session, peer: &Session, name: &str) {
    assert!(!visible(peer, name));
    assert!(visible(s, name));
    s.rollback_to("S").unwrap();
    assert!(visible(s, name));
    s.rollback().unwrap();
    assert!(!visible(s, name));
}

#[test]
fn complete_syntax_check_precedes_commit_even_after_a_signature_mismatch() {
    let mismatch = replace(BODY).replace("OUT NUMBER", "OUT VARCHAR2(8)");
    let mut valid_syntax = installed();
    let p = valid_syntax.ada.execute_package_ddl(&mismatch).unwrap();
    let b = p.body.as_ref().unwrap();
    assert_eq!(b.status, Invalid);
    assert_eq!(b.diagnostic.unwrap().error.code(), "TYPE_MISMATCH");
    assert_eq!(valid_syntax.peer.package_info("p").unwrap(), p);

    for (sql, code) in [
        (format!("{mismatch} ROLLBACK;"), "SYNTAX"),
        (EMPTY_RANGE.replace("END LOOP;", "END;"), "SYNTAX"),
        (EMPTY_RANGE.replace("2..1", "2. .1"), "SYNTAX"),
        (EMPTY_RANGE.replace("2..1", "2.1"), "SYNTAX"),
        (format!("{COMPILE}; COMMIT"), "SYNTAX"),
        (format!("{SPEC}\0"), "SYNTAX"),
        (
            format!("{SPEC}{}", " ".repeat(65_537 - SPEC.len())),
            "SQL_LENGTH",
        ),
    ] {
        let mut f = installed();
        let old = f.peer.package_info("p").unwrap();
        pending(&mut f.ada, "ada.u");
        #[cfg(feature = "journal-test")]
        let position = f.peer.journal_position().unwrap();
        rejected(f.ada.execute_package_ddl(&sql), code);
        #[cfg(feature = "journal-test")]
        assert_eq!(f.peer.journal_position().unwrap(), position);
        assert_eq!(f.peer.package_info("p").unwrap(), old);
        still_pending(&mut f.ada, &f.peer, "ada.u");
    }
}

#[test]
fn malformed_loops_and_handlers_keep_the_savepoint_and_previous_body() {
    let mut f = installed();
    let old = f.peer.package_info("p").unwrap();
    for statement in [
        "if 1=0 and then v := 1; end if;",
        "if 1=1 then v := 7; elsif 1=1 or then v := 0; end if;",
        "while not loop v := 1; end loop;",
        "for i in 1..2 loop exit when (); end loop;",
        "if (v = 1 or v = 2 then v := 1; end if;",
        "if v = 1) then v := 1; end if;",
        "if 0 < v < 2 then v := 1; end if;",
        "if (v = 0) + 1 > 0 then v := 1; end if;",
        "v := missing; exception when no_data_found then if 1=1 or not then v := 0; end if;",
        "if v is not then v := 1; end if;",
        "while v is not loop v := 1; end loop;",
        "for i in 1..2 loop exit when i is not; end loop;",
        "if v is null v := 1; end if;",
        "if 1=1 then v := 1; elsif v is not null v := 2; end if;",
        "if 1=1 then elsif v is null then v := 2; end if;",
        "if 1=1 then v := 1; elsif v is null then end if;",
        "if 1=1 then v := 1; elsif 1=0 then else v := 2; end if;",
        "if 1=1 then v := 1; elsif 1=0 then v := 2; else end if;",
        "if 1=1 then v := 1; else v := 2; elsif 1=0 then v := 3; end if;",
        "v := 1; exception when no_data_found then if v is null then v := 2; elsif v is not then v := 3; end if;",
        "while 1 = 0 loop end loop;",
        "while 1 = 0 v := 1; end loop;",
        "while 1 = 0 loop v := 1; end;",
        "while 1 = 0 loop exit; end loop;",
        "while 1 = 0 loop exit 1 = 1; end loop;",
        "exit when 1 = 1;",
        "if 1 = 0 then exit when 1 = 1; end if;",
        "while 1 = 0 loop v := 1; end loop; exception when no_data_found then exit when 1 = 1;",
        "v := 0; exception when no_data_found then for i in 1..2 loop exit when i = 1; end loop; when too_many_rows then exit when 1 = 1;",
        "v := 1; exception",
        "v := 1; exception when no_data_found then",
        "v := 1; exception when no_data_found then when too_many_rows then v := 2;",
        "v := 1; exception when no_data_found then v := 2; when too_many_rows then",
        "v := 1; exception when no_data_found v := 2;",
        "v := 1; exception when too_many_rows then v := 2; when TOO_MANY_ROWS then v := 3;",
        "v := 1; exception when missing_row then v := 2;",
        "v := 1; exception when others then v := 2;",
        "v := 1; exception when no_data_found or too_many_rows then v := 2;",
        "v := 1; exception when no_data_found then v := 2; exception when too_many_rows then v := 3;",
        "if 1=1 then v := 1; exception when no_data_found then v := 2; end if;",
        "for i in 1..2 loop v := i; exception when too_many_rows then v := 2; end loop;",
    ] {
        let source = format!(
            "create or replace package body p as procedure read_n(v out number) as begin {statement} end; end;"
        );
        pending(&mut f.ada, "ada.u");
        #[cfg(feature = "journal-test")]
        let position = f.peer.journal_position().unwrap();
        rejected(f.ada.execute_package_ddl(&source), "SYNTAX");
        #[cfg(feature = "journal-test")]
        assert_eq!(f.peer.journal_position().unwrap(), position);
        assert_eq!(f.peer.package_info("p").unwrap(), old);
        still_pending(&mut f.ada, &f.peer, "ada.u");
    }
}

#[test]
fn unknown_variable_in_handler_publishes_invalid_body_after_commit() {
    let mut f = installed();
    let old = f.peer.package_info("p").unwrap();
    let before = old.body.as_ref().unwrap().generation;
    pending(&mut f.ada, "ada.u");
    let source = HANDLER.replace("SELECT n INTO v FROM app.t;", "unknown_var := 1;");
    let info = f.ada.execute_package_ddl(&source).unwrap();
    failed_body(&info, &source, before + 2, "UNKNOWN_NAME", 12);
    assert_eq!(f.peer.package_info("p").unwrap(), info);
    assert!(visible(&f.peer, "ada.u"));
    rejected(f.ada.rollback_to("S"), "NO_SAVEPOINT");
}

#[test]
fn select_used_only_in_handler_invalidates_the_regular_path_until_recompiled() {
    let mut f = setup();
    let t = f.admin.table("app.t").unwrap();
    let u = f.ada.table("ada.u").unwrap();
    f.admin
        .execute_insert("insert into app.t values (23)", &[])
        .unwrap();
    f.ada
        .execute_insert("insert into ada.u values (17)", &[])
        .unwrap();
    let spec = f
        .ada
        .execute_package_ddl(SPEC)
        .unwrap()
        .specification
        .generation;
    let denied = f.ada.execute_package_ddl(HANDLER).unwrap();
    failed_body(&denied, HANDLER, spec + 1, "NO_TABLE", 33);
    f.admin.grant(&t, "ADA", &[Select]).unwrap();
    let info = f.ada.execute_package_ddl(COMPILE).unwrap();
    let generation = info.body.as_ref().unwrap().generation;
    let dependencies = &[("ADA", "U", u.version), ("APP", "T", t.version)];
    bound_body(&info, HANDLER, generation, spec, dependencies, None);
    let call = "begin ada.p.read_n(:v); end;";
    let args = [OutputBind::Out(8)];
    let old = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&old, &args).unwrap(), [Number(17)]);

    f.admin.revoke(&t, "ADA", &[Select]).unwrap();
    let revoked = f.peer.package_info("p").unwrap();
    bound_body(
        &revoked,
        HANDLER,
        generation,
        spec,
        dependencies,
        Some(SelectRevoked),
    );
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    f.admin.grant(&t, "ADA", &[Select]).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), revoked);
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");

    let repaired = f.ada.execute_package_ddl(COMPILE).unwrap();
    bound_body(&repaired, HANDLER, generation + 3, spec, dependencies, None);
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    let new = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&new, &args).unwrap(), [Number(17)]);
    let delete = f.ada.prepare_dml("delete from ada.u where n = 17").unwrap();
    assert_eq!(f.ada.execute_dml(&delete, &[]).unwrap(), 1);
    assert_eq!(f.peer.execute_output(&new, &args).unwrap(), [Number(23)]);
}

#[test]
fn write_to_loop_index_publishes_invalid_body_after_commit() {
    let mut f = installed();
    let old = f.peer.package_info("p").unwrap();
    let before = old.body.as_ref().unwrap().generation;
    pending(&mut f.ada, "ada.u");
    let source = EMPTY_RANGE.replace("INTO v", "INTO i");
    let info = f.ada.execute_package_ddl(&source).unwrap();
    failed_body(&info, &source, before + 2, "WRITE_TO_INDEX", 28);
    assert_eq!(f.peer.package_info("p").unwrap(), info);
    assert!(visible(&f.peer, "ada.u"));
    rejected(f.ada.rollback_to("S"), "NO_SAVEPOINT");
}

fn loop_source(statement: &str) -> String {
    format!(
        "CREATE OR REPLACE PACKAGE BODY p AS\r\n\
         PROCEDURE read_n(v OUT NUMBER) AS\r\n\
         BEGIN\r\n\
         v := 7;\r\n    /*ёж*/ {statement}\r\n\
         END read_n;\r\n\
         END p;"
    )
}

#[test]
fn loop_binding_errors_publish_invalid_body_after_commit() {
    for (statement, code, column) in [
        (
            "WHILE absent > 0 LOOP v := 1; END LOOP;",
            "UNKNOWN_NAME",
            18,
        ),
        (
            "WHILE 1 = 0 LOOP EXIT WHEN absent > 0; END LOOP;",
            "UNKNOWN_NAME",
            39,
        ),
        (
            "WHILE 1 = 0 LOOP EXIT WHEN 0 = 'нет'; END LOOP;",
            "TYPE_MISMATCH",
            43,
        ),
        (
            "WHILE 1 = 0 LOOP v := 'нет'; END LOOP;",
            "TYPE_MISMATCH",
            34,
        ),
    ] {
        let mut f = installed();
        let old = f.peer.package_info("p").unwrap();
        let before = old.body.as_ref().unwrap().generation;
        pending(&mut f.ada, "ada.u");
        let source = loop_source(statement);
        let info = f.ada.execute_package_ddl(&source).unwrap();
        failed_body(&info, &source, before + 2, code, column);
        assert_eq!(f.peer.package_info("p").unwrap(), info);
        assert!(visible(&f.peer, "ada.u"));
        rejected(f.ada.rollback_to("S"), "NO_SAVEPOINT");
    }
}

#[test]
fn empty_loop_still_requires_select_and_recompilation_after_regrant() {
    check_skipped_select(EMPTY_RANGE);
    let skipped =
        loop_source("WHILE v < 7 LOOP SELECT n INTO v FROM app.t; EXIT WHEN v > 0; END LOOP;");
    check_skipped_select(&skipped);
}

fn check_skipped_select(source: &str) {
    let mut f = installed();
    let t = f.admin.table("app.t").unwrap();
    let info = f.ada.execute_package_ddl(source).unwrap();
    let generation = info.body.as_ref().unwrap().generation;
    let spec = info.specification.generation;
    let dependencies = &[("APP", "T", t.version)];
    bound_body(&info, source, generation, spec, dependencies, None);
    let call = "BEGIN ada.p.read_n(:v); END;";
    rejected(f.ben.prepare_output(call), "NO_PACKAGE");
    let args = [OutputBind::Out(8)];
    let old = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&old, &args).unwrap(), [Number(7)]);

    f.admin.revoke(&t, "ADA", &[Select]).unwrap();
    let revoked = f.peer.package_info("p").unwrap();
    bound_body(
        &revoked,
        source,
        generation,
        spec,
        dependencies,
        Some(SelectRevoked),
    );
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    f.admin.grant(&t, "ADA", &[Select]).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), revoked);
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");

    let repaired = f.ada.execute_package_ddl(COMPILE).unwrap();
    bound_body(&repaired, source, generation + 3, spec, dependencies, None);
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    let new = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&new, &args).unwrap(), [Number(7)]);
}

#[test]
fn catalog_conflicts_follow_commit_and_invalid_compilation_publishes_once_more() {
    for (sql, error) in [
        (SPEC, Some("PACKAGE_EXISTS")),
        ("ALTER PACKAGE ben.p COMPILE BODY", Some("ACCESS_DENIED")),
        (COMPILE, Some("WRITE_BUSY")),
        (&bad_column(), None),
    ] {
        let mut f = installed();
        let old = f.peer.package_info("p").unwrap();
        let before = old.body.as_ref().unwrap().generation;
        pending(&mut f.ada, "ada.u");
        let mut third = f.db.open_session_as("ADA").unwrap();
        if error == Some("WRITE_BUSY") {
            third.enable_transactions();
            third
                .execute_insert("INSERT INTO ada.u VALUES (18)", &[])
                .unwrap();
        }
        let result = f.ada.execute_package_ddl(sql);
        if let Some(code) = error {
            rejected(result, code);
            assert_eq!(f.peer.package_info("p").unwrap(), old);
        } else {
            let new = result.unwrap();
            failed_body(&new, sql, before + 2, "UNKNOWN_NAME", 40);
            assert_eq!(f.peer.package_info("p").unwrap(), new);
        }
        #[cfg(feature = "journal-test")]
        assert_eq!(
            f.peer.journal_position().unwrap().0,
            before + 1 + u64::from(error.is_none())
        );
        assert!(visible(&f.peer, "ada.u"));
        rejected(f.ada.rollback_to("S"), "NO_SAVEPOINT");
    }
}

struct Dir(PathBuf);

impl Dir {
    fn path() -> PathBuf {
        env::temp_dir().join(format!("altora-pkg-{:016x}", getrandom::u64().unwrap()))
    }

    fn files(&self) -> BTreeMap<OsString, Vec<u8>> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn disk_refuses_before_commit_without_touching_files_and_normal_dml_still_works() {
    for version in [1, 2] {
        for sql in [SPEC, BODY, COMPILE] {
            let path = Dir::path();
            let storage = if version == 1 {
                wal_v1::create(&path)
            } else {
                Database::create(&path).unwrap()
            };
            let dir = Dir(path);
            let db = Instance::new(storage).unwrap();
            let mut s = db.open_session().unwrap();
            let peer = db.open_session().unwrap();
            s.execute_ddl(TABLE).unwrap();
            pending(&mut s, "app.t");
            let before = dir.files();
            #[cfg(feature = "journal-test")]
            let position = peer.journal_position().unwrap();
            rejected(s.execute_package_ddl(sql), "UNSUPPORTED_JOURNAL_METADATA");
            #[cfg(feature = "journal-test")]
            assert_eq!(peer.journal_position().unwrap(), position);
            assert_eq!(dir.files(), before);
            still_pending(&mut s, &peer, "app.t");
            s.execute_insert("INSERT INTO app.t VALUES (17)", &[])
                .unwrap();
            s.commit().unwrap();
            assert!(visible(&peer, "app.t"));
        }
    }
}

#[test]
fn legacy_refuses_without_modifying_the_header_or_creating_a_journal() {
    for sql in [SPEC, BODY, COMPILE] {
        let path = Dir::path();
        common::create_v1(&path);
        let dir = Dir(path);
        let before = dir.files();
        let db = Instance::new(Database::open(&dir.0).unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        #[cfg(feature = "journal-test")]
        let position = s.journal_position().unwrap();
        rejected(s.execute_package_ddl(sql), "DATABASE_UPGRADE_REQUIRED");
        #[cfg(feature = "journal-test")]
        assert_eq!(s.journal_position().unwrap(), position);
        assert_eq!(dir.files(), before);
    }
}

#[test]
fn body_can_be_a_schema_qualifier_or_a_package_part() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_schema("body", "altora").unwrap();
    let mut s = db.open_session().unwrap();
    let sql = "create package BoDy /* schema */ .p as procedure q; end;";
    assert_eq!(
        s.compile_package_specification(sql).unwrap().schema(),
        "BODY"
    );
    let info = s.execute_package_ddl(sql).unwrap();
    assert_eq!(info.schema, "BODY");
    assert_eq!(info.specification.source.as_ref(), sql);
    assert!(info.body.is_none());
    let body =
        "create package body body.p as procedure q as begin dbms_output.put_line('x'); end; end;";
    let published = s.execute_package_ddl(body).unwrap();
    assert_eq!(published.body.as_ref().unwrap().status, Valid);
    assert_eq!(s.package_info("body.p").unwrap(), published);
    let replaced = s
        .execute_package_ddl(&sql.replacen("create", "create or replace", 1))
        .unwrap();
    assert_eq!(
        replaced.body.as_ref().unwrap().invalidation,
        Some(SpecificationChanged)
    );
    s.execute_package_ddl("alter package body.p compile body")
        .unwrap();
    s.set_current_schema("body").unwrap();
    assert_eq!(
        s.package_info("p").unwrap().body.as_ref().unwrap().status,
        Valid
    );
}

#[test]
fn into_delimiter_inside_projection_cannot_publish_or_commit() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    let peer = db.open_session().unwrap();
    s.execute_ddl("create table app.t(n number, into number)")
        .unwrap();
    s.execute_ddl("create table app.u(n number)").unwrap();
    s.execute_package_ddl("create package p as procedure q(v out number,w out number); end;")
        .unwrap();
    let body = "create or replace package body p as procedure q(v out number,w out number) as
        begin select n,n into v,w from app.t; end; end;";
    let valid = s.execute_package_ddl(body).unwrap();
    assert_eq!(valid.body.as_ref().unwrap().status, Valid);
    for projection in ["into,n", "n,INTO", "n, /*c*/ Into"] {
        pending(&mut s, "app.u");
        rejected(
            s.execute_package_ddl(&body.replace("n,n", projection)),
            "SYNTAX",
        );
        assert_eq!(peer.package_info("p").unwrap(), valid);
        still_pending(&mut s, &peer, "app.u");
    }
}

#[test]
fn ddl_result_describes_only_the_published_part() {
    let Setup {
        mut ada,
        mut ben,
        peer,
        ..
    } = installed();
    let spec = ada.execute_package_ddl_status(&replace(SPEC)).unwrap();
    assert_eq!(
        (spec.part, spec.status, spec.diagnostic),
        (Specification, Valid, None)
    );
    let p = peer.package_info("p").unwrap();
    assert_eq!(
        p.body.as_ref().unwrap().invalidation,
        Some(SpecificationChanged)
    );
    rejected(ben.execute_package_ddl_status(COMPILE), "ACCESS_DENIED");
    assert!(Arc::ptr_eq(&p, &peer.package_info("p").unwrap()));

    let bad = replace(BODY).replace("v OUT", "v IN");
    let body = ada.execute_package_ddl_status(&bad).unwrap();
    assert_eq!((body.part, body.status), (Body, Invalid));
    let diagnostic = body.diagnostic.unwrap();
    assert_eq!(
        (
            diagnostic.part,
            diagnostic.error.code(),
            diagnostic.line,
            diagnostic.column
        ),
        (Body, "DIRECTION_MISMATCH", 2, 22)
    );
    assert_eq!(
        peer.package_info("p")
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .diagnostic,
        Some(diagnostic)
    );
    assert_eq!(ada.execute_package_ddl_status(COMPILE).unwrap(), body);
    for statement in [replace(BODY), COMPILE.to_owned()] {
        let fixed = ada.execute_package_ddl_status(&statement).unwrap();
        assert_eq!(
            (fixed.part, fixed.status, fixed.diagnostic),
            (Body, Valid, None)
        );
    }
    assert_eq!(ada.execute_package_ddl_status(COMPILE_SPEC).unwrap(), spec);
}

#[test]
fn skipped_elsif_binding_errors_publish_invalid_body_after_commit() {
    for (expr, code) in [("absent", "UNKNOWN_NAME"), ("msg + 1", "TYPE_MISMATCH")] {
        let mut f = installed();
        let old = f.peer.package_info("p").unwrap();
        let before = old.body.as_ref().unwrap().generation;
        let source = format!(
            "CREATE OR REPLACE PACKAGE BODY p AS\r\n\
             PROCEDURE read_n(v OUT NUMBER) AS msg VARCHAR2(16);\r\n\
             BEGIN\r\n\
             IF NULL IS NULL THEN v := 7;\r\n    /*ёж*/ ELSIF {expr} IS NOT NULL THEN v := 8; END IF;\r\n\
             END read_n; END p;"
        );
        pending(&mut f.ada, "ada.u");
        let info = f.ada.execute_package_ddl(&source).unwrap();
        failed_body(&info, &source, before + 2, code, 18);
        assert_eq!(f.peer.package_info("p").unwrap(), info);
        assert!(visible(&f.peer, "ada.u"));
        rejected(f.ada.rollback_to("S"), "NO_SAVEPOINT");
        rejected(
            f.peer.prepare_output("begin ada.p.read_n(:v); end;"),
            "INVALID_PACKAGE",
        );
    }
}

#[test]
fn select_only_in_unreachable_elsif_requires_privilege_and_recompilation() {
    let source = concat!(
        "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
        "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
        "  BEGIN IF NULL IS NULL THEN v := 7;\r\n",
        "    ELSIF 1 IS NOT NULL THEN\r\n",
        "    /*ёж*/ SELECT n INTO v FROM app.t;\r\n",
        "    END IF; END read_n; END p;"
    );
    let mut f = setup();
    let spec = f
        .ada
        .execute_package_ddl(SPEC)
        .unwrap()
        .specification
        .generation;
    let denied = f.ada.execute_package_ddl(source).unwrap();
    failed_body(&denied, source, spec + 1, "NO_TABLE", 33);
    check_skipped_select(source);
}

#[test]
fn short_circuited_operands_publish_invalid_body_after_commit() {
    for (statement, column) in [
        ("IF 1=1 OR expr = 0 THEN v := 1; END IF;", 22),
        ("WHILE 1=0 AND 0 = expr LOOP v := 1; END LOOP;", 30),
    ] {
        for (expr, code) in [("absent", "UNKNOWN_NAME"), ("'нет'", "TYPE_MISMATCH")] {
            let mut f = installed();
            let old = f.peer.package_info("p").unwrap();
            let before = old.body.as_ref().unwrap().generation;
            let source = loop_source(&statement.replace("expr", expr));
            pending(&mut f.ada, "ada.u");
            let info = f.ada.execute_package_ddl(&source).unwrap();
            failed_body(&info, &source, before + 2, code, column);
            assert_eq!(info.specification, old.specification);
            assert_eq!(f.peer.package_info("p").unwrap(), info);
            assert!(visible(&f.peer, "ada.u"));
            rejected(f.ada.rollback_to("S"), "NO_SAVEPOINT");
            rejected(
                f.peer.prepare_output("begin ada.p.read_n(:v); end;"),
                "INVALID_PACKAGE",
            );
        }
    }
}

#[test]
fn unreachable_select_under_compound_condition_still_requires_select() {
    let source = concat!(
        "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
        "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
        "  BEGIN v := 7;\r\n",
        "    IF 1=0 AND NOT (v IS NULL OR v = 7) THEN\r\n",
        "    /*ёж*/ SELECT n INTO v FROM app.t;\r\n",
        "    END IF; END read_n; END p;"
    );
    let mut f = setup();
    let spec = f
        .ada
        .execute_package_ddl(SPEC)
        .unwrap()
        .specification
        .generation;
    let denied = f.ada.execute_package_ddl(source).unwrap();
    failed_body(&denied, source, spec + 1, "NO_TABLE", 33);
    check_skipped_select(source);
}

#[test]
fn dictionary_tracks_republication_and_invalidation_without_a_new_generation() {
    use altora_core::Value::{self, Text};
    fn read(s: &mut Session, sql: &str) -> Vec<Vec<Value>> {
        let id = s.prepare_additional(sql).unwrap();
        let cursor = s.execute(id, &[]).unwrap();
        let rows = s.fetch(cursor, 1024).unwrap();
        assert!(s.close_cursor(cursor));
        assert!(s.release_stmt(id));
        rows
    }
    fn text(t: &str) -> Value {
        Text(t.into())
    }
    fn verify(s: &mut Session, arg: &str) -> u64 {
        let info = s.package_info("p").unwrap();
        let body = info.body.as_ref().unwrap();
        let status = match body.status {
            Valid => "VALID",
            Invalid => "INVALID",
        };
        let objects = read(s, "select object_name,object_type,status from all_objects");
        assert!(objects.contains(&vec![text("P"), text("PACKAGE BODY"), text(status)]));
        let source = read(s, "select name,type,text from user_source order by line");
        let lines: String = source
            .iter()
            .filter(|row| row[0] == text("P") && row[1] == text("PACKAGE BODY"))
            .map(|row| match &row[2] {
                Text(line) => line.as_str(),
                _ => panic!(),
            })
            .collect();
        assert!(lines == *body.source);
        let args = read(s, "select package_name, argument_name from user_arguments");
        assert!(args
            .iter()
            .filter(|row| row[0] == text("P"))
            .eq([&vec![text("P"), text(arg)]]));
        let errors = read(s, "select name,type,line,position,text from all_errors");
        let expected: Vec<_> = body
            .diagnostic
            .into_iter()
            .map(|d| {
                vec![
                    text("P"),
                    text("PACKAGE BODY"),
                    Number(d.line as i64),
                    Number(d.column as i64),
                    text(d.error.code()),
                ]
            })
            .collect();
        assert!(errors == expected);
        body.generation
    }
    let mut f = installed();
    f.peer.enable_package_dictionary();
    let before = verify(&mut f.peer, "V");
    let t = f.admin.table("app.t").unwrap();
    f.admin.revoke(&t, "ADA", &[Select]).unwrap();
    assert_eq!(
        f.peer
            .package_info("p")
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .invalidation,
        Some(SelectRevoked)
    );
    assert_eq!(verify(&mut f.peer, "V"), before);
    f.admin.grant(&t, "ADA", &[Select]).unwrap();
    f.ada.execute_package_ddl(COMPILE).unwrap();
    assert!(verify(&mut f.peer, "V") > before);
    f.ada.execute_package_ddl(&bad_column()).unwrap();
    verify(&mut f.peer, "V");
    f.ada.execute_package_ddl(&replace(BODY)).unwrap();
    let repaired = verify(&mut f.peer, "V");
    f.ada
        .execute_package_ddl(&replace(SPEC).replace("v OUT", "w OUT"))
        .unwrap();
    assert_eq!(verify(&mut f.peer, "W"), repaired);
}

const NESTED_HANDLER: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "  BEGIN FOR i IN 1..1 LOOP\r\n",
    "    DECLARE x NUMBER := 7; BEGIN v := x; CONTINUE; EXCEPTION WHEN NO_DATA_FOUND THEN\r\n",
    "    /*ёж*/ SELECT n INTO v FROM app.t;\r\n",
    "    END; END LOOP; END read_n; END p;"
);

#[test]
fn nested_syntax_errors_preserve_ddl_state_but_unreachable_name_commits() {
    let mut f = installed();
    let old = f.peer.package_info("p").unwrap();
    for tail in [
        "END LOOP;",
        "WHEN no_data_found THEN CONTINUE; END; END LOOP;",
        "END; END LOOP; CONTINUE;",
    ] {
        let source = NESTED_HANDLER.replace("END; END LOOP;", tail);
        pending(&mut f.ada, "ada.u");
        #[cfg(feature = "journal-test")]
        let position = f.peer.journal_position().unwrap();
        rejected(f.ada.execute_package_ddl(&source), "SYNTAX");
        #[cfg(feature = "journal-test")]
        assert_eq!(f.peer.journal_position().unwrap(), position);
        assert_eq!(f.peer.package_info("p").unwrap(), old);
        still_pending(&mut f.ada, &f.peer, "ada.u");
    }

    let source = NESTED_HANDLER.replace(
        "SELECT n INTO v FROM app.t;",
        "IF 1=0 THEN absent := x; END IF;",
    );
    pending(&mut f.ada, "ada.u");
    let info = f.ada.execute_package_ddl(&source).unwrap();
    let before = old.body.as_ref().unwrap().generation;
    failed_body(&info, &source, before + 2, "UNKNOWN_NAME", 24);
    assert_eq!(info.specification, old.specification);
    assert_eq!(f.peer.package_info("p").unwrap(), info);
    assert!(visible(&f.peer, "ada.u"));
    rejected(f.ada.rollback_to("S"), "NO_SAVEPOINT");
}

#[test]
fn nested_handler_alone_requires_select_even_when_continue_skips_it() {
    let mut f = setup();
    let spec = f
        .ada
        .execute_package_ddl(SPEC)
        .unwrap()
        .specification
        .generation;
    let denied = f.ada.execute_package_ddl(NESTED_HANDLER).unwrap();
    failed_body(&denied, NESTED_HANDLER, spec + 1, "NO_TABLE", 33);
    check_skipped_select(NESTED_HANDLER);
}

const UNUSED_HELPER: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "    FUNCTION hidden RETURN NUMBER IS\r\n",
    "      x NUMBER; BEGIN\r\n",
    "    /*ёж*/ SELECT n INTO x FROM app.t;\r\n",
    "      RETURN x; END hidden;\r\n",
    "  BEGIN v := 7; END read_n; END p;"
);

#[test]
fn select_in_an_uncalled_local_function_requires_and_tracks_select() {
    let mut f = setup();
    let spec = f
        .ada
        .execute_package_ddl(SPEC)
        .unwrap()
        .specification
        .generation;
    let denied = f.ada.execute_package_ddl(UNUSED_HELPER).unwrap();
    failed_body(&denied, UNUSED_HELPER, spec + 1, "NO_TABLE", 33);
    check_skipped_select(UNUSED_HELPER);
}

fn check_wal_v1_and_v2_guard(sql: &str) {
    for version in [1, 2] {
        let path = Dir::path();
        let storage = if version == 1 {
            wal_v1::create(&path)
        } else {
            Database::create(&path).unwrap()
        };
        let dir = Dir(path);
        let db = Instance::new(storage).unwrap();
        let mut s = db.open_session().unwrap();
        let peer = db.open_session().unwrap();
        s.execute_ddl(TABLE).unwrap();
        pending(&mut s, "app.t");
        let before = dir.files();
        #[cfg(feature = "journal-test")]
        let position = peer.journal_position().unwrap();
        rejected(s.execute_package_ddl(sql), "UNSUPPORTED_JOURNAL_METADATA");
        #[cfg(feature = "journal-test")]
        assert_eq!(peer.journal_position().unwrap(), position);
        assert_eq!(dir.files(), before);
        still_pending(&mut s, &peer, "app.t");
    }
}

#[test]
fn local_declarations_do_not_bypass_the_wal_v1_or_v2_guard() {
    check_wal_v1_and_v2_guard(UNUSED_HELPER);
}

#[test]
fn both_anonymous_profiles_reject_helpers_and_keep_chararr_and_return_names() {
    use altora_core::Value::{Null, Text};

    let mut s = setup().ada;
    for sql in [
        "declare function f(x in number) return number is
         begin return x; end; begin :v := f(1); end;",
        "declare procedure store_n(v out number) as
         begin v := 7; end; begin store_n(:v); end;",
        "begin declare function f return number as
         begin return 7; end; begin :v := f(); end; end;",
    ] {
        assert!(s.prepare_output(sql).is_err(), "{sql}");
        assert!(s.prepare_extended_output(sql).is_err(), "{sql}");
    }

    let scalar = "declare return number := :x; begin
                  return /* имя */ := return + 1; :v := return; end;";
    for plan in [
        s.prepare_output(scalar).unwrap(),
        s.prepare_extended_output(scalar).unwrap(),
    ] {
        let args = [OutputBind::In(Number(6)), OutputBind::Out(8)];
        assert_eq!(s.execute_output(&plan, &args).unwrap(), [Number(7)]);
    }

    let batch = "declare tray sys.dbms_output.chararr; begin
                 :n := 1; sys.dbms_output.get_lines(lines => tray, numlines => :n);
                 if :n >= 1 then :msg := tray(1); end if; end;";
    for plan in [
        s.prepare_output(batch).unwrap(),
        s.prepare_extended_output(batch).unwrap(),
    ] {
        let args = [OutputBind::Out(4), OutputBind::Out(4)];
        s.dbms_output().enable();
        s.dbms_output().put_line("ёж").unwrap();
        assert_eq!(
            s.execute_output(&plan, &args).unwrap(),
            [Number(1), Text("ёж".into())]
        );
        assert_eq!(s.execute_output(&plan, &args).unwrap(), [Number(0), Null]);
    }
}

const SKIPPED_CURSOR: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "    FUNCTION pick(k IN NUMBER) RETURN NUMBER IS\r\n",
    "    BEGIN IF k = 1 THEN\r\n",
    "      /*ёж*/ FOR r IN (SELECT n FROM app.t ORDER BY 1) LOOP\r\n",
    "        RETURN r.n;\r\n",
    "      END LOOP; END IF; RETURN 7; END pick;\r\n",
    "  BEGIN v := pick(0); END read_n; END p;"
);

#[test]
fn skipped_cursor_in_a_local_function_requires_select_and_tracks_revocation() {
    let mut f = setup();
    let spec = f.ada.execute_package_ddl(SPEC).unwrap();
    let denied = f.ada.execute_package_ddl(SKIPPED_CURSOR).unwrap();
    let column = "      /*ёж*/ FOR r IN (SELECT n FROM ".chars().count() + 1;
    failed_body(
        &denied,
        SKIPPED_CURSOR,
        spec.specification.generation + 1,
        "NO_TABLE",
        column,
    );
    assert_eq!(f.peer.package_info("p").unwrap(), denied);

    // У BEN есть SELECT, но пакет ADA ему недоступен. Для ADA проверяем
    // отзыв, возврат права и явную перекомпиляцию при пропущенном FOR.
    check_skipped_select(SKIPPED_CURSOR);
}

#[test]
fn replacing_the_only_table_of_a_skipped_cursor_requires_explicit_recompilation() {
    let mut f = installed();
    let t = f.admin.table("app.t").unwrap();
    let info = f.ada.execute_package_ddl(SKIPPED_CURSOR).unwrap();
    let generation = info.body.as_ref().unwrap().generation;
    let spec = info.specification.generation;
    let call = "begin ada.p.read_n(:v); end;";
    let old = f.peer.prepare_output(call).unwrap();
    let args = [OutputBind::Out(8)];
    assert_eq!(f.peer.execute_output(&old, &args).unwrap(), [Number(7)]);

    f.admin.execute_ddl(DROP).unwrap();
    let dropped = f.peer.package_info("p").unwrap();
    bound_body(
        &dropped,
        SKIPPED_CURSOR,
        generation,
        spec,
        &[("APP", "T", t.version)],
        Some(TableDropped),
    );
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");

    f.admin.execute_ddl(TABLE).unwrap();
    let new = f.admin.table("app.t").unwrap();
    assert_ne!(new.version, t.version);
    f.admin.grant(&new, "ADA", &[Select]).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), dropped);
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    let fixed = f.ada.execute_package_ddl(COMPILE).unwrap();
    bound_body(
        &fixed,
        SKIPPED_CURSOR,
        generation + 4,
        spec,
        &[("APP", "T", new.version)],
        None,
    );
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    let fresh = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&fresh, &args).unwrap(), [Number(7)]);
}

#[test]
fn cursor_for_respects_the_wal_v1_and_v2_guard_before_commit() {
    check_wal_v1_and_v2_guard(SKIPPED_CURSOR);
}

#[test]
fn both_anonymous_profiles_reject_cursor_for_even_without_field_references() {
    let mut s = setup().ada;
    s.execute_insert("insert into ada.u values (7)", &[])
        .unwrap();
    for body in [":v := 1;", ":v := r.n;"] {
        let sql = format!("begin for r in (/*ёж*/ select n from ada.u) loop {body} end loop; end;");
        assert!(s.prepare_output(&sql).is_err(), "{sql}");
        assert!(s.prepare_extended_output(&sql).is_err(), "{sql}");
    }
}

const SKIPPED_COLUMN_TYPE: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "    FUNCTION pick(k IN NUMBER) RETURN NUMBER IS\r\n",
    "    BEGIN IF k = 1 THEN DECLARE\r\n",
    "      /*ёж*/ x app.pick_list.zone%TYPE;\r\n",
    "      BEGIN x := 'вход'; RETURN 1; END;\r\n",
    "    END IF; RETURN 7; END pick;\r\n",
    "  BEGIN v := pick(0); END read_n; END p;"
);

#[test]
fn skipped_column_type_requires_select_and_tracks_only_the_declared_table() {
    let mut f = setup();
    let source = SKIPPED_COLUMN_TYPE;
    let call = "begin ada.p.read_n(:v); end;";
    let args = [OutputBind::Out(8)];
    f.admin
        .execute_ddl("create table app.pick_list(zone varchar2(8))")
        .unwrap();
    let list = f.admin.table("app.pick_list").unwrap();
    f.admin.grant(&list, "ADA", &[Metadata]).unwrap();
    f.admin.grant(&list, "BEN", &[Select]).unwrap();
    let signature = f.ada.execute_package_ddl(SPEC).unwrap();
    let spec = signature.specification.generation;
    let denied = f.ada.execute_package_ddl(source).unwrap();
    let table_column = "      /*ёж*/ x ".chars().count() + 1;
    failed_body(&denied, source, spec + 1, "NO_TABLE", table_column);
    assert_eq!(f.peer.package_info("p").unwrap(), denied);

    f.admin.revoke(&list, "ADA", &[Metadata]).unwrap();
    f.admin.grant(&list, "ADA", &[Select]).unwrap();
    assert!(f.ada.has_privilege(&list, Select).unwrap());
    assert!(!f.ada.has_privilege(&list, Metadata).unwrap());
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    let deps = &[("APP", "PICK_LIST", list.version)];
    let first = f.ada.execute_package_ddl(COMPILE).unwrap();
    bound_body(&first, source, spec + 4, spec, deps, None);
    rejected(f.ben.package_info("ada.p"), "NO_PACKAGE");
    rejected(f.ben.prepare_output(call), "NO_PACKAGE");
    let old = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&old, &args).unwrap(), [Number(7)]);

    f.admin.revoke(&list, "ADA", &[Select]).unwrap();
    let revoked = f.peer.package_info("p").unwrap();
    bound_body(&revoked, source, spec + 4, spec, deps, Some(SelectRevoked));
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    f.admin.grant(&list, "ADA", &[Select]).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), revoked);
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    let restored = f.ada.execute_package_ddl(COMPILE).unwrap();
    bound_body(&restored, source, spec + 7, spec, deps, None);
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    let plan = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&plan, &args).unwrap(), [Number(7)]);

    let drop_list = "drop table app.pick_list";
    f.admin.execute_ddl(drop_list).unwrap();
    let dropped = f.peer.package_info("p").unwrap();
    bound_body(&dropped, source, spec + 7, spec, deps, Some(TableDropped));
    rejected(f.peer.execute_output(&plan, &args), "STALE_PACKAGE");
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    f.admin
        .execute_ddl("create table app.pick_list(other_zone varchar2(12))")
        .unwrap();
    let missing = f.admin.table("app.pick_list").unwrap();
    f.admin.grant(&missing, "ADA", &[Select]).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), dropped);
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    let broken = f.ada.execute_package_ddl(COMPILE).unwrap();
    let field_column = "      /*ёж*/ x app.pick_list.".chars().count() + 1;
    failed_body(&broken, source, spec + 11, "UNKNOWN_NAME", field_column);
    assert_eq!(broken.specification, signature.specification);
    assert_eq!(f.peer.package_info("p").unwrap(), broken);

    f.admin.execute_ddl(drop_list).unwrap();
    f.admin
        .execute_ddl("create table app.pick_list(zone varchar2(12))")
        .unwrap();
    let wide = f.admin.table("app.pick_list").unwrap();
    assert_ne!(wide.version, missing.version);
    assert_ne!(wide.version, list.version);
    f.admin.grant(&wide, "ADA", &[Select]).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), broken);
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    let fixed = f.ada.execute_package_ddl(COMPILE).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    bound_body(
        &fixed,
        source,
        spec + 15,
        spec,
        &[("APP", "PICK_LIST", wide.version)],
        None,
    );
    rejected(f.peer.execute_output(&plan, &args), "STALE_PACKAGE");
    let fresh = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&fresh, &args).unwrap(), [Number(7)]);
}

#[test]
fn column_type_is_rejected_before_commit_on_wal_v1_and_v2() {
    check_wal_v1_and_v2_guard(
        "create package body p as procedure read_n(v out number) as
         x app.t.n%type; begin x := 7; v := x; end; end;",
    );
}

#[test]
fn column_type_rejected_in_both_anonymous_profiles_keeps_the_transaction() {
    check_anonymous_rejection("x ada.u.n%type; begin x := 7; :v := x; end;");
}

fn check_anonymous_rejection(declaration_and_block: &str) {
    let mut f = setup();
    pending(&mut f.ada, "ada.u");
    let before = f.peer.package_info("q").unwrap();
    #[cfg(feature = "journal-test")]
    let position = f.peer.journal_position().unwrap();
    let outer = format!("declare {declaration_and_block}");
    let nested = format!("begin {outer} end;");
    rejected(f.ada.prepare_output(&outer), "SYNTAX");
    // Вложенный DECLARE входит только в расширенный профиль.
    for sql in [&outer, &nested] {
        assert_eq!(
            f.ada.prepare_extended_output(sql).unwrap_err().error.code(),
            "SYNTAX"
        );
    }
    #[cfg(feature = "journal-test")]
    assert_eq!(f.peer.journal_position().unwrap(), position);
    assert_eq!(f.peer.package_info("q").unwrap(), before);
    still_pending(&mut f.ada, &f.peer, "ada.u");
}

const SKIPPED_ROWTYPE: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "    FUNCTION pick(k IN NUMBER) RETURN NUMBER IS\r\n",
    "    BEGIN IF k = 1 THEN DECLARE\r\n",
    "      /*ёж*/ r app.t%ROWTYPE;\r\n",
    "      BEGIN r.n := 1; RETURN r.n; END;\r\n",
    "    END IF; RETURN 7; END pick;\r\n",
    "  BEGIN v := pick(0); END read_n; END p;"
);

#[test]
fn skipped_rowtype_in_a_helper_requires_only_select_and_tracks_revocation() {
    let mut f = setup();
    let t = f.admin.table("app.t").unwrap();
    assert!(f.ada.has_privilege(&t, Metadata).unwrap());
    assert!(!f.ada.has_privilege(&t, Select).unwrap());
    let signature = f.ada.execute_package_ddl(SPEC).unwrap();
    let spec = signature.specification.generation;
    let denied = f.ada.execute_package_ddl(SKIPPED_ROWTYPE).unwrap();
    let column = "      /*ёж*/ r ".chars().count() + 1;
    failed_body(&denied, SKIPPED_ROWTYPE, spec + 1, "NO_TABLE", column);
    assert_eq!(f.peer.package_info("p").unwrap(), denied);

    f.admin.revoke(&t, "ADA", &[Metadata]).unwrap();
    f.admin.grant(&t, "ADA", &[Select]).unwrap();
    assert!(!f.ada.has_privilege(&t, Metadata).unwrap());
    assert!(f.ada.has_privilege(&t, Select).unwrap());
    let call = "begin ada.p.read_n(:v); end;";
    let args = [OutputBind::Out(8)];
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    let deps = &[("APP", "T", t.version)];
    let first = f.ada.execute_package_ddl(COMPILE).unwrap();
    bound_body(&first, SKIPPED_ROWTYPE, spec + 4, spec, deps, None);
    rejected(f.ben.prepare_output(call), "NO_PACKAGE");
    let old = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&old, &args).unwrap(), [Number(7)]);

    f.admin.revoke(&t, "ADA", &[Select]).unwrap();
    let revoked = f.peer.package_info("p").unwrap();
    bound_body(
        &revoked,
        SKIPPED_ROWTYPE,
        spec + 4,
        spec,
        deps,
        Some(SelectRevoked),
    );
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    f.admin.grant(&t, "ADA", &[Select]).unwrap();
    assert_eq!(f.peer.package_info("p").unwrap(), revoked);
    rejected(f.peer.prepare_output(call), "INVALID_PACKAGE");
    let restored = f.ada.execute_package_ddl(COMPILE).unwrap();
    assert_eq!(restored.specification, signature.specification);
    bound_body(&restored, SKIPPED_ROWTYPE, spec + 7, spec, deps, None);
    rejected(f.peer.execute_output(&old, &args), "STALE_PACKAGE");
    let fresh = f.peer.prepare_output(call).unwrap();
    assert_eq!(f.peer.execute_output(&fresh, &args).unwrap(), [Number(7)]);
}

#[test]
fn rowtype_type_and_select_share_one_dependency_and_rebind_reordered_stock() {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Text,
    };

    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut owner = db.open_session().unwrap();
    let mut peer = db.open_session().unwrap();
    let table =
        "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))";
    let drop_stock = "drop table altora.stock";
    let package = "altora.stock_quote";
    let header = concat!(
        "procedure check_pick(p_id in number, p_free out number, ",
        "p_need in number, p_status out varchar2(16))"
    );
    let spec = format!("create package {package} as {header}; end;");
    // Привязка %TYPE к qty остаётся корректной и без held.
    let source = format!(
        "create or replace package body {package} as\r\n\
         {header} as\r\n\
         v_bin altora.stock%rowtype; v_need altora.stock.qty%type := p_need;\r\n\
         begin select * into v_bin from altora.stock where id = p_id;\r\n\
         /*ёж*/ v_bin.qty := v_bin.qty - v_bin.held;\r\n\
         p_free := v_bin.qty;\r\n\
         if v_bin.qty < v_need then p_status := 'мало'; else p_status := 'готово'; end if;\r\n\
         end check_pick; end stock_quote;"
    );
    let call = "begin altora.stock_quote.check_pick(:id, :free, :need, :status); end;";
    let compile = "alter package altora.stock_quote compile body";
    let args = [In(Number(1)), Out(8), In(Number(5)), Out(16)];
    let expected = [Number(5), Text("готово".into())];

    owner.execute_ddl(table).unwrap();
    owner
        .execute_insert("insert into altora.stock values (1,7,2,'юг')", &[])
        .unwrap();
    let version = owner.table("altora.stock").unwrap().version;
    let signature = owner.execute_package_ddl(&spec).unwrap();
    let generation = signature.specification.generation;
    let installed = owner.execute_package_ddl(&source).unwrap();
    let deps = &[("ALTORA", "STOCK", version)];
    bound_body(&installed, &source, generation + 1, generation, deps, None);
    let old = peer.prepare_output(call).unwrap();
    assert_eq!(peer.execute_output(&old, &args).unwrap(), expected);

    owner.execute_ddl(drop_stock).unwrap();
    let dropped = peer.package_info(package).unwrap();
    bound_body(
        &dropped,
        &source,
        generation + 1,
        generation,
        deps,
        Some(TableDropped),
    );
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");

    owner
        .execute_ddl(&table.replace("held number, ", ""))
        .unwrap();
    let missing = owner.table("altora.stock").unwrap().version;
    assert_ne!(missing, version);
    assert_eq!(peer.package_info(package).unwrap(), dropped);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    let broken = owner.execute_package_ddl(compile).unwrap();
    let column = "/*ёж*/ v_bin.qty := v_bin.qty - v_bin.".chars().count() + 1;
    failed_body(&broken, &source, generation + 4, "UNKNOWN_NAME", column);
    assert_eq!(broken.specification, signature.specification);
    assert_eq!(peer.package_info(package).unwrap(), broken);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");

    owner.execute_ddl(drop_stock).unwrap();
    owner
        .execute_ddl(&table.replace("qty number, held", "held number, qty"))
        .unwrap();
    owner
        .execute_insert("insert into altora.stock values (1,2,7,'юг')", &[])
        .unwrap();
    let reordered = owner.table("altora.stock").unwrap().version;
    assert_ne!(reordered, version);
    assert_ne!(reordered, missing);
    assert_eq!(peer.package_info(package).unwrap(), broken);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    let fixed = owner.execute_package_ddl(compile).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    bound_body(
        &fixed,
        &source,
        generation + 8,
        generation,
        &[("ALTORA", "STOCK", reordered)],
        None,
    );
    assert_eq!(peer.package_info(package).unwrap(), fixed);
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");
    let fresh = peer.prepare_output(call).unwrap();
    assert_eq!(peer.execute_output(&fresh, &args).unwrap(), expected);
}

#[test]
fn rowtype_respects_the_wal_v1_and_v2_guard_before_commit() {
    check_wal_v1_and_v2_guard(
        "create package body p as procedure read_n(v out number) as
         r app.t%rowtype; begin select * into r from app.t; v := r.n; end; end;",
    );
}

#[test]
fn rowtype_is_rejected_in_both_anonymous_profiles_before_commit() {
    check_anonymous_rejection("r ada.u%rowtype; begin :v := 7; end;");
}

#[test]
fn insert_and_column_type_share_one_dependency_after_target_replacement() {
    for database in [Database::new(), Database::new_typed()] {
        check_request_dependency(database.unwrap(), false);
    }
}

#[test]
fn unreachable_insert_alone_tracks_the_table_and_requires_recompilation() {
    for database in [Database::new(), Database::new_typed()] {
        check_request_dependency(database.unwrap(), true);
    }
}

fn check_request_dependency(database: Database, skipped: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Text,
    };

    let db = Instance::new(database).unwrap();
    let mut owner = db.open_session().unwrap();
    let mut peer = db.open_session().unwrap();
    let table = concat!(
        "create table altora.pick_request(request_id number primary key, ",
        "stock_id number not null, need number not null, zone varchar2(16) not null)"
    );
    let drop_target = "drop table altora.pick_request";
    let package = "altora.pick_api";
    let header = "procedure submit(p_request in number, result_n out number)";
    let spec = format!("create package {package} as {header}; end;");
    // NEED остаётся в короткой таблице. Ссылка на ZONE дала бы UNKNOWN_NAME до VALUES.
    // Во втором случае единственная ссылка на таблицу находится в пропущенном INSERT.
    let (ty, condition) = if skipped {
        ("number", "0 = 1")
    } else {
        ("altora.pick_request.need%type", "1 = 1")
    };
    let prefix = "/*ёж*/ insert into altora.pick_request ";
    let source = format!(
        "create or replace package body {package} as\r\n\
         {header} as\r\n\
         v_need {ty} := 5;\r\n\
         begin if {condition} then\r\n\
         {prefix}values (p_request, 1, v_need, 'юг');\r\n\
         end if; result_n := p_request; end submit; end pick_api;"
    );
    let compile = "alter package altora.pick_api compile body";
    let call = "begin altora.pick_api.submit(:request, :result_n); end;";
    let args = [In(Number(101)), Out(8)];
    let run = |s: &mut Session, plan: &altora_core::OutputPlan| {
        let target = s.table("altora.pick_request").unwrap();
        assert_eq!(s.row_snapshot(&target).unwrap().scan().len(), 0);
        assert_eq!(s.execute_output(plan, &args).unwrap(), [Number(101)]);
        let snapshot = s.row_snapshot(&target).unwrap();
        assert_eq!(s.has_pending_writes().unwrap(), !skipped);
        if skipped {
            assert_eq!(snapshot.scan().len(), 0);
        } else {
            let row = [Number(101), Number(1), Number(5), Text("юг".into())];
            assert!(snapshot.scan().eq([row.as_slice()]));
        }
        // Владелец выполняет DROP в другой сессии, без незавершённых записей.
        s.rollback().unwrap();
        assert_eq!(s.row_snapshot(&target).unwrap().scan().len(), 0);
    };

    owner.execute_ddl(table).unwrap();
    let version = owner.table("altora.pick_request").unwrap().version;
    let signature = owner.execute_package_ddl(&spec).unwrap();
    let generation = signature.specification.generation;
    let installed = owner.execute_package_ddl(&source).unwrap();
    let deps = &[("ALTORA", "PICK_REQUEST", version)];
    bound_body(&installed, &source, generation + 1, generation, deps, None);
    peer.enable_transactions();
    peer.enable_package_insert();
    let old = peer.prepare_output(call).unwrap();
    run(&mut peer, &old);

    owner.execute_ddl(drop_target).unwrap();
    let dropped = peer.package_info(package).unwrap();
    bound_body(
        &dropped,
        &source,
        generation + 1,
        generation,
        deps,
        Some(TableDropped),
    );
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");

    owner
        .execute_ddl(&table.replace(", zone varchar2(16) not null", ""))
        .unwrap();
    let missing = owner.table("altora.pick_request").unwrap().version;
    assert_ne!(missing, version);
    assert_eq!(peer.package_info(package).unwrap(), dropped);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    let broken = owner.execute_package_ddl(compile).unwrap();
    failed_body(
        &broken,
        &source,
        generation + 4,
        "COLUMN_COUNT",
        prefix.chars().count() + 1,
    );
    assert_eq!(broken.specification, signature.specification);
    assert_eq!(peer.package_info(package).unwrap(), broken);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");

    owner.execute_ddl(drop_target).unwrap();
    owner.execute_ddl(table).unwrap();
    let restored = owner.table("altora.pick_request").unwrap().version;
    assert_ne!(restored, version);
    assert_ne!(restored, missing);
    assert_eq!(peer.package_info(package).unwrap(), broken);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    let fixed = owner.execute_package_ddl(compile).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    bound_body(
        &fixed,
        &source,
        generation + 7,
        generation,
        &[("ALTORA", "PICK_REQUEST", restored)],
        None,
    );
    assert_eq!(peer.package_info(package).unwrap(), fixed);
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");
    let fresh = peer.prepare_output(call).unwrap();
    run(&mut peer, &fresh);
}

#[test]
fn package_insert_respects_the_wal_v1_and_v2_guard_before_commit() {
    check_wal_v1_and_v2_guard(
        "create package body app.p as procedure read_n(v out number) as
         begin insert into app.t values (7); v := 7; end; end;",
    );
}

#[test]
fn rowtype_select_and_update_share_one_dependency_and_rebind_reordered_columns() {
    for database in [Database::new(), Database::new_typed()] {
        check_balance_dependency(database.unwrap(), false);
    }
}

#[test]
fn skipped_update_alone_requires_the_table_and_its_primary_key() {
    for database in [Database::new(), Database::new_typed()] {
        check_balance_dependency(database.unwrap(), true);
    }
}

fn check_balance_dependency(database: Database, skipped: bool) {
    use altora_core::{
        OutputBind::{In, Out},
        Value::Text,
    };

    let db = Instance::new(database).unwrap();
    let mut owner = db.open_session().unwrap();
    let mut peer = db.open_session().unwrap();
    let name = "altora.stock_balance";
    let table = concat!(
        "create table altora.stock_balance(id number primary key, ",
        "qty number, held number, zone varchar2(16))"
    );
    let drop_target = "drop table altora.stock_balance";
    let package = "altora.reserve_api";
    let header = "procedure change_n(p_id in number, n out number)";
    let spec = format!("create package {package} as {header}; end;");
    let compile = "alter package altora.reserve_api compile body";
    let call = "begin altora.reserve_api.change_n(:id,:n); end;";
    let args = [In(Number(1)), Out(8)];
    // В пропущенной ветви единственная ссылка на таблицу — сама цель UPDATE.
    let (declaration, read, condition) = if skipped {
        ("", "", "0 = 1")
    } else {
        (
            "v_bin altora.stock_balance%rowtype;",
            concat!(
                "select * into v_bin from altora.stock_balance where id = p_id; ",
                "v_old := v_bin.held; v_qty := v_bin.qty; v_zone := v_bin.zone;"
            ),
            "1 = 1",
        )
    };
    let prefix = "/*ёж*/ update ";
    let source = format!(
        "create or replace package body {package} as\r\n\
         {header} as\r\n\
         {declaration} v_qty number; v_old number; v_new number; v_zone varchar2(16);\r\n\
         begin n := 0; {read} if {condition} then v_new := v_old + 3;\r\n\
         {prefix}altora.stock_balance set held = v_new\r\n\
         where id = p_id and qty = v_qty and held = v_old and zone = v_zone;\r\n\
         n := sql%rowcount; end if; end change_n; end reserve_api;"
    );
    let run = |s: &mut Session, plan: &altora_core::OutputPlan, reordered: bool| {
        let table = s.table(name).unwrap();
        let check = |s: &Session, held| {
            let (_, row) = s.row_by_key(&table, &Number(1)).unwrap().unwrap();
            let (second, third) = if reordered { (held, 7) } else { (7, held) };
            assert_eq!(
                row,
                [Number(1), Number(second), Number(third), Text("юг".into())]
            );
        };
        check(s, 2);
        assert_eq!(
            s.execute_output(plan, &args).unwrap(),
            [Number(i64::from(!skipped))]
        );
        assert_eq!(s.has_pending_writes().unwrap(), !skipped);
        check(s, if skipped { 2 } else { 5 });
        s.rollback().unwrap();
        check(s, 2);
    };

    owner.execute_ddl(table).unwrap();
    owner
        .execute_insert("insert into altora.stock_balance values (1,7,2,'юг')", &[])
        .unwrap();
    let version = owner.table(name).unwrap().version;
    let signature = owner.execute_package_ddl(&spec).unwrap();
    let generation = signature.specification.generation;
    let installed = owner.execute_package_ddl(&source).unwrap();
    let deps = &[("ALTORA", "STOCK_BALANCE", version)];
    bound_body(&installed, &source, generation + 1, generation, deps, None);
    peer.enable_transactions();
    peer.enable_package_update();
    let old = peer.prepare_output(call).unwrap();
    run(&mut peer, &old, false);

    owner.execute_ddl(drop_target).unwrap();
    let dropped = peer.package_info(package).unwrap();
    bound_body(
        &dropped,
        &source,
        generation + 1,
        generation,
        deps,
        Some(TableDropped),
    );
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");

    // Все столбцы для чтения сохранены. Перекомпиляцию останавливает именно UPDATE.
    owner
        .execute_ddl(&table.replace("primary key", "not null"))
        .unwrap();
    let keyless = owner.table(name).unwrap().version;
    assert_ne!(keyless, version);
    assert_eq!(peer.package_info(package).unwrap(), dropped);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    let broken = owner.execute_package_ddl(compile).unwrap();
    failed_body(
        &broken,
        &source,
        generation + 4,
        "NO_PRIMARY_KEY",
        prefix.chars().count() + 1,
    );
    assert_eq!(broken.specification, signature.specification);
    assert_eq!(peer.package_info(package).unwrap(), broken);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");

    owner.execute_ddl(drop_target).unwrap();
    owner
        .execute_ddl(&table.replace("qty number, held", "held number, qty"))
        .unwrap();
    owner
        .execute_insert("insert into altora.stock_balance values (1,2,7,'юг')", &[])
        .unwrap();
    let restored = owner.table(name).unwrap().version;
    assert_ne!(restored, version);
    assert_ne!(restored, keyless);
    assert_eq!(peer.package_info(package).unwrap(), broken);
    rejected(peer.prepare_output(call), "INVALID_PACKAGE");
    let fixed = owner.execute_package_ddl(compile).unwrap();
    assert_eq!(fixed.specification, signature.specification);
    bound_body(
        &fixed,
        &source,
        generation + 8,
        generation,
        &[("ALTORA", "STOCK_BALANCE", restored)],
        None,
    );
    assert_eq!(peer.package_info(package).unwrap(), fixed);
    rejected(peer.execute_output(&old, &args), "STALE_PACKAGE");
    let fresh = peer.prepare_output(call).unwrap();
    run(&mut peer, &fresh, true);
}

#[test]
fn package_update_respects_the_wal_v1_and_v2_guard_before_commit() {
    check_wal_v1_and_v2_guard(
        "create package body app.p as procedure read_n(v out number) as
           k number; old_n number; new_n number;
         begin
           update app.t set n = new_n where id = k and n = old_n;
           v := sql%rowcount;
         end; end;",
    );
}

#[test]
fn skipped_delete_alone_tracks_the_table_and_rebinds_only_after_recompilation() {
    use altora_core::OutputBind::{In, Out};

    let name = "altora.stock_hold";
    let table = "create table altora.stock_hold(request_id number primary key, need number)";
    let drop_target = "drop table altora.stock_hold";
    let package = "altora.reserve_api";
    let header = "procedure remove_n(k in number, v in number, n out number)";
    let spec = format!("create package {package} as {header}; end;");
    let compile = "alter package altora.reserve_api compile body";
    let call = "begin altora.reserve_api.remove_n(:k,:v,:n); end;";
    // Кроме DELETE, ссылок на stock_hold нет. Первый разрешённый вызов обходит удаление.
    let prefix = "/*ёж*/ delete from ";
    let source = format!(
        "create package body {package} as\r\n\
         {header} as\r\n\
         begin n := 0;\r\n\
         if k > 0 then\r\n\
         {prefix}altora.stock_hold where request_id = k and need = v;\r\n\
         n := sql%rowcount; end if; end remove_n; end reserve_api;"
    );
    let args = |k, v| [In(Number(k)), In(Number(v)), Out(8)];
    for database in [Database::new(), Database::new_typed()] {
        let db = Instance::new(database.unwrap()).unwrap();
        let mut owner = db.open_session().unwrap();
        let mut peer = db.open_session().unwrap();
        owner.execute_ddl(table).unwrap();
        owner
            .execute_insert("insert into altora.stock_hold values (201,3)", &[])
            .unwrap();
        let version = owner.table(name).unwrap().version;
        let signature = owner.execute_package_ddl(&spec).unwrap();
        let generation = signature.specification.generation;
        let installed = owner.execute_package_ddl(&source).unwrap();
        let deps = &[("ALTORA", "STOCK_HOLD", version)];
        bound_body(&installed, &source, generation + 1, generation, deps, None);
        peer.enable_transactions();
        let old = peer.prepare_output(call).unwrap();
        rejected(
            peer.execute_output(&old, &args(201, 3)),
            "PACKAGE_DELETE_DISABLED",
        );
        assert!(!peer.has_pending_writes().unwrap());
        peer.enable_package_delete();
        assert_eq!(peer.execute_output(&old, &args(0, 3)).unwrap(), [Number(0)]);
        peer.rollback().unwrap();

        owner.execute_ddl(drop_target).unwrap();
        let dropped = peer.package_info(package).unwrap();
        bound_body(
            &dropped,
            &source,
            generation + 1,
            generation,
            deps,
            Some(TableDropped),
        );
        // Даже вызов, пропускающий DELETE, требует актуального тела.
        rejected(peer.execute_output(&old, &args(0, 3)), "STALE_PACKAGE");
        rejected(peer.prepare_output(call), "INVALID_PACKAGE");
        owner
            .execute_ddl(&table.replace("primary key", "not null"))
            .unwrap();
        let keyless = owner.table(name).unwrap().version;
        assert_ne!(keyless, version);
        assert_eq!(peer.package_info(package).unwrap(), dropped);
        let broken = owner.execute_package_ddl(compile).unwrap();
        failed_body(
            &broken,
            &source,
            generation + 4,
            "NO_PRIMARY_KEY",
            prefix.chars().count() + 1,
        );
        assert_eq!(broken.specification, signature.specification);
        rejected(peer.prepare_output(call), "INVALID_PACKAGE");

        owner.execute_ddl(drop_target).unwrap();
        owner
            .execute_ddl(
                "create table altora.stock_hold(need number, request_id number primary key)",
            )
            .unwrap();
        owner
            .execute_insert("insert into altora.stock_hold values (3,201)", &[])
            .unwrap();
        let restored = owner.table(name).unwrap();
        assert_ne!(restored.version, version);
        assert_ne!(restored.version, keyless);
        assert_eq!(peer.package_info(package).unwrap(), broken);
        rejected(peer.prepare_output(call), "INVALID_PACKAGE");
        let fixed = owner.execute_package_ddl(compile).unwrap();
        bound_body(
            &fixed,
            &source,
            generation + 8,
            generation,
            &[("ALTORA", "STOCK_HOLD", restored.version)],
            None,
        );
        assert_eq!(fixed.specification, signature.specification);
        assert_eq!(peer.package_info(package).unwrap(), fixed);
        rejected(peer.execute_output(&old, &args(201, 3)), "STALE_PACKAGE");
        let fresh = peer.prepare_output(call).unwrap();
        assert_eq!(
            peer.execute_output(&fresh, &args(201, 4)).unwrap(),
            [Number(0)]
        );
        assert!(!peer.has_pending_writes().unwrap());
        assert_eq!(
            peer.execute_output(&fresh, &args(201, 3)).unwrap(),
            [Number(1)]
        );
        assert_eq!(peer.row_by_key(&restored, &Number(201)).unwrap(), None);
        let before = owner.row_by_key(&restored, &Number(201)).unwrap().unwrap();
        assert_eq!(before.1, [Number(3), Number(201)]);
        peer.rollback().unwrap();
        assert_eq!(
            peer.row_by_key(&restored, &Number(201)).unwrap(),
            Some(before)
        );
    }
}

#[test]
fn ordinary_delete_grant_does_not_authorize_foreign_package_writes() {
    use altora_core::Privilege::Delete;

    for database in [Database::new(), Database::new_typed()] {
        let db = Instance::new(database.unwrap()).unwrap();
        db.create_principal("OTHER").unwrap();
        let mut other = db.open_session_as("OTHER").unwrap();
        let mut s = db.open_session().unwrap();
        other
            .execute_ddl(
                "create table other.stock_hold(request_id number primary key, need number)",
            )
            .unwrap();
        other
            .execute_insert("insert into other.stock_hold values (201,3)", &[])
            .unwrap();
        let target = other.table("other.stock_hold").unwrap();
        other.grant(&target, s.user(), &[Select, Delete]).unwrap();
        assert!(s.has_privilege(&target, Select).unwrap());
        assert!(s.has_privilege(&target, Delete).unwrap());
        let header = "procedure remove_n(k in number, v in number, n out number)";
        let package = "altora.reserve_api";
        let spec = format!("create package {package} as {header}; end;");
        let prefix = "/*ёж*/ delete from ";
        let source = format!(
            "create package body {package} as\r\n\
             {header} as\r\n\
             begin n := 0;\r\n\
             if 0 = 1 then\r\n\
             {prefix}other.stock_hold where request_id = k and need = v;\r\n\
             n := sql%rowcount; end if; end remove_n; end reserve_api;"
        );
        let signature = s.execute_package_ddl(&spec).unwrap();
        s.enable_package_delete();
        s.set_current_schema("OTHER").unwrap();
        let bad = s.execute_package_ddl(&source).unwrap();
        let generation = signature.specification.generation;
        failed_body(
            &bad,
            &source,
            generation + 1,
            "NO_TABLE",
            prefix.chars().count() + 1,
        );
        let recompiled = s
            .execute_package_ddl("alter package altora.reserve_api compile body")
            .unwrap();
        failed_body(
            &recompiled,
            &source,
            generation + 2,
            "NO_TABLE",
            prefix.chars().count() + 1,
        );
        assert_eq!(recompiled.specification, signature.specification);
        rejected(
            s.prepare_output("begin altora.reserve_api.remove_n(:k,:v,:n); end;"),
            "INVALID_PACKAGE",
        );
        assert!(other.row_by_key(&target, &Number(201)).unwrap().is_some());
    }
}

#[test]
fn package_delete_respects_the_wal_v1_and_v2_guard_before_commit() {
    check_wal_v1_and_v2_guard(
        "create package body app.p as procedure read_n(v out number) as
           k number; prev number;
         begin
           delete from app.t where id = k and n = prev;
           v := sql%rowcount;
         end; end;",
    );
}
