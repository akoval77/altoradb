//! Входы подготовленного оператора. Масштаб параметра не зависит от столбца.
use crate::{ColumnType, DecimalInput, Error, Value, TYPE_MISMATCH};
use std::borrow::Cow;

/// Для точного числа передавайте исходный коэффициент вместе с масштабом.
/// Value::Decimal описывает хранимую ячейку без масштаба и не подходит для ввода.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parameter {
    Value(Value),
    Decimal(DecimalInput),
}

/// Старые методы получают срез Value без копирования и сохраняют правила привязки.
#[derive(Clone, Copy)]
pub(crate) enum Binds<'a> {
    Legacy(&'a [Value]),
    Typed(&'a [Parameter]),
}

impl<'a> Binds<'a> {
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Legacy(values) => values.len(),
            Self::Typed(values) => values.len(),
        }
    }

    pub(crate) fn decimal(self, i: usize) -> Option<&'a DecimalInput> {
        match self {
            Self::Typed(values) => match values.get(i) {
                Some(Parameter::Decimal(n)) => Some(n),
                _ => None,
            },
            Self::Legacy(_) => None,
        }
    }

    pub(crate) fn value(self, i: usize) -> Result<&'a Value, Error> {
        let value = match self {
            Self::Legacy(values) => values.get(i),
            Self::Typed(values) => match values.get(i) {
                Some(Parameter::Value(value)) => Some(value),
                Some(Parameter::Decimal(_)) => return Err(TYPE_MISMATCH),
                None => None,
            },
        };
        value.ok_or(Error("BIND_COUNT"))
    }

    pub(crate) fn date(self, i: usize) -> Result<Value, Error> {
        match self.value(i)? {
            value @ (Value::Date(_) | Value::Null) => Ok(value.clone()),
            _ => Err(TYPE_MISMATCH),
        }
    }

    /// Для числовых выражений допустимы только точные целые.
    pub(crate) fn operand(self, i: usize) -> Result<Cow<'a, Value>, Error> {
        match self.decimal(i) {
            Some(n) => Ok(Cow::Owned(Value::Number(n.integer()?))),
            None => self.value(i).map(Cow::Borrowed),
        }
    }

    /// Числовые выражения используют те же позиции, что и исходные параметры.
    pub(crate) fn select_numbers(
        self,
        count: usize,
        types: &[ColumnType],
    ) -> Result<Vec<i64>, Error> {
        if self.len() != count {
            return Err(Error("BIND_COUNT"));
        }
        let mut numbers = vec![0; count];
        for (i, number) in numbers.iter_mut().enumerate() {
            let ty = types.get(i).copied().unwrap_or(ColumnType::Number);
            if ty.is_exact() {
                // TablePlan::read проверит границу после проверки прав и версии таблицы.
                continue;
            }
            match (ty, self.operand(i)?.as_ref()) {
                (ColumnType::Number, Value::Number(n)) => *number = *n,
                (ColumnType::Varchar2(_), Value::Null) => (),
                (ColumnType::Varchar2(width), Value::Text(s)) => {
                    if s.len() > width {
                        return Err(Error("STRING_LENGTH"));
                    }
                    if s.contains('\0') {
                        return Err(Error("BAD_ENCODING"));
                    }
                }
                _ => return Err(TYPE_MISMATCH),
            }
        }
        Ok(numbers)
    }
}
