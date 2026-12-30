//! Синтетические блоки BEGIN и DECLARE с вызовами SYS.DBMS_OUTPUT. Все имена,
//! аргументы и обе ветви IF проверяются до обращения к буферу сессии.
use super::{insert::Scalar, parser, select::Comparison, Parser, Token, PARAM_LIMIT, SYNTAX};
use crate::{
    dbms_output::{LINE_LIMIT, SESSION_BYTES, SESSION_LINES},
    Checkpoint, ColumnType, DbmsOutput, Error, Execution, Session, SessionId, Value, TYPE_MISMATCH,
};
use ColumnType::Number;
use Token::{Symbol, Word};

const LINE: ColumnType = ColumnType::Varchar2(LINE_LIMIT);
const ARRAY_INDEX: Error = Error("ARRAY_INDEX");
const INVALID_NUMLINES: Error = Error("INVALID_NUMLINES");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindDirection {
    In,
    Out,
    InOut,
}

#[derive(Debug, PartialEq, Eq)]
pub struct OutputParam {
    pub name: String,
    pub column_type: ColumnType,
    pub direction: BindDirection,
}

/// Один слот. Для OUT и IN OUT указывается доступное число байт результата.
#[derive(Debug)]
pub enum OutputBind {
    In(Value),
    Out(usize),
    InOut(Value, usize),
}

#[derive(Debug)]
pub struct OutputPlan {
    owner: SessionId,
    pub(crate) names: Vec<String>,
    params: Vec<OutputParam>,
    actions: Vec<Action>,
}

impl OutputPlan {
    pub fn owner(&self) -> SessionId {
        self.owner
    }

    /// Имена в верхнем регистре без двоеточия, в порядке первого появления.
    pub fn params(&self) -> &[OutputParam] {
        &self.params
    }
}

#[derive(Debug)]
enum Action {
    Enable(Option<Scalar>),
    Disable,
    PutLine(Scalar),
    GetLine {
        line: usize,
        status: usize,
    },
    GetLines {
        count: usize,
    },
    SetNumber {
        target: usize,
        number: i64,
    },
    CopyLine {
        target: usize,
        index: usize,
    },
    If {
        lhs: Scalar,
        op: Comparison,
        rhs: Scalar,
        yes: Vec<Action>,
        no: Vec<Action>,
    },
}

struct BlockParser<'a> {
    p: Parser<'a>,
    action_count: usize,
    params: Vec<OutputParam>,
    array: Option<&'a str>,
    assigned: [bool; PARAM_LIMIT],
}

impl Session {
    /// Подготовка не меняет буфер, SQL-планы и курсоры. План принадлежит этой сессии.
    pub fn prepare_output(&self, sql: &str) -> Result<OutputPlan, Error> {
        let mut block = BlockParser {
            p: parser(sql)?,
            action_count: 0,
            params: Vec::new(),
            array: None,
            assigned: [false; PARAM_LIMIT],
        };
        block.p.comparisons = true;
        if block.p.consume(Word("DECLARE"))? {
            block.declaration()?;
        }
        block.p.expect(Word("BEGIN"))?;
        let actions = block.actions(0)?;
        block.p.expect(Word("END"))?;
        block.p.expect(Symbol(b';'))?;
        block.p.expect(Token::End)?;
        Ok(OutputPlan {
            owner: self.id(),
            names: block.p.params,
            params: block.params,
            actions,
        })
    }

    /// Принимает все слоты params(), возвращает только OUT и IN OUT в том же порядке.
    pub fn execute_output(
        &mut self,
        plan: &OutputPlan,
        binds: &[OutputBind],
    ) -> Result<Vec<Value>, Error> {
        self.execute_output_with(plan, binds, &Execution::default())
    }

    pub(crate) fn execute_output_with(
        &mut self,
        plan: &OutputPlan,
        binds: &[OutputBind],
        execution: &Execution<'_>,
    ) -> Result<Vec<Value>, Error> {
        execution.check(Checkpoint::Begin)?;
        if plan.owner() != self.id() {
            return Err(Error("NO_STATEMENT"));
        }
        if plan.params.len() != binds.len() {
            return Err(Error("BIND_COUNT"));
        }
        let mut values = Vec::with_capacity(binds.len());
        for (param, bind) in plan.params.iter().zip(binds) {
            values.push(bind.initial(param)?);
        }
        let output = self.dbms_output();
        let mut local = Locals {
            lines: Vec::new(),
            remaining: SESSION_BYTES,
        };
        // В составном блоке более поздняя ошибка отменяет предыдущие вызовы.
        // Для GET_LINES проверяем объём текста после извлечения из копии очереди.
        match plan.actions.as_slice() {
            [Action::If { .. } | Action::GetLines { .. }] | [_, _, ..] => {
                let mut staged = output.clone();
                run(
                    &plan.actions,
                    &mut staged,
                    &mut values,
                    binds,
                    &mut local,
                    execution,
                )?;
                execution.check(Checkpoint::Publish)?;
                *output = staged;
            }
            _ => run(
                &plan.actions,
                output,
                &mut values,
                binds,
                &mut local,
                execution,
            )?,
        }
        Ok(values
            .into_iter()
            .zip(binds)
            .filter_map(|(value, bind)| (!matches!(bind, OutputBind::In(_))).then_some(value))
            .collect())
    }
}

fn check_type(value: &Value, ty: ColumnType) -> Result<(), Error> {
    match (value, ty) {
        (Value::Null, _) | (Value::Number(_), Number) => Ok(()),
        (Value::Text(text), ColumnType::Varchar2(limit)) => {
            if text.len() > limit {
                return Err(Error("ORU-10028"));
            }
            Ok(())
        }
        _ => Err(TYPE_MISMATCH),
    }
}

impl BlockParser<'_> {
    fn package(&mut self) -> Result<(), Error> {
        if self.p.consume(Word("SYS"))? {
            self.p.expect(Symbol(b'.'))?;
        }
        self.p.expect(Word("DBMS_OUTPUT"))?;
        self.p.expect(Symbol(b'.'))
    }

    fn declaration(&mut self) -> Result<(), Error> {
        let Word(name) = self.p.current else {
            return Err(SYNTAX);
        };
        if matches!(
            name.to_ascii_uppercase().as_str(),
            "DECLARE" | "BEGIN" | "END" | "IF" | "THEN" | "ELSE" | "NULL"
        ) {
            return Err(SYNTAX);
        }
        self.array = Some(name);
        self.p.advance()?;
        self.package()?;
        self.p.expect(Word("CHARARR"))?;
        self.p.expect(Symbol(b';'))
    }

    fn array_name(&mut self) -> Result<(), Error> {
        let name = self.array.ok_or(Error("UNKNOWN_NAME"))?;
        if !self.p.consume(Word(name))? {
            return Err(Error("UNKNOWN_NAME"));
        }
        Ok(())
    }

    fn register(
        &mut self,
        index: usize,
        column_type: ColumnType,
        direction: BindDirection,
    ) -> Result<(), Error> {
        // В DECLARE чтение после гарантированной записи не требует входного
        // буфера OCI. Для прежних BEGIN сохраняем соглашение IN OUT.
        if let Some(slot) = self.params.get_mut(index) {
            if slot.column_type != column_type {
                return Err(TYPE_MISMATCH);
            }
            if !self.assigned[index] && slot.direction != direction {
                slot.direction = BindDirection::InOut;
            }
        } else {
            self.params.push(OutputParam {
                name: self.p.params[index].clone(),
                column_type,
                direction,
            });
        }
        if self.array.is_some() && direction != BindDirection::In {
            self.assigned[index] = true;
        }
        Ok(())
    }

    fn input(&mut self, ty: ColumnType) -> Result<Scalar, Error> {
        let scalar = self.p.scalar()?;
        match &scalar {
            Scalar::Bind(i) => self.register(*i, ty, BindDirection::In)?,
            Scalar::Literal(value) => check_type(value, ty)?,
        }
        Ok(scalar)
    }

    fn bind(&mut self) -> Result<usize, Error> {
        let Token::Bind(name) = self.p.current else {
            return Err(SYNTAX);
        };
        let index = self.p.param(name)?;
        self.p.advance()?;
        Ok(index)
    }

    fn output(&mut self, ty: ColumnType) -> Result<usize, Error> {
        let index = self.bind()?;
        self.register(index, ty, BindDirection::Out)?;
        Ok(index)
    }

    fn integer(&mut self) -> Result<i64, Error> {
        let Scalar::Literal(Value::Number(n)) = self.p.scalar()? else {
            return Err(SYNTAX);
        };
        Ok(n)
    }

    fn assignment(&mut self) -> Result<Action, Error> {
        let target = self.bind()?;
        self.p.expect(Token::Assign)?;
        if matches!(self.p.current, Word(_)) {
            self.array_name()?;
            self.p.expect(Symbol(b'('))?;
            let index = usize::try_from(self.integer()?)
                .ok()
                .filter(|i| (1..=SESSION_LINES).contains(i))
                .ok_or(ARRAY_INDEX)?;
            self.p.expect(Symbol(b')'))?;
            self.register(target, LINE, BindDirection::Out)?;
            Ok(Action::CopyLine {
                target,
                index: index - 1,
            })
        } else {
            let number = self.integer()?;
            self.register(target, Number, BindDirection::Out)?;
            Ok(Action::SetNumber { target, number })
        }
    }

    fn named(&mut self, name: &str) -> Result<bool, Error> {
        if !self.p.consume(Word(name))? {
            return Ok(false);
        }
        self.p.expect(Token::Named)?;
        Ok(true)
    }

    fn get_line(&mut self) -> Result<Action, Error> {
        self.p.expect(Symbol(b'('))?;
        // Позиционные аргументы разрешены только до первого именованного.
        let (line, status) = if self.named("STATUS")? {
            let status = self.output(Number)?;
            self.p.expect(Symbol(b','))?;
            self.p.expect(Word("LINE"))?;
            self.p.expect(Token::Named)?;
            (self.output(LINE)?, status)
        } else {
            let named = self.named("LINE")?;
            let line = self.output(LINE)?;
            self.p.expect(Symbol(b','))?;
            if !self.named("STATUS")? && named {
                return Err(SYNTAX);
            }
            (line, self.output(Number)?)
        };
        self.p.expect(Symbol(b')'))?;
        Ok(Action::GetLine { line, status })
    }

    fn get_lines(&mut self) -> Result<Action, Error> {
        self.p.expect(Symbol(b'('))?;
        let count = if self.named("LINES")? {
            self.array_name()?;
            self.p.expect(Symbol(b','))?;
            self.p.expect(Word("NUMLINES"))?;
            self.p.expect(Token::Named)?;
            self.bind()?
        } else {
            self.p.expect(Word("NUMLINES"))?;
            self.p.expect(Token::Named)?;
            let count = self.bind()?;
            self.p.expect(Symbol(b','))?;
            self.p.expect(Word("LINES"))?;
            self.p.expect(Token::Named)?;
            self.array_name()?;
            count
        };
        self.p.expect(Symbol(b')'))?;
        self.register(count, Number, BindDirection::InOut)?;
        Ok(Action::GetLines { count })
    }

    fn call(&mut self) -> Result<Action, Error> {
        self.package()?;
        if self.p.consume(Word("ENABLE"))? {
            if !self.p.consume(Symbol(b'('))? || self.p.consume(Symbol(b')'))? {
                return Ok(Action::Enable(None));
            }
            self.named("BUFFER_SIZE")?;
            let size = self.input(Number)?;
            self.p.expect(Symbol(b')'))?;
            Ok(Action::Enable(Some(size)))
        } else if self.p.consume(Word("DISABLE"))? {
            if self.p.consume(Symbol(b'('))? {
                self.p.expect(Symbol(b')'))?;
            }
            Ok(Action::Disable)
        } else if self.p.consume(Word("PUT_LINE"))? {
            self.p.expect(Symbol(b'('))?;
            self.named("ITEM")?;
            let item = self.input(LINE)?;
            self.p.expect(Symbol(b')'))?;
            Ok(Action::PutLine(item))
        } else if self.p.consume(Word("GET_LINE"))? {
            self.get_line()
        } else if self.array.is_some() && self.p.consume(Word("GET_LINES"))? {
            self.get_lines()
        } else {
            Err(Error("UNKNOWN_NAME"))
        }
    }

    fn actions(&mut self, depth: usize) -> Result<Vec<Action>, Error> {
        if depth > 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        let mut actions = Vec::new();
        loop {
            if self.action_count == 1024 {
                return Err(Error("ACTION_LIMIT"));
            }
            self.action_count += 1;
            let action = if self.p.consume(Word("IF"))? {
                let lhs = self.input(Number)?;
                let Token::Comparison(op) = self.p.current else {
                    return Err(SYNTAX);
                };
                self.p.advance()?;
                let rhs = self.input(Number)?;
                self.p.expect(Word("THEN"))?;
                let before = self.assigned;
                let yes = self.actions(depth + 1)?;
                let after_yes = self.assigned;
                self.assigned = before;
                let no = if self.p.consume(Word("ELSE"))? {
                    self.actions(depth + 1)?
                } else {
                    Vec::new()
                };
                // После IF гарантированы только записи, общие для обеих ветвей.
                for (assigned, yes) in self.assigned.iter_mut().zip(after_yes) {
                    *assigned &= yes;
                }
                self.p.expect(Word("END"))?;
                self.p.expect(Word("IF"))?;
                Action::If {
                    lhs,
                    op,
                    rhs,
                    yes,
                    no,
                }
            } else if self.array.is_some() && matches!(self.p.current, Token::Bind(_)) {
                self.assignment()?
            } else {
                self.call()?
            };
            self.p.expect(Symbol(b';'))?;
            actions.push(action);
            if self.p.at(Word("END")) || self.p.at(Word("ELSE")) {
                return Ok(actions);
            }
        }
    }
}

impl OutputBind {
    fn capacity(&self) -> usize {
        match self {
            Self::In(_) => 0,
            Self::Out(n) | Self::InOut(_, n) => *n,
        }
    }

    fn initial(&self, param: &OutputParam) -> Result<Value, Error> {
        use BindDirection::*;
        let value = match (self, param.direction) {
            (Self::In(value), In) | (Self::InOut(value, _), InOut) => value,
            (Self::Out(_), Out) => &Value::Null,
            _ => return Err(Error("BIND_DIRECTION")),
        };
        check_type(value, param.column_type)?;
        if param.direction != In {
            // До записи в IN OUT исходное значение может сохраниться в пропущенной ветви.
            let required = match (param.column_type, value) {
                (Number, Value::Number(n)) if i32::try_from(*n).is_err() => 8,
                (Number, _) => 4,
                (_, Value::Text(text)) => text.len(),
                _ => 0,
            };
            if self.capacity() < required {
                return Err(Error("OUT_CAPACITY"));
            }
        }
        Ok(value.clone())
    }
}

fn resolve<'a>(scalar: &'a Scalar, values: &'a [Value]) -> &'a Value {
    match scalar {
        Scalar::Literal(value) => value,
        Scalar::Bind(index) => &values[*index],
    }
}

struct Locals {
    lines: Vec<String>,
    remaining: usize,
}

impl Locals {
    // Учитываем каждую передачу текста, даже при повторе одного и того же слота.
    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(Error("OUTPUT_LIMIT"))?;
        Ok(())
    }
}

fn run(
    actions: &[Action],
    output: &mut DbmsOutput,
    values: &mut [Value],
    binds: &[OutputBind],
    local: &mut Locals,
    execution: &Execution<'_>,
) -> Result<(), Error> {
    for action in actions {
        execution.check(Checkpoint::Output)?;
        match action {
            Action::Enable(None) => output.enable(),
            Action::Enable(Some(size)) => output.enable_with_size(match resolve(size, values) {
                Value::Number(n) => Some(*n),
                Value::Null => None,
                _ => return Err(TYPE_MISMATCH),
            }),
            Action::Disable => output.disable(),
            Action::PutLine(item) => {
                let text = match resolve(item, values) {
                    Value::Text(text) => text,
                    Value::Null => "",
                    _ => return Err(TYPE_MISMATCH),
                };
                local.charge(text.len())?;
                output.put_line(text)?;
            }
            Action::GetLine { line, status } => {
                let len = output.next_line_bytes();
                if len > binds[*line].capacity() {
                    return Err(Error("OUT_CAPACITY"));
                }
                local.charge(len)?;
                let (text, code) = output.get_line();
                values[*line] = text.map_or(Value::Null, Value::Text);
                values[*status] = Value::Number(i64::from(code));
            }
            Action::SetNumber { target, number } => {
                if i32::try_from(*number).is_err() && binds[*target].capacity() < 8 {
                    return Err(Error("OUT_CAPACITY"));
                }
                values[*target] = Value::Number(*number);
            }
            Action::GetLines { count } => {
                let Value::Number(n) = values[*count] else {
                    return Err(INVALID_NUMLINES);
                };
                let requested = usize::try_from(n)
                    .ok()
                    .filter(|n| *n <= SESSION_LINES)
                    .ok_or(INVALID_NUMLINES)?;
                let lines = output.get_lines(requested);
                local.charge(lines.iter().map(String::len).sum())?;
                values[*count] = Value::Number(lines.len() as i64);
                local.lines = lines;
            }
            Action::CopyLine { target, index } => {
                let len = local.lines.get(*index).ok_or(ARRAY_INDEX)?.len();
                if len > binds[*target].capacity() {
                    return Err(Error("OUT_CAPACITY"));
                }
                local.charge(len)?;
                values[*target] = Value::Text(local.lines[*index].clone());
            }
            Action::If {
                lhs,
                op,
                rhs,
                yes,
                no,
            } => {
                let condition = op.matches(resolve(lhs, values), resolve(rhs, values));
                run(
                    if condition { yes } else { no },
                    output,
                    values,
                    binds,
                    local,
                    execution,
                )?;
            }
        }
    }
    Ok(())
}
