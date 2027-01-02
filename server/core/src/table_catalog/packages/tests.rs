use super::*;
use crate::{
    journal::{
        codec::{Position, WalVersion},
        file::RECOVERY,
    },
    Database, Instance,
    Privilege::Select,
    Value::Number,
};
use std::{
    sync::{mpsc::sync_channel, TryLockError},
    thread,
};

const SPEC: &str = "create package p as procedure read_n(v out number); end p;";
const BODY: &str = "create or replace package body p as
    procedure read_n(v out number) as begin
      select n into v from app.t;
    end read_n;
end p;";
const LOCAL: &str = "create or replace package body p as
    procedure read_n(v out number) as begin v := 9; end read_n; end p;";
const COMPILE: &str = "alter package ada.p compile body";

fn setup() -> (Session, Session, Session) {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("ada").unwrap();
    let mut owner = db.open_session().unwrap();
    let mut a = db.open_session_as("ada").unwrap();
    owner.execute_ddl("create table app.t(n number)").unwrap();
    owner
        .grant(&owner.table("app.t").unwrap(), "ada", &[Select])
        .unwrap();
    a.execute_ddl("create table u(n number)").unwrap();
    a.execute_package_ddl(SPEC).unwrap();
    a.execute_package_ddl(BODY).unwrap();
    assert!(definition(&a).code.is_some());
    (owner, a, db.open_session_as("ada").unwrap())
}

fn definition(s: &Session) -> Arc<Definition> {
    let catalog = s.tables().0.read().unwrap();
    let key = (catalog.identities.schema("ADA").unwrap(), "P".into());
    catalog.packages[&key].clone()
}

fn position(s: &Session) -> Position {
    let catalog = s.tables().0.read().unwrap();
    assert_eq!(catalog.last_tx, catalog.position.last_tx);
    catalog.position
}

#[test]
fn package_publications_advance_only_seq_and_last_tx_and_clear_obsolete_code() {
    let (_, mut a, b) = setup();
    let bad = BODY.replace("select n", "select missing");
    for (sql, valid) in [
        (COMPILE, true),
        (&bad, false),
        (BODY, true),
        ("alter package p compile specification", false),
        (COMPILE, true),
    ] {
        let before = position(&b);
        let info = a.execute_package_ddl(sql).unwrap();
        let after = position(&b);
        assert_eq!(
            after,
            Position {
                last_tx: before.last_tx + 1,
                seq: before.seq + 1,
                ..before
            }
        );
        let current = definition(&b);
        assert!(Arc::ptr_eq(&info, &current.info));
        assert_eq!(current.code.is_some(), valid);
        let body = info.body.as_ref().unwrap();
        assert_eq!(body.status == PackageStatus::Valid, valid);
        assert_eq!(
            info.specification.generation.max(body.generation),
            after.seq
        );
    }
}

#[test]
fn overflow_before_or_after_precommit_preserves_definition() {
    for before in [u64::MAX, u64::MAX - 1] {
        let (_, mut a, b) = setup();
        let old = definition(&b);
        let u = b.table("u").unwrap();
        a.enable_transactions();
        a.execute_insert("insert into u values (17)", &[]).unwrap();
        a.savepoint("s").unwrap();
        a.tables().0.write().unwrap().position.seq = before;
        let start = a.journal_position().unwrap();
        assert_eq!(a.execute_package_ddl(COMPILE), Err(Error("ID_EXHAUSTED")));
        assert!(Arc::ptr_eq(&old, &definition(&b)));
        let has_row = |s: &Session| {
            s.row_snapshot(&u)
                .unwrap()
                .scan()
                .any(|row| row == [Number(17)])
        };
        assert!(has_row(&a));
        if before == u64::MAX {
            assert!(!has_row(&b));
            assert_eq!(b.journal_position().unwrap(), start);
            a.rollback_to("s").unwrap();
        } else {
            assert!(has_row(&b));
            assert_eq!(b.journal_position().unwrap().0, before + 1);
            assert_eq!(a.rollback_to("s"), Err(Error("NO_SAVEPOINT")));
        }
    }
}

#[test]
fn exhausted_counters_prevent_all_publications_including_invalidations() {
    for seq in [false, true] {
        let (mut owner, mut a, b) = setup();
        let old = definition(&b);
        let t = owner.table("app.t").unwrap();
        {
            let mut catalog = a.tables().0.write().unwrap();
            if seq {
                catalog.position.seq = u64::MAX;
            } else {
                catalog.last_tx = u64::MAX;
            }
        }
        let start = b.journal_position().unwrap();
        let exhausted = Error("ID_EXHAUSTED");
        assert_eq!(a.execute_package_ddl(COMPILE), Err(exhausted));
        assert_eq!(owner.revoke(&t, "ada", &[Select]), Err(exhausted));
        assert_eq!(owner.execute_ddl("drop table app.t"), Err(exhausted));
        assert_eq!(b.journal_position().unwrap(), start);
        assert!(Arc::ptr_eq(&old, &definition(&b)));
        assert_eq!(b.has_privilege(&t, Select), Ok(true));
    }
}

#[test]
fn snapshots_and_wal_do_not_silently_lose_definitions() {
    // Без дополнительных схем и прав оба формата допускают снимок до CREATE.
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = db.open_session().unwrap();
    for version in [WalVersion::V1, WalVersion::V2] {
        a.tables().snapshot(version).unwrap();
    }
    a.execute_package_ddl(SPEC).unwrap();
    assert_eq!(db.checkpoint(), Err(Error("CHECKPOINT_UNSUPPORTED")));
    let unsupported = Error("UNSUPPORTED_JOURNAL_METADATA");
    for version in [WalVersion::V1, WalVersion::V2] {
        assert_eq!(a.tables().snapshot(version).err(), Some(unsupported));
        let mut catalog = a.tables().0.write().unwrap();
        let (key, definition) = catalog.packages.iter().next().unwrap();
        let change = Metadata::Package(key.clone(), definition.clone());
        catalog.wal = Some(version);
        assert_eq!(catalog.prepare_metadata(change).err(), Some(unsupported));
    }
    crate::storage::with_test_disk(|disk| {
        let db = Instance::new(disk).unwrap();
        let mut s = db.open_session().unwrap();
        s.writer_lock().lock().unwrap().require_recovery(s.tables());
        assert_eq!(s.execute_package_ddl(SPEC), Err(RECOVERY));
    });
}

#[derive(Clone, Copy)]
enum Concurrent {
    Drop,
    Revoke,
    Replace,
}

impl Concurrent {
    fn run(self, mut owner: Session, mut ada: Session) -> Option<Arc<PackageInfo>> {
        match self {
            Self::Drop => owner.execute_ddl("drop table app.t").unwrap(),
            Self::Revoke => owner
                .revoke(&owner.table("app.t").unwrap(), "ada", &[Select])
                .unwrap(),
            Self::Replace => return Some(ada.execute_package_ddl(LOCAL).unwrap()),
        }
        None
    }
}

#[test]
fn binding_releases_catalog_but_keeps_writer_through_install() {
    for action in [Concurrent::Drop, Concurrent::Revoke, Concurrent::Replace] {
        let (owner, a, b) = setup();
        let old = b.package_info("p").unwrap();
        let before = position(&b).seq;
        let (bound, wait_bound) = sync_channel(0);
        let (resume, wait_resume) = sync_channel(0);
        let first = thread::spawn(move || {
            let (published, status) = a
                .publish_package(BODY, || {
                    bound.send(()).unwrap();
                    wait_resume.recv().unwrap();
                })
                .unwrap();
            assert_eq!(status.part, PackagePart::Body);
            assert_eq!(status.status, published.body.as_ref().unwrap().status);
            (published, a)
        });
        wait_bound.recv().unwrap();
        assert!(Arc::ptr_eq(&old, &b.package_info("p").unwrap()));
        let (ready, wait_ready) = sync_channel(0);
        // Вторая сессия пробует взять писателя, пока первая удерживает его.
        let second = thread::spawn(move || {
            assert!(matches!(
                owner.writer_lock().try_lock(),
                Err(TryLockError::WouldBlock)
            ));
            ready.send(()).unwrap();
            action.run(owner, b)
        });
        wait_ready.recv().unwrap();
        resume.send(()).unwrap();
        let (published, reader) = first.join().unwrap();
        let next = second.join().unwrap();
        let body = published.body.as_ref().unwrap();
        assert_eq!(body.status, PackageStatus::Valid);
        assert_eq!(body.generation, before + 1);
        assert_eq!(body.source.as_ref(), BODY);
        let current = definition(&reader);
        assert_eq!(position(&reader).seq, before + 2);
        if let Some(next) = next {
            assert!(Arc::ptr_eq(&current.info, &next));
            let replacement = next.body.as_ref().unwrap();
            assert_eq!(replacement.generation, before + 2);
            assert_eq!(replacement.source.as_ref(), LOCAL);
            assert!(replacement.dependencies.is_empty());
        } else {
            let cause = match action {
                Concurrent::Drop => PackageInvalidation::TableDropped,
                Concurrent::Revoke => PackageInvalidation::SelectRevoked,
                Concurrent::Replace => unreachable!(),
            };
            let mut expected = body.clone();
            expected.status = PackageStatus::Invalid;
            expected.invalidation = Some(cause);
            assert_eq!(current.info.body.as_ref(), Some(&expected));
            assert!(current.code.is_none());
        }
    }
}

#[test]
fn revocation_or_drop_before_binding_publishes_a_diagnostic_without_code() {
    for action in [Concurrent::Drop, Concurrent::Revoke] {
        let (owner, mut a, b) = setup();
        action.run(owner, b);
        let old = definition(&a);
        assert!(old.code.is_none());
        let info = a.execute_package_ddl(BODY).unwrap();
        let body = info.body.as_ref().unwrap();
        assert_eq!(body.status, PackageStatus::Invalid);
        assert_eq!(body.diagnostic.unwrap().error, Error("NO_TABLE"));
        assert!(body.dependencies.is_empty());
        assert!(definition(&a).code.is_none());
    }
}

mod dictionary;

const LOCAL_BODY: &str = concat!(
    "create or replace package body p as\r\n",
    "  /*ёж*/ procedure read_n(v out number) as\r\n",
    "    function f(x in number default 1) return number is\r\n",
    "    begin return x; end f;\r\n",
    "    procedure g(a in number, b out number) as\r\n",
    "    begin b := f(a); exception when no_data_found then b := f(); end g;\r\n",
    "  begin g(1, b => v); end read_n; end p;"
);

fn pending_row(s: &mut Session) {
    s.enable_transactions();
    s.execute_insert("insert into u values (17)", &[]).unwrap();
    s.savepoint("s").unwrap();
}

fn sees_row(s: &Session) -> bool {
    let u = s.table("u").unwrap();
    s.row_snapshot(&u)
        .unwrap()
        .scan()
        .any(|row| row == [Number(17)])
}

#[test]
fn subprogram_syntax_errors_precede_commit_and_signature_checks() {
    let (_, mut owner, peer) = setup();
    let saved = definition(&peer);
    pending_row(&mut owner);
    let before = peer.journal_position().unwrap();
    let mismatch = LOCAL_BODY.replace("v out number", "v in number");
    for (from, to, code) in [
        ("default 1", "default", "SYNTAX"),
        ("end f;", "end g;", "END_NAME_MISMATCH"),
        ("end g;", "end f;", "END_NAME_MISMATCH"),
        ("end g;", "end g", "SYNTAX"),
        ("return x;", "continue;", "SYNTAX"),
        ("b := f();", "exit when 1=1;", "SYNTAX"),
        ("b := f();", "continue;", "SYNTAX"),
        ("b := f();", "b := f(x => );", "SYNTAX"),
        ("b := f();", "b := f(x => 1, 2);", "SYNTAX"),
        ("b := f();", "b := f(1,);", "SYNTAX"),
        ("b := f();", "b := f(,1);", "SYNTAX"),
        ("b := f();", "b := f((1);", "SYNTAX"),
        ("b := f();", "b := f(1 + );", "SYNTAX"),
        ("g(1, b => v)", "g(a => 1, v)", "SYNTAX"),
        ("g(1, b => v)", "g(=> 1, v)", "SYNTAX"),
        ("g(1, b => v)", "g(1, b => v))", "SYNTAX"),
        ("g(1, b => v)", "g(1, b => v", "SYNTAX"),
        ("g(1, b => v)", "g(1, b => v); continue", "SYNTAX"),
        ("end read_n;", "end p;", "END_NAME_MISMATCH"),
        ("end p;", "end p; rollback;", "SYNTAX"),
    ] {
        let sql = mismatch.replace(from, to);
        assert_eq!(owner.execute_package_ddl(&sql), Err(Error(code)), "{sql}");
        assert_eq!(peer.journal_position().unwrap(), before);
        assert!(Arc::ptr_eq(&definition(&peer), &saved));
        assert!(sees_row(&owner));
        assert!(!sees_row(&peer));
        owner.rollback_to("s").unwrap();
    }
}

#[test]
fn subprogram_semantic_errors_commit_only_on_ddl_and_keep_character_positions() {
    for (header, token, code) in [
        ("missing(v out number)", "missing", "UNKNOWN_NAME"),
        ("read_n(v in number)", "in number", "DIRECTION_MISMATCH"),
        ("read_n(v out varchar2(8))", "varchar2", "TYPE_MISMATCH"),
        ("read_n()", ")", "PARAM_COUNT"),
    ] {
        let (_, mut owner, peer) = setup();
        let saved = definition(&peer);
        let spec = owner.compile_package_specification(SPEC).unwrap();
        let sql = LOCAL_BODY
            .replace("read_n(v out number)", header)
            .replace("end read_n;", "end;");
        pending_row(&mut owner);
        let before = peer.journal_position().unwrap();
        let direct = owner.compile_package_body(&sql, &spec).unwrap_err();
        let prefix = sql.lines().nth(1).unwrap().split_once(token).unwrap().0;
        assert_eq!(direct.part, PackagePart::Body);
        assert_eq!(
            (direct.error.code(), direct.line, direct.column),
            (code, 2, prefix.chars().count() + 1)
        );
        assert_eq!(peer.journal_position().unwrap(), before);
        assert!(Arc::ptr_eq(&definition(&peer), &saved));
        assert!(!sees_row(&peer));
        owner.rollback_to("s").unwrap();
        assert!(sees_row(&owner));

        let info = owner.execute_package_ddl(&sql).unwrap();
        let body = info.body.as_ref().unwrap();
        assert_eq!(body.status, PackageStatus::Invalid);
        assert_eq!(body.diagnostic, Some(direct));
        assert_eq!(body.generation, before.0 + 2);
        assert_eq!(peer.journal_position().unwrap().0, before.0 + 2);
        assert_eq!(info.specification, saved.info.specification);
        assert_eq!(peer.package_info("p").unwrap(), info);
        assert!(definition(&peer).code.is_none());
        assert!(sees_row(&peer));
        assert_eq!(owner.rollback_to("s"), Err(Error("NO_SAVEPOINT")));
    }
}

#[test]
fn subprogram_unknown_named_argument_has_a_body_diagnostic_after_commit() {
    let (_, mut owner, peer) = setup();
    let sql = LOCAL_BODY.replace("b => v", "/*ёж*/ absent => v");
    let prefix = sql.lines().nth(6).unwrap().split_once("absent").unwrap().0;
    pending_row(&mut owner);
    let info = owner.execute_package_ddl(&sql).unwrap();
    let body = info.body.as_ref().unwrap();
    assert_eq!(body.status, PackageStatus::Invalid);
    let d = body.diagnostic.unwrap();
    assert_eq!(
        (d.part, d.error, d.line, d.column),
        (
            PackagePart::Body,
            Error("UNKNOWN_NAME"),
            7,
            prefix.chars().count() + 1
        )
    );
    assert!(definition(&peer).code.is_none());
    assert!(sees_row(&peer));
    assert_eq!(owner.rollback_to("s"), Err(Error("NO_SAVEPOINT")));
}

#[test]
fn column_type_only_ddl_commits_before_a_binding_error() {
    let (_, mut a, b) = setup();
    let old = b.package_info("p").unwrap();
    let source = LOCAL.replace("as begin", "as x app.t.n%TYPE; begin");
    let bad = source.replace("app.t.n", "app.t.missing");
    let spec = a.compile_package_specification(SPEC).unwrap();
    pending_row(&mut a);
    let before = b.journal_position().unwrap();
    a.compile_package_body(&source, &spec).unwrap();
    let error = a.compile_package_body(&bad, &spec).unwrap_err();
    assert_eq!(error.error.code(), "UNKNOWN_NAME");
    assert_eq!(b.journal_position().unwrap(), before);
    assert_eq!(b.package_info("p").unwrap(), old);
    assert!(!sees_row(&b));
    a.rollback_to("s").unwrap();
    assert!(sees_row(&a));

    let status = a.execute_package_ddl_status(&bad).unwrap();
    let info = a.package_info("p").unwrap();
    assert_eq!(status.part, PackagePart::Body);
    assert_eq!(status.status, PackageStatus::Invalid);
    assert_eq!(status.diagnostic, Some(error));
    assert_eq!(info.specification, old.specification);
    assert_eq!(b.package_info("p").unwrap(), info);
    assert!(definition(&b).code.is_none());
    assert!(sees_row(&b));
    assert_eq!(a.rollback_to("s"), Err(Error("NO_SAVEPOINT")));
}

#[test]
fn lost_transaction_before_publication_does_not_publish_package_changes() {
    use crate::{Checkpoint, Execution, OutputBind::Out};
    use std::cell::Cell;

    for failure_at in [Checkpoint::Output, Checkpoint::Publish] {
        let (peer, mut s, _) = setup();
        s.execute_package_ddl(
            "create or replace package p as procedure save; procedure read_n(v out number); end;",
        )
        .unwrap();
        s.execute_package_ddl(
            "create or replace package body p as n number := 0;
              procedure save as begin
                n := n + 1;
                insert into ada.u values (n);
                dbms_output.put_line('line');
              end;
              procedure read_n(v out number) as begin v := n; end;
            end;",
        )
        .unwrap();
        s.enable_transactions();
        s.enable_package_insert();
        s.dbms_output().enable();
        let save = s.prepare_output("begin p.save(); end;").unwrap();
        let read = s.prepare_output("begin p.read_n(:n); end;").unwrap();
        s.execute_output(&save, &[]).unwrap();
        s.commit().unwrap();
        let inserted = Cell::new(false);
        let stop = Cell::new(false);
        let observe = |point| {
            if point == Checkpoint::Apply {
                inserted.set(true);
            }
            if inserted.get() && point == failure_at {
                stop.set(true);
            }
            false
        };
        let id = s.id();
        // Проверка соединения выполняется вне блокировки каталога.
        let disconnected = || {
            if stop.replace(false) {
                assert!(peer.tables().has_transaction(id));
                peer.writer_lock()
                    .lock()
                    .unwrap()
                    .require_recovery(peer.tables());
            }
            false
        };
        let error = s
            .execute_output_with_diagnostics(&save, &[], &Execution::new(&observe, &disconnected))
            .unwrap_err();
        assert_eq!(error.error, RECOVERY);
        assert!(!s.has_pending_writes().unwrap());
        assert_eq!(s.dbms_output().get_lines(10), ["line"]);
        assert_eq!(s.execute_output(&read, &[Out(8)]).unwrap(), [Number(1)]);
    }
}

#[test]
fn function_metadata_stays_out_of_old_package_images_even_when_binding_fails() {
    let (_, mut a, b) = setup();
    let current = definition(&b);
    for sql in [
        "create or replace package p as function f(x in number) return number; end;",
        "create or replace package p as procedure q; procedure q; function f(x in number) return number; end;",
        "create or replace package body p as function f(x in number) return number as begin return x; end; end;",
    ] {
        let (target, create) = a.parse_package_ddl(sql).unwrap();
        assert!(create.unwrap().has_functions);
        let input = a.tables().0.read().unwrap()
            .compilation(a.principal_id(), target, create, sql).unwrap();
        let compiled = input.compile(Context::Session(&a)).unwrap();
        let unsupported = Error("UNSUPPORTED_JOURNAL_METADATA");
        assert_eq!(compiled.image(input.key.0).unwrap_err(), unsupported);
        if let Some(interface) = compiled.interface.as_deref().filter(|i| !i.functions().is_empty()) {
            assert_eq!(PackageImage::encode(input.key.0.number(), &compiled.info, Some(interface)).unwrap_err(), unsupported);
        }
        assert_eq!(a.execute_package_ddl(sql).unwrap_err(), Error("PACKAGE_FUNCTION_DISABLED"));
        assert!(Arc::ptr_eq(&current, &definition(&b)));
    }
}
