//! Один экземпляр на каталог. Проверка, выдача и снятие прав проходят
//! под записью каталога. Только Wait переживает выход из этой секции.

use super::{TableId, UNAVAILABLE};
use crate::{Error, RowId, SessionId, Value};
use std::collections::{hash_map::Entry, HashMap};
use std::sync::{Arc, OnceLock};
use std::thread::{self, Thread};
use std::time::Duration;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) enum Resource {
    Row(RowId),
    Key(TableId, Value),
}

type Owner = (SessionId, u64);

#[derive(Default)]
pub(super) struct Locks {
    owners: HashMap<Resource, Owner>,
    waiters: HashMap<SessionId, Edge>,
}

struct Edge {
    active: Option<u64>,
    resource: Resource,
    owner: Owner,
    signal: Arc<Signal>,
}

#[must_use]
pub(super) enum Decision<'a> {
    Ready(Grant<'a>),
    Wait(Wait),
}

pub(super) struct Grant<'a> {
    locks: &'a mut Locks,
    session: SessionId,
    active: Option<u64>,
    resources: Vec<Resource>,
}

impl Grant<'_> {
    /// После успешной проверки изменений Manual сохраняет результат в undo.
    /// При ошибке или в Auto достаточно отбросить Grant без захвата.
    pub(super) fn acquire(self, tx: u64) -> Result<Vec<Resource>, Error> {
        if self.active.is_some_and(|id| id != tx) {
            return Err(UNAVAILABLE);
        }
        let owner = (self.session, tx);
        let mut new = Vec::new();
        for resource in self.resources {
            if let Entry::Vacant(slot) = self.locks.owners.entry(resource) {
                new.push(slot.key().clone());
                slot.insert(owner);
            }
        }
        Ok(new)
    }
}

impl Locks {
    /// До первого успешного DML достаточно идентификатора сессии.
    pub(super) fn request(
        &mut self,
        session: SessionId,
        active: Option<u64>,
        resources: Vec<Resource>,
    ) -> Result<Decision<'_>, Error> {
        if self.waiters.contains_key(&session) {
            return Err(UNAVAILABLE);
        }
        for resource in &resources {
            let Some(&owner) = self.owners.get(resource) else {
                continue;
            };
            if owner.0 == session {
                if active != Some(owner.1) {
                    return Err(UNAVAILABLE);
                }
                continue;
            }
            // Граф ацикличен до добавления ребра, исходящее ребро одно.
            let mut current = owner;
            while let Some(edge) = self.waiters.get(&current.0) {
                if edge.active != Some(current.1) {
                    return Err(UNAVAILABLE);
                }
                current = edge.owner;
                if current.0 == session {
                    return Err(Error("DEADLOCK"));
                }
            }
            let signal = Arc::new(Signal {
                thread: thread::current(),
                result: OnceLock::new(),
            });
            self.waiters.insert(
                session,
                Edge {
                    active,
                    resource: resource.clone(),
                    owner,
                    signal: signal.clone(),
                },
            );
            return Ok(Decision::Wait(Wait { session, signal }));
        }
        Ok(Decision::Ready(Grant {
            locks: self,
            session,
            active,
            resources,
        }))
    }

    pub(super) fn cancel(&mut self, wait: &Wait) {
        if self
            .waiters
            .get(&wait.session)
            .is_some_and(|edge| Arc::ptr_eq(&edge.signal, &wait.signal))
        {
            self.waiters.remove(&wait.session);
            wait.signal.notify(Err(Error("CANCELLED")));
        }
    }

    /// ROLLBACK TO снимает только первые захваты отменённых операторов.
    pub(super) fn release(&mut self, session: SessionId, tx: u64, resources: &[Resource]) {
        for resource in resources {
            if self.owners.get(resource) == Some(&(session, tx)) {
                self.owners.remove(resource);
            }
        }
        self.wake_released();
    }

    /// Общая граница COMMIT, полного ROLLBACK и выхода из сессии.
    pub(super) fn finish(&mut self, session: SessionId, active: Option<u64>) {
        if let Entry::Occupied(edge) = self.waiters.entry(session) {
            if edge.get().active == active {
                edge.remove().signal.notify(Err(Error("CANCELLED")));
            }
        }
        if let Some(tx) = active {
            self.owners.retain(|_, owner| *owner != (session, tx));
            self.wake_released();
        }
    }

    pub(super) fn abort_all(&mut self) {
        self.owners.clear();
        for (_, edge) in self.waiters.drain() {
            edge.signal.notify(Err(crate::journal::file::RECOVERY));
        }
    }

    fn wake_released(&mut self) {
        self.waiters.retain(|_, edge| {
            if self.owners.get(&edge.resource) == Some(&edge.owner) {
                return true;
            }
            edge.signal.notify(Ok(()));
            false
        });
    }
}

struct Signal {
    thread: Thread,
    result: OnceLock<Result<(), Error>>,
}

impl Signal {
    fn notify(&self, result: Result<(), Error>) {
        // Раннее пробуждение сохраняется, даже если другой вызов уже
        // израсходовал разрешение на выход из park.
        self.result.set(result).expect("one signal per edge");
        self.thread.unpark();
    }
}

#[must_use]
pub(super) struct Wait {
    session: SessionId,
    signal: Arc<Signal>,
}

impl Wait {
    /// Вызывать в том же потоке вне каталога. Успех требует заново собрать
    /// весь набор. Ложные пробуждения не запускают подготовку изменений.
    pub(super) fn wait(
        self,
        mut check: impl FnMut() -> Result<(), Error>,
        cancel: impl FnOnce(&Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        loop {
            if let Err(err) = check() {
                cancel(&self)?;
                return Err(err);
            }
            if let Some(result) = self.signal.result.get() {
                return *result;
            }
            thread::park_timeout(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod sessions;
