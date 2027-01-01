//! Таблица хранит ключ и накопители каждой группы. Пары сюда не копируются.
use super::*;
use std::hash::{BuildHasher, RandomState};

type State = Accumulator<CellPosition>;
struct Group {
    key: Value,
    states: Vec<State>,
}

pub(super) struct Groups<'a> {
    column: CellPosition,
    items: &'a [Aggregate<CellPosition>],
    hash: RandomState,
    slots: Vec<Option<Group>>,
    len: usize,
}

impl<'a> Groups<'a> {
    pub(super) fn new(column: CellPosition, items: &'a [Aggregate<CellPosition>]) -> Self {
        Self {
            column,
            items,
            hash: RandomState::new(),
            slots: Vec::new(),
            len: 0,
        }
    }

    // Заполняем максимум половину таблицы. Даже при коллизии всех хешей
    // найдётся свободная позиция. Два NULL попадают в одну группу.
    fn position(&self, key: &Value) -> usize {
        let mask = self.slots.len() - 1;
        let mut i = self.hash.hash_one(key) as usize & mask;
        while let Some(group) = &self.slots[i] {
            if group.key == *key {
                break;
            }
            i = (i + 1) & mask;
        }
        i
    }

    fn grow(&mut self) -> Result<(), Error> {
        let size = self.slots.len().checked_mul(2).ok_or(MEMORY_LIMIT)?.max(4);
        let mut slots = Vec::new();
        slots.try_reserve_exact(size).map_err(|_| MEMORY_LIMIT)?;
        slots.resize_with(size, || None);
        for group in std::mem::replace(&mut self.slots, slots)
            .into_iter()
            .flatten()
        {
            let i = self.position(&group.key);
            self.slots[i] = Some(group);
        }
        Ok(())
    }

    fn states(&mut self, key: &Value) -> Result<&mut [State], Error> {
        if self.slots.is_empty() {
            self.grow()?;
        }
        let mut i = self.position(key);
        if self.slots[i].is_none() {
            if self.len == self.slots.len() / 2 {
                self.grow()?;
                i = self.position(key);
            }
            let states = self.items.iter().map(Aggregate::start).collect();
            self.slots[i] = Some(Group {
                key: key.clone(),
                states,
            });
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

    pub(super) fn finish(self, remaining: &mut usize) -> Result<TypedCursor, Error> {
        let mut rows = Vec::new();
        for Group { key, states } in self.slots.into_iter().flatten() {
            let mut row = Vec::with_capacity(1 + states.len());
            row.push(key);
            for state in states {
                row.push(state.finish()?);
            }
            reserve_projection(remaining, row.iter())?;
            rows.push(row);
        }
        Ok(TypedCursor {
            rows: rows.into_iter(),
        })
    }
}
