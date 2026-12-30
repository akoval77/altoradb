//! Состояние одной базы под блокировкой каталога. Владение записью
//! переживает запрос, сама блокировка — только исполнение оператора.
use super::{Catalog, Name, Rows, Table, TableId, NO_TABLE, UNAVAILABLE};
use crate::parser::tx::{self, Command};
use crate::rows::{Changes, Stamp, Undo};
use crate::{Error, Session, SessionId};
use std::collections::HashMap;

pub(crate) enum Target<'a> {
    Name(&'a Name),
    Plan(&'a Table),
}

#[derive(Default)]
pub(super) struct Transaction {
    id: u64,
    change: u64,
    working: HashMap<TableId, Rows>,
    undo: Vec<Entry>,
    points: Vec<(String, usize)>,
}

struct Entry {
    table: TableId,
    first: bool,
    rows: Undo,
}

pub(super) struct Publication {
    tx: u64,
    seq: u64,
}

fn next(n: u64) -> Result<u64, Error> {
    n.checked_add(1).ok_or(Error("ID_EXHAUSTED"))
}

impl Catalog {
    pub(super) fn visible(&self, session: SessionId, table: TableId) -> Result<&Rows, Error> {
        self.active
            .get(&session)
            .and_then(|tx| tx.working.get(&table))
            .or_else(|| self.rows.get(&table).map(|stored| &stored.committed))
            .ok_or(UNAVAILABLE)
    }

    pub(super) fn check_writer(&self, session: SessionId) -> Result<(), Error> {
        if self.writer.is_some_and(|owner| owner != session) {
            return Err(Error("WRITE_BUSY"));
        }
        Ok(())
    }

    fn transaction(&mut self, session: SessionId) -> Result<&mut Transaction, Error> {
        use std::collections::hash_map::Entry;
        Ok(match self.active.entry(session) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                self.last_tx = next(self.last_tx)?;
                entry.insert(Transaction {
                    id: self.last_tx,
                    ..Default::default()
                })
            }
        })
    }

    // Для DDL и Auto нужна отдельная транзакция на каждый оператор.
    pub(super) fn prepare_publication(
        &self,
        active: Option<&Transaction>,
    ) -> Result<Publication, Error> {
        let tx = match active {
            Some(tx) => {
                // DROP не может пройти, пока занят писатель. Проверяем все
                // назначения до публикации первой таблицы.
                if tx.working.keys().any(|id| !self.rows.contains_key(id)) {
                    return Err(UNAVAILABLE);
                }
                tx.id
            }
            None => next(self.last_tx)?,
        };
        Ok(Publication {
            tx,
            seq: next(self.published)?,
        })
    }

    pub(super) fn publish(&mut self, publication: Publication) {
        // Пока писатель работал, другие сессии могли создать точки.
        self.last_tx = self.last_tx.max(publication.tx);
        self.published = publication.seq;
    }

    fn apply(&mut self, session: &Session, table: &Table, changes: Changes) -> Result<(), Error> {
        if changes.edits.is_empty() {
            return Ok(());
        }
        let id = session.id();
        if !session.manual {
            let publication = self.prepare_publication(None)?;
            let stamp = Stamp {
                author: publication.tx,
                change: 1,
                commit: Some(publication.seq),
            };
            let stored = self.rows.get_mut(&table.id).ok_or(UNAVAILABLE)?;
            stored.next = changes.next;
            stored.committed.apply(table, changes, stamp);
            self.publish(publication);
            return Ok(());
        }

        let tx = self.transaction(id)?;
        let stamp = Stamp {
            author: tx.id,
            change: next(tx.change)?,
            commit: None,
        };
        let stored = self.rows.get_mut(&table.id).ok_or(UNAVAILABLE)?;
        let tx = self.active.get_mut(&id).ok_or(UNAVAILABLE)?;
        let first = !tx.working.contains_key(&table.id);
        let rows = tx
            .working
            .entry(table.id)
            .or_insert_with(|| stored.committed.clone());
        stored.next = changes.next;
        tx.undo.push(Entry {
            table: table.id,
            first,
            rows: rows.apply(table, changes, stamp),
        });
        tx.change = stamp.change;
        self.writer = Some(id);
        Ok(())
    }

    fn finish(&mut self, session: SessionId) -> Option<Transaction> {
        if self.writer == Some(session) {
            self.writer = None;
        }
        self.active.remove(&session)
    }

    pub(super) fn commit(&mut self, session: SessionId) -> Result<(), Error> {
        if self.writer != Some(session) {
            self.finish(session);
            return Ok(());
        }
        let tx = self.active.get(&session).ok_or(UNAVAILABLE)?;
        let publication = self.prepare_publication(Some(tx))?;
        let tx = self.finish(session).ok_or(UNAVAILABLE)?;
        for (table, mut rows) in tx.working {
            rows.publish(tx.id, tx.change, publication.seq);
            if let Some(stored) = self.rows.get_mut(&table) {
                stored.committed = rows;
            }
        }
        self.publish(publication);
        Ok(())
    }

    fn rollback_to(&mut self, session: SessionId, name: &str) -> Result<(), Error> {
        let missing = Error("NO_SAVEPOINT");
        let tx = self.active.get_mut(&session).ok_or(missing)?;
        let index = tx
            .points
            .iter()
            .position(|(n, _)| n == name)
            .ok_or(missing)?;
        tx.points.truncate(index + 1);
        for entry in tx.undo.drain(tx.points[index].1..).rev() {
            if entry.first {
                tx.working.remove(&entry.table);
            } else if let Some(rows) = tx.working.get_mut(&entry.table) {
                rows.undo(entry.rows);
            }
        }
        if tx.undo.is_empty() && self.writer == Some(session) {
            self.writer = None;
        }
        Ok(())
    }
}

impl Session {
    /// Включает ручную фиксацию до закрытия сессии. Повторный вызов безопасен.
    pub fn enable_transactions(&mut self) {
        self.manual = true;
    }

    /// Исполняет одну команду управления транзакцией без слота плана.
    pub fn execute_tx(&mut self, sql: &str) -> Result<(), Error> {
        self.run_tx(|| tx::parse(sql))
    }

    /// Публикует все изменения сессии, сохраняя открытые курсоры.
    pub fn commit(&mut self) -> Result<(), Error> {
        self.run_tx(|| Ok(Command::Commit))
    }

    /// Отменяет все изменения и точки текущей транзакции.
    pub fn rollback(&mut self) -> Result<(), Error> {
        self.run_tx(|| Ok(Command::Rollback))
    }

    /// Создаёт или переносит именованную точку сохранения.
    pub fn savepoint(&mut self, name: &str) -> Result<(), Error> {
        self.run_tx(|| tx::name(name).map(Command::Savepoint))
    }

    /// Отменяет изменения и точки после указанной, сохраняя её саму.
    pub fn rollback_to(&mut self, name: &str) -> Result<(), Error> {
        self.run_tx(|| tx::name(name).map(Command::RollbackTo))
    }

    fn run_tx(&self, parse: impl FnOnce() -> Result<Command, Error>) -> Result<(), Error> {
        if !self.manual {
            return Err(Error("TX_DISABLED"));
        }
        let cmd = parse()?;
        let mut catalog = self.tables().0.write().map_err(|_| UNAVAILABLE)?;
        let id = self.id();
        match cmd {
            Command::Commit => catalog.commit(id)?,
            Command::Rollback => {
                catalog.finish(id);
            }
            Command::RollbackTo(name) => catalog.rollback_to(id, &name)?,
            Command::Savepoint(name) => {
                let tx = catalog.transaction(id)?;
                tx.points.retain(|(old, _)| *old != name);
                if tx.points.len() >= 256 {
                    return Err(Error("SAVEPOINT_LIMIT"));
                }
                tx.points.push((name, tx.undo.len()));
            }
        }
        Ok(())
    }

    pub(crate) fn write_rows<T>(
        &self,
        target: Target<'_>,
        prepare: impl FnOnce(&Table, &Rows, usize) -> Result<(T, Changes), Error>,
    ) -> Result<T, Error> {
        let mut catalog = self.tables().0.write().map_err(|_| UNAVAILABLE)?;
        catalog.check_writer(self.id())?;
        let table = match target {
            Target::Name(name) => catalog.tables.get(name).ok_or(NO_TABLE)?,
            Target::Plan(plan) => catalog.current(plan)?,
        }
        .clone();
        let rows = catalog.visible(self.id(), table.id)?;
        let next = catalog.rows.get(&table.id).ok_or(UNAVAILABLE)?.next;
        let (result, changes) = prepare(&table, rows, next)?;
        catalog.apply(self, &table, changes)?;
        Ok(result)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.manual {
            if let Ok(mut catalog) = self.tables().0.write() {
                catalog.finish(self.id());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Instance};

    fn counters(s: &Session) -> (u64, u64) {
        let catalog = s.tables().0.read().unwrap();
        (catalog.published, catalog.version)
    }

    #[test]
    fn ddl_publication_sequence_and_failure_before_commit() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.enable_transactions();
        a.execute_ddl("create table t (n number)").unwrap();
        let t = a.table("t").unwrap();
        let insert = "insert into t values (1)";
        assert_eq!(counters(&a), (1, 1));
        a.execute_insert(insert, &[]).unwrap();
        a.execute_ddl("create table u (n number)").unwrap();
        assert_eq!(counters(&a), (3, 2));
        a.execute_insert(insert, &[]).unwrap();
        assert!(a.execute_ddl("create table u (n number)").is_err());
        assert_eq!(counters(&a), (4, 2));
        a.execute_insert(insert, &[]).unwrap();
        a.execute_ddl("drop table u").unwrap();
        a.commit().unwrap();
        a.rollback().unwrap();
        assert_eq!(counters(&a), (6, 3));
        a.execute_insert(insert, &[]).unwrap();
        a.savepoint("pt").unwrap();
        a.tables().0.write().unwrap().published = u64::MAX;
        assert_eq!(a.execute_ddl("drop table t"), Err(Error("ID_EXHAUSTED")));
        assert_eq!(a.commit(), Err(Error("ID_EXHAUSTED")));
        assert_eq!(counters(&a), (u64::MAX, 3));
        a.rollback_to("pt").unwrap();
        assert_eq!(a.row_snapshot(&t).unwrap().scan().len(), 4);
        assert_eq!(b.row_snapshot(&t).unwrap().scan().len(), 3);
        assert_eq!(b.execute_insert(insert, &[]), Err(Error("WRITE_BUSY")));
        a.rollback().unwrap();
        assert_eq!(b.execute_insert(insert, &[]), Err(Error("ID_EXHAUSTED")));
        assert_eq!(a.row_snapshot(&t).unwrap().scan().len(), 3);
    }
}
