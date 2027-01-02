use super::catalog::{Relation, BANNER, DUAL, LOCAL_USER, VERSION};
use super::{
    Binary, Branch, ColumnType, Error, Expression, Op, Order, Projection, Statement, OVERFLOW,
};

pub(super) mod ddl;
mod decimal;
pub(super) mod dml;
pub(crate) mod dual;
pub(super) mod insert;
pub(super) mod output;
pub(super) mod select;
pub(super) mod tx;

const SYNTAX: Error = Error("SYNTAX");
const POSITION: Error = Error("ORDER_POSITION");
const PARAM_LIMIT: usize = 32;
const SQL_LIMIT: usize = 65_536;

#[derive(Clone, Copy, PartialEq)]
enum Token<'a> {
    Word(&'a str),
    Number(&'a str),
    Text(&'a str),
    Bind(&'a str),
    Comparison(select::Comparison),
    Named,
    Assign,
    Symbol(u8),
    End,
}

fn identifier(input: &str, allow_dollar: bool) -> Result<(&str, &str), Error> {
    if !input.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(SYNTAX);
    }
    let len = input
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || (allow_dollar && *b == b'$'))
        .count();
    if len > 30 {
        return Err(Error("NAME_LENGTH"));
    }
    Ok(input.split_at(len))
}

// Возвращаем содержимое в исходном виде. Двойные кавычки-апострофы
// внутри литерала не завершают токен.
fn quoted(input: &str) -> Result<(Token<'_>, &str), Error> {
    let mut chars = input.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch == '\'' && chars.next_if(|(_, next)| *next == '\'').is_none() {
            return Ok((Token::Text(&input[..i]), &input[i + 1..]));
        }
    }
    Err(SYNTAX)
}

fn scan<'a>(start: &mut &'a str, comparisons: bool) -> Result<(Token<'a>, &'a str), Error> {
    scan_next(start, comparisons, false)
}

fn scan_next<'a>(
    start: &mut &'a str,
    comparisons: bool,
    percent_suffix: bool,
) -> Result<(Token<'a>, &'a str), Error> {
    let mut input = start.trim_ascii_start();
    loop {
        *start = input;
        if let Some(comment) = input.strip_prefix("--") {
            input = comment
                .split_once(['\r', '\n'])
                .map_or("", |(_, rest)| rest);
        } else if let Some(comment) = input.strip_prefix("/*") {
            input = comment.split_once("*/").ok_or(SYNTAX)?.1;
        } else {
            break;
        }
        input = input.trim_ascii_start();
    }
    let Some(&first) = input.as_bytes().first() else {
        return Ok((Token::End, input));
    };
    match first {
        b'0'..=b'9' => {
            let len = input.bytes().take_while(u8::is_ascii_digit).count();
            let (number, rest) = input.split_at(len);
            if rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
                return Err(SYNTAX);
            }
            Ok((Token::Number(number), rest))
        }
        b'\'' => quoted(&input[1..]),
        b'A'..=b'Z' | b'a'..=b'z' => {
            let (word, rest) = identifier(input, true)?;
            // Alternative quoting is not part of the supported literal grammar.
            if rest.starts_with('\'')
                && (word.eq_ignore_ascii_case("q") || word.eq_ignore_ascii_case("nq"))
            {
                return Err(SYNTAX);
            }
            Ok((Token::Word(word), rest))
        }
        b'%' if percent_suffix => Ok((Token::Symbol(first), &input[1..])),
        b':' if comparisons && input.starts_with(":=") => Ok((Token::Assign, &input[2..])),
        b':' => {
            let (name, rest) = identifier(&input[1..], false)?;
            Ok((Token::Bind(name), rest))
        }
        b'=' if comparisons && input.starts_with("=>") => Ok((Token::Named, &input[2..])),
        b'=' | b'<' | b'>' | b'!' if comparisons => select::comparison(input),
        b'+' | b'-' | b'*' | b'/' | b'(' | b')' | b',' | b';' | b'.' => {
            Ok((Token::Symbol(first), &input[1..]))
        }
        _ => Err(SYNTAX),
    }
}

type CheckName = fn(&mut Parser<'_>, &str) -> Result<(), Error>;

struct Parser<'a> {
    current: Token<'a>,
    start: &'a str,
    // Локальные имена доступны только в числовых операндах вложенного SQL.
    locals: Vec<&'a str>,
    // Только вложенный SELECT процедуры собирает имя и длину хвоста
    // от позиции ссылки для диагностики совпадений со столбцами.
    local_refs: Option<Vec<(&'a str, usize)>>,
    rest: &'a str,
    comparisons: bool,
    // Только при чтении имени столбца в объявлении локальной переменной.
    percent_suffix: bool,
    predicates: PredicateOptions,
    // Хранимые процедуры получают только формальные параметры.
    allow_binds: bool,
    // Предварительный разбор CREATE PACKAGE ещё не связывает имена.
    unbound_name: Option<CheckName>,
    params: Vec<String>,
    // У верхнеуровневого SELECT с расширениями типы идут в порядке params.
    bind_types: Option<Vec<ColumnType>>,
}

/// Разбирает один оператор, проверяет его форму и назначает позиции параметров.
pub fn prepare(sql: &str) -> Result<Statement, Error> {
    prepare_builtin(sql, LOCAL_USER)
}

pub(crate) fn prepare_builtin(sql: &str, user: &str) -> Result<Statement, Error> {
    parser(sql)?.query(user)
}

pub(crate) enum StatementPlan {
    Select(crate::select::Plan),
    Insert(std::sync::Arc<crate::Table>, insert::Insert),
    Change(dml::DmlPlan),
    Output(std::sync::Arc<output::OutputPlan>),
}

/// Разрешения для параметров сравнений при подготовке одного оператора.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PredicateOptions {
    /// Сравнения по DATE.
    pub date: bool,
    /// Сравнения по NUMBER(p,s).
    pub number: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PrepareMode {
    Sql,
    WithOutput,
    Predicates(PredicateOptions),
}

pub(crate) fn statement(
    session: &crate::Session,
    sql: &str,
    mode: PrepareMode,
) -> Result<StatementPlan, Error> {
    let mut p = parser(sql)?;
    let enable_v6 = mode != PrepareMode::Sql;
    // Вложенный SQL блока и восстановление используют собственный parser().
    if let PrepareMode::Predicates(options) = mode {
        if session.typed_columns() {
            p.predicates = options;
        }
    }
    if enable_v6 && (p.at(Token::Word("BEGIN")) || p.at(Token::Word("DECLARE"))) {
        Ok(StatementPlan::Output(std::sync::Arc::new(
            session.prepare_output(sql)?,
        )))
    } else if p.at(Token::Word("SELECT")) {
        if enable_v6 {
            p.bind_types = Some(Vec::new());
        }
        select::prepare_parser(session, &mut p).map(StatementPlan::Select)
    } else if p.at(Token::Word("INSERT")) {
        let (name, insert) = insert::parse_values(sql, session)?;
        let table = session.lookup_table(name, crate::Privilege::Insert)?;
        if table.columns.len() != insert.width() {
            return Err(Error("COLUMN_COUNT"));
        }
        Ok(StatementPlan::Insert(table, insert))
    } else {
        session.parse_dml(p).map(StatementPlan::Change)
    }
}

fn parser(sql: &str) -> Result<Parser<'_>, Error> {
    if sql.len() > SQL_LIMIT {
        return Err(Error("SQL_LENGTH"));
    }
    if sql.contains('\0') {
        return Err(SYNTAX);
    }
    let mut start = sql;
    let (current, rest) = scan(&mut start, false)?;
    Ok(Parser {
        current,
        start,
        locals: Vec::new(),
        local_refs: None,
        rest,
        comparisons: false,
        percent_suffix: false,
        predicates: PredicateOptions::default(),
        allow_binds: true,
        unbound_name: None,
        params: Vec::new(),
        bind_types: None,
    })
}

impl<'a> Parser<'a> {
    fn record_reference(&mut self) {
        if let (Some(refs), Token::Word(name)) = (&mut self.local_refs, self.current) {
            if self.locals.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                refs.push((name, self.start.len()));
            }
        }
    }

    fn advance(&mut self) -> Result<(), Error> {
        self.start = self.rest;
        (self.current, self.rest) =
            scan_next(&mut self.start, self.comparisons, self.percent_suffix)?;
        if !self.allow_binds && matches!(self.current, Token::Bind(_)) {
            return Err(Error("BIND_IN_PACKAGE"));
        }
        Ok(())
    }

    fn at(&self, token: Token<'_>) -> bool {
        match (self.current, token) {
            (Token::Word(word), Token::Word(expected)) => word.eq_ignore_ascii_case(expected),
            _ => self.current == token,
        }
    }

    fn consume(&mut self, token: Token<'_>) -> Result<bool, Error> {
        if !self.at(token) {
            return Ok(false);
        }
        self.advance()?;
        Ok(true)
    }

    fn expect(&mut self, token: Token<'_>) -> Result<(), Error> {
        if self.consume(token)? {
            Ok(())
        } else {
            Err(SYNTAX)
        }
    }

    fn query(&mut self, user: &str) -> Result<Statement, Error> {
        let mut columns = Vec::new();
        let mut branches = Vec::new();
        let mut column_types: Vec<ColumnType> = Vec::new();
        loop {
            if branches.len() == 1024 {
                return Err(Error("BRANCH_LIMIT"));
            }
            self.expect(Token::Word("SELECT"))?;
            let (source, branch) = self.select_from(&mut columns, user)?;
            let types = branch.column_types();
            if types.len() != columns.len() {
                return Err(Error("COLUMN_COUNT"));
            }
            if branches.is_empty() {
                column_types = types;
            } else {
                for (ty, next) in column_types.iter_mut().zip(types) {
                    *ty = ty.merge(next)?;
                }
            }
            branches.push((source, branch));
            if !self.consume(Token::Word("UNION"))? {
                break;
            }
            self.expect(Token::Word("ALL"))?;
        }
        let order = self.order(columns.len())?;
        self.consume(Token::Symbol(b';'))?;
        self.expect(Token::End)?;
        Ok(Statement {
            result: crate::result::ResultColumns::new(columns, column_types),
            params: std::mem::take(&mut self.params),
            bind_types: self.bind_types.take().unwrap_or_default(),
            branches,
            order,
        })
    }

    fn source(&mut self) -> Result<Relation, Error> {
        self.expect(Token::Word("FROM"))?;
        if self.consume(Token::Word("SYS"))? && !self.consume(Token::Symbol(b'.'))? {
            return Err(Error("EXPECTED_DUAL"));
        }
        if self.consume(Token::Word("DUAL"))? {
            Ok(DUAL)
        } else if self.consume(Token::Word("V$VERSION"))? {
            Ok(VERSION)
        } else {
            Err(Error("EXPECTED_DUAL"))
        }
    }

    fn builtin_item(&mut self, user: &str) -> Result<(Projection, Option<&'static str>), Error> {
        let mut name = None;

        let projection = if self.bind_types.is_some() && self.consume(Token::Word("CAST"))? {
            self.cast_text()?
        } else if self.consume(Token::Word("USER"))? {
            name = Some("USER");
            Projection::Text(user.into())
        } else if self.consume(Token::Word(BANNER.name))? {
            name = Some(BANNER.name);
            Projection::Column(BANNER)
        } else if let Token::Text(raw) = self.current {
            let text = raw.replace("''", "'");
            if text.len() > 4000 {
                return Err(Error("STRING_LENGTH"));
            }
            self.advance()?;
            Projection::Text(text)
        } else {
            let mut expr = Vec::new();
            self.expression(&mut expr, 0, 0)?;
            Projection::Number(expr)
        };
        Ok((projection, name))
    }

    fn select_from(
        &mut self,
        columns: &mut Vec<String>,
        user: &str,
    ) -> Result<(Relation, Branch), Error> {
        let first = columns.is_empty();
        if self.consume(Token::Symbol(b'*'))? {
            let source = self.source()?;
            if source.columns.is_empty() {
                return Err(SYNTAX);
            }
            if first {
                columns.extend(source.columns.iter().map(|column| column.name.to_owned()));
            }
            let items = source
                .columns
                .iter()
                .copied()
                .map(Projection::Column)
                .collect();
            return Ok((source, Branch::Project(items)));
        }
        let first_token = self.start;
        if self.consume(Token::Word("COUNT"))? {
            if !self.consume(Token::Symbol(b'('))? {
                self.start = first_token;
                return Err(Error("UNKNOWN_NAME"));
            }
            self.expect(Token::Symbol(b'*'))?;
            self.expect(Token::Symbol(b')'))?;
            self.column_alias(columns, first, None)?;
            return Ok((self.source()?, Branch::CountStar));
        }

        let mut expressions = Vec::new();
        let mut banner_start = None;
        loop {
            if expressions.len() == 32 {
                return Err(Error("COLUMN_LIMIT"));
            }
            let start = self.start;
            let (projection, name) = self.builtin_item(user)?;
            if matches!(projection, Projection::Column(_)) {
                banner_start.get_or_insert(start);
            }
            expressions.push(projection);
            self.column_alias(columns, first, name)?;
            if !self.consume(Token::Symbol(b','))? {
                break;
            }
        }
        let source = self.source()?;
        if source.name != DUAL.name
            && expressions
                .iter()
                .any(|e| matches!(e, Projection::TextParam(..)))
        {
            return Err(SYNTAX);
        }
        if let Some(start) = banner_start {
            if !source.columns.contains(&BANNER) {
                self.start = start;
                return Err(Error("UNKNOWN_NAME"));
            }
        }
        Ok((source, Branch::Project(expressions)))
    }

    fn column_alias(
        &mut self,
        columns: &mut Vec<String>,
        first: bool,
        default: Option<&str>,
    ) -> Result<(), Error> {
        let alias = self.alias()?;
        if first {
            columns.push(match alias.or(default) {
                Some(name) => name.to_ascii_uppercase(),
                None => format!("EXPR_{}", columns.len() + 1),
            });
        }
        Ok(())
    }

    fn alias(&mut self) -> Result<Option<&'a str>, Error> {
        if self.at(Token::Word("FROM")) || self.at(Token::Symbol(b',')) {
            return Ok(None);
        }
        self.consume(Token::Word("AS"))?;
        match self.current {
            Token::Word(name) if !name.contains('$') => {
                if [
                    "SELECT", "FROM", "AS", "UNION", "ALL", "ORDER", "BY", "ASC", "DESC",
                ]
                .iter()
                .any(|word| name.eq_ignore_ascii_case(word))
                {
                    return Err(SYNTAX);
                }
                self.advance()?;
                Ok(Some(name))
            }
            _ => Err(SYNTAX),
        }
    }

    fn order(&mut self, width: usize) -> Result<Option<Order>, Error> {
        if !self.consume(Token::Word("ORDER"))? {
            return Ok(None);
        }
        self.expect(Token::Word("BY"))?;
        let Token::Number(text) = self.current else {
            return Err(POSITION);
        };
        let position = text.parse::<usize>().map_err(|_| POSITION)?;
        if !(1..=width).contains(&position) {
            return Err(POSITION);
        }
        self.advance()?;
        self.direction(position - 1).map(Some)
    }

    fn direction(&mut self, column: usize) -> Result<Order, Error> {
        let descending = self.consume(Token::Word("DESC"))?;
        if !descending {
            self.consume(Token::Word("ASC"))?;
        }
        Ok(Order { column, descending })
    }

    fn cast_text(&mut self) -> Result<Projection, Error> {
        self.expect(Token::Symbol(b'('))?;
        let Token::Bind(name) = self.current else {
            return Err(SYNTAX);
        };
        self.advance()?;
        self.expect(Token::Word("AS"))?;
        self.expect(Token::Word("VARCHAR2"))?;
        self.expect(Token::Symbol(b'('))?;
        let Token::Number(size) = self.current else {
            return Err(SYNTAX);
        };
        let width = size
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=4000).contains(n))
            .ok_or(Error("STRING_LENGTH"))?;
        self.advance()?;
        self.expect(Token::Symbol(b')'))?;
        self.expect(Token::Symbol(b')'))?;
        let index = self.typed_param(name, ColumnType::Varchar2(width))?;
        Ok(Projection::TextParam(index, width))
    }

    fn param(&mut self, name: &str) -> Result<usize, Error> {
        self.typed_param(name, ColumnType::Number)
    }

    fn typed_param(&mut self, name: &str, ty: ColumnType) -> Result<usize, Error> {
        if let Some(index) = self
            .params
            .iter()
            .position(|p| p.eq_ignore_ascii_case(name))
        {
            if let Some(types) = &mut self.bind_types {
                // Одно значение обязано уместиться во всех местах использования.
                types[index] = match (types[index], ty) {
                    (previous, _) if previous == ty => ty,
                    (ColumnType::Varchar2(a), ColumnType::Varchar2(b)) => {
                        ColumnType::Varchar2(a.min(b))
                    }
                    _ => return Err(super::TYPE_MISMATCH),
                };
            }
            return Ok(index);
        }
        let index = self.params.len();
        // Внутренние ссылки на локальные значения не занимают внешние слоты.
        if index == PARAM_LIMIT + self.locals.len() {
            return Err(Error("PARAM_LIMIT"));
        }
        if let Some(types) = &mut self.bind_types {
            types.push(ty);
        }
        self.params.push(name.to_ascii_uppercase());
        Ok(index)
    }

    // Цепочки равного приоритета разбираем циклом слева направо.
    fn expression(&mut self, expr: &mut Expression, min: u8, depth: usize) -> Result<(), Error> {
        self.operand(expr, depth)?;
        loop {
            let (priority, op) = match self.current {
                Token::Symbol(b'+') => (1, Binary::Add),
                Token::Symbol(b'-') => (1, Binary::Subtract),
                Token::Symbol(b'*') => (2, Binary::Multiply),
                Token::Symbol(b'/') => (2, Binary::Divide),
                _ => break,
            };
            if priority < min {
                break;
            }
            self.advance()?;
            self.expression(expr, priority + 1, depth)?;
            expr.push(Op::Binary(op));
        }
        Ok(())
    }

    fn operand(&mut self, expr: &mut Expression, depth: usize) -> Result<(), Error> {
        if depth > 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        // Как в v1–v3, проверяем следующий токен до разрешения имени
        // и значения. При ошибке операнда диагностика указывает на него.
        self.record_reference();
        let token = self.current;
        let start = self.start;
        self.advance()?;
        if let (Token::Word(name), Some(validate)) = (token, self.unbound_name) {
            if self.at(Token::Symbol(b'(')) {
                return Err(SYNTAX);
            }
            return validate(self, name);
        }
        match token {
            Token::Number(text) => {
                let number = text.parse().map_err(|_| {
                    self.start = start;
                    OVERFLOW
                })?;
                expr.push(Op::Literal(number));
            }
            Token::Bind(name) => {
                expr.push(Op::Param(self.param(name)?));
            }
            Token::Symbol(b'(') => {
                self.expression(expr, 0, depth + 1)?;
                self.expect(Token::Symbol(b')'))?;
            }
            Token::Symbol(b'+') => {
                self.operand(expr, depth + 1)?;
                // Унарный плюс тоже требует числовой операнд в блоке.
                if !self.locals.is_empty() {
                    expr.push(Op::Literal(0));
                    expr.push(Op::Binary(Binary::Add));
                }
            }
            Token::Symbol(b'-') => {
                if let Token::Number(text) = self.current {
                    // Для i64::MIN модуль сам по себе не представим в i64.
                    let magnitude = text.parse::<i128>().map_err(|_| OVERFLOW)?;
                    let value = i64::try_from(-magnitude).map_err(|_| OVERFLOW)?;
                    expr.push(Op::Literal(value));
                    self.advance()?;
                } else {
                    self.operand(expr, depth + 1)?;
                    expr.push(Op::Negate);
                }
            }
            // В скалярном выражении блока вызовы функций пока не поддержаны.
            Token::Word(_) if !self.locals.is_empty() && self.at(Token::Symbol(b'(')) => {
                self.start = start;
                return Err(SYNTAX);
            }
            Token::Word(name) if self.locals.iter().any(|s| s.eq_ignore_ascii_case(name)) => {
                // Знак $ недопустим во внешнем имени привязки.
                expr.push(Op::Param(self.param(&format!("${name}"))?));
            }
            token => {
                self.start = start;
                return Err(match token {
                    Token::Word(_) => Error("UNKNOWN_NAME"),
                    _ => SYNTAX,
                });
            }
        }
        Ok(())
    }
}
