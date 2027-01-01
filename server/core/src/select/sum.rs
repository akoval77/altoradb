//! Точная сумма коэффициентов одной колонки NUMBER(p,s).
//! Масштаб s остаётся в описании результата NUMBER(38,s).

const BASE: i128 = 10_i128.pow(38);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SumOverflow;

#[derive(Default)]
pub(crate) struct DecimalSum {
    // Сумма = high * BASE + low, 0 <= low < BASE. Каждая строка меняет
    // high максимум на единицу, поэтому для u64::MAX строк i128 достаточен.
    high: i128,
    low: u128,
    seen: bool,
}

impl DecimalSum {
    /// Проверяется только входной коэффициент. Промежуточная сумма может
    /// выйти за 38 цифр и позже вернуться в диапазон.
    pub(crate) fn push(&mut self, value: Option<i128>) -> Result<(), SumOverflow> {
        let Some(n) = value else {
            return Ok(());
        };
        if n <= -BASE || n >= BASE {
            return Err(SumOverflow);
        }

        // Для отрицательного n занимаем единицу старшего разряда.
        // Сумма двух остатков меньше 2 * 10^38 и помещается в u128.
        self.low += if n < 0 {
            self.high -= 1;
            (BASE + n) as u128
        } else {
            n as u128
        };
        if self.low >= BASE as u128 {
            self.low -= BASE as u128;
            self.high += 1;
        }
        self.seen = true;
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<Option<i128>, SumOverflow> {
        if !self.seen {
            return Ok(None);
        }
        // При high == -1 и low == 0 итог равен -BASE и уже не помещается.
        match self.high {
            0 => Ok(Some(self.low as i128)),
            -1 if self.low != 0 => Ok(Some(self.low as i128 - BASE)),
            _ => Err(SumOverflow),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: i128 = BASE - 1;

    fn sum(values: &[i128]) -> Result<Option<i128>, SumOverflow> {
        let mut total = DecimalSum::default();
        for &n in values {
            total.push(Some(n))?;
        }
        total.finish()
    }

    #[test]
    fn empty_null_and_zero_are_distinct() {
        assert!(sum(&[]) == Ok(None));
        let mut total = DecimalSum::default();
        total.push(None).unwrap();
        total.push(None).unwrap();
        assert!(total.finish() == Ok(None));

        let mut total = DecimalSum::default();
        for value in [None, Some(0), None] {
            total.push(value).unwrap();
        }
        assert!(total.finish() == Ok(Some(0)));
        assert!(sum(&[-MAX, MAX]) == Ok(Some(0)));
    }

    #[test]
    fn both_result_boundaries() {
        for sign in [-1, 1] {
            let limit = MAX * sign;
            assert!(sum(&[limit]) == Ok(Some(limit)));
            assert!(sum(&[limit - sign, sign]) == Ok(Some(limit)));
            assert!(sum(&[limit, sign]) == Err(SumOverflow));
            assert!(sum(&[limit, limit]) == Err(SumOverflow));
            assert!(sum(&[limit, sign, -sign]) == Ok(Some(limit)));
            assert!(sum(&[limit, sign, -limit, -sign, -sign]) == Ok(Some(-sign)));
        }
    }

    #[test]
    fn cancellation_outside_i128_in_both_directions() {
        for sign in [-1, 1] {
            let n = sign * MAX;
            for values in [[n, n, -n], [n, -n, n], [-n, n, n]] {
                assert!(sum(&values) == Ok(Some(n)));
            }
            assert!(sum(&[n, n, -n, -n, sign]) == Ok(Some(sign)));
        }
    }

    #[test]
    fn long_runs_preserve_a_single_unit() {
        for sign in [-1, 1] {
            let mut total = DecimalSum::default();
            for _ in 0..100_000 {
                total.push(Some(MAX * sign)).unwrap();
            }
            total.push(None).unwrap();
            total.push(Some(-sign)).unwrap();
            for _ in 0..100_000 {
                total.push(Some(-MAX * sign)).unwrap();
            }
            assert!(total.finish() == Ok(Some(-sign)));
        }
    }

    #[test]
    fn invalid_input_leaves_previous_sum_unchanged() {
        let mut total = DecimalSum::default();
        total.push(Some(-MAX)).unwrap();
        for n in [i128::MIN, -BASE, BASE, i128::MAX] {
            assert!(total.push(Some(n)) == Err(SumOverflow));
        }
        assert!(total.finish() == Ok(Some(-MAX)));
    }
}
