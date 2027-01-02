//! Публичные функции и процедуры с курсорами или локальными подпрограммами.
//! Один Frame владеет бюджетами и очередью. При вызове меняются слоты и продолжения.
use super::*;
use crate::{result::INVALID_PLAN, session::InnerCursor};
use expression::{Instruction, LocalCall};
use package::LocalRoutine;
use std::{mem, ops::RangeInclusive};

const CALL_LIMIT: usize = 8;

pub(super) fn run(
    frame: &mut Frame<'_>,
    code: &BlockCode,
    routines: &[LocalRoutine],
    first_local: usize,
    returns: Option<ColumnType>,
) -> Result<Option<Value>, Error> {
    let active = code
        .local_types
        .len()
        .checked_sub(first_local)
        .ok_or(INVALID_PLAN)?;
    check_locals(active)?;
    let mut machine = Machine {
        frame,
        routines,
        active,
        callers: Vec::new(),
        control: Control::default(),
    };
    machine.control.block(code);
    machine.run(returns)
}

fn check_locals(active: usize) -> Result<(), Error> {
    if active > expression::LOCAL_LIMIT {
        return Err(Error("LOCAL_LIMIT"));
    }
    Ok(())
}

struct Machine<'a, 's, 'c> {
    frame: &'a mut Frame<'s>,
    routines: &'c [LocalRoutine],
    // Переменные и индексы всего стека без закрытых и формальных.
    active: usize,
    callers: Vec<Caller<'c>>,
    control: Control<'c>,
}

struct Caller<'c> {
    call: &'c LocalCall,
    values: Vec<Value>,
    types: Vec<ColumnType>,
    offset: usize,
    active: usize,
    control: Control<'c>,
}

#[derive(Default)]
struct Control<'c> {
    pending: Vec<Task<'c>>,
    operands: Vec<Value>,
    truth: Option<bool>,
}

enum Flow {
    Next,
    Continue,
    ExitLoop,
    Return(Option<Value>),
}

#[derive(Clone, Copy)]
struct ForBody<'c> {
    index: usize,
    reverse: bool,
    body: &'c [Step],
}

enum Task<'c> {
    Steps(&'c [Step]),
    Begin(&'c BlockCode),
    Handle(&'c [(Error, Vec<Step>)]),
    // Маркер под шагами WHEN. Снимается вместе с ними при любом
    // выходе из ветви, в том числе при переходе к следующей итерации.
    Caught(Caught),
    Leave(usize),
    Expr(&'c Expr),
    Instructions(&'c [Instruction]),
    Invoke(&'c LocalCall),
    Return,
    Assign(usize),
    PutLine,
    Test(&'c Condition),
    Compare(&'c Comparison),
    IsNull(bool),
    Not,
    Terms {
        rest: &'c [Condition],
        decisive: bool,
        unknown: bool,
    },
    Branch {
        yes: &'c [Step],
        elsif: &'c [Elsif],
        no: &'c [Step],
    },
    ExitWhen,
    WhileTest(&'c Step, &'c [Step]),
    WhileNext(&'c Step),
    Lower(ForBody<'c>, &'c Expr),
    Upper(ForBody<'c>, i64),
    ForNext(ForBody<'c>, RangeInclusive<i64>),
    CursorNext(&'c CursorFor, Box<InnerCursor<'c>>, usize),
}

impl<'c> Control<'c> {
    fn push(&mut self, task: Task<'c>) {
        self.pending.push(task);
    }

    fn steps(&mut self, steps: &'c [Step]) {
        if !steps.is_empty() {
            self.push(Task::Steps(steps));
        }
    }

    fn block(&mut self, code: &'c BlockCode) {
        // Свои WHEN доступны только после успешных инициализаторов.
        self.push(Task::Begin(code));
        self.steps(&code.initializers);
    }

    fn pop(&mut self) -> Result<Value, Error> {
        self.operands.pop().ok_or(INVALID_PLAN)
    }

    fn number(&mut self) -> Result<i64, Error> {
        match self.pop()? {
            Value::Number(n) => Ok(n),
            _ => Err(TYPE_MISMATCH),
        }
    }
}

impl<'c> Machine<'_, '_, 'c> {
    fn run(&mut self, returns: Option<ColumnType>) -> Result<Option<Value>, Error> {
        loop {
            let flow = match self.control.pending.pop() {
                Some(task) => self.resume(task),
                None => Ok(Flow::Return(None)),
            };
            match flow {
                Ok(Flow::Next) => {}
                Ok(Flow::Continue) => self.jump(false)?,
                Ok(Flow::ExitLoop) => self.jump(true)?,
                Ok(Flow::Return(value)) => {
                    self.frame.execution.check(Checkpoint::Output)?;
                    if self.callers.is_empty() {
                        // RETURN внешнего члена мог произойти внутри DECLARE или FOR.
                        while let Some(task) = self.control.pending.pop() {
                            if let Task::Leave(first) = task {
                                self.leave(first);
                            }
                        }
                        let mut result = value;
                        let bytes = return_bytes(returns, &mut result)?;
                        self.frame.charge(bytes)?;
                        return Ok(result);
                    }
                    if let Err(error) = self.finish(value) {
                        self.catch(error)?;
                    }
                }
                Err(error) => self.catch(error)?,
            }
        }
    }

    fn enter(&mut self, types: &[ColumnType]) -> Result<(), Error> {
        check_locals(self.active + types.len())?;
        self.active += types.len();
        let first = self.frame.local_types.len();
        self.control.push(Task::Leave(first));
        self.frame.local_types.extend_from_slice(types);
        self.frame
            .values
            .resize(PARAM_LIMIT + first + types.len(), Value::Null);
        Ok(())
    }

    fn leave(&mut self, first: usize) {
        self.active -= self.frame.local_types.len() - first;
        self.frame.local_types.truncate(first);
        self.frame.values.truncate(PARAM_LIMIT + first);
    }

    // На всё время исполнения тела цикла его продолжение владеет курсором.
    // Снятие продолжения автоматически возвращает весь резерв выборки.
    fn held(&self) -> usize {
        std::iter::once(&self.control)
            .chain(self.callers.iter().map(|caller| &caller.control))
            .flat_map(|control| &control.pending)
            .filter_map(|task| match task {
                Task::CursorNext(_, cursor, _) => Some(cursor.bytes),
                _ => None,
            })
            .sum()
    }

    fn jump(&mut self, exit: bool) -> Result<(), Error> {
        while let Some(task) = self.control.pending.pop() {
            match task {
                Task::Leave(first) => self.leave(first),
                Task::WhileNext(_) | Task::ForNext(..) | Task::CursorNext(..) => {
                    if !exit {
                        self.control.push(task);
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        Err(INVALID_PLAN)
    }

    fn catch(&mut self, error: Error) -> Result<(), Error> {
        let caught = Caught {
            error,
            offset: self.frame.offset,
        };
        loop {
            // У границы блока нет незаконченных выражений. Остаток аргументов
            // и операнды прерванного сравнения не должны попасть в обработчик.
            self.control.operands.clear();
            while let Some(task) = self.control.pending.pop() {
                match task {
                    Task::Leave(first) => self.leave(first),
                    Task::Handle(handlers) => {
                        if let Some((_, steps)) = handlers.iter().find(|h| h.0 == error) {
                            // Сами WHEN уже сняты. Их ошибки пойдут наружу.
                            self.control.push(Task::Caught(caught));
                            self.control.steps(steps);
                            return Ok(());
                        }
                    }
                    _ => {}
                }
            }
            let Some(caller) = self.callers.pop() else {
                return Err(error);
            };
            // Аварийный выход, OUT остаются нетронутыми.
            self.restore(caller);
            // При ошибке сохраняем позицию команды помощника, а не вызова.
            self.frame.offset = caught.offset;
        }
    }

    fn restore(&mut self, caller: Caller<'c>) {
        self.frame.values = caller.values;
        self.frame.local_types = caller.types;
        self.frame.offset = caller.offset;
        self.control = caller.control;
        self.active = caller.active;
    }

    fn invoke(&mut self, call: &'c LocalCall) -> Result<(), Error> {
        let routine = self.routines.get(call.index).ok_or(INVALID_PLAN)?;
        if routine.signature.returns.is_some() {
            // За команду процедуры уже заплатили при входе в action.
            self.frame.begin_step(call.offset)?;
        } else {
            self.frame.execution.check(Checkpoint::Output)?;
        }
        if self.callers.len() >= CALL_LIMIT {
            return Err(Error("CALL_LIMIT"));
        }
        let params = &routine.signature.params;
        let types = &routine.code.local_types;
        let active = self.active + types.len().checked_sub(params.len()).ok_or(INVALID_PLAN)?;
        check_locals(active)?;

        // На вершине лежит только хвост из явных IN. Под ним могут оставаться
        // другие аргументы или левый операнд прерванного выражения.
        let mut values = vec![Value::Null; PARAM_LIMIT + types.len()];
        let mut supplied = [false; PARAM_LIMIT];
        let first = self
            .control
            .operands
            .len()
            .checked_sub(call.inputs.len())
            .ok_or(INVALID_PLAN)?;
        for (&i, mut value) in call.inputs.iter().zip(self.control.operands.drain(first..)) {
            let bytes = transfer(&mut value, params[i].param.column_type)?;
            self.frame.charge(bytes)?;
            values[PARAM_LIMIT + i] = value;
            supplied[i] = true;
        }
        for (i, formal) in params.iter().enumerate() {
            if !supplied[i] && formal.param.direction == BindDirection::In {
                let mut value = formal.default.as_ref().ok_or(INVALID_PLAN)?.1.clone();
                let bytes = transfer(&mut value, formal.param.column_type)?;
                self.frame.charge(bytes)?;
                values[PARAM_LIMIT + i] = value;
            }
        }
        self.callers.push(Caller {
            call,
            values: mem::replace(&mut self.frame.values, values),
            types: mem::replace(&mut self.frame.local_types, types.clone()),
            offset: self.frame.offset,
            active: self.active,
            control: mem::take(&mut self.control),
        });
        self.active = active;
        self.control.block(&routine.code);
        Ok(())
    }

    fn finish(&mut self, mut result: Option<Value>) -> Result<(), Error> {
        let caller = self.callers.last().ok_or(INVALID_PLAN)?;
        let call = caller.call;
        let mut bytes = return_bytes(self.routines[call.index].signature.returns, &mut result)?;
        if result.is_none() {
            for &(i, target, ty) in &call.outputs {
                if target < PARAM_LIMIT || caller.types.get(target - PARAM_LIMIT) != Some(&ty) {
                    return Err(INVALID_PLAN);
                }
                bytes += transfer(&mut self.frame.values[PARAM_LIMIT + i], ty)?;
            }
        }
        // Все проверки, включая общий бюджет текста, предшествуют
        // первой записи в слоты вызывающей процедуры.
        self.frame.charge(bytes)?;
        let mut caller = self.callers.pop().ok_or(INVALID_PLAN)?;
        if let Some(value) = result {
            caller.control.operands.push(value);
        }
        for &(i, target, _) in &call.outputs {
            caller.values[target] =
                mem::replace(&mut self.frame.values[PARAM_LIMIT + i], Value::Null);
        }
        self.restore(caller);
        Ok(())
    }

    fn action(&mut self, step: &'c Step) -> Result<Flow, Error> {
        self.frame.begin_step(step.offset)?;
        match &step.action {
            Action::Block(code) => {
                self.enter(&code.local_types)?;
                self.control.block(code);
            }
            Action::Assign { target, expr } => {
                self.control.push(Task::Assign(*target));
                self.control.push(Task::Expr(expr));
            }
            Action::Raise(error) => return Err(*error),
            Action::Reraise => {
                // Ищем только в текущем вызове. Продолжения вызывающей
                // процедуры до возврата лежат отдельно в callers.
                let caught = self
                    .control
                    .pending
                    .iter()
                    .rev()
                    .find_map(|task| match task {
                        Task::Caught(caught) => Some(*caught),
                        _ => None,
                    });
                return Err(self.frame.reraise(caught));
            }
            Action::Select(query) => self.frame.select(query, self.held())?,
            Action::Change {
                table,
                assignment,
                predicates,
                count_slot,
                count_offset,
            } => self
                .frame
                .change(table, *assignment, predicates, *count_slot, *count_offset)?,
            Action::Insert { table, values } => self.frame.insert(table, values)?,
            Action::PutLine(item) => {
                self.control.push(Task::PutLine);
                self.control.push(Task::Expr(item));
            }
            Action::Call { inputs, call } => {
                self.control.push(Task::Invoke(call));
                self.control.push(Task::Instructions(inputs));
            }
            Action::Return(Some(expr)) => {
                self.control.push(Task::Return);
                self.control.push(Task::Expr(expr));
            }
            Action::Return(None) => return Ok(Flow::Return(None)),
            Action::Continue => return Ok(Flow::Continue),
            Action::ExitWhen(condition) => {
                self.control.push(Task::ExitWhen);
                self.control.push(Task::Test(condition));
            }
            Action::If {
                condition,
                yes,
                elsif,
                no,
            } => {
                self.control.push(Task::Branch { yes, elsif, no });
                self.control.push(Task::Test(condition));
            }
            Action::While { condition, body } => {
                self.control.push(Task::WhileTest(step, body));
                self.control.push(Task::Test(condition));
            }
            Action::For {
                index,
                lower,
                upper,
                reverse,
                body,
            } => {
                let header = ForBody {
                    index: *index,
                    reverse: *reverse,
                    body,
                };
                self.control.push(Task::Lower(header, upper));
                self.control.push(Task::Expr(lower));
            }
            Action::CursorFor(spec) => {
                if spec.first != self.frame.values.len() {
                    return Err(INVALID_PLAN);
                }
                let params = self.frame.numbers(&spec.query.inputs)?;
                self.enter(&spec.types)?;
                let cursor = self.frame.session.open_inner(
                    &spec.query.plan,
                    &params,
                    self.held(),
                    self.frame.execution,
                )?;
                self.control
                    .push(Task::CursorNext(spec, Box::new(cursor), step.offset));
            }
            // Эти команды возможны только в анонимных блоках.
            Action::Enable(_)
            | Action::Disable
            | Action::GetLine { .. }
            | Action::GetLines { .. }
            | Action::CopyLine { .. } => return Err(INVALID_PLAN),
        }
        Ok(Flow::Next)
    }

    fn resume(&mut self, task: Task<'c>) -> Result<Flow, Error> {
        match task {
            Task::Steps(steps) => {
                let (step, rest) = steps.split_first().ok_or(INVALID_PLAN)?;
                self.control.steps(rest);
                return self.action(step);
            }
            Task::Begin(code) => {
                if !code.handlers.is_empty() {
                    self.control.push(Task::Handle(&code.handlers));
                }
                self.control.steps(&code.actions);
            }
            Task::Handle(_) | Task::Caught(_) => {}
            Task::Leave(first) => self.leave(first),
            Task::Expr(Expr::Local(ops)) => self.control.push(Task::Instructions(ops)),
            Task::Expr(expr) => self.control.operands.push(expr.eval(&self.frame.values)?),
            Task::Instructions(ops) => {
                for (i, op) in ops.iter().enumerate() {
                    if let Some(call) = op.apply(&self.frame.values, &mut self.control.operands)? {
                        if i + 1 < ops.len() {
                            self.control.push(Task::Instructions(&ops[i + 1..]));
                        }
                        self.invoke(call)?;
                        break;
                    }
                }
            }
            Task::Invoke(call) => self.invoke(call)?,
            Task::Return => return Ok(Flow::Return(Some(self.control.pop()?))),
            Task::Assign(target) => {
                let value = self.control.pop()?;
                self.frame.check(target, &value)?;
                self.frame.values[target] = value;
            }
            Task::PutLine => {
                let text = match self.control.pop()? {
                    Value::Text(text) => text,
                    Value::Null => String::new(),
                    _ => return Err(TYPE_MISMATCH),
                };
                self.frame.charge(text.len())?;
                self.frame.output.put_line(&text)?;
            }
            Task::Test(condition) => self.test(condition)?,
            Task::Compare(op) => {
                let right = self.control.pop()?;
                let left = self.control.pop()?;
                self.control.truth = if matches!(left, Value::Null) || matches!(right, Value::Null)
                {
                    None
                } else {
                    Some(op.matches(&left, &right))
                };
            }
            Task::IsNull(negated) => {
                let value = self.control.pop()?;
                let null =
                    matches!(value, Value::Null) || matches!(value, Value::Text(s) if s.is_empty());
                self.control.truth = Some(null != negated);
            }
            Task::Not => self.control.truth = self.control.truth.map(|v| !v),
            Task::Terms {
                rest,
                decisive,
                unknown,
            } => {
                if self.control.truth != Some(decisive) {
                    let unknown = unknown || self.control.truth.is_none();
                    if let Some((term, rest)) = rest.split_first() {
                        self.frame.execution.check(Checkpoint::Output)?;
                        self.control.push(Task::Terms {
                            rest,
                            decisive,
                            unknown,
                        });
                        self.control.push(Task::Test(term));
                    } else if unknown {
                        self.control.truth = None;
                    }
                }
            }
            Task::Branch { yes, elsif, no } => {
                if self.control.truth == Some(true) {
                    self.control.steps(yes);
                } else if let Some((arm, rest)) = elsif.split_first() {
                    self.frame.begin_step(arm.offset)?;
                    self.control.push(Task::Branch {
                        yes: &arm.actions,
                        elsif: rest,
                        no,
                    });
                    self.control.push(Task::Test(&arm.condition));
                } else {
                    self.control.steps(no);
                }
            }
            Task::ExitWhen => {
                if self.control.truth == Some(true) {
                    return Ok(Flow::ExitLoop);
                }
            }
            Task::WhileTest(step, body) => {
                if self.control.truth == Some(true) {
                    self.control.push(Task::WhileNext(step));
                    self.control.steps(body);
                }
            }
            // Каждая повторная проверка WHILE — ещё один шаг, даже ложная.
            Task::WhileNext(step) => return self.action(step),
            Task::Lower(header, upper) => {
                let first = self.control.number()?;
                self.control.push(Task::Upper(header, first));
                self.control.push(Task::Expr(upper));
            }
            Task::Upper(header, first) => {
                let last = self.control.number()?;
                self.enter(&[Number])?;
                self.control.push(Task::ForNext(header, first..=last));
            }
            Task::CursorNext(spec, mut cursor, offset) => {
                self.frame.offset = offset;
                self.frame.execution.check(Checkpoint::Output)?;
                if let Some(row) = cursor.next_row()? {
                    self.frame.steps.take()?;
                    if row.len() != spec.types.len() {
                        return Err(INVALID_PLAN);
                    }
                    for (i, value) in row.into_iter().enumerate() {
                        let slot = spec.first + i;
                        self.frame.check(slot, &value)?;
                        self.frame.values[slot] = value;
                    }
                    self.control.push(Task::CursorNext(spec, cursor, offset));
                    self.control.steps(&spec.body);
                }
            }
            Task::ForNext(header, mut range) => {
                let next = if header.reverse {
                    range.next_back()
                } else {
                    range.next()
                };
                if let Some(i) = next {
                    self.frame.values[header.index] = Value::Number(i);
                    self.control.push(Task::ForNext(header, range));
                    self.control.steps(header.body);
                }
            }
        }
        Ok(Flow::Next)
    }

    fn test(&mut self, condition: &'c Condition) -> Result<(), Error> {
        match condition {
            Condition::Compare { lhs, op, rhs } => {
                self.control.push(Task::Compare(op));
                self.control.push(Task::Expr(rhs));
                self.control.push(Task::Expr(lhs));
            }
            Condition::NullTest { operand, negated } => {
                self.control.push(Task::IsNull(*negated));
                self.control.push(Task::Expr(operand));
            }
            Condition::Not(inner) => {
                self.control.push(Task::Not);
                self.control.push(Task::Test(inner));
            }
            Condition::And(terms) | Condition::Or(terms) => {
                let (term, rest) = terms.split_first().ok_or(INVALID_PLAN)?;
                self.control.push(Task::Terms {
                    rest,
                    decisive: matches!(condition, Condition::Or(_)),
                    unknown: false,
                });
                self.control.push(Task::Test(term));
            }
        }
        Ok(())
    }
}

// И локальная, и публичная функция могут вернуть SQL NULL.
// Только отсутствие самого результата означает выход через END.
fn return_bytes(returns: Option<ColumnType>, result: &mut Option<Value>) -> Result<usize, Error> {
    match (returns, result.as_mut()) {
        (Some(ty), Some(value)) => transfer(value, ty),
        (Some(_), None) => Err(Error("MISSING_RETURN")),
        (None, Some(_)) => Err(INVALID_PLAN),
        (None, None) => Ok(0),
    }
}

// На каждой границе вызова проверяем фактическую ширину строки в байтах.
fn transfer(value: &mut Value, ty: ColumnType) -> Result<usize, Error> {
    package::check_literal(value, ty)?;
    if let Value::Text(text) = value {
        if !text.is_empty() {
            return Ok(text.len());
        }
        *value = Value::Null;
    }
    Ok(0)
}
