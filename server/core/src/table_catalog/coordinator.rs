//! Порядок захвата для всех изменений — писатель базы, затем каталог.
//! На время записи и sync_all удерживается только писатель.
use super::{publication::Publication, Catalog, Session, TableCatalog, UNAVAILABLE};
use crate::{
    journal::file::{Journal, RECOVERY},
    storage::{Phase, Writer},
    Checkpoint, Error, Execution,
};
use std::{
    sync::{MutexGuard, RwLockWriteGuard, TryLockError},
    thread,
    time::Duration,
};

pub(super) enum Access<'a> {
    Write,
    Rollback,
    Dml(&'a Execution<'a>),
}

pub(super) enum Boundary {
    BeforeDdl,
    Final,
}

pub(super) struct WriteGuard<'a> {
    tables: &'a TableCatalog,
    session: Option<&'a Session>,
    writer: MutexGuard<'a, Writer>,
    // Поля уничтожаются по порядку, поэтому пауза не мешает следующим писателям.
    #[cfg(any(test, feature = "journal-test"))]
    pauses: Pauses,
}

#[cfg(any(test, feature = "journal-test"))]
#[derive(Default)]
struct Pauses(Vec<crate::journal_test::PendingStop>);

#[cfg(any(test, feature = "journal-test"))]
impl Drop for Pauses {
    fn drop(&mut self) {
        if !thread::panicking() {
            for stop in self.0.drain(..) {
                stop.wait();
            }
        }
    }
}

impl Session {
    pub(super) fn writer(&self, access: Access<'_>) -> Result<WriteGuard<'_>, Error> {
        let lock = self.writer_lock();
        let writer = if let Access::Dml(execution) = access {
            loop {
                match lock.try_lock() {
                    Ok(guard) => break guard,
                    Err(TryLockError::Poisoned(_)) => return Err(RECOVERY),
                    Err(TryLockError::WouldBlock) => {
                        execution.check(Checkpoint::Wait)?;
                        thread::park_timeout(Duration::from_millis(10));
                        execution.check(Checkpoint::Wait)?;
                    }
                }
            }
        } else {
            lock.lock().map_err(|_| RECOVERY)?
        };
        if !(matches!(access, Access::Rollback) && matches!(writer.journal, Journal::Legacy)) {
            writer.require_writable()?;
        }
        Ok(WriteGuard {
            tables: self.tables(),
            session: Some(self),
            writer,
            #[cfg(any(test, feature = "journal-test"))]
            pauses: Pauses::default(),
        })
    }

    #[cfg(any(test, feature = "journal-test"))]
    pub fn journal_position(&self) -> Result<(u64, u64), Error> {
        let position = self.tables().0.read().map_err(|_| UNAVAILABLE)?.position;
        Ok((position.seq, position.lsn))
    }
}

impl<'a> WriteGuard<'a> {
    pub(super) fn metadata(
        tables: &'a TableCatalog,
        writer: MutexGuard<'a, Writer>,
        session: Option<&'a Session>,
    ) -> Self {
        Self {
            tables,
            writer,
            session,
            #[cfg(any(test, feature = "journal-test"))]
            pauses: Pauses::default(),
        }
    }

    pub(super) fn catalog(&self) -> Result<RwLockWriteGuard<'a, Catalog>, Error> {
        self.tables.0.write().map_err(|_| UNAVAILABLE)
    }

    // Проверяем поддержку пакетов до BeforeDdl,
    // но уже после проверки состояния писателя и заголовка базы.
    pub(super) fn require_package_support(&self, has_functions: bool) -> Result<(), Error> {
        match &self.writer.journal {
            Journal::Temporary if has_functions => Err(Error("PACKAGE_FUNCTION_DISABLED")),
            Journal::Temporary => Ok(()),
            Journal::Disk(file) if !has_functions && file.version.packages() => Ok(()),
            _ => Err(Error("UNSUPPORTED_JOURNAL_METADATA")),
        }
    }

    pub(super) fn commit(&mut self, boundary: Boundary) -> Result<(), Error> {
        let mut catalog = self.catalog()?;
        let id = self.session.ok_or(UNAVAILABLE)?.id();
        if let Some(publication) = catalog.prepare_commit(id)? {
            self.install(catalog, publication, boundary)
        } else {
            catalog.finish(id);
            Ok(())
        }
    }

    pub(super) fn install(
        &mut self,
        mut catalog: RwLockWriteGuard<'a, Catalog>,
        publication: Publication,
        _boundary: Boundary,
    ) -> Result<(), Error> {
        let Writer { journal, phase } = &mut *self.writer;
        let Journal::Disk(file) = journal else {
            catalog.publish(publication);
            return Ok(());
        };
        let group = publication.disk_group()?;
        *phase = Phase::Writing;
        if file.position() != Some(publication.start) || catalog.position != publication.start {
            return Err(RECOVERY);
        }
        drop(catalog);
        let end = file.append(
            group,
            #[cfg(any(test, feature = "journal-test"))]
            self.session.and_then(|s| s.request),
        )?;
        if end != publication.end {
            return Err(RECOVERY);
        }
        #[cfg(any(test, feature = "journal-test"))]
        let (probe, tx) = (file.probe.clone(), group.tx);
        let mut catalog = self.catalog()?;
        catalog.publish(publication);
        self.writer.phase = Phase::Ready;
        #[cfg(any(test, feature = "journal-test"))]
        {
            let attempt = probe
                .attempt(tx, end.seq)
                .for_request(self.session.and_then(|s| s.request));
            if let Some(stop) = attempt.mark(crate::journal_test::Step::Published) {
                self.pauses.0.push(stop);
            }
            if matches!(_boundary, Boundary::Final) {
                if let Some(session) = self.session {
                    *session.published.lock().unwrap() = Some((tx, end.seq));
                }
            }
        }
        Ok(())
    }
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        // Даже если append уже продвинул файловую границу, после ошибки
        // установки или паники не даём следующему писателю продолжить.
        if matches!(self.writer.phase, Phase::Writing) || thread::panicking() {
            self.writer.require_recovery(self.tables);
        }
    }
}

impl Writer {
    pub(crate) fn require_recovery(&mut self, tables: &super::TableCatalog) {
        self.phase = Phase::RecoveryRequired;
        let mut catalog = tables.0.write().unwrap_or_else(|e| e.into_inner());
        catalog.active.clear();
        catalog.locks.abort_all();
    }
}
