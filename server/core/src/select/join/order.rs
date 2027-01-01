//! Сортировка кучей переставляет элементы на месте. Входы слияния
//! хранят позиции, итоговый курсор — уже закреплённые пары строк.
use super::{Checkpoint, Error, Execution, JoinCursor, BATCH};

pub(super) fn sort<T>(
    items: &mut [T],
    execution: &Execution<'_>,
    less: impl Fn(&T, &T) -> bool,
) -> Result<usize, Error> {
    execution.check(Checkpoint::Sort)?;
    let mut comparisons = 0usize;
    let mut compare = |a: &T, b: &T| -> Result<bool, Error> {
        comparisons = comparisons.saturating_add(1);
        if comparisons % BATCH == 0 {
            execution.check(Checkpoint::Sort)?;
        }
        Ok(less(a, b))
    };
    let mut sift = |heap: &mut [T], mut root: usize| -> Result<(), Error> {
        while root < heap.len() / 2 {
            let mut child = 2 * root + 1;
            if child + 1 < heap.len() && compare(&heap[child], &heap[child + 1])? {
                child += 1;
            }
            if !compare(&heap[root], &heap[child])? {
                break;
            }
            heap.swap(root, child);
            root = child;
        }
        Ok(())
    };
    for root in (0..items.len() / 2).rev() {
        sift(items, root)?;
    }
    for end in (1..items.len()).rev() {
        items.swap(0, end);
        sift(&mut items[..end], 0)?;
    }
    Ok(comparisons)
}

impl JoinCursor {
    pub(super) fn sort_pairs(
        &mut self,
        order: &[(usize, crate::Order)],
        execution: &Execution<'_>,
    ) -> Result<(), Error> {
        if order.is_empty() {
            return Ok(());
        }
        let view = self.view;
        sort(&mut self.pairs, execution, |a, b| {
            for (side, key) in order {
                let column = (*side, key.column);
                let cmp = a.cell(view, column).cmp(b.cell(view, column));
                if !cmp.is_eq() {
                    return if key.descending {
                        cmp.is_gt()
                    } else {
                        cmp.is_lt()
                    };
                }
            }
            false
        })?;
        Ok(())
    }
}
