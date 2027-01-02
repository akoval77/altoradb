//! Состояние одной базы под блокировкой каталога. Владение записью
//! переживает запрос, сама блокировка — только исполнение оператора.
use super::coordinator::{Access, Boundary};
use super::locks::{Decision, Resource, Wait};
use super::publication::Publication;
use super::{Catalog, Name, Privilege, Rows, Table, TableId, UNAVAILABLE};
use crate::parser::tx::{self, Command};
use crate::rows::{Changes, Delta, Stamp, Undo};
use crate::{Checkpoint, Error, Execution, Session, SessionId};
use std::borrow::Cow;
use std::collections::HashMap;

/// Граница одного оператора. Чтение без транзакции не выдаёт TxId.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadView {
    published: u64,
    own: Option<(u64, u64)>,
}

impl ReadView {
    // После слияния каждая оставшаяся версия должна входить в снимок.
    pub(crate) fn check(self, stamp: Stamp) -> Result<(), Error> {
        let visible = match self.own {
            Some((author, change)) if author == stamp.author => stamp.change <= change,
            _ => stamp.commit.is_some_and(|seq| seq <= self.published),
        };
        if visible {
            Ok(())
        } else {
            Err(UNAVAILABLE)
        }
    }
}

pub(crate) enum Target<'a> {
    Name(&'a Name),
    Plan(&'a Table),
}

#[derive(Default)]
pub(super) struct Transaction {
    id: u64,
    change: u64,
    deltas: HashMap<TableId, Delta>,
    undo: Vec<Entry>,
    points: Vec<(String, usize)>,
}

impl Transaction {
    pub(super) fn has_writes(&self) -> bool {
        !self.undo.is_empty()
    }
}

enum Applied {
    Done,
    Wait(Wait),
    Auto(Publication),
}

struct Entry {
    table: TableId,
    rows: Undo,
    resources: Vec<Resource>,
}

pub(super) fn next(n: u64) -> Result<u64, Error> {
    n.checked_add(1).ok_or(Error("ID_EXHAUSTED"))
}

impl Catalog {
    pub(super) fn visible(
        &self,
        session: SessionId,
        table: TableId,
    ) -> Result<(Cow<'_, Rows>, ReadView), Error> {
        let active = self.active.get(&session);
        let view = ReadView {
            published: self.position.seq,
            own: active.map(|tx| (tx.id, tx.change)),
        };
        let committed = &self.rows.get(&table).ok_or(UNAVAILABLE)?.committed;
        let rows = match active.and_then(|tx| tx.deltas.get(&table)) {
            Some(delta) => Cow::Owned(committed.merge(table, delta, None)?),
            None => Cow::Borrowed(committed),
        };
        Ok((rows, view))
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

    // Пока каталог закрыт для записи, либо применяем оператор целиком,
    // либо регистрируем одно ожидание без захвата части ресурсов.
    fn try_apply(
        &mut self,
        session: &Session,
        table: &Table,
        mut changes: Changes,
        execution: &Execution<'_>,
    ) -> Result<Applied, Error> {
        let id = session.id();
        let active = self.active.get(&id);
        let resources = std::mem::take(&mut changes.resources);
        let grant = match self.locks.request(id, active.map(|tx| tx.id), resources)? {
            Decision::Wait(wait) => return Ok(Applied::Wait(wait)),
            Decision::Ready(grant) => grant,
        };
        if changes.duplicate {
            return Err(Error("DUPLICATE_KEY"));
        }
        let next_row = changes.next.ok_or(Error("ID_EXHAUSTED"))?;
        if changes.edits.is_empty() {
            execution.check_flag(Checkpoint::Apply)?;
            return Ok(Applied::Done);
        }

        if !session.manual {
            drop(grant);
            let publication = self.prepare_auto(table, changes, next_row)?;
            return Ok(Applied::Auto(publication));
        }

        let (author, change) = match active {
            Some(tx) => (tx.id, next(tx.change)?),
            None => (next(self.last_tx)?, 1),
        };
        let stamp = Stamp {
            author,
            change,
            commit: None,
        };
        let stored = self.rows.get_mut(&table.id).ok_or(UNAVAILABLE)?;
        execution.check_flag(Checkpoint::Apply)?;
        let resources = grant.acquire(author)?;
        // После выдачи прав ни одна проверка больше не может отказать.
        self.last_tx = self.last_tx.max(author);
        let tx = self.active.entry(id).or_insert_with(|| Transaction {
            id: author,
            ..Default::default()
        });
        let delta = tx
            .deltas
            .entry(table.id)
            .or_insert_with(|| Delta::new(table));
        stored.next = next_row;
        tx.undo.push(Entry {
            table: table.id,
            rows: delta.apply(changes, stamp),
            resources,
        });
        tx.change = change;
        Ok(Applied::Done)
    }

    pub(super) fn finish(&mut self, session: SessionId) {
        let tx = self.active.remove(&session);
        self.locks.finish(session, tx.map(|tx| tx.id));
    }

    pub(super) fn prepare_commit(&self, session: SessionId) -> Result<Option<Publication>, Error> {
        let Some(tx) = self.active.get(&session).filter(|tx| !tx.deltas.is_empty()) else {
            return Ok(None);
        };
        let mut tables = Vec::with_capacity(tx.deltas.len());
        for (&id, delta) in &tx.deltas {
            let next = self.rows.get(&id).ok_or(UNAVAILABLE)?.next;
            tables.push((id, delta, next));
        }
        self.prepare_rows(tx.id, Some(session), tables).map(Some)
    }

    // Существующая транзакция без записей может содержать точки клиента.
    pub(super) fn call_mark(&self, session: SessionId) -> Option<(u64, usize)> {
        self.active.get(&session).map(|tx| (tx.id, tx.undo.len()))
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
        let keep = tx.points[index].1;
        self.undo_to(session, keep)
    }

    fn undo_to(&mut self, session: SessionId, keep: usize) -> Result<(), Error> {
        let tx = self.active.get_mut(&session).ok_or(UNAVAILABLE)?;
        if keep > tx.undo.len() || tx.points.last().is_some_and(|&(_, pos)| pos > keep) {
            return Err(UNAVAILABLE);
        }
        // Номера изменений и строк уже выданы и повторно не используются.
        for entry in tx.undo.drain(keep..).rev() {
            let delta = tx.deltas.get_mut(&entry.table).unwrap();
            delta.undo(entry.rows);
            self.locks.release(session, tx.id, &entry.resources);
            if delta.is_empty() {
                tx.deltas.remove(&entry.table);
            }
        }
        Ok(())
    }
}

impl Session {
    /// Вызов не управляет транзакцией и не занимает именованную точку.
    /// Успех оставляет все изменения клиенту, включая решение о фиксации.
    pub(crate) fn with_call_rollback<T, E>(
        &mut self,
        at_call: impl Fn(Error) -> E,
        run: impl FnOnce(&mut Self) -> Result<T, E>,
    ) -> Result<T, E> {
        if !self.manual {
            return Err(at_call(Error("TX_DISABLED")));
        }
        let mark = self.call_mark().map_err(&at_call)?;
        let result = run(self);
        if result.is_err() {
            self.rollback_call(mark).map_err(at_call)?;
        }
        result
    }

    pub(super) fn call_mark(&self) -> Result<Option<(u64, usize)>, Error> {
        Ok(self
            .tables()
            .0
            .read()
            .map_err(|_| UNAVAILABLE)?
            .call_mark(self.id()))
    }

    fn rollback_call(&self, mark: Option<(u64, usize)>) -> Result<(), Error> {
        // Если до записи не дошли, не ждём писателя. После отмены запроса
        // сам откат выполняем без повторной проверки флага отмены.
        if self.call_mark()? == mark {
            return Ok(());
        }
        let writer = self.writer(Access::Rollback)?;
        let mut catalog = writer.catalog()?;
        let id = self.id();
        if let Some((tx, keep)) = mark {
            if catalog.active.get(&id).map(|active| active.id) != Some(tx) {
                return Err(UNAVAILABLE);
            }
            catalog.undo_to(id, keep)
        } else {
            catalog.undo_to(id, 0)?;
            catalog.finish(id);
            Ok(())
        }
    }

    /// Собирает статистику вторичного индекса по подтверждённым строкам.
    /// Требует SELECT и отсутствия своих незавершённых изменений этой таблицы.
    /// Статистика хранится только в памяти, до первой публикации изменений строк.
    pub fn collect_stats(&self, table: &Table) -> Result<crate::TableStats, Error> {
        let writer = self.writer(Access::Write)?;
        let mut catalog = writer.catalog()?;
        catalog.authorized(table, self.principal_id(), Privilege::Select)?;
        if catalog
            .active
            .get(&self.id())
            .is_some_and(|tx| tx.deltas.contains_key(&table.id))
        {
            return Err(Error("PENDING_CHANGES"));
        }
        catalog
            .rows
            .get_mut(&table.id)
            .ok_or(UNAVAILABLE)?
            .committed
            .collect_stats()
    }

    /// Включает ручную фиксацию до закрытия сессии. Повторный вызов безопасен.
    pub fn enable_transactions(&mut self) {
        self.manual = true;
    }

    /// Есть ли изменения, которые сессия ещё может откатить.
    /// Точки сохранения без изменений не удерживают право записи.
    pub fn has_pending_writes(&self) -> Result<bool, Error> {
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        Ok(catalog
            .active
            .get(&self.id())
            .is_some_and(Transaction::has_writes))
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
        let access = match cmd {
            Command::Rollback | Command::RollbackTo(_) => Access::Rollback,
            _ => Access::Write,
        };
        let mut writer = self.writer(access)?;
        let id = self.id();
        match cmd {
            Command::Commit => writer.commit(Boundary::Final)?,
            Command::Rollback => writer.catalog()?.finish(id),
            Command::RollbackTo(name) => writer.catalog()?.rollback_to(id, &name)?,
            Command::Savepoint(name) => {
                let mut catalog = writer.catalog()?;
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
        action: Privilege,
        execution: &Execution<'_>,
        prepare: impl Fn(&Table, &Rows, ReadView, usize) -> Result<(T, Changes), Error>,
    ) -> Result<T, Error> {
        let mut writer = self.writer(Access::Dml(execution))?;
        let mut catalog = writer.catalog()?;
        let table = match target {
            Target::Name(name) => catalog.lookup(name, self.principal_id(), action)?,
            Target::Plan(plan) => catalog.authorized(plan, self.principal_id(), action)?,
        }
        .clone();
        loop {
            let (rows, view) = catalog.visible(self.id(), table.id)?;
            let next = catalog.rows.get(&table.id).ok_or(UNAVAILABLE)?.next;
            let (result, changes) = prepare(&table, &rows, view, next)?;
            drop(rows);
            let wait = match catalog.try_apply(self, &table, changes, execution)? {
                Applied::Done => return Ok(result),
                Applied::Auto(publication) => {
                    execution.check_flag(Checkpoint::Apply)?;
                    writer.install(catalog, publication, Boundary::Final)?;
                    return Ok(result);
                }
                Applied::Wait(wait) => wait,
            };
            drop(catalog);
            drop(writer);
            drop(result);
            wait.wait(
                || execution.check(Checkpoint::Wait),
                |w| {
                    let writer = self.writer(Access::Write)?;
                    writer.catalog()?.locks.cancel(w);
                    Ok(())
                },
            )?;
            writer = self.writer(Access::Dml(execution))?;
            execution.check_flag(Checkpoint::Change)?;
            catalog = writer.catalog()?;
            // В том числе для прямого INSERT по имени сохраняем первое определение.
            catalog.authorized(&table, self.principal_id(), action)?;
        }
    }

    /// Внутренняя очистка перед закрытием соединения, в том числе после отказа WAL.
    pub fn close_transaction(&mut self) {
        if self.manual {
            let _writer = self.writer_lock().lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(mut catalog) = self.tables().0.write() {
                catalog.finish(self.id());
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close_transaction();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Instance, Value::Number};

    fn counters(s: &Session) -> (u64, u64) {
        let catalog = s.tables().0.read().unwrap();
        (catalog.position.seq, catalog.position.schema_version)
    }

    fn stage_update(s: &mut Session, key: i64, value: i64) {
        let plan = s.prepare_dml("update t set v=:v where id=:id").unwrap();
        assert_eq!(s.execute_dml(&plan, &[Number(value), Number(key)]), Ok(1));
    }

    #[test]
    fn independent_edits_merge_in_either_commit_order() {
        for b_first in [true, false] {
            for commit_a in [true, false] {
                for commit_b in [true, false] {
                    verify_independent_edits(b_first, commit_a, commit_b);
                }
            }
        }
    }

    fn verify_independent_edits(b_first: bool, commit_a: bool, commit_b: bool) {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.execute_ddl("create table t (id number primary key, v number)")
            .unwrap();
        let t = a.table("t").unwrap();
        let one = a
            .execute_insert("insert into t values (1,10)", &[])
            .unwrap();
        let two = a
            .execute_insert("insert into t values (2,20)", &[])
            .unwrap();
        a.enable_transactions();
        b.enable_transactions();
        stage_update(&mut a, 1, 11);
        stage_update(&mut b, 2, 22);
        let check = |s: &Session, v1, v2| {
            let expected = [[Number(1), Number(v1)], [Number(2), Number(v2)]];
            let snapshot = s.row_snapshot(&t).unwrap();
            assert_eq!(snapshot.scan().collect::<Vec<_>>(), expected);
            for (id, row) in [one, two].into_iter().zip(expected) {
                assert_eq!(s.row_by_key(&t, &row[0]).unwrap(), Some((id, row.to_vec())));
            }
        };
        check(&a, 11, 20);
        check(&b, 10, 22);
        let final_a = if commit_a { 11 } else { 10 };
        let final_b = if commit_b { 22 } else { 20 };
        let (first, second, previous, visible, commit_first, commit_second) = if b_first {
            (&mut b, &mut a, [11, 20], [11, final_b], commit_b, commit_a)
        } else {
            (&mut a, &mut b, [10, 22], [final_a, 22], commit_a, commit_b)
        };
        let finish = |s: &mut Session, commit: bool| {
            if commit {
                s.commit().unwrap()
            } else {
                s.rollback().unwrap()
            }
        };
        let sql = "select v from t order by id";
        let plan = second.prepare(sql).unwrap();
        let old = second.execute(plan, &[]).unwrap();
        finish(first, commit_first);
        check(second, visible[0], visible[1]);
        let another = second.prepare_additional(sql).unwrap();
        let fresh = second.execute(another, &[]).unwrap();
        assert_eq!(
            second.fetch(fresh, 2).unwrap(),
            visible.map(|v| [Number(v)])
        );
        finish(second, commit_second);
        check(first, final_a, final_b);
        assert_eq!(second.fetch(old, 2).unwrap(), previous.map(|v| [Number(v)]));
    }

    #[test]
    fn undo_first_edit_follows_new_publications_and_keeps_prior_edits() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.execute_ddl("create table t (id number primary key, v number)")
            .unwrap();
        let t = a.table("t").unwrap();
        let first = a
            .execute_insert("insert into t values (1,10)", &[])
            .unwrap();
        a.execute_insert("insert into t values (2,20)", &[])
            .unwrap();
        a.enable_transactions();
        b.enable_transactions();
        stage_update(&mut a, 1, 11);
        a.savepoint("keep").unwrap();
        stage_update(&mut a, 1, 12);
        stage_update(&mut a, 2, 23);
        a.rollback_to("keep").unwrap();
        stage_update(&mut b, 2, 22);
        b.commit().unwrap();
        let delete = a.prepare_dml("delete from t where v = 22").unwrap();
        assert_eq!(a.execute_dml(&delete, &[]), Ok(1));
        assert_eq!(a.explain("select * from t").unwrap()[0].estimated_rows, 1);
        assert_eq!(a.row_by_key(&t, &Number(2)).unwrap(), None);
        a.commit().unwrap();
        assert_eq!(b.row_by_key(&t, &Number(2)).unwrap(), None);
        assert_eq!(
            b.row_by_key(&t, &Number(1)).unwrap(),
            Some((first, vec![Number(1), Number(11)]))
        );
    }

    #[test]
    fn conflicting_publication_preserves_all_tables_savepoint_and_locks() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut a = db.open_session().unwrap();
        let mut b = db.open_session().unwrap();
        a.execute_ddl("create table t (id number primary key)")
            .unwrap();
        a.execute_ddl("create table u (id number)").unwrap();
        let t = a.table("t").unwrap();
        let u = a.table("u").unwrap();
        a.enable_transactions();
        a.execute_insert("insert into u values (9)", &[]).unwrap();
        a.savepoint("keep").unwrap();
        let lost = a.execute_insert("insert into t values (1)", &[]).unwrap();
        // Имитируем публикацию того же ключа в обход проверки прав.
        let winner = {
            let mut catalog = b.tables().0.write().unwrap();
            let stored = &catalog.rows[&t.id];
            let (id, mut changes) = stored
                .committed
                .insert(&t, &[Number(1)], stored.next)
                .unwrap();
            changes.resources.clear();
            let Applied::Auto(publication) = catalog
                .try_apply(&b, &t, changes, &Execution::default())
                .unwrap()
            else {
                panic!()
            };
            catalog.publish(publication);
            id
        };
        assert_ne!(winner, lost);
        let before = counters(&b);
        assert_eq!(a.commit(), Err(Error("DUPLICATE_KEY")));
        assert_eq!(counters(&b), before);
        assert_eq!(b.row_snapshot(&u).unwrap().scan().len(), 0);
        assert_eq!(a.row_snapshot(&u).unwrap().scan().len(), 1);
        assert_eq!(b.execute_ddl("drop table u"), Err(Error("WRITE_BUSY")));
        a.rollback_to("keep").unwrap();
        a.commit().unwrap();
        assert_eq!(b.row_snapshot(&u).unwrap().scan().len(), 1);
        assert_eq!(
            b.row_by_key(&t, &Number(1)).unwrap(),
            Some((winner, vec![Number(1)]))
        );
    }

    #[test]
    fn read_view_rejects_future_and_foreign_uncommitted_versions() {
        let view = ReadView {
            published: 5,
            own: Some((8, 2)),
        };
        let own = Stamp {
            author: 8,
            change: 2,
            commit: None,
        };
        assert_eq!(view.check(own), Ok(()));
        assert_eq!(view.check(Stamp { change: 3, ..own }), Err(UNAVAILABLE));
        let other = Stamp { author: 4, ..own };
        assert_eq!(view.check(other), Err(UNAVAILABLE));
        assert_eq!(
            view.check(Stamp {
                commit: Some(6),
                ..other
            }),
            Err(UNAVAILABLE)
        );
        assert_eq!(
            view.check(Stamp {
                commit: Some(5),
                ..other
            }),
            Ok(())
        );
        assert_eq!(ReadView { own: None, ..view }.check(own), Err(UNAVAILABLE));
    }

    #[test]
    fn reads_and_cursor_cleanup_do_not_allocate_transaction_or_commit_ids() {
        let db = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = db.open_session().unwrap();
        s.enable_transactions();
        s.execute_ddl("create table t (n number)").unwrap();
        let stmt = s.prepare("select * from t").unwrap();
        let (cursor, _) = s.analyze(stmt, &[]).unwrap();
        assert!(s.fetch(cursor, 1).unwrap().is_empty());
        assert!(s.close_cursor(cursor));
        let catalog = s.tables().0.read().unwrap();
        assert_eq!((catalog.last_tx, catalog.position.seq), (1, 1));
        assert!(catalog.active.is_empty());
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
        a.tables().0.write().unwrap().position.seq = u64::MAX;
        assert_eq!(a.execute_ddl("drop table t"), Err(Error("ID_EXHAUSTED")));
        assert_eq!(a.commit(), Err(Error("ID_EXHAUSTED")));
        assert_eq!(counters(&a), (u64::MAX, 3));
        a.rollback_to("pt").unwrap();
        assert_eq!(a.row_snapshot(&t).unwrap().scan().len(), 4);
        assert_eq!(b.row_snapshot(&t).unwrap().scan().len(), 3);
        assert_eq!(b.execute_insert(insert, &[]), Err(Error("ID_EXHAUSTED")));
        a.rollback().unwrap();
        assert_eq!(b.execute_insert(insert, &[]), Err(Error("ID_EXHAUSTED")));
        assert_eq!(a.row_snapshot(&t).unwrap().scan().len(), 3);
    }
}

#[cfg(test)]
mod calls;
