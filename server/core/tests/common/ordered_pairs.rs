//! Ключ сортировки и проекцию вычисляем независимо по исходным позициям.
//! В частности, в проекции могут отсутствовать оба столбца сортировки.
use super::left_pairs::{pairs, Key};
use std::cmp::Reverse;

pub type Pair = (usize, Option<usize>);

pub enum Kind {
    Inner,
    Left,
}

pub fn asc<T: Ord>(value: Option<T>) -> impl Ord {
    (value.is_none(), value)
}

pub fn desc<T: Ord>(value: Option<T>) -> impl Ord {
    Reverse(asc(value))
}

pub struct Expected<K>(Vec<(K, Pair)>);

/// Для двух столбцов key возвращает кортеж с отдельным направлением для каждого.
pub fn ordered<K: Ord>(
    kind: Kind,
    left: &[Key],
    right: &[Key],
    key: impl Fn(Pair) -> K,
) -> Expected<K> {
    filtered(kind, left, right, |_| true, key)
}

/// Отбор видит уже дополненные пары. Отказ не меняет факт совпадения.
/// Без сортировки передаём |_| (), тогда вся выдача сравнивается как мультимножество.
pub fn filtered<K: Ord>(
    kind: Kind,
    left: &[Key],
    right: &[Key],
    keep: impl Fn(Pair) -> bool,
    key: impl Fn(Pair) -> K,
) -> Expected<K> {
    let mut expected: Vec<_> = pairs(left, right)
        .into_iter()
        .filter(|(_, j)| matches!(kind, Kind::Left) || j.is_some())
        .filter(|&pair| keep(pair))
        .map(|pair| (key(pair), pair))
        .collect();
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    Expected(expected)
}

impl<K: Eq> Expected<K> {
    /// Читаем выдачу строго по порядку. Перестановки допустимы только
    /// внутри текущей группы, каждую ожидаемую строку расходуем один раз.
    pub fn matches<T: Eq>(&self, actual: &[T], project: impl Fn(Pair) -> T) -> bool {
        if actual.len() != self.0.len() {
            return false;
        }
        let mut rows = actual.iter();
        for group in self.0.chunk_by(|a, b| a.0 == b.0) {
            let mut missing: Vec<_> = group.iter().map(|&(_, pair)| project(pair)).collect();
            for row in rows.by_ref().take(group.len()) {
                let Some(index) = missing.iter().position(|item| item == row) else {
                    return false;
                };
                missing.swap_remove(index);
            }
        }
        true
    }
}
