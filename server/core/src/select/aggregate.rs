//! Позиции и типы хранятся в плане, состояние — только в одном исполнении.
use super::sum::DecimalSum;
use crate::{ColumnType, DecimalType, Error, Nullability, Value, OVERFLOW, TYPE_MISMATCH};

pub(crate) enum Aggregate<C = usize> {
    CountStar,
    Sum { column: C, result: DecimalType },
}

impl<C: Copy> Aggregate<C> {
    pub(crate) fn describe(&self) -> (ColumnType, Nullability) {
        match self {
            Self::CountStar => (ColumnType::Number, Nullability::NotNull),
            Self::Sum { result, .. } => (ColumnType::Decimal(*result), Nullability::Nullable),
        }
    }

    pub(super) fn start(&self) -> Accumulator<C> {
        match *self {
            Self::CountStar => Accumulator::Count(0),
            Self::Sum { column, result } => Accumulator::Sum {
                column,
                result,
                total: DecimalSum::default(),
            },
        }
    }
}

pub(super) enum Accumulator<C> {
    Count(i64),
    Sum {
        column: C,
        result: DecimalType,
        total: DecimalSum,
    },
}

impl<C: Copy> Accumulator<C> {
    pub(super) fn push<'a>(&mut self, cell: impl FnOnce(C) -> &'a Value) -> Result<(), Error> {
        match self {
            Self::Count(count) => super::increment(count),
            Self::Sum { column, total, .. } => {
                let coefficient = match cell(*column) {
                    Value::Null => None,
                    Value::Decimal(n) => Some(n.into()),
                    _ => return Err(TYPE_MISMATCH),
                };
                total.push(coefficient).map_err(|_| OVERFLOW)
            }
        }
    }

    pub(super) fn finish(self) -> Result<Value, Error> {
        match self {
            Self::Count(count) => Ok(Value::Number(count)),
            Self::Sum { result, total, .. } => match total.finish().map_err(|_| OVERFLOW)? {
                Some(n) => Ok(Value::Decimal(result.coefficient(n)?)),
                None => Ok(Value::Null),
            },
        }
    }
}

#[test]
fn count_overflow_is_checked_before_publishing() {
    let mut count = Accumulator::<usize>::Count(i64::MAX - 1);
    count.push(|_| unreachable!()).unwrap();
    assert!(matches!(count.push(|_| unreachable!()), Err(OVERFLOW)));
    assert!(matches!(count.finish(), Ok(Value::Number(i64::MAX))));
}
