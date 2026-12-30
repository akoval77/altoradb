//! Синтетические блоки BEGIN с вызовами SYS.DBMS_OUTPUT. Все имена,
//! аргументы и обе ветви IF проверяются до обращения к буферу сессии.
use super::{insert::Scalar, parser, select::Comparison, Parser, Token, SYNTAX};
use crate::{
    dbms_output::{LINE_LIMIT, SESSION_BYTES},
    ColumnType, DbmsOutput, Error, Session, SessionId, Value, TYPE_MISMATCH,
};
use ColumnType::Number;
use Token::{Symbol, Word};

const LINE: ColumnType = ColumnType::Varchar2(LINE_LIMIT);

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
}

impl Session {
    /// Подготовка не меняет буфер, SQL-планы и курсоры. План принадлежит этой сессии.
    pub fn prepare_output(&self, sql: &str) -> Result<OutputPlan, Error> {
        let mut block = BlockParser {
            p: parser(sql)?,
            action_count: 0,
            params: Vec::new(),
        };
        block.p.comparisons = true;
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
        let mut remaining = SESSION_BYTES;
        // Одна процедура сама проверяет ограничения до изменения состояния.
        // В составном блоке более поздняя ошибка отменяет и предыдущие вызовы.
        match plan.actions.as_slice() {
            [Action::If { .. }] | [_, _, ..] => {
                let mut staged = output.clone();
                run(
                    &plan.actions,
                    &mut staged,
                    &mut values,
                    binds,
                    &mut remaining,
                )?;
                *output = staged;
            }
            _ => run(&plan.actions, output, &mut values, binds, &mut remaining)?,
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
    fn register(
        &mut self,
        index: usize,
        column_type: ColumnType,
        direction: BindDirection,
    ) -> Result<(), Error> {
        if let Some(slot) = self.params.get_mut(index) {
            if slot.column_type != column_type {
                return Err(TYPE_MISMATCH);
            }
            if slot.direction != direction {
                slot.direction = BindDirection::InOut;
            }
        } else {
            self.params.push(OutputParam {
                name: self.p.params[index].clone(),
                column_type,
                direction,
            });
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

    fn output(&mut self, ty: ColumnType) -> Result<usize, Error> {
        let Token::Bind(name) = self.p.current else {
            return Err(SYNTAX);
        };
        let index = self.p.param(name)?;
        self.p.advance()?;
        self.register(index, ty, BindDirection::Out)?;
        Ok(index)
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

    fn call(&mut self) -> Result<Action, Error> {
        if self.p.consume(Word("SYS"))? {
            self.p.expect(Symbol(b'.'))?;
        }
        self.p.expect(Word("DBMS_OUTPUT"))?;
        self.p.expect(Symbol(b'.'))?;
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
                let yes = self.actions(depth + 1)?;
                let no = if self.p.consume(Word("ELSE"))? {
                    self.actions(depth + 1)?
                } else {
                    Vec::new()
                };
                self.p.expect(Word("END"))?;
                self.p.expect(Word("IF"))?;
                Action::If {
                    lhs,
                    op,
                    rhs,
                    yes,
                    no,
                }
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

// Учитываем каждую передачу текста, даже при повторе одного и того же слота.
fn charge(remaining: &mut usize, bytes: usize) -> Result<(), Error> {
    *remaining = remaining.checked_sub(bytes).ok_or(Error("OUTPUT_LIMIT"))?;
    Ok(())
}

fn run(
    actions: &[Action],
    output: &mut DbmsOutput,
    values: &mut [Value],
    binds: &[OutputBind],
    remaining: &mut usize,
) -> Result<(), Error> {
    for action in actions {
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
                charge(remaining, text.len())?;
                output.put_line(text)?;
            }
            Action::GetLine { line, status } => {
                let len = output.next_line_bytes();
                if len > binds[*line].capacity() {
                    return Err(Error("OUT_CAPACITY"));
                }
                charge(remaining, len)?;
                let (text, code) = output.get_line();
                values[*line] = text.map_or(Value::Null, Value::Text);
                values[*status] = Value::Number(i64::from(code));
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
                    remaining,
                )?;
            }
        }
    }
    Ok(())
}
