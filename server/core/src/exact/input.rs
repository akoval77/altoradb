use crate::{ColumnType, Error, Value, OVERFLOW, TYPE_MISMATCH};

/// Входной параметр со значением coefficient × 10^(-scale).
/// Масштаб источника независим от типа столбца и может быть отрицательным.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecimalInput {
    coefficient: i128,
    scale: i32,
}

impl DecimalInput {
    /// Проверяем предел в 38 цифр до любого округления.
    pub fn new(coefficient: i128, scale: i32) -> Result<Self, Error> {
        if coefficient.unsigned_abs() >= 10u128.pow(38) {
            return Err(OVERFLOW);
        }
        Ok(Self { coefficient, scale })
    }

    pub fn coefficient(&self) -> i128 {
        self.coefficient
    }

    pub fn scale(&self) -> i32 {
        self.scale
    }

    pub(crate) fn assign(&self, target: ColumnType) -> Result<Value, Error> {
        match target {
            ColumnType::Decimal(ty) => ty.assign(self.coefficient, self.scale).map(Value::Decimal),
            ColumnType::Number => self.integer().map(Value::Number),
            _ => Err(TYPE_MISMATCH),
        }
    }

    /// Для целых ключей и границ фильтра потеря дробной части запрещена.
    pub(crate) fn integer(&self) -> Result<i64, Error> {
        if self.coefficient == 0 {
            return Ok(0);
        }
        // Ненулевое целое i64 содержит до 19 цифр, вход — до 38.
        let n = match self.scale {
            -18..=0 => self
                .coefficient
                .checked_mul(10i128.pow((-self.scale) as u32))
                .ok_or(OVERFLOW)?,
            1..=37 => {
                let factor = 10i128.pow(self.scale as u32);
                if self.coefficient % factor != 0 {
                    return Err(OVERFLOW);
                }
                self.coefficient / factor
            }
            _ => return Err(OVERFLOW),
        };
        i64::try_from(n).map_err(|_| OVERFLOW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DecimalType;

    fn decimal(input: &DecimalInput, p: i16, s: i16) -> Result<i128, Error> {
        let target = ColumnType::Decimal(DecimalType::new(p, s).unwrap());
        let Value::Decimal(n) = input.assign(target)? else {
            panic!("expected decimal");
        };
        Ok(n.into())
    }

    #[test]
    fn validate_source_before_rounding() {
        let bound = 10i128.pow(38);
        for n in [i128::MIN, -bound, bound, i128::MAX] {
            assert_eq!(DecimalInput::new(n, i32::MAX), Err(OVERFLOW));
        }
        for n in [1 - bound, bound - 1] {
            let input = DecimalInput::new(n, 38).unwrap();
            assert_eq!(input.coefficient(), n);
            assert_eq!(input.scale(), 38);
            assert_eq!(decimal(&input, 38, 38), Ok(n));
            assert_eq!(decimal(&input, 1, 0), Ok(n.signum()));
            assert_eq!(input.integer(), Err(OVERFLOW));
            assert_eq!(input.assign(ColumnType::Date), Err(TYPE_MISMATCH));
            assert_eq!(input.assign(ColumnType::Varchar2(1)), Err(TYPE_MISMATCH));
        }
    }

    #[test]
    fn round_each_target_once_and_check_carry() {
        for sign in [-1, 1] {
            let input = DecimalInput::new(sign * 149, 2).unwrap();
            assert_eq!(decimal(&input, 2, 1), Ok(sign * 15));
            assert_eq!(decimal(&input, 1, 0), Ok(sign));
            assert_eq!(input.assign(ColumnType::Number), Err(OVERFLOW));

            let carry = DecimalInput::new(sign * 995, 2).unwrap();
            assert_eq!(decimal(&carry, 2, 1), Err(OVERFLOW));
            assert_eq!(decimal(&carry, 3, 1), Ok(sign * 100));
            let half = DecimalInput::new(sign * 5 * 10i128.pow(37), 38).unwrap();
            assert_eq!(decimal(&half, 1, 0), Ok(sign));
        }
    }

    #[test]
    fn bound_shifts_before_exponentiation() {
        for scale in [i32::MIN, i32::MAX] {
            let zero = DecimalInput::new(0, scale).unwrap();
            assert_eq!(decimal(&zero, 38, 38), Ok(0));
            assert_eq!(zero.integer(), Ok(0));
        }
        for scale in [39, i32::MAX] {
            let tiny = DecimalInput::new(10i128.pow(38) - 1, scale).unwrap();
            assert_eq!(decimal(&tiny, 1, 0), Ok(0));
            assert_eq!(tiny.integer(), Err(OVERFLOW));
        }
        for scale in [-38, i32::MIN] {
            let huge = DecimalInput::new(-1, scale).unwrap();
            assert_eq!(decimal(&huge, 38, 0), Err(OVERFLOW));
            assert_eq!(decimal(&huge, 38, 38), Err(OVERFLOW));
            assert_eq!(huge.integer(), Err(OVERFLOW));
        }
        let big = DecimalInput::new(-9, -36).unwrap();
        assert_eq!(decimal(&big, 38, 1), Ok(-9 * 10i128.pow(37)));
        assert_eq!(decimal(&big, 38, 2), Err(OVERFLOW));
    }

    #[test]
    fn integer_requires_exact_division_and_signed_range() {
        for n in [i64::MIN, i64::MAX] {
            let input = DecimalInput::new(i128::from(n) * 10, 1).unwrap();
            assert_eq!(input.assign(ColumnType::Number), Ok(Value::Number(n)));
            let outside = i128::from(n) + i128::from(n.signum());
            assert_eq!(
                DecimalInput::new(outside, 0).unwrap().integer(),
                Err(OVERFLOW)
            );
        }
        let unit = DecimalInput::new(-10i128.pow(37), 37).unwrap();
        assert_eq!(unit.integer(), Ok(-1));
        let big = DecimalInput::new(-9, -18).unwrap();
        assert_eq!(big.integer(), Ok(-9 * 10i64.pow(18)));
        for (n, scale) in [(-1, 1), (1, -19), (10i128.pow(38) - 1, -1)] {
            assert_eq!(
                DecimalInput::new(n, scale).unwrap().integer(),
                Err(OVERFLOW)
            );
        }
    }
}
