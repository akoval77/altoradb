use super::*;
use Change::*;

const START: Position = Position::START;
const AFTER_CREATE: Position = Position {
    lsn: 164,
    seq: 1,
    last_tx: 1,
    schema_version: 1,
};
const AFTER_PUT: Position = Position {
    lsn: 354,
    seq: 2,
    last_tx: 2,
    schema_version: 1,
};

// Независимые эталоны ALT-45 (struct.pack little-endian и zlib.crc32).
const DDL: &str = concat!(
    "38000000c7ffffff20000000000000000100000000000000010000003d0969f1",
    "010000000000000006414c544f5241015401014e01020000",
    "4c000000b3ffffff5800000000000000010000000000000006000000680a7a02",
    "010000000000000020000000000000000100000000000000010000000000000001000000000000007e9d45c7"
);
const DML: &str = concat!(
    "30000000cfffffffa40000000000000002000000000000000300000000824351",
    "01000000000000000100000000000000",
    "42000000bdffffffd40000000000000002000000000000000400000002613edc",
    "01000000000000000000000000000000010000000000000001012a00000000000000",
    "4c000000b3ffffff16010000000000000200000000000000060000005ac808e7",
    "0200000000000000a4000000000000000200000000000000020000000000000001000000000000004f787335"
);

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn create() -> Group {
    Group {
        tx: 1,
        last_tx: 1,
        changes: vec![Create {
            object_id: 1,
            schema: "ALTORA".into(),
            table: "T".into(),
            columns: vec![TableColumn {
                name: "N".into(),
                column_type: ColumnType::Number,
                nullable: false,
                primary_key: true,
            }],
        }],
    }
}

fn put(values: Vec<Value>) -> Group {
    Group {
        tx: 2,
        last_tx: 2,
        changes: vec![
            TableState {
                object_id: 1,
                next_row: 1,
            },
            Put {
                object_id: 1,
                row_no: 0,
                change: 1,
                values,
            },
        ],
    }
}

fn round_trip(start: Position, group: Group) -> (Position, Vec<u8>) {
    let mut bytes = vec![];
    let end = encode_group(start, &group, &mut bytes).unwrap();
    assert_eq!(end.lsn - start.lsn, bytes.len() as u64);
    assert_eq!(decode_group(start, &bytes), Ok((group, end)));
    (end, bytes)
}

#[test]
fn header_binds_version_size_checksum_and_database() {
    let id = std::array::from_fn(|i| i as u8);
    let mut header = encode_header(id);
    assert_eq!(
        header.as_slice(),
        hex("416c746f7261574c01002000000102030405060708090a0b0c0d0e0f1a587a4e")
    );
    assert_eq!(check_header(&header, id), Ok(()));
    assert_eq!(
        check_header(&header, [0; 16]),
        Err(Error("JOURNAL_DATABASE_MISMATCH"))
    );
    for len in 0..32 {
        assert!(check_header(&header[..len], id).is_err());
    }
    for byte in 0..32 {
        let mut bad = header;
        bad[byte] ^= 1;
        assert_eq!(check_header(&bad, id), Err(Error("INVALID_JOURNAL_HEADER")));
    }
    header[8] = 2;
    let crc = crc32fast::hash(&header[..28]);
    header[28..].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        check_header(&header, id),
        Err(Error("UNSUPPORTED_JOURNAL_FORMAT"))
    );
}

#[test]
fn create_then_insert_match_both_reference_groups_byte_for_byte() {
    let (first, mut bytes) = round_trip(START, create());
    assert_eq!(first, AFTER_CREATE);
    assert_eq!(bytes, hex(DDL));
    let second = put(vec![Value::Number(42)]);
    assert_eq!(encode_group(first, &second, &mut bytes), Ok(AFTER_PUT));
    assert_eq!(bytes[first.lsn as usize - 32..], hex(DML));
    assert_eq!(decode_group(START, &bytes), Ok((create(), first)));
    assert_eq!(decode_group(first, &bytes[132..]), Ok((second, AFTER_PUT)));
}

#[test]
fn every_truncation_is_incomplete_and_every_single_bit_error_is_detected() {
    for (start, mut bytes) in [(START, hex(DDL)), (AFTER_CREATE, hex(DML))] {
        for i in 0..bytes.len() {
            assert_eq!(decode_group(start, &bytes[..i]), Err(TRUNCATED));
            for bit in 0..8 {
                bytes[i] ^= 1 << bit;
                assert_eq!(
                    decode_group(start, &bytes),
                    Err(INVALID),
                    "byte {i} bit {bit}"
                );
                bytes[i] ^= 1 << bit;
            }
        }
    }
    let mut both = [hex(DDL), hex(DML)].concat();
    both[50] ^= 1;
    assert_eq!(decode_group(START, &both), Err(INVALID));
}

fn repair_record(bytes: &mut [u8]) {
    let crc = record_crc(bytes);
    bytes[28..32].copy_from_slice(&crc.to_le_bytes());
}

fn repair_group(bytes: &mut [u8], last: usize) {
    let (data, commit) = bytes.split_at_mut(bytes.len() - 76);
    repair_record(&mut data[last..]);
    commit[72..].copy_from_slice(&crc32fast::hash(data).to_le_bytes());
    repair_record(commit);
}

#[test]
fn rejects_forged_headers_and_commit_fields_even_with_correct_record_crc() {
    for (i, value) in [
        (8, 213),
        (16, 0),
        (16, 1),
        (24, 7),
        (24, 10),
        (24, 255),
        (25, 1),
        (26, 1),
        (27, 1),
    ] {
        let mut bytes = hex(DML);
        bytes[48 + i] = value;
        repair_group(&mut bytes, 48);
        assert_eq!(decode_group(AFTER_CREATE, &bytes), Err(INVALID));
    }
    for i in [16, 32, 40, 48, 56, 64, 72] {
        let mut bytes = hex(DML);
        let commit = &mut bytes[114..];
        commit[i] ^= 2;
        repair_record(commit);
        assert_eq!(
            decode_group(AFTER_CREATE, &bytes),
            Err(INVALID),
            "field {i}"
        );
    }
    let mut bytes = hex(DML);
    bytes[48 + 58] ^= 1;
    repair_record(&mut bytes[48..114]); // устарела только сумма группы
    assert_eq!(decode_group(AFTER_CREATE, &bytes), Err(INVALID));
}

#[test]
fn lengths_counts_and_offsets_are_checked_before_allocation() {
    for n in [0u32, 31, 32, 49, 1 << 20, (1 << 20) + 1, u32::MAX] {
        let mut frame = hex(DML);
        frame[..4].copy_from_slice(&n.to_le_bytes());
        frame[4..8].copy_from_slice(&(!n).to_le_bytes());
        assert_eq!(decode_group(AFTER_CREATE, &frame[..32]), Err(INVALID));
    }
    let mut bytes = hex(DDL);
    bytes[56 + 48..56 + 56].fill(255);
    repair_record(&mut bytes[56..]);
    assert_eq!(decode_group(START, &bytes), Err(INVALID));
    bytes[8..16].fill(255);
    assert_eq!(
        decode_group(
            Position {
                lsn: u64::MAX,
                ..START
            },
            &bytes[..32]
        ),
        Err(OVERFLOW)
    );
    assert_eq!(
        decode_group(
            Position {
                seq: u64::MAX,
                ..START
            },
            &hex(DDL)
        ),
        Err(OVERFLOW)
    );
}

#[test]
fn malformed_names_columns_and_values_are_corruption_even_with_valid_checksums() {
    for (i, value) in [
        (40, 255),
        (41, b'a'),
        (49, 0),
        (49, 33),
        (50, 2),
        (51, 0xff),
        (52, 3),
        (53, 3),
        (53, 4),
        (54, 1),
    ] {
        let mut bytes = hex(DDL);
        bytes[i] = value;
        repair_group(&mut bytes, 0);
        assert_eq!(decode_group(START, &bytes), Err(INVALID), "byte {i}");
    }
    let (_, data) = round_trip(AFTER_CREATE, put(vec![Value::Text("🦀".into())]));
    for (i, value) in [
        (32, 2),
        (40, 1),
        (48, 0),
        (56, 33),
        (57, 3),
        (57, 0),
        (58, 0),
        (58, 5),
        (61, 255),
        (62, 255),
    ] {
        let mut bytes = data.clone();
        bytes[48 + i] = value;
        repair_group(&mut bytes, 48);
        assert_eq!(decode_group(AFTER_CREATE, &bytes), Err(INVALID), "byte {i}");
    }
}

#[test]
fn maximum_definition_and_row_preserve_utf8_null_and_signed_numbers() {
    let mut ddl = create();
    let Create {
        schema,
        table,
        columns,
        ..
    } = &mut ddl.changes[0]
    else {
        unreachable!()
    };
    *schema = "S".repeat(30);
    *table = "T".repeat(30);
    *columns = (0..32)
        .map(|i| TableColumn {
            name: format!("C{i:029}"),
            primary_key: false,
            nullable: true,
            column_type: ColumnType::Varchar2(4000),
        })
        .collect();
    let (first, _) = round_trip(START, ddl);
    let values = vec![Value::Text("я".repeat(2000)); 32];
    let (_, bytes) = round_trip(first, put(values));
    assert_eq!(bytes.len(), 48 + 57 + 32 * 4005 + 76);
    round_trip(
        AFTER_CREATE,
        put(vec![
            Value::Number(i64::MIN),
            Value::Null,
            Value::Number(i64::MAX),
        ]),
    );
}

#[test]
fn reverse_tx_order_two_tables_change_gaps_and_recreation() {
    let mut second = create();
    let Create {
        object_id, table, ..
    } = &mut second.changes[0]
    else {
        unreachable!()
    };
    *object_id = 2;
    *table = "U".into();
    second.tx = 2;
    second.last_tx = 2;
    let (start, _) = round_trip(AFTER_CREATE, second);
    let (first, _) = round_trip(
        start,
        Group {
            tx: 4,
            last_tx: 5,
            changes: vec![
                TableState {
                    object_id: 1,
                    next_row: 4,
                },
                Put {
                    object_id: 1,
                    row_no: 0,
                    change: 3,
                    values: vec![Value::Number(7)],
                },
                Delete {
                    object_id: 1,
                    row_no: 3,
                    change: 9,
                },
                TableState {
                    object_id: 2,
                    next_row: 2,
                },
            ],
        },
    );
    let (second, _) = round_trip(
        first,
        Group {
            tx: 3,
            last_tx: 5,
            changes: vec![TableState {
                object_id: 2,
                next_row: 3,
            }],
        },
    );
    assert_eq!((first.seq, second.seq, second.last_tx), (3, 4, 5));
    let (dropped, _) = round_trip(
        second,
        Group {
            tx: 6,
            last_tx: 6,
            changes: vec![Drop { object_id: 1 }],
        },
    );
    let mut ddl = create();
    if let Create { object_id, .. } = &mut ddl.changes[0] {
        *object_id = 4;
    }
    ddl.tx = 7;
    ddl.last_tx = 7;
    assert_eq!(round_trip(dropped, ddl).0.schema_version, 4);
}

#[test]
fn preparation_errors_leave_writer_untouched() {
    let mut out = vec![123];
    for start in [
        Position {
            seq: u64::MAX,
            ..START
        },
        Position {
            schema_version: u64::MAX,
            ..START
        },
        Position {
            lsn: u64::MAX - 55,
            ..START
        },
        Position {
            lsn: u64::MAX - 131,
            ..START
        },
    ] {
        assert_eq!(encode_group(start, &create(), &mut out), Err(OVERFLOW));
    }
    for values in [
        vec![],
        vec![Value::Null; 33],
        vec![Value::Text(String::new())],
        vec![Value::Text("a".repeat(4001))],
    ] {
        assert_eq!(
            encode_group(AFTER_CREATE, &put(values), &mut out),
            Err(INVALID)
        );
    }
    let mut edits = put(vec![Value::Null]);
    edits.changes.push(Delete {
        object_id: 1,
        row_no: 0,
        change: 1,
    });
    assert_eq!(encode_group(AFTER_CREATE, &edits, &mut out), Err(INVALID));
    edits.changes.pop();
    edits.changes.push(TableState {
        object_id: 1,
        next_row: 3,
    });
    assert_eq!(encode_group(AFTER_CREATE, &edits, &mut out), Err(INVALID));
    edits.changes.clear();
    assert_eq!(encode_group(AFTER_CREATE, &edits, &mut out), Err(INVALID));
    let mut old = put(vec![Value::Null]);
    old.tx = 1;
    old.last_tx = 1;
    assert_eq!(encode_group(AFTER_PUT, &old, &mut out), Err(INVALID));
    assert_eq!(out, [123]);
}

#[test]
fn short_write_is_retried_but_write_zero_stops_the_group() {
    struct Short(Vec<u8>, usize);
    impl std::io::Write for Short {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            let n = data.len().min(3).min(self.1 - self.0.len());
            self.0.extend_from_slice(&data[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut out = Short(vec![], 132);
    assert_eq!(encode_group(START, &create(), &mut out), Ok(AFTER_CREATE));
    assert_eq!(out.0, hex(DDL));
    for limit in [0, 40, 80, 131] {
        let mut out = Short(vec![], limit);
        assert_eq!(
            encode_group(START, &create(), &mut out),
            Err(Error("JOURNAL_WRITE_FAILED"))
        );
        assert_eq!(out.0, hex(DDL)[..limit]);
    }
}
