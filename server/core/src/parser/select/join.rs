//! Два источника с квалифицированными именами в JOIN или коррелированном подзапросе.
use super::{resolve, Comparison, Error, Parser, Plan, Session, Symbol, Token, Word, SYNTAX};
use crate::{
    parser::ddl::TableName,
    select::join::{GroupPlan, Having, JoinPlan, NullFilter},
    Existence, Privilege,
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
    Columns(Vec<super::SelectedColumn>),
    Totals(super::Totals, Option<(String, String)>),
}

// После разбора ключей и условий обе формы используют общие проекцию и сортировку.
struct JoinInput {
    sources: Sources,
    keys: [usize; 2],
    left_outer: bool,
    existence: Option<Existence>,
    filter: Option<NullFilter>,
    deadline: Option<(usize, super::Condition)>,
}

// Позиции сторон задаёт FROM, а порядок операндов равенства на них не влияет.
struct Sources {
    tables: [std::sync::Arc<crate::Table>; 2],
    aliases: [Option<String>; 2],
}

impl Sources {
    fn new(
        session: &Session,
        [left, right]: [TableName; 2],
        aliases: [Option<String>; 2],
    ) -> Result<Self, Error> {
        if left.dictionary(session.package_dictionary).is_some()
            || right.dictionary(session.package_dictionary).is_some()
        {
            return Err(SYNTAX);
        }
        let tables = [
            session.lookup_table(left, Privilege::Select)?,
            session.lookup_table(right, Privilege::Select)?,
        ];
        let sources = Self { tables, aliases };
        if sources.visible(0) == sources.visible(1)
            || (sources.tables[0].name == sources.tables[1].name
                && sources.aliases.iter().any(Option::is_none))
        {
            return Err(SYNTAX);
        }
        Ok(sources)
    }

    fn visible(&self, side: usize) -> &str {
        self.aliases[side]
            .as_deref()
            .unwrap_or(&self.tables[side].name)
    }

    fn locate(&self, name: &str, field: &str) -> Result<(usize, usize), Error> {
        let side = (0..2)
            .find(|&i| self.visible(i) == name)
            .ok_or(Error("UNKNOWN_NAME"))?;
        Ok((side, resolve(&self.tables[side].columns, field)?))
    }

    fn check_keys(&self, keys: [usize; 2]) -> Result<(), Error> {
        check_keys(
            self.tables[0].columns[keys[0]].column_type,
            self.tables[1].columns[keys[1]].column_type,
        )
    }
}

impl Parser<'_> {
    fn source_equality(&mut self, sources: &Sources) -> Result<[usize; 2], Error> {
        let mut keys = [0; 2];
        let mut first = None;
        for operand in 0..2 {
            let qualifier = self.ddl_name()?;
            self.expect(Symbol(b'.'))?;
            self.comparisons = operand == 0;
            let field = self.ddl_name()?;
            self.comparisons = false;
            let (side, key) = sources.locate(&qualifier, &field)?;
            if first == Some(side) {
                return Err(SYNTAX);
            }
            keys[side] = key;
            if operand == 0 {
                first = Some(side);
                self.expect(Token::Comparison(Comparison::Eq))?;
            }
        }
        Ok(keys)
    }

    fn group_options(
        &mut self,
        key: (usize, usize),
        projection: &super::Projection<(usize, usize)>,
        locate: impl Fn(&str, &str) -> Result<(usize, usize), Error>,
    ) -> Result<Box<GroupPlan>, Error> {
        let super::Projection::Aggregates(items) = projection else {
            return Err(SYNTAX);
        };
        // Ключ занимает позицию 0. Псевдоним COUNT и порядок показателей произвольны.
        let count = items
            .iter()
            .position(|i| matches!(i, super::Aggregate::CountStar))
            .map(|i| i + 1);
        let having = if self.consume(Word("HAVING"))? {
            let column = count.ok_or(SYNTAX)?;
            self.expect(Word("COUNT"))?;
            self.expect(Symbol(b'('))?;
            self.expect(Symbol(b'*'))?;
            self.comparisons = true;
            self.expect(Symbol(b')'))?;
            self.comparisons = false;
            self.expect(Token::Comparison(Comparison::Ge))?;
            let Token::Number(text) = self.current else {
                return Err(SYNTAX);
            };
            let minimum = text.parse::<i64>().map_err(|_| SYNTAX)?;
            self.advance()?;
            Some(Having { column, minimum })
        } else {
            None
        };
        let mut order = Vec::new();
        if self.consume(Word("ORDER"))? {
            self.expect(Word("BY"))?;
            let mut name = self.ddl_name()?;
            if name == "COUNT" && self.consume(Symbol(b'('))? {
                self.expect(Symbol(b'*'))?;
                self.expect(Symbol(b')'))?;
                order.push(self.direction(count.ok_or(SYNTAX)?)?);
                if !self.consume(Symbol(b','))? {
                    return Ok(Box::new(GroupPlan { key, having, order }));
                }
                name = self.ddl_name()?;
            }
            self.expect(Symbol(b'.'))?;
            if locate(&name, &self.ddl_name()?)? != key {
                return Err(SYNTAX);
            }
            order.push(self.direction(0)?);
        }
        Ok(Box::new(GroupPlan { key, having, order }))
    }

    fn date_condition(&mut self, column: usize, op: Comparison) -> Result<super::Condition, Error> {
        let ty = crate::ColumnType::Date;
        let rhs = match self.exact_parameter(ty)? {
            Some(param) => super::Operand::ExactParam(param),
            None => super::Operand::Literal(self.exact_bound(ty)?),
        };
        Ok(super::Condition { column, op, rhs })
    }

    pub(super) fn exists_select(
        &mut self,
        session: &Session,
        left: TableName,
        alias: String,
        columns: Vec<super::SelectedColumn>,
    ) -> Result<Plan, Error> {
        if columns.is_empty() {
            return Err(SYNTAX);
        }
        self.expect(Word("WHERE"))?;
        let mode = if self.consume(Word("NOT"))? {
            Existence::NotExists
        } else {
            Existence::Exists
        };
        self.expect(Word("EXISTS"))?;
        self.expect(Symbol(b'('))?;
        self.expect(Word("SELECT"))?;
        self.expect(Token::Number("1"))?;
        self.expect(Word("FROM"))?;
        let right = self.table_name()?;
        let inner = self.source_alias()?.ok_or(SYNTAX)?;
        self.expect(Word("WHERE"))?;
        let sources = Sources::new(session, [left, right], [Some(alias), Some(inner)])?;
        let keys = self.source_equality(&sources)?;
        let deadline = if self.consume(Word("AND"))? {
            if !session.typed_columns() {
                return Err(SYNTAX);
            }
            let qualifier = self.ddl_name()?;
            self.expect(Symbol(b'.'))?;
            self.comparisons = true;
            let field = self.ddl_name()?;
            self.comparisons = false;
            let (side, column) = sources.locate(&qualifier, &field)?;
            if side != 1
                || sources.tables[side].columns[column].column_type != crate::ColumnType::Date
            {
                return Err(SYNTAX);
            }
            self.expect(Token::Comparison(Comparison::Le))?;
            Some((side, self.date_condition(column, Comparison::Le)?))
        } else {
            None
        };
        self.expect(Symbol(b')'))?;
        self.finish_join(
            session,
            Fields::Columns(columns),
            JoinInput {
                sources,
                keys,
                left_outer: false,
                existence: Some(mode),
                filter: None,
                deadline,
            },
        )
    }

    pub(super) fn join_select(
        &mut self,
        session: &Session,
        left: TableName,
        left_alias: Option<String>,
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
        let right_alias = self.source_alias()?;
        if matches!(&fields,Fields::Columns(cols) if cols.is_empty()) {
            return Err(SYNTAX);
        }
        let sources = Sources::new(session, [left, right], [left_alias, right_alias])?;
        let tables = &sources.tables;
        let locate = |name: &str, field: &str| sources.locate(name, field);
        self.expect(Word("ON"))?;
        let keys = self.source_equality(&sources)?;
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
                    deadline = Some((side, self.date_condition(column, op)?));
                }
                if (filter.is_some() && deadline.is_some()) || !self.consume(Word("AND"))? {
                    break;
                }
            }
        }
        self.finish_join(
            session,
            fields,
            JoinInput {
                sources,
                keys,
                left_outer,
                existence: None,
                filter,
                deadline,
            },
        )
    }

    fn finish_join(
        &mut self,
        session: &Session,
        fields: Fields,
        input: JoinInput,
    ) -> Result<Plan, Error> {
        let JoinInput {
            sources,
            keys,
            left_outer,
            existence,
            filter,
            deadline,
        } = input;
        let tables = &sources.tables;
        let locate = |name: &str, field: &str| {
            // После закрывающей скобки внутренний источник больше не виден.
            if existence.is_some() && name != sources.visible(0) {
                return Err(Error("UNKNOWN_NAME"));
            }
            sources.locate(name, field)
        };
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
        if group.is_none() {
            self.consume(Symbol(b';'))?;
            self.expect(Token::End)?;
        }
        sources.check_keys(keys)?;

        let (projection, mut result) = match fields {
            Fields::Totals(totals, _) => totals.resolve(|qualifier, field| {
                let pos = locate(&qualifier.ok_or(SYNTAX)?, field)?;
                Ok((pos, tables[pos.0].columns[pos.1].column_type))
            })?,
            Fields::Columns(fields) => {
                let mut projection = Vec::new();
                for field in &fields {
                    projection.push(locate(
                        field.qualifier.as_deref().ok_or(SYNTAX)?,
                        &field.name,
                    )?);
                }
                let mut result = crate::result::ResultColumns::projection(
                    projection
                        .iter()
                        .map(|&(side, column)| &tables[side].columns[column]),
                    session.typed_columns(),
                );
                // Имя результата не участвует в разрешении ссылок на входные столбцы.
                for (name, field) in result.names.iter_mut().zip(fields) {
                    if let Some(alias) = field.alias {
                        *name = alias;
                    }
                }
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
        let group = if let Some((side, column)) = group {
            let key = &tables[side].columns[column];
            let mut desc = key.descriptor();
            if left_outer && side == 1 {
                desc.nullability = crate::Nullability::Nullable;
            }
            result.names.insert(0, key.name.clone());
            result.types.insert(0, key.column_type);
            result.descriptors.insert(0, desc);
            let options = self.group_options((side, column), &projection, locate)?;
            self.consume(Symbol(b';'))?;
            self.expect(Token::End)?;
            Some(options)
        } else {
            None
        };
        Ok(Plan::Join(JoinPlan {
            group,
            filter,
            deadline,
            params: std::mem::take(&mut self.params),
            bind_types: self.bind_types.take().unwrap_or_default(),
            left_outer,
            existence,
            tables: sources.tables,
            keys,
            result,
            projection,
            order,
        }))
    }
}
