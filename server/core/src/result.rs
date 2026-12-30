//! Описание принадлежит плану. Расширенные ячейки существуют только на выходе SELECT.
use crate::{ColumnType, Description, Error, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultType {
    Number,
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
    pub fn precision(self) -> u8 {
        match self.data_type {
            ResultType::Number => 19,
            ResultType::Varchar2(_) => 0,
        }
    }

    pub fn scale(self) -> u8 {
        match self.data_type {
            ResultType::Number | ResultType::Varchar2(_) => 0,
        }
    }

    /// Максимум байтов данных, без тега и длины строки.
    pub fn size(self) -> usize {
        match self.data_type {
            ResultType::Number => 8,
            ResultType::Varchar2(width) => width,
        }
    }
}

impl From<ColumnType> for Descriptor {
    fn from(ty: ColumnType) -> Self {
        Self {
            data_type: match ty {
                ColumnType::Number => ResultType::Number,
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
    Text(String),
    Null,
}

impl From<Value> for ResultValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Number(n) => Self::Number(n),
            Value::Text(s) => Self::Text(s),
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

    pub(crate) fn describe<'a>(&'a self, params: &'a [String]) -> Result<Description<'a>, Error> {
        let description = Description {
            columns: &self.names,
            column_types: &self.types,
            descriptors: &self.descriptors,
            params,
        };
        description.check_width(self.names.len())?;
        for (&ty, &desc) in self.types.iter().zip(&self.descriptors) {
            if Descriptor::from(ty) != desc {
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

    fn check_result(&self, rows: &[Vec<ResultValue>]) -> Result<(), Error> {
        self.check_rows(rows)?;
        for row in rows {
            for (cell, desc) in row.iter().zip(self.descriptors) {
                let valid = match (cell, desc.data_type) {
                    (ResultValue::Null, _) => desc.nullability != Nullability::NotNull,
                    (ResultValue::Number(_), ResultType::Number) => true,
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
        desc: &Description<'_>,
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
        desc: &Description<'_>,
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
        let desc = plan.describe(&[]).unwrap();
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
        let desc = plan.describe(&[]).unwrap();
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
