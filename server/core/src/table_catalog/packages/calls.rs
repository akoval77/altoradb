//! План запоминает ключ и поколения, но не удерживает старое тело.
//! Значения закрытых переменных живут только в сессии, вне транзакции.
use super::*;
use crate::{Checkpoint, DbmsOutput, Execution, Value};
use std::collections::HashMap;

const INVALID_PACKAGE: Error = Error("INVALID_PACKAGE");
const LIMIT: Error = Error("PACKAGE_STATE_LIMIT");
const MAX_PACKAGES: usize = 64;
const MAX_BYTES: usize = 2 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Generations {
    spec: u64,
    body: u64,
}

pub(crate) struct PackageRef {
    key: Key,
    generations: Generations,
}

struct State {
    generations: Generations,
    values: Vec<Value>,
    bytes: usize,
}

#[derive(Default)]
pub(crate) struct PackageStates(HashMap<Key, State>);

impl PackageStates {
    fn fits(&self, key: &Key, bytes: usize) -> bool {
        if self.0.len() >= MAX_PACKAGES && !self.0.contains_key(key) {
            return false;
        }
        let used = self
            .0
            .iter()
            .filter(|(k, _)| *k != key)
            .try_fold(bytes, |sum, (_, state)| sum.checked_add(state.bytes));
        used.is_some_and(|n| n <= MAX_BYTES)
    }
}

impl Definition {
    fn generations(&self) -> Option<Generations> {
        let spec = &self.info.specification;
        let body = self.info.body.as_ref()?;
        (spec.status == PackageStatus::Valid
            && body.status == PackageStatus::Valid
            && body.specification_generation == Some(spec.generation)
            && self.interface.is_some()
            && self.code.is_some())
        .then_some(Generations {
            spec: spec.generation,
            body: body.generation,
        })
    }
}

impl Catalog {
    fn callable(
        &self,
        actor: PrincipalId,
        key: &Key,
    ) -> Result<(Generations, &Arc<PackageBody>), Error> {
        let definition = self.packages.get(key).ok_or(NO_PACKAGE)?;
        self.require_owner(&definition.info.schema, actor)
            .map_err(|_| NO_PACKAGE)?;
        let generations = definition.generations().ok_or(INVALID_PACKAGE)?;
        let code = definition.code.as_ref().ok_or(INVALID_PACKAGE)?;
        // Проверяем ссылки всего тела, в том числе пропускаемые ветви.
        for d in code.dependencies() {
            let name = (d.schema.clone(), d.name.clone());
            match self.lookup(&name, actor, Privilege::Select) {
                Ok(table) if table.version == d.version => (),
                Ok(_) | Err(Error("NO_TABLE")) => return Err(INVALID_PACKAGE),
                Err(e) => return Err(e),
            }
        }
        Ok((generations, code))
    }

    fn current_package(
        &self,
        actor: PrincipalId,
        package: &PackageRef,
    ) -> Result<&Arc<PackageBody>, Error> {
        match self.callable(actor, &package.key) {
            Ok((generations, code)) if generations == package.generations => Ok(code),
            Ok(_) | Err(NO_PACKAGE | INVALID_PACKAGE) => Err(STALE_PACKAGE),
            Err(e) => Err(e),
        }
    }
}

impl Session {
    pub(crate) fn resolve_package(
        &self,
        schema: &str,
        name: String,
    ) -> Result<(PackageRef, Arc<PackageBody>), Error> {
        let catalog = self.tables().0.read().map_err(|_| UNAVAILABLE)?;
        let key = (
            catalog.identities.schema(schema).map_err(|_| NO_PACKAGE)?,
            name,
        );
        let (generations, code) = catalog.callable(self.principal_id(), &key)?;
        Ok((PackageRef { key, generations }, code.clone()))
    }

    pub(crate) fn package_code(&mut self, package: &PackageRef) -> Result<Arc<PackageBody>, Error> {
        let actor = self.principal_id();
        let (tables, states, _) = self.package_resources();
        let catalog = tables.0.read().map_err(|_| UNAVAILABLE)?;
        // Сверяем с каталогом, а не с запросившим код планом. Старый
        // план не может удалить состояние новой версии.
        let key = &package.key;
        let current = catalog.packages.get(key).and_then(|d| d.generations());
        if states
            .0
            .get(key)
            .is_some_and(|s| Some(s.generations) != current)
        {
            states.0.remove(key);
        }
        catalog.current_package(actor, package).cloned()
    }

    pub(crate) fn package_values(&mut self, package: &PackageRef, initial: &[Value]) -> Vec<Value> {
        let (_, states, _) = self.package_resources();
        states
            .0
            .get(&package.key)
            .filter(|state| state.generations == package.generations)
            .map_or(initial, |state| state.values.as_slice())
            .to_vec()
    }

    pub(crate) fn publish_call(
        &mut self,
        package: &PackageRef,
        values: Vec<Value>,
        output: DbmsOutput,
        wrote_rows: bool,
        execution: &Execution<'_>,
    ) -> Result<(), Error> {
        let actor = self.principal_id();
        let id = self.id();
        // Авария WAL другой сессии может удалить даже нашу транзакцию.
        // Сверяем её под той же блокировкой, что и поколение пакета.
        let expected = if wrote_rows {
            Some(self.call_mark()?.ok_or(crate::journal::file::RECOVERY)?)
        } else {
            None
        };
        let (tables, states, queue) = self.package_resources();
        let bytes = values.iter().try_fold(0usize, |sum, value| {
            let n = match value {
                Value::Decimal(_) | Value::Date(_) => return Err(crate::TYPE_MISMATCH),
                Value::Null => 0,
                Value::Number(_) => 8,
                Value::Text(s) => s.len(),
            };
            sum.checked_add(n).ok_or(LIMIT)
        })?;
        let state = State {
            generations: package.generations,
            values,
            bytes,
        };
        let key = package.key.clone();
        if !states.fits(&key, bytes) {
            // До отказа освобождаем устаревшие экземпляры других пакетов.
            let catalog = tables.0.read().map_err(|_| UNAVAILABLE)?;
            states.0.retain(|k, state| {
                catalog.packages.get(k).and_then(|d| d.generations()) == Some(state.generations)
            });
            if !states.fits(&key, bytes) {
                return Err(LIMIT);
            }
        }
        if !states.0.contains_key(&key) {
            states.0.try_reserve(1).map_err(|_| LIMIT)?;
        }
        execution.check(Checkpoint::Publish)?;
        let catalog = tables.0.read().map_err(|_| UNAVAILABLE)?;
        catalog.current_package(actor, package)?;
        if expected.is_some() && catalog.call_mark(id) != expected {
            return Err(crate::journal::file::RECOVERY);
        }
        execution.check_flag(Checkpoint::Apply)?;
        states.0.insert(key, state);
        *queue = output;
        Ok(())
    }
}
