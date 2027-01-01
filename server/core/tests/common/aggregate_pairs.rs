use super::left_pairs::{pairs, Key};

pub type Pair = (usize, Option<usize>);

#[derive(Clone, Copy)]
pub enum Kind {
    Inner,
    Left,
}

/// Для небольших синтетических наборов. Слагаемые и итог выражены в
/// целых единицах одного масштаба, заданного столбцом (например, копейках).
pub fn aggregate(
    kind: Kind,
    left: &[Key],
    right: &[Key],
    keep: impl Fn(Pair) -> bool,
    units: impl Fn(Pair) -> Option<i128>,
) -> (i64, Option<i128>) {
    let mut count = 0;
    let mut sum: Option<i128> = None;
    // pairs дополняет строку только при отсутствии совпадений по ключу.
    // Отказ при последующем отборе уже не создаёт новых пар.
    for pair in pairs(left, right) {
        if matches!(kind, Kind::Inner) && pair.1.is_none() {
            continue;
        }
        if !keep(pair) {
            continue;
        }
        count += 1;
        if let Some(value) = units(pair) {
            sum = Some(
                sum.unwrap_or(0)
                    .checked_add(value)
                    .expect("переполнение эталона"),
            );
        }
    }
    (count, sum)
}
