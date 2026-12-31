//! Сравнение исходного числа с целыми коэффициентами одной колонки.
use super::{DecimalInput, DecimalType, ExactType};
use crate::{
    parameter::Binds, parser::select::Comparison, select::Predicate, Error, Value, TYPE_MISMATCH,
};

#[derive(Debug)]
pub(crate) struct ExactParam {
    pub slot: usize,
    pub ty: ExactType,
}

impl ExactParam {
    pub(crate) fn bind(&self, binds: Binds<'_>, op: Comparison) -> Result<Predicate, Error> {
        let i = self.slot;
        match self.ty {
            ExactType::Date => Ok(Predicate::Compare(op, binds.date(i)?)),
            ExactType::Decimal(ty) => {
                if let Some(input) = binds.decimal(i) {
                    return ty.predicate(input, op);
                }
                match (binds, binds.value(i)?) {
                    (Binds::Typed(_), Value::Number(n)) => {
                        ty.predicate(&DecimalInput::new(i128::from(*n), 0)?, op)
                    }
                    (Binds::Typed(_), Value::Null) => Ok(Predicate::Empty),
                    _ => Err(TYPE_MISMATCH),
                }
            }
        }
    }
}

impl DecimalType {
    // Первые ключи >= x и > x. Конец домена служит маркером, а не ключом.
    pub(crate) fn cuts(self, input: &DecimalInput) -> (i128, i128) {
        let n = input.coefficient();
        if n == 0 {
            return (0, 1);
        }
        let end = 10i128.pow(self.precision.into());
        let start = 1 - end;
        let shift = i64::from(self.scale) - i64::from(input.scale());
        let (floor, fractional) = if shift >= 0 {
            // Проверяем разрядность до умножения даже при предельном масштабе.
            if i64::from(n.unsigned_abs().ilog10()) + shift >= i64::from(self.precision) {
                return if n < 0 { (start, start) } else { (end, end) };
            }
            (n * 10i128.pow(shift as u32), false)
        } else if shift <= -38 {
            // Модуль ненулевого коэффициента строго меньше 10^38.
            (if n < 0 { -1 } else { 0 }, true)
        } else {
            let divisor = 10i128.pow((-shift) as u32);
            (n.div_euclid(divisor), n.rem_euclid(divisor) != 0)
        };
        (
            (floor + i128::from(fractional)).clamp(start, end),
            (floor + 1).clamp(start, end),
        )
    }

    fn predicate(self, input: &DecimalInput, op: Comparison) -> Result<Predicate, Error> {
        use Comparison::*;
        use Predicate::*;
        let (a, b) = self.cuts(input);
        let end = 10i128.pow(self.precision.into());
        let start = 1 - end;
        // Непустое равенство всегда точечное. Остальные диапазоны
        // нормализуем к одной включённой нижней или исключённой верхней границе.
        let (kind, key) = match op {
            Eq if a == b => return Ok(Empty),
            Ne if a == b => return Ok(NonNull),
            Eq | Ne => (op, a),
            Lt => (Lt, a),
            Le => (Lt, b),
            Gt => (Ge, b),
            Ge => (Ge, a),
        };
        Ok(match kind {
            Lt if key == start => Empty,
            Ge if key == end => Empty,
            Lt if key == end => NonNull,
            Ge if key == start => NonNull,
            _ => Compare(kind, Value::Decimal(self.coefficient(key)?)),
        })
    }
}
