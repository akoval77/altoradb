//! Общая грамматика UPDATE и присваивания результата до фиксации DDL
//! и при компиляции процедуры. Обе команды принадлежат одной ветви.
use super::*;

impl BlockParser<'_> {
    fn update_equality(&mut self) -> Result<(), Error> {
        self.p.ddl_name()?;
        self.p.expect(Token::Comparison(Comparison::Eq))?;
        self.member_name()?;
        Ok(())
    }

    pub(super) fn update_syntax(&mut self) -> Result<(), Error> {
        self.p.expect(Word("UPDATE"))?;
        self.write_target()?;
        self.p.expect(Word("SET"))?;
        self.update_equality()?;
        self.p.expect(Word("WHERE"))?;
        self.update_equality()?;
        self.p.expect(Word("AND"))?;
        self.update_equality()?;
        let mut count = 2;
        while self.p.consume(Word("AND"))? {
            if count == 32 {
                return Err(Error("COLUMN_LIMIT"));
            }
            self.update_equality()?;
            count += 1;
        }
        self.p.expect(Symbol(b';'))?;
        self.member_name()?;
        self.p.expect(Token::Assign)?;
        // Разрешаем % только при чтении следующего токена после SQL.
        self.p.percent_suffix = true;
        let sql = self.p.expect(Word("SQL"));
        self.p.percent_suffix = false;
        sql?;
        self.p.expect(Symbol(b'%'))?;
        self.p.expect(Word("ROWCOUNT"))
    }
}
