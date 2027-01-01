//! Таблица хранит ключ и накопители каждой группы. Пары сюда не копируются.
use super::*;
use std::hash::{BuildHasher, RandomState};

type State = Accumulator<CellPosition>;
type Slot = Option<Group>;

// Рабочие массивы соединения могут жить до окончания группировки.
// В Auto метод уже выбран с учётом доступной памяти, включая смену
// на циклы при отказе выделения. Повторно соединение не запускаем.
pub(super) fn budget(d: &JoinDecision) -> Result<usize, Error> {
    let occupied = match d.method {
        JoinMethod::NestedLoops(side) => d.nested_bytes[side.index()],
        JoinMethod::Hash(side) => d.hash_bytes[side.index()].ok_or(MEMORY_LIMIT)?,
        JoinMethod::Merge => d.merge_bytes.ok_or(MEMORY_LIMIT)?,
        JoinMethod::Auto => unreachable!(),
    };
    d.memory_limit.checked_sub(occupied).ok_or(MEMORY_LIMIT)
}

fn bytes<T>(n: usize) -> Result<usize, Error> {
    n.checked_mul(size_of::<T>()).ok_or(MEMORY_LIMIT)
}

struct Group {
    key: Value,
    states: Vec<State>,
}

pub(super) struct Groups<'a> {
    column: CellPosition,
    items: &'a [Aggregate<CellPosition>],
    hash: RandomState,
    slots: Vec<Slot>,
    free: usize,
    execution: &'a Execution<'a>,
    len: usize,
}

impl<'a> Groups<'a> {
    pub(super) fn new(
        column: CellPosition,
        items: &'a [Aggregate<CellPosition>],
        free: usize,
        execution: &'a Execution<'a>,
    ) -> Self {
        Self {
            column,
            items,
            free,
            execution,
            hash: RandomState::new(),
            slots: Vec::new(),
            len: 0,
        }
    }

    // Заполняем максимум половину таблицы. Даже при коллизии всех хешей
    // найдётся свободная позиция. Два NULL попадают в одну группу.
    fn position(&self, key: &Value) -> Result<usize, Error> {
        let mut probes = 0;
        let mask = self.slots.len() - 1;
        let mut i = self.hash.hash_one(key) as usize & mask;
        while let Some(group) = &self.slots[i] {
            if group.key == *key {
                break;
            }
            probes += 1;
            if probes == BATCH {
                self.execution.check(Checkpoint::Scan)?;
                probes = 0;
            }
            i = (i + 1) & mask;
        }
        Ok(i)
    }

    fn grow(&mut self) -> Result<(), Error> {
        let size = self.slots.len().checked_mul(2).ok_or(MEMORY_LIMIT)?.max(4);
        // Пока идёт перенос, в памяти одновременно находятся обе таблицы.
        let after = self
            .free
            .checked_sub(bytes::<Slot>(size)?)
            .ok_or(MEMORY_LIMIT)?;
        let previous = bytes::<Slot>(self.slots.len())?;
        let mut slots = Vec::new();
        slots.try_reserve_exact(size).map_err(|_| MEMORY_LIMIT)?;
        for i in 0..size {
            if i % BATCH == 0 {
                self.execution.check(Checkpoint::Scan)?;
            }
            slots.push(None);
        }
        for (n, slot) in std::mem::replace(&mut self.slots, slots)
            .into_iter()
            .enumerate()
        {
            if n % BATCH == 0 {
                self.execution.check(Checkpoint::Scan)?;
            }
            if let Some(group) = slot {
                let i = self.position(&group.key)?;
                self.slots[i] = Some(group);
            }
        }
        self.free = after.checked_add(previous).ok_or(MEMORY_LIMIT)?;
        Ok(())
    }

    fn states(&mut self, key: &Value) -> Result<&mut [State], Error> {
        if self.slots.is_empty() {
            self.grow()?;
        }
        let mut i = self.position(key)?;
        if self.slots[i].is_none() {
            if self.len == self.slots.len() / 2 {
                self.grow()?;
                i = self.position(key)?;
            }
            let key_bytes = match key {
                Value::Text(s) => s.len(),
                Value::Null => 0,
                _ => return Err(crate::TYPE_MISMATCH),
            };
            self.free = self
                .free
                .checked_sub(bytes::<State>(self.items.len())?)
                .and_then(|n| n.checked_sub(key_bytes))
                .ok_or(MEMORY_LIMIT)?;
            let mut states = Vec::new();
            states
                .try_reserve_exact(self.items.len())
                .map_err(|_| MEMORY_LIMIT)?;
            states.extend(self.items.iter().map(Aggregate::start));
            let key = if let Value::Text(s) = key {
                let mut copy = String::new();
                copy.try_reserve_exact(s.len()).map_err(|_| MEMORY_LIMIT)?;
                copy.push_str(s);
                Value::Text(copy)
            } else {
                Value::Null
            };
            self.slots[i] = Some(Group { key, states });
            self.len += 1;
        }
        Ok(&mut self.slots[i].as_mut().unwrap().states)
    }

    pub(super) fn push(&mut self, pair: &Pair, view: ReadView) -> Result<(), Error> {
        let key = pair.cell(view, self.column);
        self.states(key)?
            .iter_mut()
            .try_for_each(|state| state.push(|p| pair.cell(view, p)))
    }

    pub(super) fn finish(
        self,
        remaining: &mut usize,
        having: Option<Having>,
    ) -> Result<(usize, TypedCursor), Error> {
        let mut rows = Vec::new();
        for (i, slot) in self.slots.into_iter().enumerate() {
            if i % BATCH == 0 {
                self.execution.check(Checkpoint::Scan)?;
            }
            let Some(Group { key, states }) = slot else {
                continue;
            };

            let mut row = Vec::with_capacity(1 + states.len());
            row.push(key);
            for state in states {
                row.push(state.finish()?);
            }
            // Даже у отброшенной группы SUM должен быть вычислен и проверен.
            if let Some(filter) = having {
                let Value::Number(n) = row[filter.column] else {
                    return Err(crate::TYPE_MISMATCH);
                };
                if n < filter.minimum {
                    continue;
                }
            }
            reserve_projection(remaining, row.iter())?;
            rows.push(row);
        }
        Ok((
            self.len,
            TypedCursor {
                rows: rows.into_iter(),
            },
        ))
    }
}

#[cfg(test)]
pub(super) fn group_bytes(slots: usize, count: usize, text_bytes: usize) -> usize {
    slots * size_of::<Slot>() + count * 2 * size_of::<State>() + text_bytes
}
