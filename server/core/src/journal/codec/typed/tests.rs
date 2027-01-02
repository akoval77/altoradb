use super::*;
use crate::{ColumnType::*, DecimalType, ResultValue as V};

const ID: [u8; 16] = [11; 16];

fn columns(p: i16, s: i16) -> Vec<TableColumn> {
    [
        ("ID", Number, false, true),
        (
            "AMOUNT",
            Decimal(DecimalType::new(p, s).unwrap()),
            true,
            false,
        ),
        ("D", Date, true, false),
        ("NOTE", Varchar2(8), true, false),
    ]
    .into_iter()
    .map(|(name, column_type, nullable, primary_key)| TableColumn {
        name: name.into(),
        column_type,
        nullable,
        primary_key,
    })
    .collect()
}

fn ddl(p: i16, s: i16) -> Group {
    Group {
        tx: 1,
        last_tx: 1,
        changes: vec![
            Change::Create {
                object_id: 1,
                schema: "APP".into(),
                table: "T".into(),
                columns: columns(p, s),
            },
            Change::BindSchema {
                object_id: 1,
                schema_id: 2,
            },
        ],
    }
}

fn values(n: i128) -> Vec<V> {
    vec![
        V::Number(5),
        V::Decimal(n),
        V::Date(crate::Date::new(2000, 2, 29, 23, 59, 59).unwrap()),
        V::Text("Тест".into()),
    ]
}

fn dml(n: i128) -> Group {
    Group {
        tx: 2,
        last_tx: 2,
        changes: vec![
            Change::TableState {
                object_id: 1,
                next_row: 2,
            },
            Change::Put {
                object_id: 1,
                row_no: 0,
                change: 1,
                values: values(n),
            },
            Change::Put {
                object_id: 1,
                row_no: 1,
                change: 2,
                values: vec![V::Number(6), V::Null, V::Null, V::Null],
            },
        ],
    }
}

fn snapshot() -> Snapshot {
    Snapshot {
        rights: Rights {
            principals: vec![(1, "ALTORA".into())],
            schemas: vec![(1, "ALTORA".into(), 1), (2, "APP".into(), 1)],
            bindings: vec![(1, 2)],
            grants: vec![],
        },
        tables: vec![Table {
            object_id: 1,
            rows: vec![
                Row {
                    number: 0,
                    author: 2,
                    change: 1,
                    commit: 2,
                    values: values(-1231),
                },
                Row {
                    number: 1,
                    author: 2,
                    change: 2,
                    commit: 2,
                    values: vec![V::Number(6), V::Null, V::Null, V::Null],
                },
            ],
        }],
        packages: vec![],
    }
}

fn reseal(bytes: &mut [u8]) {
    let n = bytes.len() - 4;
    let crc = crc32fast::hash(&bytes[..n]);
    bytes[n..].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn only_the_new_header_pair_is_valid_and_old_readers_stay_closed() {
    let (db, wal) = headers(ID);
    assert!(Journal::open(&db, &wal).is_ok());
    assert_eq!(
        super::super::check_header(&wal, ID, crate::storage::DatabaseFormat::Standard),
        Err(Error("UNSUPPORTED_JOURNAL_FORMAT"))
    );
    for (d, w) in [(2, 4), (3, 3), (3, 2), (3, 1), (4, 4), (3, 5), (4, 5)] {
        let (mut db, mut wal) = (db, wal);
        db[8] = d;
        wal[8] = w;
        reseal(&mut db);
        reseal(&mut wal);
        assert!(Journal::open(&db, &wal).is_err());
    }
    assert!(Journal::open(&db, &wal[..31]).is_err());
    assert!(Journal::open(&[db.as_slice(), &[0]].concat(), &wal).is_err());
    assert!(Journal::open(&db, &headers([1; 16]).1).is_err());
}

fn journal() -> Journal {
    let (db, wal) = headers(ID);
    Journal::open(&db, &wal).unwrap()
}

#[test]
fn every_scale_extremes_nulls_and_leap_day_round_trip() {
    for p in 1..=38 {
        let max = 10i128.pow(p as u32) - 1;
        for s in 0..=p {
            let (mut writer, mut reader) = (journal(), journal());
            for group in [ddl(p, s), dml(-max), dml(max)] {
                let bytes = writer.encode_group(&group).unwrap();
                let decoded = reader.decode_group(&bytes).unwrap();
                assert_eq!(decoded, group);
                assert_eq!(reader.position(), writer.position());
            }
        }
    }
}

fn offset(bytes: &[u8], needle: &[u8]) -> usize {
    bytes
        .windows(needle.len())
        .position(|slice| slice == needle)
        .unwrap()
}

fn repair_group(bytes: &mut [u8]) {
    let mut i = 0;
    while i < bytes.len() {
        let len = u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        if bytes[i + 24] == 6 {
            let crc = crc32fast::hash(&bytes[..i]);
            bytes[i + 72..i + 76].copy_from_slice(&crc.to_le_bytes());
        }
        let crc = super::super::record_crc(&bytes[i..i + len]);
        bytes[i + 28..i + 32].copy_from_slice(&crc.to_le_bytes());
        i += len;
    }
}

#[test]
fn invalid_values_with_recomputed_record_group_commit_and_checkpoint_crc() {
    let mut writer = journal();
    let mut reader = journal();
    reader
        .decode_group(&writer.encode_group(&ddl(5, 2)).unwrap())
        .unwrap();
    let pos = reader.position();
    let group = writer.encode_group(&dml(-1231)).unwrap();
    let cp = writer.encode_checkpoint(&snapshot()).unwrap();
    for (index, bad) in [
        (0, 100_000i128.to_le_bytes().to_vec()),
        (0, (-100_000i128).to_le_bytes().to_vec()),
        (0, i128::MIN.to_le_bytes().to_vec()),
        (17, 1900u16.to_le_bytes().to_vec()),
        (21, vec![24]),
        (22, vec![60]),
        (23, vec![60]),
        (16, vec![3]),
    ] {
        let mutate = |b: &mut [u8]| {
            let i = offset(b, &(-1231i128).to_le_bytes()) + index;
            b[i..i + bad.len()].copy_from_slice(&bad);
        };
        let mut bytes = group.clone();
        mutate(&mut bytes);
        repair_group(&mut bytes);
        assert_eq!(reader.decode_group(&bytes), Err(INVALID));
        assert_eq!(reader.position(), pos);
        let mut bytes = cp.clone();
        mutate(&mut bytes);
        reseal(&mut bytes);
        assert_eq!(writer.decode_checkpoint(&bytes), Err(CHECKPOINT));
    }
    assert_eq!(reader.decode_group(&group).unwrap(), dml(-1231));
    assert_eq!(reader.decode_checkpoint(&cp).unwrap(), snapshot());
}

#[test]
fn both_checkpoint_versions_and_prefix_are_mandatory() {
    let mut wal = journal();
    wal.encode_group(&ddl(5, 2)).unwrap();
    wal.encode_group(&dml(-1231)).unwrap();
    let cp = wal.encode_checkpoint(&snapshot()).unwrap();
    for i in [8, 10, 12, 28, 36, 44, 52, 60, 64, 72] {
        let mut bad = cp.clone();
        bad[i] ^= 7;
        reseal(&mut bad);
        assert_eq!(wal.decode_checkpoint(&bad), Err(CHECKPOINT));
    }
    let mut bad = cp.clone();
    bad[8] = 3;
    bad[10] = 3;
    reseal(&mut bad);
    assert_eq!(wal.decode_checkpoint(&bad), Err(CHECKPOINT));
    for i in 0..cp.len() {
        assert!(wal.decode_checkpoint(&cp[..i]).is_err());
    }
    assert!(wal.decode_checkpoint(&[cp, vec![0u8]].concat()).is_err());
}

#[test]
fn definitions_are_checked_in_wal_and_matched_to_checkpoint() {
    let mut wal = journal();
    let ddl_bytes = wal.encode_group(&ddl(5, 2)).unwrap();
    wal.encode_group(&dml(-1231)).unwrap();
    let cp = wal.encode_checkpoint(&snapshot()).unwrap();
    for (pattern, i, bad) in [
        (b"AMOUNT".as_slice(), 0, 5),
        (b"AMOUNT".as_slice(), 1, 2),
        (b"AMOUNT".as_slice(), 2, 0),
        (b"AMOUNT".as_slice(), 2, 39),
        (b"AMOUNT".as_slice(), 3, 6),
        (b"\x01D".as_slice(), 2, 1),
        (b"\x01D".as_slice(), 3, 1),
    ] {
        let mutate = |bytes: &mut [u8]| {
            let n = offset(bytes, pattern) + pattern.len() + i;
            bytes[n] = bad;
        };
        let mut bytes = ddl_bytes.clone();
        mutate(&mut bytes);
        repair_group(&mut bytes);
        let mut reader = journal();
        assert_eq!(reader.decode_group(&bytes), Err(INVALID));
        assert_eq!(reader.position(), Position::START);
        let mut bad = cp.clone();
        mutate(&mut bad);
        reseal(&mut bad);
        assert_eq!(wal.decode_checkpoint(&bad), Err(CHECKPOINT));
    }
    let mut bad = cp;
    let scale = offset(&bad, b"AMOUNT") + 9;
    bad[scale] = 1; // Допустимый масштаб, но расходится с CREATE из WAL.
    reseal(&mut bad);
    assert_eq!(wal.decode_checkpoint(&bad), Err(CHECKPOINT));
}

#[test]
fn invalid_late_changes_fail_before_advancing_the_writer() {
    let mut wal = journal();
    wal.encode_group(&ddl(5, 2)).unwrap();
    let pos = wal.position();
    for (i, bad) in [
        (0, V::Null),
        (1, V::Decimal(100_000)),
        (1, V::Number(23)),
        (2, V::Text("DATE".into())),
        (3, V::Text("123456789".into())),
    ] {
        let mut group = dml(-1231);
        let Change::Put { values, .. } = &mut group.changes[2] else {
            unreachable!()
        };
        values[i] = bad;
        assert_eq!(wal.encode_group(&group), Err(INVALID));
        assert_eq!(wal.position(), pos);
    }
    wal.encode_group(&dml(-1231)).unwrap();
    let mut bad = snapshot();
    bad.tables[0].rows[1].values[1] = V::Decimal(i128::MAX);
    assert_eq!(wal.encode_checkpoint(&bad), Err(CHECKPOINT));
}

#[test]
fn incomplete_and_corrupt_groups_never_publish_a_definition() {
    let mut writer = journal();
    let ddl_bytes = writer.encode_group(&ddl(5, 2)).unwrap();
    let dml_bytes = writer.encode_group(&dml(-1231)).unwrap();
    let mut reader = journal();
    for n in 0..ddl_bytes.len() {
        assert!(reader.decode_group(&ddl_bytes[..n]).is_err());
        assert_eq!(reader.position(), Position::START);
    }
    let mut bad = ddl_bytes.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert_eq!(reader.decode_group(&bad), Err(INVALID));
    assert_eq!(reader.position(), Position::START);
    let input = [ddl_bytes, dml_bytes].concat();
    assert_eq!(reader.decode_group(&input).unwrap(), ddl(5, 2));
    let offset = reader.position().lsn as usize - HEADER_LEN;
    assert_eq!(reader.decode_group(&input[offset..]).unwrap(), dml(-1231));
    let cp = reader.encode_checkpoint(&snapshot()).unwrap();
    let drop = Group {
        tx: 3,
        last_tx: 3,
        changes: vec![Change::Drop { object_id: 1 }],
    };
    reader
        .decode_group(&writer.encode_group(&drop).unwrap())
        .unwrap();
    assert_eq!(reader.decode_checkpoint(&cp), Err(CHECKPOINT));
    assert_eq!(reader.encode_group(&dml(-1231)), Err(INVALID));
}

#[test]
fn metadata_and_a_compiled_package_share_the_typed_format() {
    let db = crate::Instance::new(crate::Database::new_typed().unwrap()).unwrap();
    db.create_principal("reader").unwrap();
    let mut session = db.open_session().unwrap();
    session.execute_ddl("create table app.t(id number primary key, amount number(5,2), d date, note varchar2(8))").unwrap();
    let table = session.table("app.t").unwrap();
    session
        .grant(&table, "reader", &[crate::Privilege::Select])
        .unwrap();
    session
        .execute_package_ddl("create package p as procedure q(v out number); end;")
        .unwrap();
    let catalog = session
        .tables()
        .snapshot(super::super::WalVersion::V3)
        .unwrap();
    let rights = catalog.rights.unwrap();
    let (object_id, principal_id, mask) = rights.grants[0];
    let package = PackageImage::from_bytes(catalog.packages[0].bytes()).unwrap();
    let (mut writer, mut reader) = (journal(), journal());
    for group in [
        Group {
            tx: 1,
            last_tx: 1,
            changes: vec![
                Change::Principal {
                    id: 2,
                    name: "READER".into(),
                },
                Change::Schema {
                    id: 3,
                    name: "READER".into(),
                    owner_id: 2,
                },
            ],
        },
        Group {
            tx: 2,
            last_tx: 2,
            ..ddl(5, 2)
        },
        Group {
            tx: 3,
            last_tx: 3,
            changes: vec![Change::SetPrivileges {
                object_id,
                principal_id,
                mask,
            }],
        },
        Group {
            tx: 4,
            last_tx: 4,
            changes: vec![Change::Package(package)],
        },
    ] {
        let bytes = writer.encode_group(&group).unwrap();
        assert_eq!(reader.decode_group(&bytes).unwrap(), group);
    }
    let snapshot = Snapshot {
        rights,
        tables: vec![Table {
            object_id,
            rows: vec![],
        }],
        packages: catalog.packages,
    };
    let bytes = writer.encode_checkpoint(&snapshot).unwrap();
    assert_eq!(reader.decode_checkpoint(&bytes).unwrap(), snapshot);
}
