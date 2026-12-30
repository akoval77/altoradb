//! Типы точных констант принадлежат только выходу. Параметры остаются Value.
use super::{Descriptor, Nullability, ResultDescription, ResultType, ResultValue, INVALID_PLAN};
use crate::{builtin::Inputs, ColumnType, Error, Projection};

pub(crate) enum Item {
    Legacy(Projection),
    Date(Option<crate::Date>),
    Decimal {
        precision: u8,
        scale: u8,
        value: Option<i128>,
    },
}

impl Item {
    fn descriptor(&self) -> Descriptor {
        match self {
            Self::Legacy(p) => p.column_type().into(),
            Self::Date(value) => Descriptor {
                data_type: ResultType::Date,
                nullability: if value.is_some() {
                    Nullability::NotNull
                } else {
                    Nullability::Nullable
                },
            },
            Self::Decimal {
                precision,
                scale,
                value,
            } => Descriptor {
                data_type: ResultType::Decimal {
                    precision: *precision,
                    scale: *scale,
                },
                nullability: if value.is_some() {
                    Nullability::NotNull
                } else {
                    Nullability::Nullable
                },
            },
        }
    }
}

pub(crate) struct Dual {
    columns: Vec<String>,
    items: Vec<Item>,
    descriptors: Vec<Descriptor>,
    params: Vec<String>,
    pub(crate) bind_types: Vec<ColumnType>,
}

impl Dual {
    pub(crate) fn new(
        columns: Vec<String>,
        items: Vec<Item>,
        params: Vec<String>,
        bind_types: Vec<ColumnType>,
    ) -> Self {
        let descriptors = items.iter().map(Item::descriptor).collect();
        Self {
            columns,
            items,
            descriptors,
            params,
            bind_types,
        }
    }

    pub(crate) fn describe(&self) -> Result<ResultDescription<'_>, Error> {
        if self.params.len() != self.bind_types.len()
            || self.params.len() > 32
            || self.columns.len() != self.items.len()
            || !(1..=32).contains(&self.columns.len())
            || self
                .items
                .iter()
                .map(Item::descriptor)
                .ne(self.descriptors.iter().copied())
        {
            return Err(INVALID_PLAN);
        }
        for desc in &self.descriptors {
            desc.validate()?;
        }
        Ok(ResultDescription {
            columns: &self.columns,
            params: &self.params,
            descriptors: &self.descriptors,
        })
    }

    pub(crate) fn row(
        &self,
        inputs: Inputs<'_>,
        mut remaining: usize,
    ) -> Result<Vec<ResultValue>, Error> {
        let mut stack = Vec::new();
        let mut row = Vec::with_capacity(self.items.len());
        for item in &self.items {
            row.push(match item {
                Item::Date(value) => value.map_or(ResultValue::Null, ResultValue::Date),
                Item::Legacy(p) => inputs.project(p, 0, &mut stack, &mut remaining)?.into(),
                Item::Decimal { value, .. } => {
                    value.map_or(ResultValue::Null, ResultValue::Decimal)
                }
            });
        }
        Ok(row)
    }
}
