//! Позиции и типы хранятся в плане, состояние — только в одном исполнении.
use super::sum::DecimalSum;
use crate::{ColumnType, DecimalType, Error, Nullability, Value, OVERFLOW, TYPE_MISMATCH};

pub(crate) enum Aggregate {
    CountStar,
    Sum { column: usize, result: DecimalType },
}

impl Aggregate {
    pub(crate) fn describe(&self) -> (ColumnType, Nullability) {
        match self {
            Self::CountStar => (ColumnType::Number, Nullability::NotNull),
            Self::Sum { result, .. } => (ColumnType::Decimal(*result), Nullability::Nullable),
        }
    }

    pub(super) fn start(&self) -> Accumulator {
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

pub(super) enum Accumulator {
    Count(i64),
    Sum {
        column: usize,
        result: DecimalType,
        total: DecimalSum,
    },
}

impl Accumulator {
    pub(super) fn push(&mut self, row: &[Value]) -> Result<(), Error> {
        match self {
            Self::Count(count) => super::increment(count),
            Self::Sum { column, total, .. } => {
                let coefficient = match &row[*column] {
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
