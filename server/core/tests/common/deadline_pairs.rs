//! Эталон для синтетических дат. Поля от года до секунды сравниваются
//! лексикографически, без преобразований даты или предикатов ядра.
use super::{
    aggregate_pairs::{aggregate, Kind as AggregateKind},
    left_pairs::Key,
    ordered_pairs::{filtered, Expected, Kind, Pair},
};

pub type Calendar = (u16, u8, u8, u8, u8, u8);

pub fn compare(value: Option<Calendar>, op: &str, bound: Option<Calendar>) -> bool {
    let (Some(value), Some(bound)) = (value, bound) else {
        return false;
    };
    match op {
        "=" => value == bound,
        "<>" | "!=" => value != bound,
        "<" => value < bound,
        "<=" => value <= bound,
        ">" => value > bound,
        ">=" => value >= bound,
        _ => panic!("неизвестное сравнение"),
    }
}

/// Один отбор по позициям после соединения. Порядок применяется только
/// к списку, сумма в сводке выражена в тех же целых сотых, что и слагаемые.
pub fn expected<K: Ord>(
    kind: Kind,
    left: &[Key],
    right: &[Key],
    keep: impl Fn(Pair) -> bool,
    order: impl Fn(Pair) -> K,
    cents: impl Fn(Pair) -> Option<i128>,
) -> (Expected<K>, (i64, Option<i128>)) {
    let aggregate_kind = match kind {
        Kind::Inner => AggregateKind::Inner,
        Kind::Left => AggregateKind::Left,
    };
    (
        filtered(kind, left, right, &keep, order),
        aggregate(aggregate_kind, left, right, keep, cents),
    )
}
