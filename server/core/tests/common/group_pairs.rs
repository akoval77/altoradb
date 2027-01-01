//! Независимый эталон для небольших синтетических журналов.
//! Суммы заданы в целых сотых, порядок групп несущественен.
use super::{
    left_pairs::{pairs, Key},
    ordered_pairs::{Kind, Pair},
};
use std::collections::BTreeMap;

pub type Group<'a> = (Option<&'a str>, i64, Option<i128>);

pub fn groups<'a>(
    kind: &Kind,
    left: &[Key],
    right: &[Key],
    keep: impl Fn(Pair) -> bool,
    key: impl Fn(Pair) -> Option<&'a str>,
    cents: impl Fn(Pair) -> Option<i128>,
) -> Vec<Group<'a>> {
    let mut totals = BTreeMap::new();
    for pair in pairs(left, right) {
        if matches!(kind, Kind::Inner) && pair.1.is_none() {
            continue;
        }
        if !keep(pair) {
            continue;
        }
        let name = key(pair).filter(|s| !s.is_empty());
        let (count, sum) = totals.entry(name).or_insert((0, None::<i128>));
        *count += 1;
        if let Some(value) = cents(pair) {
            *sum = Some(
                sum.unwrap_or(0)
                    .checked_add(value)
                    .expect("переполнение эталона"),
            );
        }
    }
    totals.into_iter().map(|(k, (n, s))| (k, n, s)).collect()
}
