//! Публичные сигнатуры и общие пределы выдачи словаря пакетов.
use altora_core::{
    Checkpoint, Database, Descriptor, Execution, Instance,
    Nullability::{NotNull, Nullable, Unknown},
    PackageStatus::{Invalid, Valid},
    Privilege::{Metadata, Select},
    ResultType::{Number as Num, Varchar2},
    Session, StatementId,
    Value::{self, Null, Number, Text},
};
use std::{cell::Cell, mem::size_of};

const VIEWS: [&str; 4] = [
    "user_procedures",
    "all_procedures",
    "user_arguments",
    "all_arguments",
];

fn session() -> Session {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.enable_package_dictionary();
    s
}

fn text(s: &str) -> Value {
    Text(s.into())
}

fn rows(s: &mut Session, plan: StatementId) -> Vec<Vec<Value>> {
    let cursor = s.execute(plan, &[]).unwrap();
    let result = s.fetch(cursor, 1024).unwrap();
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
    assert!(s.close_cursor(cursor));
    result
}

fn query(s: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let plan = s.prepare_additional(sql).unwrap();
    let result = rows(s, plan);
    assert!(s.release_stmt(plan));
    result
}

#[test]
fn source_projection_shares_two_mib_across_cursors_and_rejects_one_extra_byte() {
    let mut s = session();
    // 32 однострочных CREATE по 17 фрагментов. В бюджет TEXT входят
    // также вектор каждой строки и одна ячейка проекции.
    let overhead = size_of::<Vec<Value>>() + size_of::<Value>();
    let width = 65_536 - 17 * overhead;
    assert_eq!(width.div_ceil(4000), 17);
    let package = |i, len: usize| {
        let ddl = format!("create or replace package p{i} as procedure run; end;");
        let fill = "x".repeat(len - ddl.len() - 4);
        format!("/*{fill}*/{ddl}")
    };
    for i in 0..32 {
        s.execute_package_ddl(&package(i, width)).unwrap();
    }
    let full = s
        .prepare_additional("select text from user_source")
        .unwrap();
    let small = s
        .prepare_additional("select line from all_source where name='P0'")
        .unwrap();
    let live = s.execute(full, &[]).unwrap();
    assert_eq!(s.execute(small, &[]).unwrap_err().code(), "RESULT_LIMIT");
    assert_eq!(s.current_cursor(small), None);
    let result = s.fetch(live, 1024).unwrap();
    assert_eq!(result.len(), 32 * 17);
    let bytes: usize = result
        .iter()
        .map(|row| match &row[0] {
            Text(t) => overhead + t.len(),
            _ => panic!(),
        })
        .sum();
    assert_eq!(bytes, 2 << 20);
    assert!(s.close_cursor(live));

    let other = s.execute(small, &[]).unwrap();
    assert_eq!(s.execute(full, &[]).unwrap_err().code(), "RESULT_LIMIT");
    assert_eq!(s.current_cursor(full), None);
    assert_eq!(s.fetch(other, 32).unwrap().len(), 17);
    assert!(s.close_cursor(other));
    s.execute_package_ddl(&package(0, width + 1)).unwrap();
    assert_eq!(s.execute(full, &[]).unwrap_err().code(), "RESULT_LIMIT");
    assert_eq!(s.current_cursor(full), None);
    s.execute_package_ddl(&package(0, width)).unwrap();
    assert_eq!(rows(&mut s, full).len(), 32 * 17);

    // Сумма самих исходников уже больше 2 МиБ. Скрытый ключ сортировки
    // не должен попасть в результат или занять его бюджет.
    s.execute_package_ddl(&package(32, 65_536)).unwrap();
    let narrow = query(&mut s, "select piece from sys.all_source order by text");
    assert_eq!(narrow.len(), 33 * 17);
    assert!(narrow
        .iter()
        .all(|r| matches!(r.as_slice(), [Number(1..=17)])));
}

#[test]
fn cancellation_and_fetch_bounds_leave_no_partial_dictionary_cursor() {
    let mut s = session();
    for i in 0..257 {
        let ddl = format!(
            "create package p{i} as
             procedure run(a in number, b in number,
             c out number, d out number);
             end;"
        );
        s.execute_package_ddl(&ddl).unwrap();
    }
    for sql in [
        "select line from user_source order by line",
        "select position from sys.all_arguments order by position",
    ] {
        let plan = s.prepare_additional(sql).unwrap();
        for target in [
            Checkpoint::Pin,
            Checkpoint::Scan,
            Checkpoint::Sort,
            Checkpoint::Merge,
            Checkpoint::Publish,
        ] {
            let scans = Cell::new(0);
            let cancel = |point| {
                if point == Checkpoint::Scan {
                    scans.set(scans.get() + 1);
                }
                // Пропускаем первую проверку при подсчёте пакетов.
                point == target && (point != Checkpoint::Scan || scans.get() > 1)
            };
            let execution = Execution::new(&cancel, &|| false);
            assert_eq!(
                s.execute_with(plan, &[], &execution).unwrap_err().code(),
                "CANCELLED",
                "{target:?}"
            );
            assert_eq!(s.current_cursor(plan), None);
        }
        let cursor = s.execute(plan, &[]).unwrap();
        for n in [0, 1025] {
            assert_eq!(s.fetch(cursor, n).unwrap_err().code(), "FETCH_LIMIT");
        }
        let mut result = s.fetch(cursor, 1).unwrap();
        assert_eq!(result.len(), 1);
        result.extend(s.fetch(cursor, 1024).unwrap());
        assert_eq!(result.len(), 1025);
        result.extend(s.fetch(cursor, 1024).unwrap());
        assert_eq!(result.len(), 1028);
        for (n, group) in result.chunks_exact(257).enumerate() {
            assert!(group.iter().all(|row| row == &[Number(n as i64 + 1)]));
        }
        assert!(s.fetch(cursor, 1).unwrap().is_empty());
        assert!(s.close_cursor(cursor));
    }
}

const SPEC: &str = "create or replace package p as
    procedure ping;
    procedure find_item(k in number, label out varchar2(32767), qty out number);
    procedure save_item(code in varchar2(9));
    end;";
const BAD_BODY: &str = "create or replace package body p as
    hidden number;
    procedure save_item(code in varchar2(9)) as begin hidden := 0; end;
    procedure ping as begin hidden := 1; end;
    procedure find_item(k in number, label out varchar2(32767), qty out number) as
    begin qty := missing; end;
    end;";

#[test]
fn descriptions_and_star_include_the_owner_and_only_public_arguments() {
    for (database, typed) in [
        (Database::new().unwrap(), false),
        (Database::new_typed().unwrap(), true),
    ] {
        let db = Instance::new(database).unwrap();
        let mut s = db.open_session().unwrap();
        s.enable_package_dictionary();
        let desc = |data_type, nullability| Descriptor {
            data_type,
            nullability: if typed { nullability } else { Unknown },
        };
        let name = desc(Varchar2(30), NotNull);
        for (prefix, schema) in [("user", "SCHEMA_NAME"), ("all", "OWNER")] {
            let p = s
                .prepare_additional(&format!("select * from sys.{prefix}_procedures"))
                .unwrap();
            let d = s.describe_result(p).unwrap();
            assert_eq!(d.columns, [schema, "OBJECT_NAME", "PROCEDURE_NAME"]);
            assert_eq!(d.descriptors, [name; 3]);
            assert!(rows(&mut s, p).is_empty());
            let a = s
                .prepare_additional(&format!("select * from {prefix}_arguments"))
                .unwrap();
            let d = s.describe_result(a).unwrap();
            assert_eq!(
                d.columns,
                [
                    schema,
                    "PACKAGE_NAME",
                    "OBJECT_NAME",
                    "ARGUMENT_NAME",
                    "POSITION",
                    "IN_OUT",
                    "DATA_TYPE",
                    "DATA_LENGTH"
                ]
            );
            assert_eq!(
                d.descriptors,
                [
                    name,
                    name,
                    name,
                    name,
                    desc(Num, NotNull),
                    desc(Varchar2(6), NotNull),
                    desc(Varchar2(8), NotNull),
                    desc(Num, Nullable),
                ]
            );
            assert!(rows(&mut s, a).is_empty());
        }
        s.execute_package_ddl(SPEC).unwrap();
        s.execute_package_ddl(&BAD_BODY.replace("missing", "k"))
            .unwrap();
        for prefix in ["user", "sys.user", "all", "sys.all"] {
            let procs = query(
                &mut s,
                &format!("select * from {prefix}_procedures order by procedure_name"),
            );
            assert_eq!(
                procs,
                ["FIND_ITEM", "PING", "SAVE_ITEM"].map(|p| [text("ALTORA"), text("P"), text(p)])
            );
            let mut args = query(&mut s, &format!("select * from {prefix}_arguments"));
            args.sort_by(|a, b| (&a[2], &a[4]).cmp(&(&b[2], &b[4])));
            let expected = [
                ("FIND_ITEM", "K", 1, "IN", "NUMBER", Null),
                ("FIND_ITEM", "LABEL", 2, "OUT", "VARCHAR2", Number(32767)),
                ("FIND_ITEM", "QTY", 3, "OUT", "NUMBER", Null),
                ("SAVE_ITEM", "CODE", 1, "IN", "VARCHAR2", Number(9)),
            ];
            assert_eq!(
                args,
                expected.map(|(p, arg, pos, mode, ty, len)| [
                    text("ALTORA"),
                    text("P"),
                    text(p),
                    text(arg),
                    Number(pos),
                    text(mode),
                    text(ty),
                    len,
                ])
            );
        }
    }
}

#[test]
fn invalid_body_keeps_the_specification_but_invalid_spec_hides_all_old_signatures() {
    let mut s = session();
    let procedures = s.prepare_additional(
        "select procedure_name from all_procedures where object_name='P' order by procedure_name"
    ).unwrap();
    let args = s.prepare_additional(
        "select argument_name, position from user_arguments where object_name='FIND_ITEM' order by position"
    ).unwrap();
    let expected_p = [[text("FIND_ITEM")], [text("PING")], [text("SAVE_ITEM")]];
    let expected_a = [
        [text("K"), Number(1)],
        [text("LABEL"), Number(2)],
        [text("QTY"), Number(3)],
    ];
    s.execute_package_ddl(SPEC).unwrap();
    assert_eq!(rows(&mut s, procedures), expected_p);
    assert_eq!(rows(&mut s, args), expected_a);
    let bad = s.execute_package_ddl_status(BAD_BODY).unwrap();
    assert_eq!(bad.status, Invalid);
    assert_eq!(bad.diagnostic.unwrap().error.code(), "UNKNOWN_NAME");
    assert_eq!(rows(&mut s, procedures), expected_p);
    assert_eq!(rows(&mut s, args), expected_a);

    let cursor = s.execute(args, &[]).unwrap();
    assert_eq!(s.fetch(cursor, 1).unwrap(), expected_a[..1]);
    let duplicate = SPEC.replace("procedure ping;", "procedure ping; procedure ping;");
    let bad = s.execute_package_ddl_status(&duplicate).unwrap();
    assert_eq!(bad.status, Invalid);
    assert_eq!(bad.diagnostic.unwrap().error.code(), "DUPLICATE_PROCEDURE");
    assert_eq!(s.fetch(cursor, 2).unwrap(), expected_a[1..]);
    assert!(s.close_cursor(cursor));
    assert!(rows(&mut s, procedures).is_empty());
    assert!(rows(&mut s, args).is_empty());
    for view in VIEWS {
        let sql = format!("select * from {view}");
        assert!(s
            .explain(&sql)
            .unwrap()
            .iter()
            .all(|n| n.estimated_rows == 0));
        assert!(query(&mut s, &sql).is_empty());
    }
    let fresh = "create or replace package p as procedure find_item(flag out number); end;";
    assert_eq!(s.execute_package_ddl_status(fresh).unwrap().status, Valid);
    assert_eq!(rows(&mut s, procedures), [[text("FIND_ITEM")]]);
    assert_eq!(rows(&mut s, args), [[text("FLAG"), Number(1)]]);
}

fn visible(s: &mut Session, owners: &[&str]) {
    for (prefix, field) in [("user", "schema_name"), ("all", "owner")] {
        for view in ["procedures", "arguments"] {
            let sql = format!("select {field} from {prefix}_{view} order by {field}");
            assert!(s
                .explain(&sql)
                .unwrap()
                .iter()
                .all(|n| n.estimated_rows == owners.len()));
            let plan = s.prepare_additional(&sql).unwrap();
            let (cursor, report) = s.analyze(plan, &[]).unwrap();
            for node in report {
                let actual = node.actual.unwrap();
                assert_eq!((actual.rows, actual.reads), (owners.len(), owners.len()));
            }
            let expected = owners.iter().map(|o| vec![text(o)]).collect::<Vec<_>>();
            assert_eq!(s.fetch(cursor, 32).unwrap(), expected);
            assert!(s.release_stmt(plan));
        }
    }
}

#[test]
fn table_rights_and_current_schema_do_not_expose_other_owners_signatures() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    db.create_principal("ada").unwrap();
    let mut owner = db.open_session().unwrap();
    let mut ada = db.open_session_as("ada").unwrap();
    owner.enable_package_dictionary();
    ada.enable_package_dictionary();
    let spec = "create package p as procedure read_n(n out number); end;";
    owner.execute_package_ddl(spec).unwrap();
    owner
        .execute_package_ddl(&spec.replace("package p", "package app.p"))
        .unwrap();
    owner.execute_ddl("create table app.t(n number)").unwrap();
    let table = owner.table("app.t").unwrap();
    ada.set_current_schema("app").unwrap();
    visible(&mut ada, &[]);
    owner.grant(&table, "ada", &[Metadata, Select]).unwrap();
    visible(&mut ada, &[]);
    assert_eq!(ada.package_info("app.p").unwrap_err().code(), "NO_PACKAGE");
    ada.set_current_schema("ada").unwrap();
    ada.execute_package_ddl(spec).unwrap();
    owner.set_current_schema("ada").unwrap();
    ada.set_current_schema("altora").unwrap();
    visible(&mut owner, &["ALTORA", "APP"]);
    visible(&mut ada, &["ADA"]);
    owner.revoke(&table, "ada", &[Metadata, Select]).unwrap();
    visible(&mut ada, &["ADA"]);
}

#[test]
fn dictionary_opt_in_preserves_existing_table_plans_and_explicit_schema_access() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut legacy = db.open_session().unwrap();
    let mut s = db.open_session().unwrap();
    let mut plans = Vec::new();
    for view in VIEWS {
        for prefix in ["", "sys."] {
            let sql = format!("select * from {prefix}{view}");
            assert_eq!(s.prepare_additional(&sql).unwrap_err().code(), "NO_TABLE");
        }
        legacy
            .execute_ddl(&format!("create table {view}(n number)"))
            .unwrap();
        legacy
            .execute_insert(&format!("insert into {view} values(7)"), &[])
            .unwrap();
        plans.push(
            s.prepare_additional(&format!("select * from {view}"))
                .unwrap(),
        );
    }
    s.enable_package_dictionary();
    for (view, plan) in VIEWS.into_iter().zip(plans) {
        let expected = [[Number(7)]];
        assert_eq!(rows(&mut s, plan), expected);
        assert_eq!(
            query(&mut legacy, &format!("select * from {view}")),
            expected
        );
        assert_eq!(
            query(&mut s, &format!("select * from altora.{view}")),
            expected
        );
        for prefix in ["", "sys."] {
            let name = format!("{prefix}{view}");
            assert!(query(&mut s, &format!("select * from {name}")).is_empty());
            assert_eq!(
                s.prepare_statement(&format!("delete from {name}"))
                    .unwrap_err()
                    .code(),
                "BUILTIN_TABLE"
            );
            assert_eq!(
                s.execute_ddl(&format!("drop table {name}"))
                    .unwrap_err()
                    .code(),
                "BUILTIN_TABLE"
            );
        }
    }
}

#[test]
fn argument_filters_and_repeated_projection_preserve_the_existing_sql_rules() {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    let sql = "select argument_name, data_length, argument_name from sys.all_arguments
               where position >= :start order by position desc";
    let plan = s.prepare_additional(sql).unwrap();
    let desc = s.describe(plan).unwrap();
    assert_eq!(desc.params, ["START"]);
    assert_eq!(
        desc.columns,
        ["ARGUMENT_NAME", "DATA_LENGTH", "ARGUMENT_NAME"]
    );
    let cursor = s.execute(plan, &[2]).unwrap();
    assert_eq!(
        s.fetch(cursor, 3).unwrap(),
        [
            [text("QTY"), Null, text("QTY")],
            [text("LABEL"), Number(32767), text("LABEL")],
        ]
    );
    for (sql, code) in [
        ("select owner from user_arguments", "UNKNOWN_NAME"),
        ("select schema_name from all_procedures", "UNKNOWN_NAME"),
        (
            "select * from user_arguments where package_name=:p",
            "TYPE_MISMATCH",
        ),
        (
            "select * from user_procedures where procedure_name like 'P%'",
            "SYNTAX",
        ),
        (
            "select * from all_arguments where object_name='PING' and position=1",
            "SYNTAX",
        ),
    ] {
        assert_eq!(s.prepare(sql).unwrap_err().code(), code);
    }
}

#[test]
fn function_result_has_position_zero_and_dictionary_cursors_keep_their_old_signature() {
    for db in [Database::new(), Database::new_typed()] {
        let db = Instance::new(db.unwrap()).unwrap();
        db.create_principal("ada").unwrap();
        let mut s = db.open_session().unwrap();
        let mut writer = db.open_session().unwrap();
        let mut ada = db.open_session_as("ada").unwrap();
        s.enable_package_dictionary();
        s.enable_package_functions();
        writer.enable_package_functions();
        ada.enable_package_functions();
        ada.enable_package_dictionary();
        ada.set_current_schema("altora").unwrap();
        let spec = "create or replace package altora.warehouse as
            function free_qty(p_id in number) return number;
            procedure read_qty(p_id in number, p_qty out number);
            end warehouse;";
        assert_eq!(
            writer.execute_package_ddl_status(spec).unwrap().status,
            Valid
        );
        for prefix in ["user", "sys.user", "all", "sys.all"] {
            for (view, count) in [("procedures", 2), ("arguments", 4)] {
                let sql = format!("select * from {prefix}_{view}");
                let nodes = s.explain(&sql).unwrap();
                assert!(!nodes.is_empty());
                assert!(nodes.iter().all(|n| n.estimated_rows == count));
                assert!(query(&mut ada, &sql).is_empty());
                assert!(ada
                    .explain(&sql)
                    .unwrap()
                    .iter()
                    .all(|n| n.estimated_rows == 0));
            }
            let procs = query(
                &mut s,
                &format!("select * from {prefix}_procedures order by procedure_name"),
            );
            assert_eq!(
                procs,
                ["FREE_QTY", "READ_QTY"].map(|name| [
                    text("ALTORA"),
                    text("WAREHOUSE"),
                    text(name)
                ])
            );
            let mut args = query(&mut s, &format!("select * from {prefix}_arguments"));
            args.sort_by(|a, b| (&a[2], &a[4]).cmp(&(&b[2], &b[4])));
            let expected = [
                ("FREE_QTY", "RETURN", 0, "OUT"),
                ("FREE_QTY", "P_ID", 1, "IN"),
                ("READ_QTY", "P_ID", 1, "IN"),
                ("READ_QTY", "P_QTY", 2, "OUT"),
            ];
            assert_eq!(
                args,
                expected.map(|(name, arg, position, mode)| [
                    text("ALTORA"),
                    text("WAREHOUSE"),
                    text(name),
                    text(arg),
                    Number(position),
                    text(mode),
                    text("NUMBER"),
                    Null,
                ])
            );
        }
        let plan = s
            .prepare_additional(
                "select argument_name, position from all_arguments
               where object_name='FREE_QTY' order by position",
            )
            .unwrap();
        let cursor = s.execute(plan, &[]).unwrap();
        assert_eq!(s.fetch(cursor, 1).unwrap(), [[text("RETURN"), Number(0)]]);
        let replace = "create or replace package altora.warehouse as
                       procedure free_qty(k in number); end warehouse;";
        assert_eq!(
            writer.execute_package_ddl_status(replace).unwrap().status,
            Valid
        );
        assert_eq!(s.fetch(cursor, 8).unwrap(), [[text("P_ID"), Number(1)]]);
        assert!(s.close_cursor(cursor));
        assert_eq!(rows(&mut s, plan), [[text("K"), Number(1)]]);
        let duplicate = spec.replace("procedure read_qty", "procedure free_qty");
        assert_eq!(
            writer
                .execute_package_ddl_status(&duplicate)
                .unwrap()
                .status,
            Invalid
        );
        assert!(rows(&mut s, plan).is_empty());
        for view in VIEWS {
            let sql = format!("select * from {view}");
            assert!(query(&mut s, &sql).is_empty());
            assert!(s
                .explain(&sql)
                .unwrap()
                .iter()
                .all(|n| n.estimated_rows == 0));
        }
        assert!(s.release_stmt(plan));
    }
}
