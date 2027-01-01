//! Цена полного обхода обоих снимков и соединения. Строки здесь не читаются.
use super::Distribution;
use crate::{execution::BATCH, rows::Rows, Checkpoint, Error, Execution};

/// Сторона в порядке FROM, независимо от порядка операндов ON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinSide {
    Left,
    Right,
}

impl JoinSide {
    pub(crate) fn index(self) -> usize {
        usize::from(self == Self::Right)
    }
}

/// Условие отбора внешней строки по наличию совпадения в подзапросе.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existence {
    Exists,
    NotExists,
}

/// У вложенных циклов задаётся внешняя сторона, у хеш-соединения — построение.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinMethod {
    Auto,
    NestedLoops(JoinSide),
    Hash(JoinSide),
    /// Слияние двух упорядоченных входов.
    Merge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JoinOptions {
    pub method: JoinMethod,
    /// Лимит массивов хеша или позиций сортировки в байтах, отдельно от снимков и выдачи.
    pub memory_limit: usize,
}

impl Default for JoinOptions {
    fn default() -> Self {
        Self {
            method: JoinMethod::Auto,
            memory_limit: 2 << 20,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinReason {
    Cost,
    Forced,
    MemoryLimit,
    AllocationFailed,
}

/// Применимость слияния в Auto. Принудительный метод от неё не зависит.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePolicy {
    /// Для коррелированного подзапроса доступны только циклы слева и хеш справа.
    Existence,
    RequiresSort,
    MissingStatistics,
    SmallInput,
    HashFits,
    Eligible,
}

/// Массивы следуют порядку FROM. Для цен индекс означает первую сторону метода.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinDecision {
    /// Для подзапроса выдаётся только внешняя сторона, без повторов от правой.
    pub existence: Option<Existence>,
    /// Сохранять левую строку, даже если справа нет совпадений.
    pub left_outer: bool,
    /// Память отметок в порядке выбора внешней стороны циклов.
    pub nested_bytes: [usize; 2],
    pub method: JoinMethod,
    pub reason: JoinReason,
    pub input_rows: [usize; 2],
    /// Наличие актуального распределения ключа на каждой стороне.
    pub statistics: [bool; 2],
    /// Без одного или обоих распределений оценка для INNER равна размеру
    /// меньшего входа, а для LEFT — размеру левого входа.
    pub estimated_rows: usize,
    pub nested_cost: [usize; 2],
    pub hash_cost: [usize; 2],
    pub merge_cost: usize,
    pub merge_policy: MergePolicy,
    /// None при переполнении размера.
    pub hash_bytes: [Option<usize>; 2],
    /// Рабочая память слияния, None при переполнении размера.
    pub merge_bytes: Option<usize>,
    /// Входы, для которых слияние использует порядок вторичного ключа.
    pub merge_ordered: [bool; 2],
    /// Сравнения при сортировке каждой стороны только после исполнения слияния.
    pub sort_comparisons: Option<[usize; 2]>,
    pub memory_limit: usize,
    /// Сравнения ключей при соединении без сортировки и логический резерв результата после исполнения.
    pub comparisons: Option<usize>,
    pub result_bytes: Option<usize>,
}

pub(crate) const MEMORY_LIMIT: Error = Error("JOIN_MEMORY_LIMIT");

impl Distribution {
    fn non_null(&self) -> usize {
        self.prefix.last().map_or(0, |(_, n)| *n)
    }

    // Слияние префиксов. При пропуске ключа также сдвигаем базу его частоты.
    fn matches(
        &self,
        other: &Self,
        mut unmatched: usize,
        first_only: bool,
        execution: &Execution<'_>,
    ) -> Result<usize, Error> {
        let (mut a, mut b) = (0, 0);
        let (mut before_a, mut before_b) = (0, 0);
        let mut total = 0usize;
        let mut steps = 0;
        while let (Some((ka, ca)), Some((kb, cb))) = (self.prefix.get(a), other.prefix.get(b)) {
            if steps % BATCH == 0 {
                execution.check_flag(Checkpoint::Pin)?;
            }
            steps += 1;
            let order = ka.cmp(kb);
            if order.is_eq() {
                // Каждая левая частота снимается один раз независимо
                // от количества совпадений справа. Для INNER запас нулевой.
                unmatched = unmatched.saturating_sub(ca - before_a);
                let right = if first_only { 1 } else { cb - before_b };
                total = total.saturating_add((ca - before_a).saturating_mul(right));
            }
            if !order.is_gt() {
                before_a = *ca;
                a += 1;
            }
            if !order.is_lt() {
                before_b = *cb;
                b += 1;
            }
        }
        Ok(total.saturating_add(unmatched))
    }
}

// Помимо доступа и выдачи учитываем обход в порядке ключа, сравнение
// и поиск границы серии. Каждая сортировка оплачивается отдельно.
fn merge_cost(base: usize, counts: [usize; 2], sorts: [usize; 2]) -> usize {
    let mut cost = base;
    for i in 0..2 {
        let n = sorts[i];
        let levels = (usize::BITS - n.saturating_sub(1).leading_zeros()) as usize;
        cost = cost
            .saturating_add(counts[i].saturating_mul(3))
            .saturating_add(n.saturating_mul(levels).saturating_mul(2));
    }
    cost
}

fn merge_bytes(rows: [usize; 2]) -> Option<usize> {
    rows[0]
        .checked_add(rows[1])?
        .checked_mul(size_of::<usize>())
}

fn hash_bytes(rows: usize) -> Option<usize> {
    rows.checked_mul(2 * size_of::<usize>())
}

impl JoinDecision {
    pub(crate) fn choose(
        rows: [&Rows; 2],
        keys: [usize; 2],
        left_outer: bool,
        left_nullable: bool,
        existence: Option<Existence>,
        options: JoinOptions,
        execution: &Execution<'_>,
    ) -> Result<Self, Error> {
        let counts = rows.map(Rows::len);
        let stats = [0, 1].map(|i| {
            rows[i]
                .stats()
                .filter(|_| rows[i].secondary_column() == Some(keys[i]))
        });
        let output = match stats {
            [Some(a), Some(b)] => a.matches(
                b,
                if left_outer { counts[0] } else { 0 },
                existence.is_some(),
                execution,
            )?,
            _ if left_outer => counts[0],
            _ => counts[0].min(counts[1]),
        };
        // Число совпавших внешних строк, а не число пар. Статистика
        // по ключу не учитывает дополнительную границу по дате.
        let output = match existence {
            Some(Existence::Exists) => output.min(counts[0]),
            Some(Existence::NotExists) => counts[0].saturating_sub(output),
            None => output,
        };
        let non_null = [0, 1].map(|i| stats[i].map_or(counts[i], Distribution::non_null));
        let base = counts[0].saturating_add(counts[1]).saturating_add(output);
        // Индекс не содержит NULL. Для левого соединения такой ключ
        // должен сохранить строку, даже если сейчас в таблице нет пропусков.
        let mut merge_ordered = [0, 1].map(|i| rows[i].secondary_column() == Some(keys[i]));
        if left_outer && left_nullable {
            merge_ordered[0] = false;
        }
        let sort_sizes = [0, 1].map(|i| if merge_ordered[i] { 0 } else { counts[i] });
        let marks = if left_outer { counts[0] } else { 0 };
        // Инициализация отметок и завершающий проход левого входа.
        let extra = marks.saturating_mul(2);
        let hash_bytes = [
            hash_bytes(counts[0]).and_then(|n| n.checked_add(marks)),
            hash_bytes(counts[1]),
        ];
        // В ALT-176 при нехватке памяти для обоих хешей слияние
        // выиграло от 64 строк меньшей стороны. Ограничиваем Auto
        // двумя готовыми порядками, без риска отказа буфера сортировки.
        let merge_policy = if existence.is_some() {
            MergePolicy::Existence
        } else if merge_ordered != [true; 2] {
            MergePolicy::RequiresSort
        } else if stats.iter().any(Option::is_none) {
            MergePolicy::MissingStatistics
        } else if non_null.iter().any(|&n| n < 64) {
            MergePolicy::SmallInput
        } else if hash_bytes
            .iter()
            .flatten()
            .any(|&b| b <= options.memory_limit)
        {
            MergePolicy::HashFits
        } else {
            MergePolicy::Eligible
        };
        let mut plan = Self {
            existence,
            left_outer,
            nested_bytes: [0, marks],
            method: options.method,
            reason: JoinReason::Forced,
            input_rows: counts,
            statistics: stats.map(|s| s.is_some()),
            estimated_rows: output,
            nested_cost: [0, 1].map(|i| {
                base.saturating_add([0, extra][i])
                    .saturating_add(counts[i])
                    .saturating_add(non_null[i].saturating_mul(counts[1 - i]))
            }),
            hash_cost: [0, 1].map(|i| {
                base.saturating_add([extra, 0][i])
                    .saturating_add(counts[i].saturating_mul(3))
                    .saturating_add(counts[1 - i].saturating_mul(2))
            }),
            hash_bytes,
            merge_cost: merge_cost(base, counts, sort_sizes),
            merge_policy,
            merge_bytes: merge_bytes(sort_sizes),
            merge_ordered,
            sort_comparisons: None,
            memory_limit: options.memory_limit,
            comparisons: None,
            result_bytes: None,
        };
        if existence.is_some() {
            let nested = JoinMethod::NestedLoops(JoinSide::Left);
            let hash = JoinMethod::Hash(JoinSide::Right);
            let fits = plan.fits(JoinSide::Right);
            match options.method {
                JoinMethod::Auto => {
                    plan.reason = JoinReason::Cost;
                    plan.method = nested;
                    if plan.hash_cost[1] < plan.nested_cost[0] {
                        if fits {
                            plan.method = hash;
                        } else {
                            plan.reason = JoinReason::MemoryLimit;
                        }
                    }
                }
                JoinMethod::Hash(JoinSide::Right) if !fits => return Err(MEMORY_LIMIT),
                JoinMethod::Hash(JoinSide::Right) | JoinMethod::NestedLoops(JoinSide::Left) => {}
                _ => return Err(Error("UNSUPPORTED_JOIN_METHOD")),
            }
            return Ok(plan);
        }
        match options.method {
            JoinMethod::NestedLoops(side)
                if plan.nested_bytes[side.index()] > plan.memory_limit =>
            {
                return Err(MEMORY_LIMIT)
            }
            JoinMethod::Auto => {
                plan.reason = JoinReason::Cost;
                let mut cost = plan.choose_nested();
                for side in [JoinSide::Left, JoinSide::Right] {
                    let candidate = plan.hash_cost[side.index()];
                    if candidate < cost && plan.fits(side) {
                        plan.method = JoinMethod::Hash(side);
                        cost = candidate;
                    }
                }
                if plan.merge_policy == MergePolicy::Eligible && plan.merge_cost < cost {
                    plan.method = JoinMethod::Merge;
                    cost = plan.merge_cost;
                }
                if plan
                    .hash_cost
                    .iter()
                    .chain(&plan.nested_cost)
                    .any(|&c| c < cost)
                {
                    plan.reason = JoinReason::MemoryLimit;
                }
            }
            JoinMethod::Merge if plan.merge_bytes.is_none_or(|n| n > plan.memory_limit) => {
                return Err(MEMORY_LIMIT)
            }
            JoinMethod::Hash(side) if !plan.fits(side) => return Err(MEMORY_LIMIT),
            _ => {}
        }
        Ok(plan)
    }

    fn fits(&self, side: JoinSide) -> bool {
        self.hash_bytes[side.index()].is_some_and(|bytes| bytes <= self.memory_limit)
    }

    pub(crate) fn choose_nested(&mut self) -> usize {
        let side = if self.nested_cost[1] < self.nested_cost[0]
            && self.nested_bytes[1] <= self.memory_limit
        {
            JoinSide::Right
        } else {
            JoinSide::Left
        };
        self.method = JoinMethod::NestedLoops(side);
        self.nested_cost[side.index()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_output_saturates_for_products_and_unmatched_rows() {
        let group = |n| Distribution {
            prefix: vec![(crate::Value::Number(1), n)],
        };
        let e = Execution::default();
        assert_eq!(
            group(usize::MAX).matches(&group(2), usize::MAX, false, &e),
            Ok(usize::MAX)
        );
        assert_eq!(
            group(1).matches(&group(usize::MAX), 2, false, &e),
            Ok(usize::MAX)
        );
    }

    #[test]
    fn cost_saturates_without_wrapping() {
        assert_eq!(merge_cost(0, [0, 1], [0, 1]), 3);
        assert_eq!(
            merge_cost(3, [3, 4], [3, 4]),
            3 + 3 * 7 + 2 * (3 * 2 + 4 * 2)
        );
        assert_eq!(merge_cost(0, [usize::MAX, 0], [0, 0]), usize::MAX);
        assert_eq!(merge_cost(usize::MAX - 1, [1, 0], [0, 0]), usize::MAX);
        let n = usize::MAX / 4;
        assert_eq!(merge_cost(0, [n, 0], [n, 0]), usize::MAX);
    }

    #[test]
    fn hash_size_is_checked_before_allocation() {
        let max_rows = usize::MAX / (2 * size_of::<usize>());
        assert_eq!(hash_bytes(0), Some(0));
        assert!(hash_bytes(max_rows).is_some());
        assert_eq!(hash_bytes(max_rows + 1), None);
        assert_eq!(hash_bytes(usize::MAX), None);
        assert_eq!(super::merge_bytes([usize::MAX, 1]), None);
        assert_eq!(super::merge_bytes([usize::MAX, 0]), None);
    }
}
