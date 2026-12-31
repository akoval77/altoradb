//! Распределение вторичного ключа и оценка двух способов чтения.
//! Сравниваются относительные затраты до общего фильтра и проекции.
pub(crate) mod join;
use crate::{parser::select::Comparison, select::Predicate, AccessPath, Value};

/// Число строк, различных ненулевых ключей и строк с NULL в момент сбора.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableStats {
    pub rows: usize,
    pub distinct: usize,
    pub nulls: usize,
}

/// Причина выбора доступа в отчёте источника.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessReason {
    /// Способ чтения задан вызывающей стороной.
    Forced,
    /// Сохраняем выбор индекса до сбора статистики.
    NoStatistics,
    /// EXPLAIN не знает значения параметра или выражения.
    UnknownBound,
    /// Выбрана меньшая цена, при равенстве выбрано полное сканирование.
    Cost,
}

/// Оценка до чтения строк. Цены измеряются в условных единицах работы.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessDecision {
    pub candidates: usize,
    pub table_cost: usize,
    pub index_cost: usize,
    pub reason: AccessReason,
}

pub(crate) struct Distribution {
    // Накопленное число строк вплоть до ключа включительно. NULL в индексе нет.
    prefix: Vec<(Value, usize)>,
}

impl Distribution {
    pub(crate) fn collect<'a>(
        rows: usize,
        groups: impl Iterator<Item = (&'a Value, usize)>,
    ) -> (Self, TableStats) {
        let mut total = 0;
        let prefix: Vec<_> = groups
            .map(|(key, size)| {
                total += size;
                (key.clone(), total)
            })
            .collect();
        let summary = TableStats {
            rows,
            distinct: prefix.len(),
            nulls: rows - total,
        };
        (Self { prefix }, summary)
    }

    fn estimate(&self, op: Comparison, bound: &Value) -> usize {
        if bound == &Value::Null {
            return 0;
        }
        let end = self.prefix.partition_point(|(key, _)| key < bound);
        let lt = self.prefix[..end].last().map_or(0, |&(_, count)| count);
        let le = match self.prefix.get(end) {
            Some((key, count)) if key == bound => *count,
            _ => lt,
        };
        let total = self.prefix.last().map_or(0, |&(_, count)| count);
        match op {
            Comparison::Eq => le - lt,
            Comparison::Lt => lt,
            Comparison::Le => le,
            Comparison::Gt => total - le,
            Comparison::Ge => total - lt,
            Comparison::Ne => unreachable!("неравенство не задаёт диапазон"),
        }
    }
}

// ceil(log2(n + 1)), включая n = 0 и usize::MAX.
fn levels(n: usize) -> usize {
    (usize::BITS - n.leading_zeros()) as usize
}

pub(crate) fn choose(
    rows: usize,
    stats: Option<&Distribution>,
    op: Comparison,
    rhs: Option<&Predicate>,
    access: AccessPath,
) -> (AccessPath, AccessDecision) {
    let (candidates, reason) = match (stats, rhs) {
        (None, _) => (rows.div_ceil(2), AccessReason::NoStatistics),
        (Some(_), None) => (rows.div_ceil(2), AccessReason::UnknownBound),
        (Some(stats), Some(predicate)) => {
            let count = match predicate {
                Predicate::Empty => 0,
                Predicate::NonNull => stats.prefix.last().map_or(0, |&(_, count)| count),
                Predicate::Compare(kind, key) => stats.estimate(*kind, key),
            };
            (count, AccessReason::Cost)
        }
    };
    // Поиск ключа, обход группы и обращение к строке. Для диапазона
    // добавляем восстановление порядка номеров строк до ORDER BY.
    let restore = if op == Comparison::Eq {
        0
    } else {
        levels(candidates)
    };
    let index_cost = levels(rows).saturating_add(candidates.saturating_mul(2 + restore));
    let (chosen, reason) = match access {
        AccessPath::Auto if reason == AccessReason::Cost && rows <= index_cost => {
            (AccessPath::TableScan, reason)
        }
        AccessPath::Auto => (AccessPath::IndexRange, reason),
        forced => (forced, AccessReason::Forced),
    };
    (
        chosen,
        AccessDecision {
            candidates,
            table_cost: rows,
            index_cost,
            reason,
        },
    )
}
