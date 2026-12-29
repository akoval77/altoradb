use super::{Binary, Branch, Error, Expression, Op, Order, Statement, OVERFLOW};

const SYNTAX: Error = Error("SYNTAX");
const POSITION: Error = Error("ORDER_POSITION");

#[derive(Clone, Copy, PartialEq)]
enum Token<'a> {
    Word(&'a str),
    Number(&'a str),
    Bind(&'a str),
    Symbol(u8),
    End,
}

fn identifier(input: &str) -> Result<(&str, &str), Error> {
    if !input.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(SYNTAX);
    }
    let len = input
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if len > 30 {
        return Err(Error("NAME_LENGTH"));
    }
    Ok(input.split_at(len))
}

fn scan(input: &str) -> Result<(Token<'_>, &str), Error> {
    let mut input = input.trim_ascii_start();
    loop {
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
        b'A'..=b'Z' => {
            let (word, rest) = identifier(input)?;
            Ok((Token::Word(word), rest))
        }
        b':' => {
            let (name, rest) = identifier(&input[1..])?;
            Ok((Token::Bind(name), rest))
        }
        b'+' | b'-' | b'*' | b'/' | b'(' | b')' | b',' | b';' | b'.' => {
            Ok((Token::Symbol(first), &input[1..]))
        }
        _ => Err(SYNTAX),
    }
}

struct Parser<'a> {
    current: Token<'a>,
    rest: &'a str,
    params: Vec<String>,
}

/// Разбирает один оператор, проверяет его форму и назначает позиции параметров.
pub fn prepare(sql: &str) -> Result<Statement, Error> {
    if sql.len() > 65_536 {
        return Err(Error("SQL_LENGTH"));
    }
    if !sql.is_ascii() || sql.contains('\0') {
        return Err(SYNTAX);
    }
    let sql = sql.to_ascii_uppercase();
    let (current, rest) = scan(&sql)?;
    Parser {
        current,
        rest,
        params: Vec::new(),
    }
    .query()
}

impl<'a> Parser<'a> {
    fn advance(&mut self) -> Result<(), Error> {
        (self.current, self.rest) = scan(self.rest)?;
        Ok(())
    }

    fn consume(&mut self, token: Token<'_>) -> Result<bool, Error> {
        if self.current != token {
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

    fn query(mut self) -> Result<Statement, Error> {
        let mut columns = Vec::new();
        let mut branches = Vec::new();
        loop {
            if branches.len() == 1024 {
                return Err(Error("BRANCH_LIMIT"));
            }
            self.expect(Token::Word("SELECT"))?;
            let branch = self.select_list(&mut columns)?;
            if branch.width() != columns.len() {
                return Err(Error("COLUMN_COUNT"));
            }
            self.expect(Token::Word("FROM"))?;
            if self.consume(Token::Word("SYS"))? && !self.consume(Token::Symbol(b'.'))? {
                return Err(Error("EXPECTED_DUAL"));
            }
            if !self.consume(Token::Word("DUAL"))? {
                return Err(Error("EXPECTED_DUAL"));
            }
            branches.push(branch);
            if !self.consume(Token::Word("UNION"))? {
                break;
            }
            self.expect(Token::Word("ALL"))?;
        }
        let order = self.order(columns.len())?;
        self.consume(Token::Symbol(b';'))?;
        self.expect(Token::End)?;
        Ok(Statement {
            columns,
            params: self.params,
            branches,
            order,
        })
    }

    fn select_list(&mut self, columns: &mut Vec<String>) -> Result<Branch, Error> {
        let first = columns.is_empty();
        if self.consume(Token::Word("COUNT"))? {
            if !self.consume(Token::Symbol(b'('))? {
                return Err(Error("UNKNOWN_NAME"));
            }
            self.expect(Token::Symbol(b'*'))?;
            self.expect(Token::Symbol(b')'))?;
            self.column_alias(columns, first)?;
            return Ok(Branch::CountStar);
        }

        let mut expressions = Vec::new();
        loop {
            if expressions.len() == 32 {
                return Err(Error("COLUMN_LIMIT"));
            }
            let mut expr = Vec::new();
            self.expression(&mut expr, 0, 0)?;
            expressions.push(expr);
            self.column_alias(columns, first)?;
            if !self.consume(Token::Symbol(b','))? {
                break;
            }
        }
        Ok(Branch::Project(expressions))
    }

    fn column_alias(&mut self, columns: &mut Vec<String>, first: bool) -> Result<(), Error> {
        let alias = self.alias()?;
        if first {
            columns.push(match alias {
                Some(name) => name.to_owned(),
                None => format!("EXPR_{}", columns.len() + 1),
            });
        }
        Ok(())
    }

    fn alias(&mut self) -> Result<Option<&'a str>, Error> {
        if self.current == Token::Word("FROM") || self.current == Token::Symbol(b',') {
            return Ok(None);
        }
        self.consume(Token::Word("AS"))?;
        match self.current {
            Token::Word(
                "SELECT" | "FROM" | "AS" | "UNION" | "ALL" | "ORDER" | "BY" | "ASC" | "DESC",
            ) => Err(SYNTAX),
            Token::Word(name) => {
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
        let descending = self.consume(Token::Word("DESC"))?;
        if !descending {
            self.consume(Token::Word("ASC"))?;
        }
        Ok(Some(Order {
            column: position - 1,
            descending,
        }))
    }

    fn param(&mut self, name: &str) -> Result<usize, Error> {
        if let Some(index) = self.params.iter().position(|p| p == name) {
            return Ok(index);
        }
        let index = self.params.len();
        if index == 32 {
            return Err(Error("PARAM_LIMIT"));
        }
        self.params.push(name.to_owned());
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
        let token = self.current;
        self.advance()?;
        match token {
            Token::Number(text) => expr.push(Op::Literal(text.parse().map_err(|_| OVERFLOW)?)),
            Token::Bind(name) => expr.push(Op::Param(self.param(name)?)),
            Token::Symbol(b'(') => {
                self.expression(expr, 0, depth + 1)?;
                self.expect(Token::Symbol(b')'))?;
            }
            Token::Symbol(b'+') => self.operand(expr, depth + 1)?,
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
            Token::Word(_) => return Err(Error("UNKNOWN_NAME")),
            _ => return Err(SYNTAX),
        }
        Ok(())
    }
}
