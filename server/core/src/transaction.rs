//! Исполняемая модель ALT-39. Один вызов соответствует одному шагу расписания.
//! Границы применения и контракт T-014 описаны в transactions.md.

use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TxId(u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct CommitSeq(u64);

struct Snapshot {
    reader: TxId,
    own_change: u64,
    published: CommitSeq,
}

struct Version {
    author: TxId,
    change: u64,
    commit: Option<CommitSeq>,
    value: Option<i64>, // None — удаление, останавливает поиск предыдущей версии.
}

// В цепочке Vec предыдущая версия находится по соседнему меньшему индексу.
fn visible(chain: &[Version], snapshot: &Snapshot) -> Option<usize> {
    chain.iter().rposition(|v| {
        if v.author == snapshot.reader {
            v.change <= snapshot.own_change
        } else {
            v.commit.is_some_and(|seq| seq <= snapshot.published)
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Error {
    Inactive,
    Busy,
    Syntax,
    Catalog,
    SyncFailed,
    RecoveryRequired,
}

enum Ddl {
    Create,
    Drop,
}

// Один объект каталога, независимый от тестовых строк.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Catalog {
    exists: bool,
    schema_version: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Synced(TxId, CommitSeq),
    SyncFailed(TxId, CommitSeq),
    Published(TxId, CommitSeq),
    Replied(TxId),
}

#[derive(Default)]
struct Model {
    last_id: u64,
    active: BTreeMap<TxId, u64>,
    published: CommitSeq,
    rows: BTreeMap<i64, Vec<Version>>,
    cursors: Vec<Weak<Snapshot>>,
    catalog: Catalog,
    fail_sync_at: Option<CommitSeq>,
    recovery_required: bool,
    trace: Vec<Event>,
}

impl Model {
    fn begin(&mut self) -> TxId {
        self.last_id = self.last_id.checked_add(1).unwrap();
        let tx = TxId(self.last_id);
        self.active.insert(tx, 0);
        tx
    }

    fn snapshot(&mut self, reader: TxId) -> Rc<Snapshot> {
        let snapshot = Rc::new(Snapshot {
            reader,
            own_change: self.active[&reader],
            published: self.published,
        });
        self.cursors.push(Rc::downgrade(&snapshot));
        snapshot
    }

    fn read(&self, snapshot: &Snapshot, key: i64) -> Option<i64> {
        let chain = self.rows.get(&key)?;
        chain[visible(chain, snapshot)?].value
    }

    fn writable(&self) -> Result<(), Error> {
        if self.recovery_required {
            return Err(Error::RecoveryRequired);
        }
        Ok(())
    }

    fn write(&mut self, tx: TxId, key: i64, value: Option<i64>) -> Result<(), Error> {
        self.writable()?;
        let change = self
            .active
            .get(&tx)
            .ok_or(Error::Inactive)?
            .checked_add(1)
            .unwrap();
        let chain = self.rows.entry(key).or_default();
        if chain
            .iter()
            .any(|v| v.commit.is_none() && v.author != tx && self.active.contains_key(&v.author))
        {
            return Err(Error::Busy);
        }
        self.active.insert(tx, change);
        chain.push(Version {
            author: tx,
            change,
            commit: None,
            value,
        });
        Ok(())
    }

    fn rollback(&mut self, tx: TxId) -> Result<(), Error> {
        self.writable()?;
        // Снимок автора может ещё ссылаться на его отменённые изменения.
        self.active.remove(&tx).ok_or(Error::Inactive)?;
        Ok(())
    }

    fn publish(&mut self, tx: TxId, catalog: Option<Catalog>) -> Result<(), Error> {
        self.writable()?;
        if !self.active.contains_key(&tx) {
            return Err(Error::Inactive);
        }
        let seq = CommitSeq(self.published.0.checked_add(1).unwrap());
        // В T-014 здесь синхронизируются все изменения и запись фиксации.
        if self.fail_sync_at == Some(seq) {
            self.recovery_required = true;
            self.trace.push(Event::SyncFailed(tx, seq));
            return Err(Error::SyncFailed);
        }
        self.trace.push(Event::Synced(tx, seq));

        // Один неделимый шаг модели. Между изменениями снимок взять нельзя.
        for version in self.rows.values_mut().flatten().filter(|v| v.author == tx) {
            version.commit = Some(seq);
        }
        if let Some(catalog) = catalog {
            self.catalog = catalog;
        }
        self.active.remove(&tx);
        self.published = seq;
        self.trace.push(Event::Published(tx, self.published));
        Ok(())
    }

    fn commit(&mut self, tx: TxId) -> Result<(), Error> {
        self.publish(tx, None)?;
        self.trace.push(Event::Replied(tx));
        Ok(())
    }

    fn ddl(&mut self, previous: Option<TxId>, parsed: Result<Ddl, Error>) -> Result<(), Error> {
        self.writable()?;
        let statement = parsed?;
        if let Some(tx) = previous {
            self.publish(tx, None)?;
        }
        let exists = matches!(statement, Ddl::Create);
        if self.catalog.exists == exists {
            return Err(Error::Catalog);
        }
        let next = Catalog {
            exists,
            schema_version: self.catalog.schema_version.checked_add(1).unwrap(),
        };
        let tx = self.begin();
        self.publish(tx, Some(next))?;
        self.trace.push(Event::Replied(tx));
        Ok(())
    }

    fn collect_undo(&mut self) {
        let live: Vec<_> = self.cursors.iter().filter_map(Weak::upgrade).collect();
        self.cursors.retain(|cursor| cursor.strong_count() > 0);
        self.rows.retain(|_, chain| {
            // Для отката нужны собственные записи и предыдущее опубликованное
            // состояние. Отдельно защищаем точную версию каждого курсора.
            let mut keep: Vec<_> = chain
                .iter()
                .map(|v| self.active.contains_key(&v.author))
                .collect();
            for cursor in &live {
                if let Some(i) = visible(chain, cursor) {
                    keep[i] = true;
                }
            }
            if let Some(i) = chain.iter().rposition(|v| v.commit.is_some()) {
                // Удаление нужно, пока оно скрывает сохранённую старую строку.
                keep[i] |= chain[i].value.is_some() || keep[..i].contains(&true);
            }
            let mut flags = keep.into_iter();
            chain.retain(|_| flags.next().unwrap());
            !chain.is_empty()
        });
    }
}

use Event::*;

fn seed() -> Model {
    let mut db = Model::default();
    let tx = db.begin();
    db.write(tx, 1, Some(10)).unwrap();
    db.write(tx, 2, Some(20)).unwrap();
    db.commit(tx).unwrap();
    db
}

fn pair(db: &Model, cursor: &Snapshot) -> [Option<i64>; 2] {
    [db.read(cursor, 1), db.read(cursor, 2)]
}

#[test]
fn two_writers_and_an_old_reader() {
    for order in [[0, 1], [1, 0]] {
        for commits in [[true, true], [false, true], [true, false], [false, false]] {
            let mut db = seed();
            let reader = db.begin();
            let old = db.snapshot(reader);
            let writers = [db.begin(), db.begin()];
            db.write(writers[0], 1, Some(11)).unwrap();
            db.write(writers[1], 2, Some(22)).unwrap();
            let a = db.snapshot(writers[0]);
            let b = db.snapshot(writers[1]);
            assert_eq!(pair(&db, &a), [Some(11), Some(20)]);
            assert_eq!(pair(&db, &b), [Some(10), Some(22)]);

            let initial = [Some(10), Some(20)];
            let mut expected = initial;
            let mut seq = 1;
            let fresh = db.snapshot(reader);
            assert_eq!(pair(&db, &fresh), initial);
            for i in order {
                if commits[i] {
                    db.commit(writers[i]).unwrap();
                    expected[i] = Some([11, 22][i]);
                    seq += 1;
                } else {
                    db.rollback(writers[i]).unwrap();
                }
                db.collect_undo();
                let new = db.snapshot(reader);
                assert_eq!(new.published, CommitSeq(seq));
                assert_eq!(pair(&db, &new), expected);
                assert_eq!(pair(&db, &old), initial);
            }
        }
    }
}

#[test]
fn own_change_boundary_and_delete_survive_cleanup() {
    let mut db = seed();
    let a = db.begin();
    let before = db.snapshot(a);
    db.write(a, 1, Some(11)).unwrap();
    let middle = db.snapshot(a);
    db.write(a, 1, None).unwrap();
    let deleted = db.snapshot(a);
    assert_eq!(db.read(&before, 1), Some(10));
    assert_eq!(db.read(&middle, 1), Some(11));
    assert_eq!(db.read(&deleted, 1), None);
    db.commit(a).unwrap();
    let b = db.begin();
    let after = db.snapshot(b);
    db.write(b, 1, Some(12)).unwrap();
    db.commit(b).unwrap();
    db.collect_undo();
    assert_eq!(db.read(&before, 1), Some(10));
    assert_eq!(db.read(&middle, 1), Some(11));
    assert_eq!(db.read(&deleted, 1), None);
    assert_eq!(db.read(&after, 1), None);
    drop((before, middle, deleted, after));
    db.collect_undo();
    assert_eq!(db.rows[&1].len(), 1);
    assert_eq!(db.rows[&1][0].value, Some(12));
}

#[test]
fn cleanup_preserves_rollback_and_open_cursor_of_aborted_writer() {
    let mut db = seed();
    let a = db.begin();
    let b = db.begin();
    db.write(a, 1, Some(11)).unwrap();
    let own = db.snapshot(a);
    db.write(a, 1, Some(12)).unwrap();
    assert_eq!(db.write(b, 1, None), Err(Error::Busy));
    db.collect_undo();
    assert_eq!(db.rows[&1].len(), 3);
    db.rollback(a).unwrap();
    assert_eq!(db.commit(a), Err(Error::Inactive));
    db.collect_undo();
    let new = db.snapshot(b);
    assert_eq!(db.read(&new, 1), Some(10));
    assert_eq!(db.read(&own, 1), Some(11));
    assert_eq!(db.rows[&1].len(), 2);
    drop(own);
    db.collect_undo();
    assert_eq!(db.rows[&1].len(), 1);
    db.write(b, 1, None).unwrap();
    db.commit(b).unwrap();
    db.collect_undo();
    let reader = db.begin();
    let after_delete = db.snapshot(reader);
    assert_eq!(db.read(&new, 1), Some(10));
    assert_eq!(db.read(&after_delete, 1), None);
    drop((new, after_delete));
    db.collect_undo();
    assert!(!db.rows.contains_key(&1));
}

#[test]
fn sync_error_stops_publication_reply_and_all_writers() {
    let mut db = seed();
    let a = db.begin();
    let b = db.begin();
    db.write(a, 1, None).unwrap();
    db.write(b, 2, Some(22)).unwrap();
    db.fail_sync_at = Some(CommitSeq(2));
    assert_eq!(db.commit(a), Err(Error::SyncFailed));
    db.fail_sync_at = None;
    let reader = db.begin();
    let new = db.snapshot(reader);
    assert_eq!(new.published, CommitSeq(1));
    assert_eq!(pair(&db, &new), [Some(10), Some(20)]);
    assert_eq!(db.commit(a), Err(Error::RecoveryRequired));
    assert_eq!(db.commit(b), Err(Error::RecoveryRequired));
    assert_eq!(db.write(reader, 3, Some(30)), Err(Error::RecoveryRequired));
    assert_eq!(db.ddl(None, Ok(Ddl::Create)), Err(Error::RecoveryRequired));
    let seed = TxId(1);
    assert_eq!(
        db.trace,
        [
            Synced(seed, CommitSeq(1)),
            Published(seed, CommitSeq(1)),
            Replied(seed),
            SyncFailed(a, CommitSeq(2)),
        ]
    );
}

#[test]
fn ddl_parse_error_keeps_transaction_but_catalog_error_follows_commit() {
    let mut db = seed();
    let a = db.begin();
    db.write(a, 1, Some(11)).unwrap();
    assert_eq!(db.ddl(Some(a), Err(Error::Syntax)), Err(Error::Syntax));
    let reader = db.begin();
    let before = db.snapshot(reader);
    assert_eq!(db.read(&before, 1), Some(10));
    assert_eq!(db.ddl(Some(a), Ok(Ddl::Drop)), Err(Error::Catalog));
    let after = db.snapshot(reader);
    assert_eq!(db.read(&after, 1), Some(11));
    assert_eq!(db.catalog, Catalog::default());
    assert_eq!(db.rollback(a), Err(Error::Inactive));
    assert_eq!(
        &db.trace[3..],
        [Synced(a, CommitSeq(2)), Published(a, CommitSeq(2))]
    );
}

#[test]
fn ddl_has_its_own_sync_and_a_single_reply() {
    for failure in [Some(CommitSeq(1)), Some(CommitSeq(2)), None] {
        let mut db = Model::default();
        let a = db.begin();
        db.write(a, 1, Some(10)).unwrap();
        db.fail_sync_at = failure;
        let result = db.ddl(Some(a), Ok(Ddl::Create));
        let ddl = TxId(2);
        let one = CommitSeq(1);
        let two = CommitSeq(2);
        if failure == Some(one) {
            assert_eq!(result, Err(Error::SyncFailed));
            assert_eq!(db.trace, [SyncFailed(a, one)]);
            assert_eq!(db.published, CommitSeq(0));
            assert_eq!(db.catalog, Catalog::default());
            continue;
        }
        assert_eq!(&db.trace[..2], [Synced(a, one), Published(a, one)]);
        let r = db.begin();
        let snapshot = db.snapshot(r);
        assert_eq!(db.read(&snapshot, 1), Some(10));
        if failure == Some(two) {
            assert_eq!(result, Err(Error::SyncFailed));
            assert_eq!(&db.trace[2..], [SyncFailed(ddl, two)]);
            assert_eq!(db.published, one);
            assert_eq!(db.catalog, Catalog::default());
            continue;
        }
        result.unwrap();
        assert_eq!(
            &db.trace[2..],
            [Synced(ddl, two), Published(ddl, two), Replied(ddl)]
        );
        assert_eq!(
            db.catalog,
            Catalog {
                exists: true,
                schema_version: 1
            }
        );
        assert_eq!(db.published, two);
        db.ddl(None, Ok(Ddl::Drop)).unwrap();
        assert_eq!(
            db.catalog,
            Catalog {
                exists: false,
                schema_version: 2
            }
        );
    }
}
