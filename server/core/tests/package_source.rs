//! Источник и ошибки пакетов через обычные подготовленные SELECT.
use altora_core::{
    ColumnType::{Number as Num, Varchar2},
    Database, Instance, PackageStatus,
    Privilege::{Metadata, Select},
    Session, StatementId,
    Value::{self, Number, Text},
};

const VIEWS: [&str; 4] = ["user_source", "all_source", "user_errors", "all_errors"];
const SPEC: &str = "CREATE PACKAGE p AS\r\n  PROCEDURE read_n(v OUT NUMBER);\r\nEND p;";
const BAD_BODY: &str = concat!(
    "CREATE OR REPLACE PACKAGE BODY p AS\r\n",
    "  PROCEDURE read_n(v OUT NUMBER) AS\r\n",
    "  BEGIN\r\n",
    "    /* проверка */\r\n",
    "\r\n",
    "    v := 1;\r\n",
    "    IF v = 1 THEN\r\n",
    "\r\n",
    "        v := missing;\r\n",
    "    END IF;\r\n",
    "  END read_n;\r\n",
    "END p;"
);

fn session() -> Session {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.enable_package_dictionary();
    s
}

fn text(value: &str) -> Value {
    Text(value.into())
}

fn fetch(s: &mut Session, plan: StatementId) -> Vec<Vec<Value>> {
    let cursor = s.execute(plan, &[]).unwrap();
    let rows = s.fetch(cursor, 1024).unwrap();
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
    assert!(s.close_cursor(cursor));
    rows
}

fn query(s: &mut Session, sql: &str) -> Vec<Vec<Value>> {
    let plan = s.prepare_additional(sql).unwrap();
    let rows = fetch(s, plan);
    assert!(s.release_stmt(plan));
    rows
}

#[test]
fn star_and_describe_match_before_and_after_publication() {
    let mut s = session();
    for (prefix, owner) in [("user", "SCHEMA_NAME"), ("all", "OWNER")] {
        for (suffix, coord, width) in [("source", "PIECE", 4000), ("errors", "POSITION", 64)] {
            let sql = format!("select * from sys.{prefix}_{suffix}");
            let id = s.prepare_additional(&sql).unwrap();
            let desc = s.describe(id).unwrap();
            assert_eq!(desc.columns, [owner, "NAME", "TYPE", "LINE", coord, "TEXT"]);
            assert_eq!(
                desc.column_types,
                [
                    Varchar2(30),
                    Varchar2(30),
                    Varchar2(12),
                    Num,
                    Num,
                    Varchar2(width)
                ]
            );
            assert!(fetch(&mut s, id).is_empty());
        }
    }
    s.execute_package_ddl(SPEC).unwrap();
    s.execute_package_ddl(BAD_BODY).unwrap();
    let mut expected = Vec::new();
    for (part, ddl) in [("PACKAGE", SPEC), ("PACKAGE BODY", BAD_BODY)] {
        for (line, content) in ddl.split_inclusive('\n').enumerate() {
            expected.push(vec![
                text("ALTORA"),
                text("P"),
                text(part),
                Number(line as i64 + 1),
                Number(1),
                text(content),
            ]);
        }
    }
    expected.sort();
    for prefix in ["user", "all", "sys.user", "sys.all"] {
        let mut rows = query(&mut s, &format!("select * from {prefix}_source"));
        rows.sort();
        assert!(rows == expected);
        assert_eq!(
            query(&mut s, &format!("select * from {prefix}_errors")),
            [[
                text("ALTORA"),
                text("P"),
                text("PACKAGE BODY"),
                Number(9),
                Number(14),
                text("UNKNOWN_NAME")
            ]]
        );
    }
}

#[test]
fn source_at_byte_limit_preserves_empty_lines_separators_and_utf8() {
    let mut s = session();
    // Первый разрез проходит перед двухбайтовой буквой, второй — внутри CRLF.
    let prefix = format!(
        "CREATE PACKAGE p AS\r\n\r\n/*{}ё*/\r/*{}*/\r\n/*",
        "x".repeat(3997),
        "y".repeat(3995)
    );
    let suffix = "*/\n  PROCEDURE read_n(v OUT NUMBER);\nEND p;\n";
    let ddl = format!(
        "{prefix}{}{suffix}",
        "z".repeat(65_536 - prefix.len() - suffix.len())
    );
    assert_eq!(ddl.len(), 65_536);
    let info = s.execute_package_ddl(&ddl).unwrap();
    assert_eq!(info.specification.status, PackageStatus::Valid);
    for view in ["user_source", "sys.all_source"] {
        let mut rows = query(
            &mut s,
            &format!(
                "select line, piece, text from {view} where type = 'PACKAGE' order by piece desc"
            ),
        );
        assert!(rows.windows(2).all(|w| w[0][1] >= w[1][1]));
        // SELECT разрешает только один ключ. Для сборки упорядочиваем пару координат.
        rows.sort_by(|a, b| a[..2].cmp(&b[..2]));
        let mut bytes = Vec::new();
        let mut coordinates = Vec::new();
        for row in &rows {
            let [Number(line), Number(piece), Text(content)] = row.as_slice() else {
                panic!()
            };
            assert!((1..=4000).contains(&content.len()));
            coordinates.push((*line, *piece, content.len()));
            bytes.extend_from_slice(content.as_bytes());
        }
        assert!(bytes == ddl.as_bytes());
        assert_eq!(
            &coordinates[..6],
            &[
                (1, 1, 21),
                (2, 1, 2),
                (3, 1, 3999),
                (3, 2, 5),
                (4, 1, 4000),
                (4, 2, 1)
            ]
        );
        let long = &coordinates[6..coordinates.len() - 2];
        assert_eq!(long.len(), 15);
        for (i, &(line, piece, _)) in long.iter().enumerate() {
            assert_eq!((line, piece), (5, i as i64 + 1));
        }
        assert_eq!(
            &coordinates[coordinates.len() - 2..],
            &[(6, 1, 34), (7, 1, 7)]
        );
    }
}

#[test]
fn diagnostic_position_counts_characters_across_pieces() {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    let prefix = format!("/*{}ё*/ ", "x".repeat(3997));
    let body = BAD_BODY.replace("        v := missing;", &format!("{prefix}missing := 1;"));
    s.execute_package_ddl(&body).unwrap();
    assert_eq!(
        query(&mut s, "select line, text from all_source where piece = 2"),
        [[Number(9), text("ё*/ missing := 1;\r\n")]]
    );
    assert_eq!(
        query(
            &mut s,
            "select line, position, text from user_errors where type='PACKAGE BODY'"
        ),
        [[
            Number(9),
            Number(prefix.chars().count() as i64 + 1),
            text("UNKNOWN_NAME")
        ]]
    );
}

#[test]
fn filters_repeated_projection_and_hidden_text_sort_keys() {
    let mut s = session();
    s.execute_package_ddl(SPEC).unwrap();
    s.execute_package_ddl(BAD_BODY).unwrap();
    for (order, lines) in [("asc", [2, 1, 3]), ("desc", [3, 1, 2])] {
        let sql =
            format!("select line from sys.user_source where type='PACKAGE' order by text {order}");
        assert_eq!(query(&mut s, &sql), lines.map(|n| [Number(n)]));
    }
    assert_eq!(
        query(
            &mut s,
            "select text, line, text from all_source where text='END p;' order by line"
        ),
        [
            [text("END p;"), Number(3), text("END p;")],
            [text("END p;"), Number(12), text("END p;")]
        ]
    );
    assert_eq!(
        query(
            &mut s,
            "select position from all_errors where text='UNKNOWN_NAME'"
        ),
        [[Number(14)]]
    );
    assert!(query(&mut s, "select line from all_source where name='Q'").is_empty());
    let plan = s
        .prepare("select line from user_source where line >= :start order by line")
        .unwrap();
    let cursor = s.execute(plan, &[11]).unwrap();
    assert_eq!(s.fetch(cursor, 2).unwrap(), [[Number(11)], [Number(12)]]);
    assert!(s.fetch(cursor, 1).unwrap().is_empty());

    let duplicate = SPEC
        .replace("PACKAGE p", "PACKAGE q")
        .replace("END p;", "  PROCEDURE read_n;\r\nEND q;");
    s.execute_package_ddl(&duplicate).unwrap();
    assert_eq!(
        query(&mut s, "select name from all_errors order by text"),
        [[text("Q")], [text("P")]]
    );
}

#[test]
fn prepared_plans_see_only_current_diagnostics_and_open_cursor_keeps_old_body() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut writer = db.open_session().unwrap();
    let mut reader = db.open_session().unwrap();
    reader.enable_package_dictionary();
    let errors = reader
        .prepare_additional("select type, line, position, text from all_errors where name='P'")
        .unwrap();
    let source = reader
        .prepare_additional("select text from user_source where type='PACKAGE BODY' order by line")
        .unwrap();
    let duplicate = SPEC.replace("END p;", "  PROCEDURE read_n;\r\nEND p;");
    writer.execute_package_ddl(&duplicate).unwrap();
    assert_eq!(
        fetch(&mut reader, errors),
        [[
            text("PACKAGE"),
            Number(3),
            Number(13),
            text("DUPLICATE_PROCEDURE")
        ]]
    );
    assert!(fetch(&mut reader, source).is_empty());
    writer
        .execute_package_ddl(&SPEC.replace("CREATE", "CREATE OR REPLACE"))
        .unwrap();
    assert!(fetch(&mut reader, errors).is_empty());
    writer.execute_package_ddl(BAD_BODY).unwrap();
    let expected = [[
        text("PACKAGE BODY"),
        Number(9),
        Number(14),
        text("UNKNOWN_NAME"),
    ]];
    assert_eq!(fetch(&mut reader, errors), expected);
    let compile = "ALTER PACKAGE p COMPILE BODY";
    writer.execute_package_ddl(compile).unwrap();
    assert_eq!(fetch(&mut reader, errors), expected);
    let cursor = reader.execute(source, &[]).unwrap();
    let mut old = reader.fetch(cursor, 1).unwrap();
    let fixed = BAD_BODY.replace("missing", "2");
    writer.execute_package_ddl(&fixed).unwrap();
    assert!(fetch(&mut reader, errors).is_empty());
    old.extend(reader.fetch(cursor, 1024).unwrap());
    let lines = |sql: &str| {
        sql.split_inclusive('\n')
            .map(|line| vec![text(line)])
            .collect::<Vec<_>>()
    };
    assert!(old == lines(BAD_BODY));
    assert!(fetch(&mut reader, source) == lines(&fixed));

    let changed = writer
        .execute_package_ddl("ALTER PACKAGE p COMPILE SPECIFICATION")
        .unwrap();
    let body = changed.body.as_ref().unwrap();
    assert_eq!(body.status, PackageStatus::Invalid);
    assert!(body.diagnostic.is_none());
    assert!(fetch(&mut reader, errors).is_empty());
    let repaired = writer.execute_package_ddl(compile).unwrap();
    assert_eq!(repaired.body.as_ref().unwrap().status, PackageStatus::Valid);
    assert!(fetch(&mut reader, errors).is_empty());
    assert!(fetch(&mut reader, source) == lines(&fixed));
}

#[test]
fn owner_scope_also_applies_to_estimates_and_scan_counters() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    db.create_principal("ben").unwrap();
    let mut owner = db.open_session().unwrap();
    let mut ben = db.open_session_as("ben").unwrap();
    owner.enable_package_dictionary();
    ben.enable_package_dictionary();
    owner.execute_package_ddl(SPEC).unwrap();
    owner.execute_package_ddl(BAD_BODY).unwrap();
    owner
        .execute_package_ddl(&SPEC.replace("PACKAGE p", "PACKAGE app.p"))
        .unwrap();
    owner.execute_ddl("create table app.t(n number)").unwrap();
    let t = owner.table("app.t").unwrap();
    owner.grant(&t, "ben", &[Metadata, Select]).unwrap();
    ben.set_current_schema("app").unwrap();
    for view in VIEWS {
        let sql = format!("select * from {view}");
        let plan = ben.prepare(&sql).unwrap();
        assert!(ben
            .explain(&sql)
            .unwrap()
            .iter()
            .all(|n| n.estimated_rows == 0));
        let (cursor, nodes) = ben.analyze(plan, &[]).unwrap();
        assert!(nodes
            .iter()
            .all(|n| n.actual.unwrap().reads == 0 && n.actual.unwrap().rows == 0));
        assert!(ben.fetch(cursor, 1).unwrap().is_empty());
    }
    ben.set_current_schema("ben").unwrap();
    ben.execute_package_ddl(&SPEC.replace("END p;", "  PROCEDURE read_n;\r\nEND p;"))
        .unwrap();
    ben.set_current_schema("altora").unwrap();
    owner.set_current_schema("ben").unwrap();
    for (prefix, schema) in [("user", "schema_name"), ("all", "owner")] {
        let sql =
            format!("select {schema}, type from {prefix}_source where line=1 order by {schema}");
        let mut own = query(&mut owner, &sql);
        own.sort();
        assert_eq!(
            own,
            [
                [text("ALTORA"), text("PACKAGE")],
                [text("ALTORA"), text("PACKAGE BODY")],
                [text("APP"), text("PACKAGE")]
            ]
        );
        assert_eq!(query(&mut ben, &sql), [[text("BEN"), text("PACKAGE")]]);
        let sql = format!("select {schema}, text from {prefix}_errors");
        assert_eq!(
            query(&mut owner, &sql),
            [[text("ALTORA"), text("UNKNOWN_NAME")]]
        );
        assert_eq!(
            query(&mut ben, &sql),
            [[text("BEN"), text("DUPLICATE_PROCEDURE")]]
        );
    }
}

#[test]
fn opt_in_shadows_short_table_names_only_in_new_plans_and_protects_views() {
    let db = Instance::new(Database::new().unwrap()).unwrap();
    let mut legacy = db.open_session().unwrap();
    let mut s = db.open_session().unwrap();
    let mut plans = Vec::new();
    for view in VIEWS {
        for name in [view.to_owned(), format!("sys.{view}")] {
            assert_eq!(
                legacy
                    .prepare(&format!("select * from {name}"))
                    .unwrap_err()
                    .code(),
                "NO_TABLE"
            );
        }
        legacy
            .execute_ddl(&format!("create table {view}(n number)"))
            .unwrap();
        legacy
            .execute_insert(&format!("insert into {view} values (7)"), &[])
            .unwrap();
        plans.push(
            s.prepare_additional(&format!("select * from {view}"))
                .unwrap(),
        );
    }
    s.enable_package_dictionary();
    for (view, plan) in VIEWS.into_iter().zip(plans) {
        let expected = [[Number(7)]];
        assert_eq!(fetch(&mut s, plan), expected);
        assert_eq!(
            query(&mut legacy, &format!("select * from {view}")),
            expected
        );
        assert_eq!(
            query(&mut s, &format!("select * from altora.{view}")),
            expected
        );
        for name in [view.to_owned(), format!("sys.{view}")] {
            assert!(query(&mut s, &format!("select * from {name}")).is_empty());
            assert_eq!(
                s.execute_ddl(&format!("drop table {name}"))
                    .unwrap_err()
                    .code(),
                "BUILTIN_TABLE"
            );
            assert_eq!(
                s.prepare_statement(&format!("delete from {name} where n=7"))
                    .unwrap_err()
                    .code(),
                "BUILTIN_TABLE"
            );
        }
    }
}
