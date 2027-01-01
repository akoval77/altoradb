//! Один INNER или LEFT JOIN с обязательной квалификацией столбцов.
use super::{resolve, Comparison, Error, Parser, Plan, Session, Symbol, Token, Word, SYNTAX};
use crate::{
    parser::ddl::TableName,
    select::join::{GroupPlan, JoinPlan, NullFilter},
    Privilege,
};

// В Value::Decimal хранится только коэффициент. Прямое сравнение,
// хеширование и статистика корректны при одинаковом масштабе.
// Для соединения преобразовывать значения к общему типу не нужно.
fn check_keys(left: crate::ColumnType, right: crate::ColumnType) -> Result<(), Error> {
    use crate::ColumnType::{Date, Decimal};
    match (left, right) {
        (Date, Date) => Ok(()),
        (Decimal(a), Decimal(b)) if a.scale() == b.scale() => Ok(()),
        _ => left.merge(right).map(|_| ()),
    }
}

pub(super) enum Fields {
    Columns(Vec<(Option<String>, String)>),
    Totals(super::Totals, Option<(String, String)>),
}

impl Parser<'_> {
    pub(super) fn join_select(
        &mut self,
        session: &Session,
        left: TableName,
        fields: Fields,
        typed_select: bool,
    ) -> Result<Plan, Error> {
        let left_outer = self.consume(Word("LEFT"))?;
        if left_outer {
            self.consume(Word("OUTER"))?;
        } else {
            self.consume(Word("INNER"))?;
        }
        self.expect(Word("JOIN"))?;
        let right = self.table_name()?;
        if matches!(&fields,Fields::Columns(cols) if cols.is_empty())
            || left.dictionary().is_some()
            || right.dictionary().is_some()
        {
            return Err(SYNTAX);
        }
        let tables = [
            session.lookup_table(left, Privilege::Select)?,
            session.lookup_table(right, Privilege::Select)?,
        ];
        if tables[0].name == tables[1].name {
            return Err(SYNTAX);
        }
        let locate = |name: &str, field: &str| {
            let side = tables
                .iter()
                .position(|t| t.name == name)
                .ok_or(Error("UNKNOWN_NAME"))?;
            Ok((side, resolve(&tables[side].columns, field)?))
        };
        self.expect(Word("ON"))?;
        let mut keys = [0; 2];
        let mut first = None;
        for operand in 0..2 {
            let qualifier = self.ddl_name()?;
            self.expect(Symbol(b'.'))?;
            self.comparisons = operand == 0;
            let field = self.ddl_name()?;
            self.comparisons = false;
            let (side, key) = locate(&qualifier, &field)?;
            if first == Some(side) {
                return Err(SYNTAX);
            }
            keys[side] = key;
            if operand == 0 {
                first = Some(side);
                self.expect(Token::Comparison(Comparison::Eq))?;
            }
        }
        let mut filter = None;
        let mut deadline = None;
        if self.consume(Word("WHERE"))? {
            loop {
                let qualifier = self.ddl_name()?;
                self.expect(Symbol(b'.'))?;
                self.comparisons = typed_select;
                let field = self.ddl_name()?;
                self.comparisons = false;
                let (side, column) = locate(&qualifier, &field)?;
                if self.consume(Word("IS"))? {
                    if filter.is_some() {
                        return Err(SYNTAX);
                    }
                    let is_null = !self.consume(Word("NOT"))?;
                    self.expect(Word("NULL"))?;
                    filter = Some(NullFilter {
                        column: (side, column),
                        is_null,
                    });
                } else {
                    let Token::Comparison(op) = self.current else {
                        return Err(SYNTAX);
                    };
                    let ty = tables[side].columns[column].column_type;
                    if !typed_select || deadline.is_some() || ty != crate::ColumnType::Date {
                        return Err(SYNTAX);
                    }
                    self.advance()?;
                    let rhs = match self.exact_parameter(ty)? {
                        Some(param) => super::Operand::ExactParam(param),
                        None => super::Operand::Literal(self.exact_bound(ty)?),
                    };
                    deadline = Some((side, super::Condition { column, op, rhs }));
                }
                if (filter.is_some() && deadline.is_some()) || !self.consume(Word("AND"))? {
                    break;
                }
            }
        }
        let group = if let Fields::Totals(_, Some((table, name))) = &fields {
            self.expect(Word("GROUP"))?;
            self.expect(Word("BY"))?;
            let qualifier = self.ddl_name()?;
            self.expect(Symbol(b'.'))?;
            let field = self.ddl_name()?;
            let key = locate(&qualifier, &field)?;
            if locate(table, name)? != key {
                return Err(SYNTAX);
            }
            if !matches!(
                tables[key.0].columns[key.1].column_type,
                crate::ColumnType::Varchar2(_)
            ) {
                return Err(crate::TYPE_MISMATCH);
            }
            Some(key)
        } else {
            None
        };
        let mut order = Vec::new();
        if matches!(fields, Fields::Columns(_)) && self.consume(Word("ORDER"))? {
            self.expect(Word("BY"))?;
            loop {
                let qualifier = self.ddl_name()?;
                self.expect(Symbol(b'.'))?;
                let field = self.ddl_name()?;
                let (side, column) = locate(&qualifier, &field)?;
                order.push((side, self.direction(column)?));
                if order.len() == 2 || !self.consume(Symbol(b','))? {
                    break;
                }
            }
        }
        self.consume(Symbol(b';'))?;
        self.expect(Token::End)?;
        check_keys(
            tables[0].columns[keys[0]].column_type,
            tables[1].columns[keys[1]].column_type,
        )?;

        let (projection, mut result) = match fields {
            Fields::Totals(totals, _) => totals.resolve(|qualifier, field| {
                let pos = locate(&qualifier.ok_or(SYNTAX)?, field)?;
                Ok((pos, tables[pos.0].columns[pos.1].column_type))
            })?,
            Fields::Columns(fields) => {
                let mut projection = Vec::new();
                for (qualifier, field) in fields {
                    projection.push(locate(&qualifier.ok_or(SYNTAX)?, &field)?);
                }
                let mut result = crate::result::ResultColumns::projection(
                    projection
                        .iter()
                        .map(|&(side, column)| &tables[side].columns[column]),
                    session.typed_columns(),
                );
                // Отсутствующая правая строка даёт NULL даже для ключа
                // с ограничением NOT NULL. Обычная база сохраняет Unknown.
                if left_outer && session.typed_columns() {
                    for (&(side, _), column) in projection.iter().zip(&mut result.descriptors) {
                        if side == 1 {
                            column.nullability = crate::Nullability::Nullable;
                        }
                    }
                }
                (super::Projection::Columns(projection), result)
            }
        };
        if let Some((side, column)) = group {
            let key = &tables[side].columns[column];
            let mut desc = key.descriptor();
            if left_outer && side == 1 {
                desc.nullability = crate::Nullability::Nullable;
            }
            result.names.insert(0, key.name.clone());
            result.types.insert(0, key.column_type);
            result.descriptors.insert(0, desc);
        }
        Ok(Plan::Join(JoinPlan {
            group: group.map(|key| {
                Box::new(GroupPlan {
                    key,
                    having: None,
                    order: Vec::new(),
                })
            }),
            filter,
            deadline,
            params: std::mem::take(&mut self.params),
            bind_types: self.bind_types.take().unwrap_or_default(),
            left_outer,
            tables,
            keys,
            result,
            projection,
            order,
        }))
    }
}
