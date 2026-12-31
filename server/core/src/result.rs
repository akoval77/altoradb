//! Описание принадлежит плану. Расширенные ячейки существуют только на выходе SELECT.
pub(crate) mod dual;
use crate::{exact::DecimalType, ColumnType, Description, Error, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultType {
    Number,
    Decimal { precision: u8, scale: u8 },
    Date,
    Varchar2(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nullability {
    Unknown,
    NotNull,
    Nullable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Descriptor {
    pub data_type: ResultType,
    pub nullability: Nullability,
}

impl Descriptor {
    fn validate(self) -> Result<(), Error> {
        if let ResultType::Decimal { precision, scale } = self.data_type {
            DecimalType::new(precision.into(), scale.into()).map_err(|_| INVALID_PLAN)?;
        }
        Ok(())
    }

    pub fn precision(self) -> u8 {
        match self.data_type {
            ResultType::Number => 19,
            ResultType::Decimal { precision, .. } => precision,
            ResultType::Varchar2(_) | ResultType::Date => 0,
        }
    }

    pub fn scale(self) -> u8 {
        match self.data_type {
            ResultType::Number | ResultType::Varchar2(_) | ResultType::Date => 0,
            ResultType::Decimal { scale, .. } => scale,
        }
    }

    /// Максимум байтов данных, без тега и длины строки.
    pub fn size(self) -> usize {
        match self.data_type {
            ResultType::Number => 8,
            ResultType::Decimal { .. } => 16,
            ResultType::Date => 7,
            ResultType::Varchar2(width) => width,
        }
    }
}

impl From<ColumnType> for Descriptor {
    fn from(ty: ColumnType) -> Self {
        Self {
            data_type: match ty {
                ColumnType::Number => ResultType::Number,
                ColumnType::Decimal(ty) => crate::exact::ExactType::Decimal(ty).into(),
                ColumnType::Date => ResultType::Date,
                ColumnType::Varchar2(width) => ResultType::Varchar2(width),
            },
            nullability: Nullability::Unknown,
        }
    }
}

/// Ячейка SELECT. Для привязок, таблиц и журнала остаётся Value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultValue {
    Number(i64),
    Decimal(i128),
    Date(crate::Date),
    Text(String),
    Null,
}

impl From<Value> for ResultValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Number(n) => Self::Number(n),
            Value::Text(s) => Self::Text(s),
            Value::Decimal(n) => Self::Decimal(n.into()),
            Value::Date(d) => Self::Date(d),
            Value::Null => Self::Null,
        }
    }
}

pub(crate) const INVALID_PLAN: Error = Error("INVALID_PLAN");

pub(crate) struct ResultColumns {
    pub names: Vec<String>,
    pub types: Vec<ColumnType>,
    pub descriptors: Vec<Descriptor>,
}

impl ResultColumns {
    pub(crate) fn new(names: Vec<String>, types: Vec<ColumnType>) -> Self {
        let descriptors = types.iter().copied().map(Descriptor::from).collect();
        Self {
            names,
            types,
            descriptors,
        }
    }

    pub(crate) fn projection<'a>(
        fields: impl Iterator<Item = &'a crate::TableColumn>,
        typed: bool,
    ) -> Self {
        let (names, types, descriptors) = fields
            .map(|field| {
                let descriptor = if typed {
                    field.descriptor()
                } else {
                    Descriptor::from(field.column_type)
                };
                (field.name.clone(), field.column_type, descriptor)
            })
            .collect();
        Self {
            names,
            types,
            descriptors,
        }
    }

    pub(crate) fn describe<'a>(&'a self, params: &'a [String]) -> Result<Description<'a>, Error> {
        let description = Description {
            columns: &self.names,
            column_types: &self.types,
            descriptors: &self.descriptors,
            params,
        };
        description.check_width(self.names.len())?;
        // ColumnType не задаёт допустимость NULL. Её задаёт определение столбца.
        for (&ty, &desc) in self.types.iter().zip(&self.descriptors) {
            if Descriptor::from(ty).data_type != desc.data_type {
                return Err(INVALID_PLAN);
            }
        }
        Ok(description)
    }
}

impl Description<'_> {
    pub(crate) fn check_width(&self, width: usize) -> Result<(), Error> {
        if !(1..=32).contains(&width)
            || self.columns.len() != width
            || self.column_types.len() != width
            || self.descriptors.len() != width
        {
            return Err(INVALID_PLAN);
        }
        Ok(())
    }

    pub(crate) fn check_rows<T>(&self, rows: &[Vec<T>]) -> Result<(), Error> {
        self.check_width(self.columns.len())?;
        if rows.iter().any(|row| row.len() != self.columns.len()) {
            return Err(INVALID_PLAN);
        }
        Ok(())
    }
}
/// Описание выдачи без преобразования типов проекции в типы хранения.
#[derive(Debug, Clone, Copy)]
pub struct ResultDescription<'a> {
    pub columns: &'a [String],
    pub descriptors: &'a [Descriptor],
    pub params: &'a [String],
}

impl<'a> From<Description<'a>> for ResultDescription<'a> {
    fn from(d: Description<'a>) -> Self {
        Self {
            columns: d.columns,
            descriptors: d.descriptors,
            params: d.params,
        }
    }
}

impl ResultDescription<'_> {
    fn check_result(&self, rows: &[Vec<ResultValue>]) -> Result<(), Error> {
        let width = self.columns.len();
        if !(1..=32).contains(&width)
            || self.descriptors.len() != width
            || rows.iter().any(|row| row.len() != width)
        {
            return Err(INVALID_PLAN);
        }
        for d in self.descriptors {
            d.validate()?;
        }
        for row in rows {
            for (cell, desc) in row.iter().zip(self.descriptors) {
                let valid = match (cell, desc.data_type) {
                    (ResultValue::Null, _) => desc.nullability != Nullability::NotNull,
                    (ResultValue::Number(_), ResultType::Number)
                    | (ResultValue::Date(_), ResultType::Date) => true,
                    (ResultValue::Decimal(n), ResultType::Decimal { precision, scale }) => {
                        DecimalType::new(precision.into(), scale.into())
                            .map_err(|_| INVALID_PLAN)?
                            .coefficient(*n)?;
                        true
                    }
                    (ResultValue::Text(text), ResultType::Varchar2(width)) => {
                        !text.is_empty() && text.len() <= width && !text.contains('\0')
                    }
                    _ => false,
                };
                if !valid {
                    return Err(crate::TYPE_MISMATCH);
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn convert(row: Vec<Value>) -> Vec<ResultValue> {
    row.into_iter().map(ResultValue::from).collect()
}

pub(crate) struct ResultRows {
    rows: std::vec::IntoIter<Vec<ResultValue>>,
}

impl ResultRows {
    // До into_iter известна ёмкость внешнего массива, включая свободные слоты.
    pub(crate) fn open(
        rows: Vec<Vec<ResultValue>>,
        desc: &ResultDescription<'_>,
        budget: usize,
    ) -> Result<(Self, usize), Error> {
        const LIMIT: Error = Error("RESULT_LIMIT");
        desc.check_result(&rows)?;
        let mut remaining = budget
            .checked_sub(
                rows.capacity()
                    .checked_mul(size_of::<Vec<ResultValue>>())
                    .ok_or(LIMIT)?,
            )
            .ok_or(LIMIT)?;
        for row in &rows {
            remaining = remaining
                .checked_sub(
                    row.capacity()
                        .checked_mul(size_of::<ResultValue>())
                        .ok_or(LIMIT)?,
                )
                .ok_or(LIMIT)?;
            for cell in row {
                if let ResultValue::Text(s) = cell {
                    remaining = remaining.checked_sub(s.capacity()).ok_or(LIMIT)?;
                }
            }
        }
        Ok((
            Self {
                rows: rows.into_iter(),
            },
            budget - remaining,
        ))
    }

    pub(crate) fn fetch(
        &mut self,
        desc: &ResultDescription<'_>,
        limit: usize,
    ) -> Result<Vec<Vec<ResultValue>>, Error> {
        crate::check_fetch_limit(limit)?;
        desc.check_result(&self.rows.as_slice()[..limit.min(self.rows.len())])?;
        Ok(self.rows.by_ref().take(limit).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ResultValue::{Null, Number, Text};

    #[test]
    fn damaged_last_row_rejects_entire_batch_without_advancing() {
        let plan = ResultColumns::new(vec!["N".into()], vec![ColumnType::Number]);
        let desc = plan.describe(&[]).unwrap().into();
        for bad in [vec![], vec![Null, Null]] {
            let rows = vec![vec![Text("x".into())], bad.clone()];
            // Сначала форма всех строк, затем проверка типов.
            assert_eq!(
                ResultRows::open(rows, &desc, 1024).err(),
                Some(INVALID_PLAN)
            );
            let (mut cursor, _) =
                ResultRows::open(vec![vec![Number(1)], vec![Number(2)]], &desc, 1024).unwrap();
            cursor.rows.as_mut_slice()[1] = bad;
            assert_eq!(cursor.fetch(&desc, 2), Err(INVALID_PLAN));
            assert_eq!(cursor.fetch(&desc, 1).unwrap(), [[Number(1)]]);
        }
        let rows = vec![vec![Number(1)], vec![Text("x".into())]];
        assert_eq!(
            ResultRows::open(rows, &desc, 1024).err(),
            Some(crate::TYPE_MISMATCH)
        );
    }

    #[test]
    fn counts_spare_capacity_at_each_level() {
        let plan = ResultColumns::new(vec!["V".into()], vec![ColumnType::Varchar2(1)]);
        let desc = plan.describe(&[]).unwrap().into();
        let make = || {
            let mut rows = Vec::with_capacity(3);
            let mut row = Vec::with_capacity(4);
            let mut s = String::with_capacity(101);
            s.push('x');
            row.push(Text(s));
            rows.push(row);
            rows
        };
        let size = 3 * size_of::<Vec<ResultValue>>() + 4 * size_of::<ResultValue>() + 101;
        assert_eq!(ResultRows::open(make(), &desc, size).unwrap().1, size);
        assert_eq!(
            ResultRows::open(make(), &desc, size - 1).err(),
            Some(Error("RESULT_LIMIT"))
        );
    }
}

#[cfg(test)]
mod decimal_tests {
    use super::*;

    #[test]
    fn minimum_i128_and_out_of_range_values_do_not_advance_fetch() {
        let names = ["D".into()];
        let descriptors = [Descriptor {
            data_type: ResultType::Decimal {
                precision: 38,
                scale: 2,
            },
            nullability: Nullability::NotNull,
        }];
        let desc = ResultDescription {
            columns: &names,
            descriptors: &descriptors,
            params: &[],
        };
        for n in [i128::MIN, -10i128.pow(38), 10i128.pow(38), i128::MAX] {
            let rows = vec![vec![ResultValue::Decimal(0)], vec![ResultValue::Decimal(1)]];
            let (mut c, _) = ResultRows::open(rows, &desc, 1024).unwrap();
            c.rows.as_mut_slice()[1][0] = ResultValue::Decimal(n);
            assert_eq!(c.fetch(&desc, 2), Err(crate::OVERFLOW));
            assert_eq!(c.fetch(&desc, 1).unwrap(), [[ResultValue::Decimal(0)]]);
        }
    }
}
