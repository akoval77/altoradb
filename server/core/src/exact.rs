//! Масштаб хранимых значений принадлежит колонке даже для NULL.
//! Представление в памяти не задаёт формат диска или сетевого протокола.
mod input;
mod predicate;
pub use input::DecimalInput;
pub(crate) use predicate::ExactParam;

use crate::{ColumnType, Date, Error, ResultType, ResultValue, Value, OVERFLOW, TYPE_MISMATCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Тип NUMBER(p,s) с проверенными точностью 1..=38 и масштабом 0..=p.
pub struct DecimalType {
    precision: u8,
    scale: u8,
}

impl DecimalType {
    pub fn new(precision: i16, scale: i16) -> Result<Self, Error> {
        if !(1..=38).contains(&precision) {
            return Err(Error("DECIMAL_PRECISION"));
        }
        if !(0..=precision).contains(&scale) {
            return Err(Error("DECIMAL_SCALE"));
        }
        Ok(Self {
            precision: precision as u8,
            scale: scale as u8,
        })
    }

    pub fn precision(self) -> u8 {
        self.precision
    }

    pub fn scale(self) -> u8 {
        self.scale
    }

    pub(crate) fn whole_digits(self) -> usize {
        usize::from(self.precision - self.scale)
    }

    /// Для CAST берём уже округлённый литерал, для параметра — исходный
    /// коэффициент. В обоих случаях округляем половины от нуля.
    fn assign(self, n: i128, source_scale: i32) -> Result<Coeff, Error> {
        let shift = i64::from(self.scale) - i64::from(source_scale);
        let converted = if n == 0 || shift < -38 {
            0
        } else if shift < 0 {
            let factor = 10i128.pow((-shift) as u32);
            let round = (n % factor).abs() >= factor / 2;
            n / factor + if round { n.signum() } else { 0 }
        } else if shift == 0 {
            n
        } else {
            let digits = n.unsigned_abs().ilog10() + 1;
            if i64::from(digits) + shift > i64::from(self.precision) {
                return Err(OVERFLOW);
            }
            // Произведение содержит не больше 38 цифр.
            n * 10i128.pow(shift as u32)
        };
        self.coefficient(converted)
    }

    pub(crate) fn check(self, n: i128) -> Result<(), Error> {
        let bound = 10i128.pow(self.precision.into());
        if n <= -bound || n >= bound {
            return Err(OVERFLOW);
        }
        Ok(())
    }

    /// Коэффициент уже округлён до масштаба колонки. Не берём abs у i128::MIN.
    pub fn coefficient(self, n: i128) -> Result<Coeff, Error> {
        self.check(n)?;
        let words = ((n >> 64) as i64, n as u64);
        #[cfg(target_pointer_width = "32")]
        let words = Box::new(words);
        Ok(Coeff(words))
    }
}

// В 32-разрядном процессе встроенная пара расширила бы все ячейки
// с 16 до 24 байт, даже в обычном профиле.
#[cfg(target_pointer_width = "32")]
type Words = Box<(i64, u64)>;
#[cfg(not(target_pointer_width = "32"))]
type Words = (i64, u64);

/// При одном масштабе сравнение старшей знаковой и младшей беззнаковой
/// частей по порядку совпадает с порядком i128.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Coeff(Words);

impl From<&Coeff> for i128 {
    fn from(Coeff(words): &Coeff) -> Self {
        (i128::from(words.0) << 64) | i128::from(words.1)
    }
}

impl From<Coeff> for i128 {
    fn from(value: Coeff) -> Self {
        Self::from(&value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExactType {
    Decimal(DecimalType),
    Date,
}

impl From<ExactType> for ResultType {
    fn from(ty: ExactType) -> Self {
        match ty {
            ExactType::Decimal(DecimalType { precision, scale }) => {
                Self::Decimal { precision, scale }
            }
            ExactType::Date => Self::Date,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExactCell {
    Decimal(Coeff),
    Date(Date),
    Null,
}

impl ExactType {
    pub(crate) fn assign(self, value: &ExactCell, target: ColumnType) -> Result<Value, Error> {
        match (self, value, target) {
            (Self::Decimal(source), ExactCell::Decimal(n), ColumnType::Decimal(ty)) => {
                ty.assign(n.into(), source.scale.into()).map(Value::Decimal)
            }
            (Self::Date, ExactCell::Date(d), ColumnType::Date) => Ok(Value::Date(*d)),
            (Self::Decimal(_), ExactCell::Null, ColumnType::Decimal(_))
            | (Self::Date, ExactCell::Null, ColumnType::Date) => Ok(Value::Null),
            _ => Err(TYPE_MISMATCH),
        }
    }

    // Граница WHERE не должна округляться или сужаться до точности колонки.
    pub(crate) fn bound(self, value: ExactCell, target: ColumnType) -> Result<Value, Error> {
        match (self, target) {
            (Self::Decimal(a), ColumnType::Decimal(b)) if a.scale == b.scale => {
                self.assign(&value, ColumnType::Decimal(a))
            }
            (Self::Date, ColumnType::Date) => self.assign(&value, target),
            _ => Err(TYPE_MISMATCH),
        }
    }
}

impl From<&ExactCell> for ResultValue {
    fn from(cell: &ExactCell) -> Self {
        match cell {
            ExactCell::Decimal(n) => Self::Decimal(n.into()),
            ExactCell::Date(d) => Self::Date(*d),
            ExactCell::Null => Self::Null,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_decimal_domain_preserves_signed_extremes() {
        let mut count = 0;
        for p in 1..=38 {
            let bound = 10i128.pow(p as u32);
            for s in 0..=p {
                let ty = DecimalType::new(p, s).unwrap();
                for n in [-bound + 1, -1, 0, 1, bound - 1] {
                    let cell = ExactCell::Decimal(ty.coefficient(n).unwrap());
                    assert_eq!(ResultValue::from(&cell), ResultValue::Decimal(n));
                }
                for n in [i128::MIN, -bound, bound, i128::MAX] {
                    assert_eq!(ty.coefficient(n), Err(OVERFLOW));
                }
                count += 1;
            }
        }
        assert_eq!(count, 779);
        for (p, s) in [(0, -1), (-1, 0), (39, 1)] {
            assert_eq!(DecimalType::new(p, s), Err(Error("DECIMAL_PRECISION")));
        }
        for s in [-1, 39] {
            assert_eq!(DecimalType::new(38, s), Err(Error("DECIMAL_SCALE")));
        }
    }

    #[test]
    fn signed_order_across_word_boundaries() {
        let ty = DecimalType::new(38, 0).unwrap();
        let word = 1i128 << 64;
        for pivot in [-word, -word / 2, 0, word / 2, word] {
            let [a, b, c] = [pivot - 1, pivot, pivot + 1].map(|n| {
                let value = ty.coefficient(n).unwrap();
                assert_eq!(i128::from(&value), n);
                value
            });
            assert!(a < b && b < c);
        }
    }

    #[test]
    fn date_cell_requires_a_valid_calendar_and_clock() {
        let d = Date::new(2000, 2, 29, 23, 59, 59).unwrap();
        assert_eq!(ResultValue::from(&ExactCell::Date(d)), ResultValue::Date(d));
        for (y, h, m, s) in [
            (1900, 0, 0, 0),
            (2000, 24, 0, 0),
            (2000, 0, 60, 0),
            (2000, 0, 0, 60),
        ] {
            assert_eq!(Date::new(y, 2, 29, h, m, s), Err(Error("INVALID_DATE")));
        }
    }
}
