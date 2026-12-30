use super::*;
use crate::{
    journal::codec::Group,
    session::initial_catalog,
    ColumnType::{Number as Numeric, Varchar2},
    TableColumn,
    Value::{Null, Number, Text},
};
use Change::{Create, Delete, Drop, Put, TableState};

fn create(object_id: u64, table: &str) -> Change {
    Create {
        object_id,
        schema: "APP".into(),
        table: table.into(),
        columns: vec![
            TableColumn {
                name: "V".into(),
                column_type: Varchar2(2),
                primary_key: false,
                nullable: true,
            },
            TableColumn {
                name: "N".into(),
                column_type: Numeric,
                primary_key: true,
                nullable: false,
            },
        ],
    }
}

fn state(object_id: u64, next_row: usize) -> Change {
    TableState {
        object_id,
        next_row,
    }
}

fn put(object_id: u64, row_no: usize, key: i64) -> Change {
    Put {
        object_id,
        row_no,
        change: 7,
        values: vec![Text("я".into()), Number(key)],
    }
}

fn apply(replay: &mut Replay, tx: u64, changes: impl Fn() -> Vec<Change>) -> Result<(), Error> {
    let start = replay.position()?;
    let group = Group {
        tx,
        last_tx: start.last_tx.max(tx),
        changes: changes(),
    };
    let end = group.end(crate::journal::codec::WalVersion::V1, start)?;
    for change in group.changes {
        replay.visit(Pass::Validate, change)?;
    }
    if end.schema_version == start.schema_version {
        for change in changes() {
            replay.visit(Pass::Remove, change)?;
        }
    }
    for change in changes() {
        replay.visit(Pass::Install { tx, seq: end.seq }, change)?;
    }
    replay.commit(end)
}

fn fixture() -> Replay {
    let mut replay = Replay::new(initial_catalog([1; 16]));
    apply(&mut replay, 1, || vec![create(1, "T")]).unwrap();
    apply(&mut replay, 2, || vec![create(2, "U")]).unwrap();
    apply(&mut replay, 5, || {
        vec![state(1, 3), put(1, 0, 10), put(1, 2, 20), state(2, 4)]
    })
    .unwrap();
    replay
}

#[test]
fn swapped_keys_late_inserts_and_uncommitted_tail() {
    let mut replay = fixture();
    apply(&mut replay, 3, || {
        vec![state(1, 3), put(1, 0, 20), put(1, 1, 30), put(1, 2, 10)]
    })
    .unwrap();
    let end = replay.position().unwrap();
    for change in [
        state(1, 4),
        Delete {
            object_id: 1,
            row_no: 0,
            change: 1,
        },
        put(1, 3, 40),
    ] {
        replay.visit(Pass::Validate, change).unwrap();
    }
    let t = replay.objects[&1].clone();
    let u = replay.objects[&2].clone();
    let catalog = replay.finish().0.into_inner().unwrap();
    assert_eq!(catalog.position, end);
    assert_eq!(
        (end.seq, end.schema_version, end.last_tx, catalog.last_tx),
        (4, 2, 5, 5)
    );
    assert!(catalog.active.is_empty());
    assert_eq!(catalog.rows[&u.id].next, 4);
    let stored = &catalog.rows[&t.id];
    assert_eq!((stored.next, stored.committed.len()), (3, 3));
    for (no, key) in [(0, 20), (1, 30), (2, 10)] {
        let (table, row, stamp, values) = stored.committed.indexed_version(&Number(key));
        assert_eq!((table, row), (t.id, no));
        assert_eq!((stamp.author, stamp.change, stamp.commit), (3, 7, Some(4)));
        assert_eq!(values, [Text("я".into()), Number(key)]);
    }
}

#[test]
fn deleted_key_reused_in_same_group_then_drop_and_recreate() {
    let mut replay = fixture();
    let old = replay.objects[&1].id;
    assert_ne!(old, fixture().objects[&1].id);
    apply(&mut replay, 6, || {
        vec![
            state(1, 3),
            put(1, 1, 20),
            Delete {
                object_id: 1,
                row_no: 2,
                change: 8,
            },
        ]
    })
    .unwrap();
    {
        let catalog = replay.tables.0.read().unwrap();
        let rows = &catalog.rows[&old].committed;
        assert!(!rows.contains(2));
        assert_eq!(rows.indexed_version(&Number(20)).1, 1);
    }
    apply(&mut replay, 7, || vec![Drop { object_id: 1 }]).unwrap();
    assert!(!replay.objects.contains_key(&1));
    apply(&mut replay, 8, || vec![create(4, "T")]).unwrap();
    let catalog = replay.finish().0.into_inner().unwrap();
    let table = &catalog.tables[&("APP".into(), "T".into())];
    assert_ne!(old, table.id);
    assert_eq!(table.version, 4);
    assert!(!catalog.rows.contains_key(&old));
    assert_eq!(catalog.rows[&table.id].next, 0);
}

#[test]
fn last_duplicate_in_second_table_discards_entire_catalog() {
    let mut replay = fixture();
    let table = Arc::downgrade(&replay.objects[&1]);
    let recover = move || {
        apply(&mut replay, 6, || {
            vec![
                state(1, 3),
                put(1, 0, 99),
                state(2, 4),
                put(2, 0, 1),
                put(2, 3, 1),
            ]
        })?;
        Ok(replay.finish())
    };
    assert_eq!(recover().err(), Some(INVALID));
    assert!(table.upgrade().is_none());
}

#[test]
fn invalid_semantics_detected_before_commit() {
    let mut replay = fixture();
    let mut unknown_schema = create(3, "W");
    if let Create { schema, .. } = &mut unknown_schema {
        *schema = "MISSING".into();
    }
    let mut reserved_column = create(3, "W");
    if let Create { columns, .. } = &mut reserved_column {
        columns[0].name = "ROWID".into();
    }
    for change in [
        unknown_schema,
        reserved_column,
        create(3, "T"),
        create(3, "SELECT"),
        create(3, "DUAL"),
        create(3, "V$VERSION"),
        state(1, 2),
        Delete {
            object_id: 1,
            row_no: 1,
            change: 1,
        },
    ] {
        assert_eq!(replay.visit(Pass::Validate, change), Err(INVALID));
    }
    for values in [
        vec![Number(1)],
        vec![Null, Null],
        vec![Number(1), Number(1)],
        vec![Text("яя".into()), Number(1)],
    ] {
        assert_eq!(
            replay.visit(
                Pass::Validate,
                Put {
                    object_id: 1,
                    row_no: 0,
                    change: 1,
                    values
                }
            ),
            Err(INVALID)
        );
    }
    apply(&mut replay, 6, || vec![Drop { object_id: 1 }]).unwrap();
    for change in [Drop { object_id: 1 }, state(1, 3)] {
        assert_eq!(replay.visit(Pass::Validate, change), Err(INVALID));
    }
}

#[test]
fn new_key_must_not_collide_with_untouched_row() {
    assert_eq!(
        apply(&mut fixture(), 6, || vec![state(1, 3), put(1, 1, 10)]),
        Err(INVALID)
    );
}

#[test]
fn sparse_numbers_and_identical_rows_without_a_key() {
    let mut replay = Replay::new(initial_catalog([1; 16]));
    apply(&mut replay, 1, || {
        let mut edit = create(1, "T");
        if let Create { columns, .. } = &mut edit {
            columns[1].primary_key = false;
        }
        vec![edit]
    })
    .unwrap();
    let row = |row_no| Put {
        object_id: 1,
        row_no,
        change: 1,
        values: vec![Null, Number(1)],
    };
    apply(&mut replay, 2, || {
        vec![state(1, usize::MAX), row(0), row(usize::MAX - 1)]
    })
    .unwrap();
    let id = replay.objects[&1].id;
    let catalog = replay.finish().0.into_inner().unwrap();
    let stored = &catalog.rows[&id];
    assert_eq!((stored.next, stored.committed.len()), (usize::MAX, 2));
    assert!(stored.committed.contains(usize::MAX - 1));
}

#[test]
fn torn_object_may_match_a_larger_id_with_the_same_low_bytes() {
    let mut replay = Replay::new(initial_catalog([1; 16]));
    for id in (1..257).step_by(2) {
        apply(&mut replay, id, || vec![create(id, "T")]).unwrap();
        apply(&mut replay, id + 1, || vec![Drop { object_id: id }]).unwrap();
    }
    apply(&mut replay, 257, || vec![create(257, "T")]).unwrap();
    let mut check = |bytes, ids| {
        replay.validate(Check::ObjectPrefix {
            bytes,
            ids,
            grant: false,
        })
    };
    assert_eq!(check(&[1], 1..=257), Ok(None));
    assert_eq!(check(&[1, 0], 1..=257), Err(INVALID));
    assert_eq!(check(&[1, 1], 1..=257), Ok(None));
    assert_eq!(check(&[1], 258..=513), Err(INVALID));
}
