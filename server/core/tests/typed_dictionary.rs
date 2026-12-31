use altora_core::{
    Database, Descriptor, Instance,
    Nullability::{NotNull, Nullable, Unknown},
    Privilege::{Metadata, Select},
    ResultType::{Date, Decimal, Number, Varchar2},
    Session, StatementId,
    Value::{self, Null, Number as Int, Text},
};

const LEDGER: &str = "create table app.ledger(
    id number primary key, label varchar2(8), n number(19,0),
    amount number(5,2) not null, posted date)";

fn text(s: &str) -> Value {
    Text(s.into())
}

fn rows(s: &mut Session, plan: StatementId) -> Vec<Vec<Value>> {
    let cursor = s.execute(plan, &[]).unwrap();
    let result = s.fetch(cursor, 32).unwrap();
    assert!(s.fetch(cursor, 1).unwrap().is_empty());
    assert!(s.close_cursor(cursor));
    result
}

fn expected() -> Vec<Vec<Value>> {
    [
        ("ID", "NUMBER", Null, "N", "Y", Null, Null),
        ("LABEL", "VARCHAR2", Int(8), "Y", "N", Null, Null),
        ("N", "NUMBER", Null, "Y", "N", Int(19), Int(0)),
        ("AMOUNT", "NUMBER", Null, "N", "N", Int(5), Int(2)),
        ("POSTED", "DATE", Null, "Y", "N", Null, Null),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, ty, len, nullable, key, precision, scale))| {
        vec![
            text("APP"),
            text("LEDGER"),
            text(name),
            Int(i as i64 + 1),
            text(ty),
            len,
            text(nullable),
            text(key),
            precision,
            scale,
        ]
    })
    .collect()
}

#[test]
fn ten_fields_even_before_create_and_while_empty() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    for (prefix, first) in [("user", "SCHEMA_NAME"), ("all", "OWNER")] {
        for schema in ["", "sys."] {
            let sql = format!("select * from {schema}{prefix}_tab_columns order by column_id");
            let (plan, _) = s.prepare_v7(&sql).unwrap();
            let desc = s.describe_result(plan).unwrap();
            assert_eq!(
                desc.columns,
                [
                    first,
                    "TABLE_NAME",
                    "COLUMN_NAME",
                    "COLUMN_ID",
                    "DATA_TYPE",
                    "DATA_LENGTH",
                    "NULLABLE",
                    "PRIMARY_KEY",
                    "DATA_PRECISION",
                    "DATA_SCALE"
                ]
            );
            let fields = [
                (Varchar2(30), NotNull),
                (Varchar2(30), NotNull),
                (Varchar2(30), NotNull),
                (Number, NotNull),
                (Varchar2(8), NotNull),
                (Number, Nullable),
                (Varchar2(1), NotNull),
                (Varchar2(1), NotNull),
                (Number, Nullable),
                (Number, Nullable),
            ];
            assert_eq!(
                desc.descriptors,
                fields.map(|(data_type, nullability)| Descriptor {
                    data_type,
                    nullability
                })
            );
            assert!(rows(&mut s, plan).is_empty());
            s.execute_ddl(LEDGER).unwrap();
            assert_eq!(rows(&mut s, plan), expected());
            s.execute_ddl("drop table app.ledger").unwrap();
            assert!(rows(&mut s, plan).is_empty());
        }
    }
}

#[test]
fn projection_preserves_order_repetitions_and_declared_types() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(LEDGER).unwrap();
    let (plan, _) = s
        .prepare_v7("select posted, amount, id, n, label, amount from app.ledger where id = :k")
        .unwrap();
    let d = s.describe_result(plan).unwrap();
    assert_eq!(
        d.columns,
        ["POSTED", "AMOUNT", "ID", "N", "LABEL", "AMOUNT"]
    );
    assert_eq!(d.params, ["K"]);
    let amount = Decimal {
        precision: 5,
        scale: 2,
    };
    let n = Decimal {
        precision: 19,
        scale: 0,
    };
    let fields = [
        (Date, Nullable),
        (amount, NotNull),
        (Number, NotNull),
        (n, Nullable),
        (Varchar2(8), Nullable),
        (amount, NotNull),
    ];
    let expected = fields.map(|(data_type, nullability)| Descriptor {
        data_type,
        nullability,
    });
    assert_eq!(d.descriptors, expected);
    assert_eq!(s.describe(plan).unwrap().descriptors, d.descriptors);
    let empty = s.execute_result(plan, &[Int(1)]).unwrap();
    assert!(s.fetch_result(empty, 1).unwrap().is_empty());
    s.execute_insert(
        "insert into app.ledger values (1,null,null,cast(-12.305 as number(5,2)),null)",
        &[],
    )
    .unwrap();
    let cursor = s.execute_result(plan, &[Int(1)]).unwrap();
    assert_eq!(
        s.describe_cursor_result(cursor).unwrap().descriptors,
        expected
    );
    use altora_core::ResultValue as Cell;
    assert!(
        s.fetch_result(cursor, 1).unwrap()
            == [[
                Cell::Null,
                Cell::Decimal(-1231),
                Cell::Number(1),
                Cell::Null,
                Cell::Null,
                Cell::Decimal(-1231)
            ]]
    );
}

#[test]
fn dictionary_and_projection_check_independent_grants_and_replacement() {
    let db = Instance::new(Database::new_typed().unwrap()).unwrap();
    db.create_principal("reader").unwrap();
    let mut owner = db.open_session().unwrap();
    let mut b = db.open_session_as("reader").unwrap();
    owner.execute_ddl(LEDGER).unwrap();
    let t = owner.table("app.ledger").unwrap();
    b.set_current_schema("app").unwrap();
    let all = b
        .prepare("select * from sys.all_tab_columns order by column_id")
        .unwrap();
    let own = b
        .prepare_additional("select * from user_tab_columns")
        .unwrap();
    let select = "select * from ledger";
    assert!(rows(&mut b, all).is_empty());
    assert_eq!(b.prepare_additional(select).unwrap_err().code(), "NO_TABLE");

    owner.grant(&t, "reader", &[Metadata]).unwrap();
    assert_eq!(rows(&mut b, all), expected());
    assert!(rows(&mut b, own).is_empty());
    assert_eq!(b.prepare_additional(select).unwrap_err().code(), "NO_TABLE");
    let snapshot = b.execute(all, &[]).unwrap();
    assert_eq!(b.fetch(snapshot, 1).unwrap(), expected()[..1]);
    owner.grant(&t, "reader", &[Select]).unwrap();
    let plan = b.prepare_additional(select).unwrap();
    owner.revoke(&t, "reader", &[Metadata]).unwrap();
    assert_eq!(
        b.describe_result(plan).unwrap().descriptors,
        t.columns.iter().map(|c| c.descriptor()).collect::<Vec<_>>()
    );
    let exact = b.prepare_additional("select data_scale, column_name, data_precision from all_tab_columns where data_scale >= 0 order by data_precision").unwrap();
    assert!(rows(&mut b, exact).is_empty());
    owner.revoke(&t, "reader", &[Select]).unwrap();
    assert_eq!(b.describe_result(plan).unwrap_err().code(), "ACCESS_DENIED");
    assert_eq!(b.execute(plan, &[]).unwrap_err().code(), "ACCESS_DENIED");
    assert_eq!(b.prepare_additional(select).unwrap_err().code(), "NO_TABLE");

    owner.grant(&t, "reader", &[Select, Metadata]).unwrap();
    assert_eq!(b.describe(plan).unwrap().columns.len(), 5);
    assert_eq!(
        rows(&mut b, exact),
        [
            [Int(2), text("AMOUNT"), Int(5)],
            [Int(0), text("N"), Int(19)]
        ]
    );
    owner.execute_ddl("drop table app.ledger").unwrap();
    assert!(rows(&mut b, exact).is_empty());
    owner
        .execute_ddl("create table app.ledger(amount number(38,38))")
        .unwrap();
    assert_eq!(b.describe_result(plan).unwrap_err().code(), "STALE_TABLE");
    assert_eq!(
        b.execute_result(plan, &[]).unwrap_err().code(),
        "STALE_TABLE"
    );
    assert_eq!(b.fetch(snapshot, 8).unwrap(), expected()[1..]);
    assert!(rows(&mut b, all).is_empty());
    assert_eq!(b.prepare_additional(select).unwrap_err().code(), "NO_TABLE");

    let new = owner.table("app.ledger").unwrap();
    owner.grant(&new, "reader", &[Metadata, Select]).unwrap();
    assert_eq!(rows(&mut b, exact), [[Int(38), text("AMOUNT"), Int(38)]]);
    let fresh = b
        .prepare_additional("select amount from app.ledger")
        .unwrap();
    assert_eq!(
        b.describe_result(fresh).unwrap().descriptors,
        [new.columns[0].descriptor()]
    );
}

#[test]
fn ordinary_tables_report_nullability_only_in_typed_database() {
    for (db, typed) in [
        (Database::new().unwrap(), false),
        (Database::new_typed().unwrap(), true),
    ] {
        let mut s = Instance::new(db).unwrap().open_session().unwrap();
        s.execute_ddl("create table t(id number primary key, note varchar2(7))")
            .unwrap();
        let plan = s.prepare("select * from t").unwrap();
        let d = s.describe_result(plan).unwrap();
        assert_eq!(
            d.descriptors[0].nullability,
            if typed { NotNull } else { Unknown }
        );
        assert_eq!(
            d.descriptors[1].nullability,
            if typed { Nullable } else { Unknown }
        );
        assert!(rows(&mut s, plan).is_empty());
        s.execute_ddl("create table other(id number)").unwrap();
        let join = s
            .prepare("select other.id,t.id from t join other on t.id=other.id")
            .unwrap();
        let d = s.describe_result(join).unwrap();
        assert_eq!(
            d.descriptors[0].nullability,
            if typed { Nullable } else { Unknown }
        );
        assert_eq!(
            d.descriptors[1].nullability,
            if typed { NotNull } else { Unknown }
        );
        if !typed {
            for field in ["data_precision", "data_scale"] {
                let sql = format!("select {field} from sys.all_tab_columns");
                assert_eq!(s.prepare(&sql).unwrap_err().code(), "UNKNOWN_NAME");
            }
        }
    }
}
