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
    let end = encode_group(WalVersion::V1, start, &group, &mut bytes).unwrap();
    assert_eq!(end.lsn - start.lsn, bytes.len() as u64);
    assert_eq!(
        decode_group(WalVersion::V1, start, &bytes),
        Ok((group, end))
    );
    (end, bytes)
}

#[test]
fn header_binds_version_size_checksum_and_database() {
    let id = std::array::from_fn(|i| i as u8);
    let mut header = encode_header(WalVersion::V1, id);
    assert_eq!(
        header.as_slice(),
        hex("416c746f7261574c01002000000102030405060708090a0b0c0d0e0f1a587a4e")
    );
    assert_eq!(
        check_header(&header, id, DatabaseFormat::Standard),
        Ok(WalVersion::V1)
    );
    assert_eq!(
        check_header(&header, [0; 16], DatabaseFormat::Standard),
        Err(Error("JOURNAL_DATABASE_MISMATCH"))
    );
    for len in 0..32 {
        assert!(check_header(&header[..len], id, DatabaseFormat::Standard).is_err());
    }
    for byte in 0..32 {
        let mut bad = header;
        bad[byte] ^= 1;
        assert_eq!(
            check_header(&bad, id, DatabaseFormat::Standard),
            Err(Error("INVALID_JOURNAL_HEADER"))
        );
    }
    header[8] = 4;
    let crc = crc32fast::hash(&header[..28]);
    header[28..].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        check_header(&header, id, DatabaseFormat::Standard),
        Err(Error("UNSUPPORTED_JOURNAL_FORMAT"))
    );
}

#[test]
fn create_then_insert_match_both_reference_groups_byte_for_byte() {
    let (first, mut bytes) = round_trip(START, create());
    assert_eq!(first, AFTER_CREATE);
    assert_eq!(bytes, hex(DDL));
    let second = put(vec![Value::Number(42)]);
    assert_eq!(
        encode_group(WalVersion::V1, first, &second, &mut bytes),
        Ok(AFTER_PUT)
    );
    assert_eq!(bytes[first.lsn as usize - 32..], hex(DML));
    assert_eq!(
        decode_group(WalVersion::V1, START, &bytes),
        Ok((create(), first))
    );
    assert_eq!(
        decode_group(WalVersion::V1, first, &bytes[132..]),
        Ok((second, AFTER_PUT))
    );
}

#[test]
fn every_truncation_is_incomplete_and_every_single_bit_error_is_detected() {
    for (start, mut bytes) in [(START, hex(DDL)), (AFTER_CREATE, hex(DML))] {
        for i in 0..bytes.len() {
            assert_eq!(
                decode_group(WalVersion::V1, start, &bytes[..i]),
                Err(TRUNCATED)
            );
            for bit in 0..8 {
                bytes[i] ^= 1 << bit;
                assert_eq!(
                    decode_group(WalVersion::V1, start, &bytes),
                    Err(INVALID),
                    "byte {i} bit {bit}"
                );
                bytes[i] ^= 1 << bit;
            }
        }
    }
    let mut both = [hex(DDL), hex(DML)].concat();
    both[50] ^= 1;
    assert_eq!(decode_group(WalVersion::V1, START, &both), Err(INVALID));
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
        assert_eq!(
            decode_group(WalVersion::V1, AFTER_CREATE, &bytes),
            Err(INVALID)
        );
    }
    for i in [16, 32, 40, 48, 56, 64, 72] {
        let mut bytes = hex(DML);
        let commit = &mut bytes[114..];
        commit[i] ^= 2;
        repair_record(commit);
        assert_eq!(
            decode_group(WalVersion::V1, AFTER_CREATE, &bytes),
            Err(INVALID),
            "field {i}"
        );
    }
    let mut bytes = hex(DML);
    bytes[48 + 58] ^= 1;
    repair_record(&mut bytes[48..114]); // устарела только сумма группы
    assert_eq!(
        decode_group(WalVersion::V1, AFTER_CREATE, &bytes),
        Err(INVALID)
    );
}

#[test]
fn lengths_counts_and_offsets_are_checked_before_allocation() {
    for n in [0u32, 31, 32, 49, 1 << 20, (1 << 20) + 1, u32::MAX] {
        let mut frame = hex(DML);
        frame[..4].copy_from_slice(&n.to_le_bytes());
        frame[4..8].copy_from_slice(&(!n).to_le_bytes());
        assert_eq!(
            decode_group(WalVersion::V1, AFTER_CREATE, &frame[..32]),
            Err(INVALID)
        );
    }
    let mut bytes = hex(DDL);
    bytes[56 + 48..56 + 56].fill(255);
    repair_record(&mut bytes[56..]);
    assert_eq!(decode_group(WalVersion::V1, START, &bytes), Err(INVALID));
    bytes[8..16].fill(255);
    assert_eq!(
        decode_group(
            WalVersion::V1,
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
            WalVersion::V1,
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
        assert_eq!(
            decode_group(WalVersion::V1, START, &bytes),
            Err(INVALID),
            "byte {i}"
        );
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
        assert_eq!(
            decode_group(WalVersion::V1, AFTER_CREATE, &bytes),
            Err(INVALID),
            "byte {i}"
        );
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
        assert_eq!(
            encode_group(WalVersion::V1, start, &create(), &mut out),
            Err(OVERFLOW)
        );
    }
    for values in [
        vec![],
        vec![Value::Null; 33],
        vec![Value::Text(String::new())],
        vec![Value::Text("a".repeat(4001))],
    ] {
        assert_eq!(
            encode_group(WalVersion::V1, AFTER_CREATE, &put(values), &mut out),
            Err(INVALID)
        );
    }
    let mut edits = put(vec![Value::Null]);
    edits.changes.push(Delete {
        object_id: 1,
        row_no: 0,
        change: 1,
    });
    assert_eq!(
        encode_group(WalVersion::V1, AFTER_CREATE, &edits, &mut out),
        Err(INVALID)
    );
    edits.changes.pop();
    edits.changes.push(TableState {
        object_id: 1,
        next_row: 3,
    });
    assert_eq!(
        encode_group(WalVersion::V1, AFTER_CREATE, &edits, &mut out),
        Err(INVALID)
    );
    edits.changes.clear();
    assert_eq!(
        encode_group(WalVersion::V1, AFTER_CREATE, &edits, &mut out),
        Err(INVALID)
    );
    let mut old = put(vec![Value::Null]);
    old.tx = 1;
    old.last_tx = 1;
    assert_eq!(
        encode_group(WalVersion::V1, AFTER_PUT, &old, &mut out),
        Err(INVALID)
    );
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
    assert_eq!(
        encode_group(WalVersion::V1, START, &create(), &mut out),
        Ok(AFTER_CREATE)
    );
    assert_eq!(out.0, hex(DDL));
    for limit in [0, 40, 80, 131] {
        let mut out = Short(vec![], limit);
        assert_eq!(
            encode_group(WalVersion::V1, START, &create(), &mut out),
            Err(Error("JOURNAL_WRITE_FAILED"))
        );
        assert_eq!(out.0, hex(DDL)[..limit]);
    }
}

#[test]
fn scan_respects_absolute_limits_and_never_calls_visitor_on_a_partial_record() {
    let both = [hex(DDL), hex(DML)].concat();
    for (start, end, tx, crc, cutoffs) in [
        (START, AFTER_CREATE, 1, 0xc7459d7e, &[88][..]),
        (AFTER_CREATE, AFTER_PUT, 2, 0x3573784f, &[212, 278][..]),
    ] {
        let input = &both[(start.lsn - START.lsn) as usize..];
        for limit in start.lsn..=AFTER_PUT.lsn {
            let mut reader = input;
            let mut visited = 0;
            let result = scan(WalVersion::V1, &mut reader, start, limit, |_| {
                visited += 1;
                Ok(())
            });
            let expected = if limit == start.lsn {
                Scan::Eof
            } else if limit < end.lsn {
                Scan::Tail
            } else {
                Scan::Complete {
                    tx,
                    end,
                    group_crc: crc,
                }
            };
            assert_eq!(result, Ok(expected), "limit {limit}");
            assert_eq!(visited, cutoffs.iter().filter(|&&lsn| lsn <= limit).count());
            assert_eq!(
                (input.len() - reader.len()) as u64,
                end.lsn.min(limit) - start.lsn
            );
        }
        for cut in 0..(end.lsn - start.lsn) as usize {
            assert_eq!(
                scan(WalVersion::V1, &mut &input[..cut], start, end.lsn, |_| Ok(
                    ()
                )),
                Err(Error("STORAGE_IO")),
                "early EOF at {cut}"
            );
        }
    }
    let mut reader = &both[..];
    assert_eq!(
        scan(WalVersion::V1, &mut reader, START, 31, |_| Ok(())),
        Err(INVALID)
    );
    assert_eq!(
        scan(WalVersion::V1, &mut reader, START, 354, |_| Err(TRUNCATED)),
        Err(TRUNCATED)
    );
    assert_eq!(reader, &both[56..]);
}

#[test]
fn rejects_contradictions_already_visible_in_torn_prefix_or_commit() {
    for (start, original, offsets) in [
        (
            START,
            hex(DDL),
            &[
                4,
                8,
                24,
                25,
                26,
                27,
                56,
                56 + 16,
                56 + 24,
                56 + 32,
                56 + 40,
                56 + 48,
                56 + 64,
                56 + 72,
            ][..],
        ),
        (
            AFTER_CREATE,
            hex(DML),
            &[
                4,
                11,
                25,
                48 + 16,
                48 + 22,
                48 + 24,
                114 + 16,
                114 + 32,
                114 + 73,
            ][..],
        ),
    ] {
        for &i in offsets {
            let mut data = original[..=i].to_vec();
            data[i] ^= 128;
            assert_eq!(
                decode_group(WalVersion::V1, start, &data),
                Err(INVALID),
                "offset {i}"
            );
        }
    }
    for n in [0u32, 31, 40, 48, 50, 1226, u32::MAX] {
        assert_eq!(
            decode_group(WalVersion::V1, START, &n.to_le_bytes()),
            Err(INVALID)
        );
    }
    let mut bytes = hex(DDL);
    bytes[16..24].fill(0);
    assert_eq!(
        decode_group(WalVersion::V1, START, &bytes[..24]),
        Err(INVALID)
    );
    bytes[56 + 56..56 + 64].fill(0);
    bytes[16] = 1;
    assert_eq!(
        decode_group(WalVersion::V1, START, &bytes[..56 + 64]),
        Err(INVALID)
    );
}

#[test]
fn valid_record_checksum_does_not_hide_invalid_edits_before_missing_commit() {
    for (start, original, last, cases) in [
        (
            START,
            hex(DDL),
            0,
            &[(32, 2), (41, b'a'), (52, 3), (53, 3)][..],
        ),
        (
            AFTER_CREATE,
            hex(DML),
            48,
            &[(32, 2), (40, 1), (48, 0), (56, 33), (57, 3)][..],
        ),
    ] {
        for &(offset, value) in cases {
            let mut bytes = original.clone();
            let commit = bytes.len() - COMMIT_LEN;
            bytes[last + offset] = value;
            repair_record(&mut bytes[last..commit]);
            for extra in [0, 2, 32, 75] {
                assert_eq!(
                    decode_group(WalVersion::V1, start, &bytes[..commit + extra]),
                    Err(INVALID),
                    "offset {offset}, commit prefix {extra}"
                );
            }
        }
    }
}

#[test]
fn short_reads_stream_a_large_uncommitted_group_one_record_at_a_time() {
    use std::cell::Cell;
    use std::io::{Read, Result as IoResult};

    const COUNT: u64 = 200_000;
    const SIZE: usize = PREFIX + 16;
    const TOTAL: u64 = COUNT * SIZE as u64;
    struct Sections<'a> {
        bytes: [u8; SIZE],
        read: &'a Cell<u64>,
        largest: usize,
    }
    impl Read for Sections<'_> {
        fn read(&mut self, buf: &mut [u8]) -> IoResult<usize> {
            let pos = self.read.get();
            assert!(pos < TOTAL);
            self.largest = self.largest.max(buf.len());
            let offset = (pos % SIZE as u64) as usize;
            if offset == 0 {
                let table = pos / SIZE as u64 + 1;
                self.bytes[8..16].copy_from_slice(&(AFTER_CREATE.lsn + pos).to_le_bytes());
                self.bytes[32..40].copy_from_slice(&table.to_le_bytes());
                repair_record(&mut self.bytes);
            }
            let n = buf.len().min(13).min(SIZE - offset);
            buf[..n].copy_from_slice(&self.bytes[offset..offset + n]);
            self.read.set(pos + n as u64);
            Ok(n)
        }
    }

    let start = Position {
        schema_version: COUNT,
        ..AFTER_CREATE
    };
    let read = Cell::new(0);
    let mut source = Sections {
        bytes: hex(DML)[..SIZE].try_into().unwrap(),
        read: &read,
        largest: 0,
    };
    let mut seen = 0;
    let result = scan(
        WalVersion::V1,
        &mut source,
        start,
        start.lsn + TOTAL,
        |edit| {
            seen += 1;
            assert_eq!(
                edit,
                TableState {
                    object_id: seen,
                    next_row: 1
                }
            );
            assert_eq!(read.get(), seen * SIZE as u64);
            Ok(())
        },
    );
    assert_eq!(result, Ok(Scan::Tail));
    assert_eq!(seen, COUNT);
    assert_eq!(read.get(), TOTAL);
    assert!(source.largest <= SIZE);
}

#[test]
fn checks_available_ids_text_and_commit_crc_on_torn_bodies() {
    let (_, data) = round_trip(AFTER_CREATE, put(vec![Value::Text("🦀".into())]));
    for cut in 1..data.len() {
        assert_eq!(
            decode_group(WalVersion::V1, AFTER_CREATE, &data[..cut]),
            Err(TRUNCATED),
            "cut {cut}"
        );
    }
    for (at, value) in [
        (32, 2),
        (48 + 32, 2),
        (48 + 40, 1),
        (48 + 56, 33),
        (48 + 57, 3),
        (48 + 58, 5),
        (48 + 62, 0xff),
    ] {
        let mut partial = data[..=at].to_vec();
        partial[at] = value;
        assert_eq!(
            decode_group(WalVersion::V1, AFTER_CREATE, &partial),
            Err(INVALID),
            "byte {at}"
        );
    }
    let mut zero_change = data[..48 + 56].to_vec();
    zero_change[48 + 48..].fill(0);
    assert_eq!(
        decode_group(WalVersion::V1, AFTER_CREATE, &zero_change),
        Err(INVALID)
    );

    for i in [32, 40, 41, 49, 52, 53, 54] {
        let mut partial = hex(DDL)[..=i].to_vec();
        partial[i] = 255;
        assert_eq!(
            decode_group(WalVersion::V1, START, &partial),
            Err(INVALID),
            "byte {i}"
        );
    }
    let mut partial = hex(DDL)[..56 + 64].to_vec();
    partial[56 + 28] ^= 1;
    assert_eq!(decode_group(WalVersion::V1, START, &partial), Err(INVALID));

    // Согласованная подмена len и !len не превращает целое тело в обрыв.
    let mut inflated = hex(DDL)[..56].to_vec();
    inflated[..4].copy_from_slice(&57u32.to_le_bytes());
    inflated[4..8].copy_from_slice(&(!57u32).to_le_bytes());
    assert_eq!(decode_group(WalVersion::V1, START, &inflated), Err(INVALID));
}

// Независимый эталон WAL v2, struct.pack little-endian и zlib.crc32.
#[test]
fn v2_pairs_and_mask_match_reference_and_never_decode_as_v1() {
    let principal = hex(concat!(
        "2d000000d2ffffff20000000000000000100000000000000070000002eaf8dc5",
        "02000000000000000442455441",
        "35000000caffffff4d00000000000000010000000000000008000000eb10b44e",
        "030000000000000004424554410200000000000000",
        "4c000000b3ffffff8200000000000000010000000000000006000000e795cbf0",
        "010000000000000020000000000000000200000000000000010000000000000000000000000000001eb7fc0f"
    ));
    let definition = hex(concat!(
        "38000000c7ffffffce000000000000000200000000000000010000000a7e88e2",
        "010000000000000006414c544f5241015401014e01020000",
        "30000000cfffffff060100000000000002000000000000000900000080536446",
        "01000000000000000100000000000000",
        "4c000000b3ffffff3601000000000000020000000000000006000000ab5c29b2",
        "0200000000000000ce00000000000000020000000000000002000000000000000100000000000000be4e6d52"
    ));
    let grant = hex(concat!(
        "31000000ceffffff820100000000000003000000000000000a0000002f8c67f1",
        "0100000000000000020000000000000015",
        "4c000000b3ffffffb3010000000000000300000000000000060000001312e79f",
        "030000000000000082010000000000000100000000000000030000000000000001000000000000001d96ce88"
    ));
    let mut position = START;
    for (bytes, lsn) in [(principal, 206), (definition, 386), (grant, 511)] {
        let (group, end) = decode_group(WalVersion::V2, position, &bytes).unwrap();
        assert_eq!(end.lsn, lsn);
        let mut out = Vec::new();
        assert_eq!(
            encode_group(WalVersion::V1, position, &group, &mut out),
            Err(INVALID)
        );
        assert!(out.is_empty());
        assert_eq!(decode_group(WalVersion::V1, position, &bytes), Err(INVALID));
        assert_eq!(
            encode_group(WalVersion::V2, position, &group, &mut out),
            Ok(end)
        );
        assert_eq!(out, bytes);
        for cut in 0..bytes.len() {
            assert_eq!(
                decode_group(WalVersion::V2, position, &bytes[..cut]),
                Err(TRUNCATED)
            );
        }
        position = end;
    }
    assert_eq!(position.schema_version, 1);
    assert_eq!(decode_group(WalVersion::V2, START, &hex(DDL)), Err(INVALID));
}

#[test]
fn v2_rejects_incomplete_or_mixed_metadata_before_writing() {
    let principal = || Principal {
        id: 2,
        name: "BETA".into(),
    };
    let schema = || Schema {
        id: 3,
        name: "BETA".into(),
        owner_id: 2,
    };
    let bind = || BindSchema {
        object_id: 1,
        schema_id: 1,
    };
    for changes in [
        vec![principal()],
        vec![principal(), principal()],
        vec![
            principal(),
            Schema {
                id: 3,
                name: "OTHER".into(),
                owner_id: 2,
            },
        ],
        vec![
            principal(),
            Schema {
                id: 3,
                name: "BETA".into(),
                owner_id: 1,
            },
        ],
        vec![principal(), schema(), schema()],
        vec![schema(), bind()],
        vec![bind()],
        create().changes,
        vec![create().changes.remove(0), schema()],
        vec![
            create().changes.remove(0),
            BindSchema {
                object_id: 2,
                schema_id: 1,
            },
        ],
    ] {
        let group = Group {
            tx: 1,
            last_tx: 1,
            changes,
        };
        let mut bytes = Vec::new();
        assert_eq!(
            encode_group(WalVersion::V2, START, &group, &mut bytes),
            Err(INVALID)
        );
        assert!(bytes.is_empty());
    }
}

#[test]
fn result_tags_are_invalid_in_create_and_put_in_both_wal_versions() {
    for wal in [WalVersion::V1, WalVersion::V2] {
        let mut ddl = create();
        if wal == WalVersion::V2 {
            ddl.changes.push(BindSchema {
                object_id: 1,
                schema_id: 1,
            });
        }
        let mut definition = vec![];
        let next = encode_group(wal, START, &ddl, &mut definition).unwrap();
        assert_eq!(decode_group(wal, START, &definition), Ok((ddl, next)));
        let mut data = vec![];
        let insert = put(vec![Value::Number(42)]);
        let end = encode_group(wal, next, &insert, &mut data).unwrap();
        assert_eq!(decode_group(wal, next, &data), Ok((insert, end)));
        for tag in [3, 4] {
            // CREATE содержит один столбец N. В v2 за ним следует BIND_SCHEMA.
            let mut bad = definition.clone();
            assert_eq!(bad[52], 1);
            bad[52] = tag;
            repair_record(&mut bad[..56]);
            repair_group(&mut bad, if wal == WalVersion::V2 { 56 } else { 0 });
            assert_eq!(decode_group(wal, START, &bad), Err(INVALID));
            let mut bad = data.clone();
            assert_eq!(bad[48 + 57], 1);
            bad[48 + 57] = tag;
            repair_group(&mut bad, 48);
            assert_eq!(decode_group(wal, next, &bad), Err(INVALID));
        }
    }
}

#[test]
fn legacy_wal_refuses_exact_values_before_first_write() {
    for wal in [WalVersion::V1, WalVersion::V2, WalVersion::V3] {
        for value in [
            Value::Date(crate::Date::new(2000, 2, 29, 0, 0, 0).unwrap()),
            Value::Decimal(
                crate::DecimalType::new(5, 2)
                    .unwrap()
                    .coefficient(-1)
                    .unwrap(),
            ),
        ] {
            let mut out = Vec::new();
            assert_eq!(
                encode_group(wal, AFTER_CREATE, &put(vec![value]), &mut out),
                Err(INVALID)
            );
            assert!(out.is_empty());
        }
    }
}
