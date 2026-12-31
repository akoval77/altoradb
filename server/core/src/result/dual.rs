//! Типы точных констант принадлежат только выходу. Параметры остаются Value.
use super::{Descriptor, Nullability, ResultDescription, ResultValue, INVALID_PLAN};
use crate::{
    builtin::Inputs,
    exact::{Coeff, DecimalType, ExactCell, ExactType},
    ColumnType, Error, Projection,
};

pub(crate) enum Item {
    Legacy(Projection),
    Exact(ExactType, ExactCell),
}

impl Item {
    pub(crate) fn date(value: Option<crate::Date>) -> Self {
        Self::Exact(
            ExactType::Date,
            value.map_or(ExactCell::Null, ExactCell::Date),
        )
    }

    pub(crate) fn decimal(ty: DecimalType, value: Option<Coeff>) -> Self {
        Self::Exact(
            ExactType::Decimal(ty),
            value.map_or(ExactCell::Null, ExactCell::Decimal),
        )
    }

    fn descriptor(&self) -> Descriptor {
        match self {
            Self::Legacy(p) => p.column_type().into(),
            Self::Exact(ty, value) => Descriptor {
                data_type: (*ty).into(),
                nullability: if *value != ExactCell::Null {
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
                Item::Exact(_, value) => (*value).into(),
                Item::Legacy(p) => inputs.project(p, 0, &mut stack, &mut remaining)?.into(),
            });
        }
        Ok(row)
    }
}
