//! Проекция v7 выбирается только при наличии новой константы.
//! Обычный SQL остаётся на пути v6, включая CAST строкового параметра.
use super::{parser, statement, Parser, PrepareMode, StatementPlan, Token, DUAL};
use crate::result::dual::{Dual, Item};
use crate::{select::Plan, Error, Projection, Session, TYPE_MISMATCH};
use Token::{Symbol, Word};

pub(crate) fn prepare(
    session: &Session,
    sql: &str,
    mode: PrepareMode,
) -> Result<StatementPlan, Error> {
    let mut p = parser(sql)?;
    if session.typed_columns() && ["INSERT", "UPDATE", "DELETE"].iter().any(|w| p.at(Word(w))) {
        // DML разбирает типизированные константы в контексте целевой колонки.
        return statement(session, sql, mode);
    }
    if !p.at(Word("SELECT")) {
        // За именем CAST может стоять вызов обычной пакетной процедуры.
        return statement(session, sql, mode).map_err(|error| {
            if forbidden_constant(&mut p) {
                TYPE_MISMATCH
            } else {
                error
            }
        });
    }
    if !extended(&mut p, session.typed_columns())? {
        return statement(session, sql, mode);
    }
    let mut p = parser(sql)?;
    p.bind_types = Some(Vec::new());
    p.expect(Word("SELECT"))?;
    let mut columns = Vec::new();
    let mut items = Vec::new();
    loop {
        if items.len() == 32 {
            return Err(Error("COLUMN_LIMIT"));
        }
        let (item, name) = if let Some(constant) = p.constant()? {
            if matches!(p.current, Symbol(b'+' | b'-' | b'*' | b'/')) {
                return Err(TYPE_MISMATCH);
            }
            (constant, None)
        } else {
            let (item, name) = p.builtin_item(session.user())?;
            if matches!(item, Projection::Column(_)) {
                return Err(Error("UNKNOWN_NAME"));
            }
            (Item::Legacy(item), name)
        };
        p.column_alias(&mut columns, true, name)?;
        items.push(item);
        if !p.consume(Symbol(b','))? {
            break;
        }
    }
    if p.source()?.name != DUAL.name {
        return Err(TYPE_MISMATCH);
    }
    p.consume(Symbol(b';'))?;
    p.expect(Token::End)?;
    Ok(StatementPlan::Select(Plan::Dual(Dual::new(
        columns,
        items,
        p.params,
        p.bind_types.unwrap(),
    ))))
}

// В блоке или DML меняем исходную диагностику только при полном
// совпадении формы константы. CAST(i) может быть элементом коллекции.
fn forbidden_constant(p: &mut Parser<'_>) -> bool {
    p.comparisons = true;
    let mut qualified = false;
    while !p.at(Token::End) {
        if !qualified {
            let cursor = (p.current, p.start, p.rest);
            if let Ok(Some(_)) = p.constant() {
                return true;
            }
            (p.current, p.start, p.rest) = cursor;
        }
        qualified = p.at(Symbol(b'.'));
        if p.advance().is_err() {
            break;
        }
    }
    false
}

// Первый проход отличает функцию от одноимённых идентификаторов и проверяет
// область применения до разрешения имён таблиц, переменных и процедур.
fn extended(p: &mut Parser<'_>, typed: bool) -> Result<bool, Error> {
    p.comparisons = true;
    let mut allowed = p.at(Word("SELECT"));
    let mut source = false;
    let mut found = false;
    let mut item_start = false;
    let mut depth = 0usize;
    while !p.at(Token::End) {
        if p.constant()?.is_some() {
            if source || !allowed || !item_start || depth != 0 {
                return Err(TYPE_MISMATCH);
            }
            found = true;
            item_start = false;
            continue;
        }
        item_start = p.at(Symbol(b',')) || p.at(Word("SELECT"));
        if p.at(Symbol(b'(')) {
            depth += 1;
        }
        if p.at(Symbol(b')')) {
            depth = depth.saturating_sub(1);
        }
        if p.at(Word("FROM")) {
            p.advance()?;
            source = true;
            if p.consume(Word("SYS"))? && !p.consume(Symbol(b'.'))? {
                allowed = false;
            }
            if !p.at(Word("DUAL")) {
                if typed && !found {
                    // Фильтр пользовательской таблицы проверяет масштаб сам.
                    return Ok(false);
                }
                allowed = false;
            }
            if found && !allowed {
                return Err(TYPE_MISMATCH);
            }
            item_start = false;
            continue;
        }
        if source
            && ["UNION", "ORDER", "WHERE", "JOIN", "GROUP", "HAVING"]
                .iter()
                .any(|w| p.at(Word(w)))
        {
            if found {
                return Err(TYPE_MISMATCH);
            }
            allowed = false;
        }
        p.advance()?;
    }
    Ok(found)
}

impl Parser<'_> {
    pub(super) fn constant(&mut self) -> Result<Option<Item>, Error> {
        if self.at(Word("TO_DATE")) {
            let cursor = (self.current, self.start, self.rest);
            self.advance()?;
            if self.consume(Symbol(b'('))? {
                let Token::Text(value) = self.current else {
                    return Err(super::SYNTAX);
                };
                self.advance()?;
                self.expect(Symbol(b','))?;
                let Token::Text(mask) = self.current else {
                    return Err(super::SYNTAX);
                };
                self.advance()?;
                self.expect(Symbol(b')'))?;
                return Ok(Some(Item::date(Some(crate::Date::parse(value, mask)?))));
            }
            (self.current, self.start, self.rest) = cursor;
            return Ok(None);
        }
        if !self.at(Word("CAST")) {
            return Ok(None);
        }
        let cursor = (self.current, self.start, self.rest);
        self.advance()?;
        if self.consume(Symbol(b'('))?
            && (self.at(Word("NULL"))
                || matches!(self.current, Token::Number(_) | Symbol(b'-' | b'+')))
        {
            if self.at(Word("NULL")) {
                let null = (self.current, self.start, self.rest);
                self.advance()?;
                self.expect(Word("AS"))?;
                if self.consume(Word("DATE"))? {
                    self.expect(Symbol(b')'))?;
                    return Ok(Some(Item::date(None)));
                }
                (self.current, self.start, self.rest) = null;
            }
            return self.decimal().map(Some);
        }
        (self.current, self.start, self.rest) = cursor;
        Ok(None)
    }
}
