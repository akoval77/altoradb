//! Один внутренний JOIN с обязательной квалификацией столбцов.
use super::{resolve, Comparison, Error, Parser, Plan, Session, Symbol, Token, Word, SYNTAX};
use crate::{parser::ddl::TableName, select::join::JoinPlan, Privilege};

impl Parser<'_> {
    pub(super) fn join_select(
        &mut self,
        session: &Session,
        left: TableName,
        fields: Vec<(Option<String>, String)>,
    ) -> Result<Plan, Error> {
        self.consume(Word("INNER"))?;
        self.expect(Word("JOIN"))?;
        let right = self.table_name()?;
        if fields.is_empty() || left.dictionary().is_some() || right.dictionary().is_some() {
            return Err(SYNTAX);
        }
        let tables = [
            session.lookup_table(left, Privilege::Select)?,
            session.lookup_table(right, Privilege::Select)?,
        ];
        if tables.iter().any(|table| table.has_exact_columns()) {
            return Err(Error("UNSUPPORTED_COLUMN_TYPE"));
        }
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
        self.consume(Symbol(b';'))?;
        self.expect(Token::End)?;
        tables[0].columns[keys[0]]
            .column_type
            .merge(tables[1].columns[keys[1]].column_type)?;

        let mut projection = Vec::new();
        for (qualifier, field) in fields {
            projection.push(locate(&qualifier.ok_or(SYNTAX)?, &field)?);
        }
        let result = crate::result::ResultColumns::projection(
            projection
                .iter()
                .map(|&(side, column)| &tables[side].columns[column]),
            session.typed_columns(),
        );
        Ok(Plan::Join(JoinPlan {
            tables,
            keys,
            result,
            projection,
        }))
    }
}
