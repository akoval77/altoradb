//! Сортируем только позиции в закреплённых снимках. Для серии равных ключей
//! сохраняем границы, а не копию строк или список всех комбинаций.
use super::*;
use std::cmp::Ordering;

struct Input<'a> {
    rows: &'a [PinnedRow],
    column: usize,
    positions: Option<&'a [usize]>,
}

impl Input<'_> {
    fn row(&self, i: usize) -> &PinnedRow {
        &self.rows[self.positions.map_or(i, |order| order[i])]
    }

    fn key(&self, i: usize) -> &Value {
        &self.row(i).as_ref()[self.column]
    }

    fn end_of_group(&self, start: usize, run: &mut Run<'_>) -> Result<usize, Error> {
        let mut end = start + 1;
        while end < self.rows.len() {
            if run.compare(self.key(start), self.key(end))? != Ordering::Equal {
                break;
            }
            end += 1;
        }
        Ok(end)
    }
}

struct Sort<'a> {
    rows: &'a [PinnedRow],
    column: usize,
    execution: &'a Execution<'a>,
    comparisons: usize,
}

impl Sort<'_> {
    fn less(&mut self, a: usize, b: usize) -> Result<bool, Error> {
        self.comparisons = self.comparisons.saturating_add(1);
        if self.comparisons % BATCH == 0 {
            self.execution.check(Checkpoint::Sort)?;
        }
        let key = |i: usize| &self.rows[i].as_ref()[self.column];
        Ok((key(a), a) < (key(b), b))
    }

    // Упорядочение кучей не требует второго буфера или рекурсии.
    fn sift(&mut self, order: &mut [usize], mut root: usize) -> Result<(), Error> {
        while root < order.len() / 2 {
            let mut child = 2 * root + 1;
            if child + 1 < order.len() && self.less(order[child], order[child + 1])? {
                child += 1;
            }
            if !self.less(order[root], order[child])? {
                break;
            }
            order.swap(root, child);
            root = child;
        }
        Ok(())
    }

    fn sort(&mut self, order: &mut [usize]) -> Result<(), Error> {
        self.execution.check(Checkpoint::Sort)?;
        for root in (0..order.len() / 2).rev() {
            self.sift(order, root)?;
        }
        for end in (1..order.len()).rev() {
            order.swap(0, end);
            self.sift(&mut order[..end], 0)?;
        }
        Ok(())
    }
}

fn workspace(total: usize) -> Result<Vec<usize>, Error> {
    let mut indices = Vec::new();
    indices.try_reserve_exact(total).map_err(|_| MEMORY_LIMIT)?;
    Ok(indices)
}

impl Run<'_> {
    fn compare(&mut self, a: &Value, b: &Value) -> Result<Ordering, Error> {
        self.comparisons = self.comparisons.saturating_add(1);
        if self.comparisons % BATCH == 0 {
            self.execution.check(Checkpoint::Merge)?;
        }
        Ok(a.cmp(b))
    }

    pub(super) fn merge(&mut self, ordered: [bool; 2]) -> Result<[usize; 2], Error> {
        let counts = self.snapshots.each_ref().map(|s| s.rows.len());
        let sizes = [0, 1].map(|i| if ordered[i] { 0 } else { counts[i] });
        let total = sizes[0].checked_add(sizes[1]).ok_or(MEMORY_LIMIT)?;
        let mut indices = workspace(total)?;
        let mut comparisons = [0; 2];
        for side in 0..2 {
            let begin = indices.len();
            self.scans[side].starts = 1;
            if ordered[side] {
                // Весь диапазон уже прочитан при закреплении снимка.
                self.scans[side].rows = counts[side];
                self.scans[side].reads = counts[side];
                continue;
            }
            for i in 0..counts[side] {
                self.read(side)?;
                indices.push(i);
            }
            let mut sorter = Sort {
                rows: &self.snapshots[side].rows,
                column: self.keys[side],
                execution: self.execution,
                comparisons: 0,
            };
            sorter.sort(&mut indices[begin..])?;
            comparisons[side] = sorter.comparisons;
        }

        let (a, b) = indices.split_at(sizes[0]);
        let [left, right] = [0, 1].map(|side| Input {
            rows: &self.snapshots[side].rows,
            column: self.keys[side],
            positions: (!ordered[side]).then_some([a, b][side]),
        });
        self.execution.check(Checkpoint::Merge)?;
        let (mut i, mut j) = (0, 0);
        while i < counts[0] && j < counts[1] {
            // NULL идёт последним в порядке Value и не равен ни одному ключу SQL.
            if *left.key(i) == Value::Null || *right.key(j) == Value::Null {
                break;
            }
            match self.compare(left.key(i), right.key(j))? {
                Ordering::Less => {
                    if self.left_outer {
                        self.unmatched(left.row(i))?;
                    }
                    i += 1;
                }
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    let hi = left.end_of_group(i, self)?;
                    let hj = right.end_of_group(j, self)?;
                    for l in i..hi {
                        for r in j..hj {
                            self.emit(0, left.row(l), right.row(r))?;
                        }
                    }
                    (i, j) = (hi, hj);
                }
            }
        }
        // Справа больше нет подходящих ключей. Это включает случай
        // пустого входа и оставшиеся левые NULL в конце сортировки.
        if self.left_outer {
            for k in i..counts[0] {
                self.unmatched(left.row(k))?;
            }
        }
        Ok(comparisons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capacity_overflow_is_a_memory_error() {
        assert_eq!(workspace(usize::MAX), Err(MEMORY_LIMIT));
    }
}
