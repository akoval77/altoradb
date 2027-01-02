use super::*;
mod local;

impl Session {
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
        self.execute_output_with_diagnostics(plan, binds, execution)
            .map_err(|e| e.error)
    }

    /// Как execute_output, с координатами ошибки и возможностью отмены.
    pub fn execute_output_with_diagnostics(
        &mut self,
        plan: &OutputPlan,
        binds: &[OutputBind],
        execution: &Execution<'_>,
    ) -> Result<Vec<Value>, BlockError> {
        let initial = |error| BlockError::at(&plan.sql, 0, error);
        execution.check(Checkpoint::Begin).map_err(initial)?;
        if plan.owner() != self.id() {
            return Err(initial(Error("NO_STATEMENT")));
        }
        if plan.params.len() != binds.len() {
            return Err(initial(Error("BIND_COUNT")));
        }
        let code = match &plan.program {
            Program::Call(call) => return call.execute(self, plan, binds, execution),
            Program::Block(code) => code,
        };
        let mut frame = Frame::new(self, plan, code, binds, execution)?;
        frame
            .run(code)
            .and_then(|_| execution.check(Checkpoint::Publish))
            .map_err(|e| BlockError::at(&plan.sql, frame.offset, e))?;
        let Frame { values, output, .. } = frame;
        *self.dbms_output() = output;
        Ok(values
            .into_iter()
            .zip(binds)
            .filter_map(|(value, bind)| (!matches!(bind, OutputBind::In(_))).then_some(value))
            .collect())
    }
}

const MAX_STEPS: usize = 4096;

struct StepBudget(usize);

impl StepBudget {
    fn take(&mut self) -> Result<(), Error> {
        self.0 = self.0.checked_sub(1).ok_or(Error("STEP_LIMIT"))?;
        Ok(())
    }
}

fn iterations(
    lower: &Expr,
    upper: &Expr,
    reverse: bool,
    values: &[Value],
) -> Result<impl Iterator<Item = i64>, Error> {
    let bound = |expr: &Expr| match expr.eval(values)? {
        Value::Number(n) => Ok(n),
        _ => Err(TYPE_MISMATCH),
    };
    // Снимок границ не удерживает заимствование кадра во время исполнения тела.
    let first = bound(lower)?;
    let last = bound(upper)?;
    let mut range = first..=last;
    Ok(std::iter::from_fn(move || {
        if reverse {
            range.next_back()
        } else {
            range.next()
        }
    }))
}

#[derive(Clone, Copy)]
struct Caught {
    error: Error,
    offset: usize,
}

struct Frame<'a> {
    steps: StepBudget,
    session: &'a Session,
    local_types: Vec<ColumnType>,
    execution: &'a Execution<'a>,
    binds: &'a [OutputBind],
    values: Vec<Value>,
    output: DbmsOutput,
    lines: Vec<String>,
    remaining: usize,
    wrote_rows: bool,
    caught: Option<Caught>,
    offset: usize,
}

impl<'a> Frame<'a> {
    fn new(
        session: &'a mut Session,
        plan: &OutputPlan,
        code: &BlockCode,
        binds: &'a [OutputBind],
        execution: &'a Execution<'a>,
    ) -> Result<Self, BlockError> {
        let size = PARAM_LIMIT + code.local_types.len();
        let mut values = Vec::with_capacity(size);
        for (i, (param, bind)) in plan.params.iter().zip(binds).enumerate() {
            values.push(bind.initial(param).map_err(|error| {
                let offset = match &plan.program {
                    Program::Block(_) => 0,
                    Program::Call(call) => call.slot_offsets[i],
                };
                BlockError::at(&plan.sql, offset, error)
            })?);
        }
        values.resize(size, Value::Null);
        let output = session.dbms_output().clone();
        Ok(Self {
            session,
            local_types: code.local_types.clone(),
            execution,
            binds,
            output,
            values,
            lines: Vec::new(),
            remaining: SESSION_BYTES,
            wrote_rows: false,
            caught: None,
            steps: StepBudget(MAX_STEPS),
            offset: 0,
        })
    }

    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(Error("OUTPUT_LIMIT"))?;
        Ok(())
    }

    fn check(&mut self, target: usize, value: &Value) -> Result<(), Error> {
        let bytes = value_bytes(value)?;
        if target < PARAM_LIMIT {
            if bytes > self.binds[target].capacity() {
                return Err(Error("OUT_CAPACITY"));
            }
        } else if let ColumnType::Varchar2(limit) = self.local_types[target - PARAM_LIMIT] {
            if bytes > limit {
                return Err(Error("STRING_LENGTH"));
            }
        }
        if let Value::Text(_) = value {
            self.charge(bytes)?;
        }
        Ok(())
    }

    fn numbers(&self, inputs: &[usize]) -> Result<Vec<i64>, Error> {
        inputs
            .iter()
            .map(|i| match self.values[*i] {
                Value::Number(n) => Ok(n),
                _ => Err(TYPE_MISMATCH),
            })
            .collect()
    }

    fn write_value(&mut self, value: Value) -> Result<Value, Error> {
        if let Value::Text(text) = &value {
            self.charge(text.len())?;
            if text.is_empty() {
                return Ok(Value::Null);
            }
        }
        Ok(value)
    }

    fn insert(&mut self, table: &crate::Table, values: &[Expr]) -> Result<(), Error> {
        // В смешанной процедуре отказ здесь отменяет и предшествующие записи.
        if !self.session.package_insert {
            return Err(Error("PACKAGE_INSERT_DISABLED"));
        }
        let mut row = Vec::with_capacity(values.len());
        for expr in values {
            row.push(self.write_value(expr.eval(&self.values)?)?);
        }
        self.session.write_rows(
            crate::table_catalog::Target::Plan(table),
            crate::Privilege::Insert,
            self.execution,
            |table, rows, _, next| rows.insert(table, &row, next),
        )?;
        self.wrote_rows = true;
        Ok(())
    }

    fn change(
        &mut self,
        table: &crate::Table,
        assignment: Option<(usize, usize)>,
        predicates: &[(usize, usize)],
        count_slot: usize,
        count_offset: usize,
    ) -> Result<(), Error> {
        // Значения и расход байтов фиксируем один раз. После каждого ожидания
        // write_rows заново передаёт видимые строки для проверки всех равенств.
        let (privilege, change) = match assignment {
            Some((column, slot)) => (
                crate::Privilege::Update,
                Some((column, self.values[slot].clone())),
            ),
            None if self.session.package_delete => (crate::Privilege::Delete, None),
            None => return Err(Error("PACKAGE_DELETE_DISABLED")),
        };
        let mut tests = Vec::with_capacity(predicates.len());
        for &(column, slot) in predicates {
            tests.push((column, self.write_value(self.values[slot].clone())?));
        }
        let count = self.session.write_rows(
            crate::table_catalog::Target::Plan(table),
            privilege,
            self.execution,
            |table, rows, view, next| {
                rows.change(table, view, next, change.as_ref(), self.execution, |row| {
                    tests
                        .iter()
                        .all(|(column, value)| Comparison::Eq.matches(&row[*column], value))
                })
            },
        )?;
        self.wrote_rows |= count != 0;
        // Счётчик существует только до следующего присваивания в этой паре.
        self.begin_step(count_offset)?;
        self.values[count_slot] = Value::Number(i64::try_from(count).map_err(|_| crate::OVERFLOW)?);
        Ok(())
    }

    fn select(&mut self, query: &SelectInto, held: usize) -> Result<(), Error> {
        let params = self.numbers(&query.inputs)?;
        let row = self
            .session
            .select_into(&query.plan, &params, held, self.execution)?;
        // Оба исполнителя сначала проверяют всю строку, включая ширину
        // последнего поля %ROWTYPE. Только затем меняются значения целей.
        for (&(target, offset), value) in query.targets.iter().zip(&row) {
            self.offset = offset;
            self.check(target, value)?;
        }
        for (&(target, _), value) in query.targets.iter().zip(row) {
            self.values[target] = value;
        }
        Ok(())
    }

    // Выход по ошибке и переход к циклу так же закрывают область, как END.
    fn with_locals<T>(
        &mut self,
        types: &[ColumnType],
        run: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let first = self.local_types.len();
        self.local_types.extend_from_slice(types);
        self.values
            .resize(PARAM_LIMIT + self.local_types.len(), Value::Null);
        let result = run(self);
        self.values.truncate(PARAM_LIMIT + first);
        self.local_types.truncate(first);
        result
    }

    fn run_block(&mut self, code: &BlockCode) -> Result<Flow, Error> {
        // Ошибка объявления минует обработчики этого блока.
        self.run_steps(&code.initializers)?;
        let error = match self.run_steps(&code.actions) {
            Ok(flow) => return Ok(flow),
            Err(error) => error,
        };
        let Some((_, steps)) = code.handlers.iter().find(|h| h.0 == error) else {
            return Err(error);
        };
        // Ошибка обработчика выходит наружу, соседние WHEN её не перехватывают.
        let outer = self.caught.replace(Caught {
            error,
            offset: self.offset,
        });
        let result = self.run_steps(steps);
        self.caught = outer;
        result
    }

    fn reraise(&mut self, caught: Option<Caught>) -> Error {
        let Some(caught) = caught else {
            return Error("INVALID_PLAN");
        };
        self.offset = caught.offset;
        caught.error
    }

    fn begin_step(&mut self, offset: usize) -> Result<(), Error> {
        self.offset = offset;
        self.execution.check(Checkpoint::Output)?;
        self.steps.take()
    }

    // Код и помощники расположены в порядке members(), а параметры —
    // в отдельном списке каждого вида. Результат не занимает слот IN.
    fn run_member(
        &mut self,
        body: &package::PackageBody,
        index: usize,
    ) -> Result<Option<Value>, Error> {
        let code = &body.code[index];
        let routines = &body.routines[index];
        let (_, params, returns) = body.signature(index);
        if returns.is_none() && routines.is_empty() && !code.has_cursor {
            self.run(code)?;
            return Ok(None);
        }
        local::run(
            self,
            code,
            routines,
            body.initial.len() + params.len(),
            returns,
        )
    }

    fn run(&mut self, code: &BlockCode) -> Result<(), Error> {
        match self.run_block(code)? {
            Flow::Next => Ok(()),
            Flow::Continue | Flow::ExitLoop => Err(SYNTAX),
        }
    }

    fn run_steps(&mut self, steps: &[Step]) -> Result<Flow, Error> {
        for step in steps {
            self.begin_step(step.offset)?;
            match &step.action {
                Action::Block(code) => {
                    let flow =
                        self.with_locals(&code.local_types, |frame| frame.run_block(code))?;
                    if !matches!(flow, Flow::Next) {
                        return Ok(flow);
                    }
                }
                Action::Assign { target, expr } => {
                    let value = expr.eval(&self.values)?;
                    self.check(*target, &value)?;
                    self.values[*target] = value;
                }
                // Этот исполнитель не имеет стека локальных вызовов.
                Action::Call { .. } | Action::Return(_) | Action::CursorFor(_) => {
                    return Err(Error("INVALID_PLAN"))
                }
                Action::Raise(error) => return Err(*error),
                Action::Reraise => return Err(self.reraise(self.caught)),
                Action::Select(query) => self.select(query, 0)?,
                Action::Change {
                    table,
                    assignment,
                    predicates,
                    count_slot,
                    count_offset,
                } => self.change(table, *assignment, predicates, *count_slot, *count_offset)?,
                Action::Insert { table, values } => self.insert(table, values)?,
                Action::Enable(None) => self.output.enable(),
                Action::Enable(Some(size)) => {
                    self.output
                        .enable_with_size(match size.eval(&self.values)? {
                            Value::Number(n) => Some(n),
                            Value::Null => None,
                            _ => return Err(TYPE_MISMATCH),
                        })
                }
                Action::Disable => self.output.disable(),
                Action::PutLine(item) => {
                    let text = match item.eval(&self.values)? {
                        Value::Text(text) => text,
                        Value::Null => String::new(),
                        _ => return Err(TYPE_MISMATCH),
                    };
                    self.charge(text.len())?;
                    self.output.put_line(&text)?;
                }
                Action::GetLine { line, status } => {
                    let len = self.output.next_line_bytes();
                    if len > self.binds[*line].capacity() {
                        return Err(Error("OUT_CAPACITY"));
                    }
                    self.charge(len)?;
                    let (text, code) = self.output.get_line();
                    self.values[*line] = text.map_or(Value::Null, Value::Text);
                    self.values[*status] = Value::Number(i64::from(code));
                }
                Action::GetLines { count } => {
                    let Value::Number(n) = self.values[*count] else {
                        return Err(INVALID_NUMLINES);
                    };
                    let requested = usize::try_from(n)
                        .ok()
                        .filter(|n| *n <= SESSION_LINES)
                        .ok_or(INVALID_NUMLINES)?;
                    let lines = self.output.get_lines(requested);
                    self.charge(lines.iter().map(String::len).sum())?;
                    self.values[*count] = Value::Number(lines.len() as i64);
                    self.lines = lines;
                }
                Action::CopyLine { target, index } => {
                    let value = Value::Text(self.lines.get(*index).ok_or(ARRAY_INDEX)?.clone());
                    self.check(*target, &value)?;
                    self.values[*target] = value;
                }
                Action::For {
                    index,
                    lower,
                    upper,
                    reverse,
                    body,
                } => {
                    let range = iterations(lower, upper, *reverse, &self.values)?;
                    self.with_locals(&[Number], |frame| {
                        for i in range {
                            frame.values[*index] = Value::Number(i);
                            if let Flow::ExitLoop = frame.run_steps(body)? {
                                break;
                            }
                        }
                        Ok(())
                    })?;
                }
                Action::While { condition, body } => {
                    // Первый шаг уже учтён. После тела заново проверяем
                    // отмену и расходуем один шаг даже на ложное условие.
                    while condition.eval(&self.values, self.execution)? {
                        if let Flow::ExitLoop = self.run_steps(body)? {
                            break;
                        }
                        self.begin_step(step.offset)?;
                    }
                }
                Action::If {
                    condition,
                    yes,
                    elsif,
                    no,
                } => {
                    let mut branch = no;
                    if condition.eval(&self.values, self.execution)? {
                        branch = yes;
                    } else {
                        for arm in elsif {
                            self.begin_step(arm.offset)?;
                            if arm.condition.eval(&self.values, self.execution)? {
                                branch = &arm.actions;
                                break;
                            }
                        }
                    }
                    let flow = self.run_steps(branch)?;
                    if !matches!(flow, Flow::Next) {
                        return Ok(flow);
                    }
                }
                Action::Continue => return Ok(Flow::Continue),
                Action::ExitWhen(condition) => {
                    if condition.eval(&self.values, self.execution)? {
                        return Ok(Flow::ExitLoop);
                    }
                }
            }
        }
        Ok(Flow::Next)
    }
}

// IF и блоки передают переход ближайшему циклу. После Continue
// FOR берёт следующий индекс, WHILE расходует шаг на проверку условия.
enum Flow {
    Next,
    Continue,
    ExitLoop,
}

fn value_bytes(value: &Value) -> Result<usize, Error> {
    Ok(match value {
        Value::Decimal(_) | Value::Date(_) => return Err(TYPE_MISMATCH),
        Value::Text(text) => text.len(),
        Value::Number(n) if i32::try_from(*n).is_err() => 8,
        Value::Number(_) => 4,
        Value::Null => 0,
    })
}

impl call::Call {
    fn execute(
        &self,
        session: &mut Session,
        plan: &OutputPlan,
        binds: &[OutputBind],
        execution: &Execution<'_>,
    ) -> Result<Vec<Value>, BlockError> {
        let at_call = |error| BlockError::at(&plan.sql, self.offset, error);
        let body = session.package_code(&self.package).map_err(at_call)?;
        let run = |s: &mut Session| self.execute_body(s, &body, plan, binds, execution);
        let code = &body.code[self.member];
        if code.has_update {
            if !session.package_update {
                return Err(at_call(Error("PACKAGE_UPDATE_DISABLED")));
            }
        } else if code.has_insert {
            // Для прежних процедур с INSERT проверка остаётся до входа в тело.
            if !session.package_insert {
                return Err(at_call(Error("PACKAGE_INSERT_DISABLED")));
            }
        } else if code.has_delete {
            // В смешанном вызове разрешение DELETE проверяется только
            // в исполняемой ветви, внутри общей границы отката.
            if !session.package_delete {
                return Err(at_call(Error("PACKAGE_DELETE_DISABLED")));
            }
        } else {
            return run(session);
        }
        session.with_call_rollback(at_call, run)
    }

    fn execute_body(
        &self,
        session: &mut Session,
        body: &package::PackageBody,
        plan: &OutputPlan,
        binds: &[OutputBind],
        execution: &Execution<'_>,
    ) -> Result<Vec<Value>, BlockError> {
        use call::Argument;
        let at = |offset, error| BlockError::at(&plan.sql, offset, error);
        let at_call = |e| at(self.offset, e);
        let code = &body.code[self.member];
        let mut private = session.package_values(&self.package, &body.initial);
        let first = PARAM_LIMIT + private.len();
        let mut frame = Frame::new(session, plan, code, binds, execution)?;
        frame.values[PARAM_LIMIT..first].swap_with_slice(&mut private);
        for (i, (offset, arg)) in self.args.iter().enumerate() {
            if let Argument::In(expr) = arg {
                // Пустой VARCHAR2 на входе процедуры имеет значение NULL.
                // Пустые строки самой очереди DBMS_OUTPUT сохраняют свой статус.
                let value = match expr.eval(&frame.values).map_err(|e| at(*offset, e))? {
                    Value::Text(text) if text.is_empty() => Value::Null,
                    value => value,
                };
                frame.check(first + i, &value).map_err(|e| at(*offset, e))?;
                frame.values[first + i] = value;
            }
        }
        let mut results = Vec::new();
        match frame.run_member(body, self.member) {
            Ok(Some(value)) => {
                let slot = self
                    .result
                    .ok_or_else(|| at_call(crate::result::INVALID_PLAN))?;
                let offset = self.slot_offsets[slot];
                check_type(&value, plan.params[slot].column_type).map_err(|e| at(offset, e))?;
                if value_bytes(&value).map_err(|e| at(offset, e))? > binds[slot].capacity() {
                    return Err(at(offset, Error("OUT_CAPACITY")));
                }
                results.push(value);
            }
            Ok(None) if self.result.is_none() => {}
            Ok(None) => return Err(at_call(crate::result::INVALID_PLAN)),
            Err(error) => {
                // При гонке с DROP/REVOKE запрос мог первым заметить изменение.
                if matches!(error, Error("STALE_TABLE" | "ACCESS_DENIED")) {
                    session.package_code(&self.package).map_err(at_call)?;
                }
                // Смещения шагов относятся к тексту тела, а не вызывающего блока.
                return Err(at_call(error));
            }
        }
        let Frame {
            mut values,
            output,
            wrote_rows,
            ..
        } = frame;
        // Каждый OUT впервые и единожды встречается в своём аргументе.
        for (i, (offset, arg)) in self.args.iter().enumerate() {
            if let Argument::Out(slot) = arg {
                let value = std::mem::replace(&mut values[first + i], Value::Null);
                if value_bytes(&value).map_err(|e| at(*offset, e))? > binds[*slot].capacity() {
                    return Err(at(*offset, Error("OUT_CAPACITY")));
                }
                results.push(value);
            }
        }
        values[PARAM_LIMIT..first].swap_with_slice(&mut private);
        session
            .publish_call(&self.package, private, output, wrote_rows, execution)
            .map_err(at_call)?;
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Op, OVERFLOW};

    #[test]
    fn range_visits_both_ends_without_stepping_past_i64() {
        for (lo, hi, expected) in [
            (-1, 1, vec![-1, 0, 1]),
            (1, -1, vec![]),
            (0, 0, vec![0]),
            (i64::MIN, i64::MIN + 1, vec![i64::MIN, i64::MIN + 1]),
            (i64::MAX - 1, i64::MAX, vec![i64::MAX - 1, i64::MAX]),
        ] {
            let mut values = [Value::Number(lo), Value::Number(hi)];
            let forward = iterations(&Expr::Slot(0), &Expr::Slot(1), false, &values).unwrap();
            let backward = iterations(&Expr::Slot(0), &Expr::Slot(1), true, &values).unwrap();
            values.fill(Value::Null);
            assert!(forward.eq(expected.iter().copied()));
            assert!(backward.eq(expected.into_iter().rev()));
        }
    }

    #[test]
    fn bounds_are_checked_in_source_order_even_in_reverse() {
        let null = Expr::Literal(Value::Null);
        let overflow = Expr::Arithmetic(vec![Op::Literal(i64::MIN), Op::Negate]);
        let one = Expr::Literal(Value::Number(1));
        for reverse in [false, true] {
            for (lo, hi, error) in [
                (&null, &overflow, TYPE_MISMATCH),
                (&overflow, &null, OVERFLOW),
                (&one, &overflow, OVERFLOW),
                (&one, &null, TYPE_MISMATCH),
            ] {
                assert_eq!(iterations(lo, hi, reverse, &[]).err(), Some(error));
            }
        }
    }

    #[test]
    fn step_limit_rejects_the_first_excess_action_and_stays_exhausted() {
        let mut budget = StepBudget(MAX_STEPS);
        for _ in 0..4096 {
            budget.take().unwrap();
        }
        assert_eq!(budget.take(), Err(Error("STEP_LIMIT")));
        assert_eq!(budget.take(), Err(Error("STEP_LIMIT")));
    }

    #[test]
    fn reraise_keeps_the_original_step_even_across_local_calls() {
        use crate::{Database, Instance};
        for (declarations, origin) in [
            ("", "raise dup_val_on_index;"),
            ("procedure unused is begin return; end;", "raise dup_val_on_index;"),
            ("procedure fail is begin raise dup_val_on_index; exception when dup_val_on_index then raise; end;", "fail();"),
        ] {
            let db = Instance::new(Database::new().unwrap()).unwrap();
            let mut s = db.open_session().unwrap();
            s.execute_package_ddl("create package app.p as procedure run; end;").unwrap();
            let source = format!("create package body app.p as
                procedure run as {declarations}
                begin
                  {origin}
                exception when dup_val_on_index then
                  begin raise no_data_found;
                  exception when no_data_found then dbms_output.put_line('nested');
                  end;
                  raise;
                end; end;");
            s.execute_package_ddl(&source).unwrap();
            let plan = s.prepare_output("begin app.p.run(); end;").unwrap();
            let Program::Call(call) = &plan.program else {panic!()};
            let body = s.package_code(&call.package).unwrap();
            let code = &body.code[call.member];
            let execution = Execution::default();
            let mut frame = Frame::new(&mut s, &plan, code, &[], &execution).unwrap();
            let result = frame.run_member(&body, call.member);
            assert_eq!(result, Err(Error("DUPLICATE_KEY")));
            assert_eq!(frame.offset, source.find("raise dup_val_on_index").unwrap());
            assert!(frame.caught.is_none());
        }
    }

    #[test]
    fn rowtype_select_checks_the_last_width_before_replacing_any_field() {
        use crate::{Database, Instance};

        for helper in ["", "function unused return number is begin return 1; end;"] {
            let db = Instance::new(Database::new_typed().unwrap()).unwrap();
            let mut s = db.open_session().unwrap();
            s.execute_ddl(
                "create table app.target(id number, label varchar2(8), zone varchar2(8))",
            )
            .unwrap();
            s.execute_ddl(
                "create table app.stock(id number, label varchar2(8), zone varchar2(16))",
            )
            .unwrap();
            s.execute_package_ddl("create package app.p as procedure pick; end;")
                .unwrap();
            let sql = format!(
                "create package body app.p as
                   procedure pick as r app.target%rowtype; {helper}
                   begin
                     r.id := 11; r.label := 'old'; r.zone := 'юг';
                     select * into r from app.stock;
                   end;
                 end;"
            );
            s.execute_package_ddl(&sql).unwrap();
            let plan = s.prepare_output("begin app.p.pick(); end;").unwrap();
            let Program::Call(call) = &plan.program else {
                panic!("Ожидался вызов пакета");
            };
            let body = s.package_code(&call.package).unwrap();
            let code = &body.code[call.member];
            let routines = &body.routines[call.member];
            assert_eq!(routines.is_empty(), helper.is_empty());
            let execution = Execution::default();
            s.enable_transactions();

            // Проверяем слоты до уничтожения кадра. У процедуры нет закрытых
            // переменных и параметров, все три локальных слота принадлежат r.
            let row = |id, label: &str, zone: &str| {
                [
                    Value::Number(id),
                    Value::Text(label.into()),
                    Value::Text(zone.into()),
                ]
            };
            for (zone, result, expected) in [
                ("входx", Err(Error("STRING_LENGTH")), row(11, "old", "юг")),
                ("вход", Ok(()), row(22, "new", "вход")),
            ] {
                s.execute_insert(
                    "insert into app.stock values (22,'new',:zone)",
                    &[Value::Text(zone.into())],
                )
                .unwrap();
                let mut frame = Frame::new(&mut s, &plan, code, &[], &execution).unwrap();
                let outcome = frame.run_member(&body, call.member);
                assert_eq!(outcome, result.map(|()| None));
                assert_eq!(frame.values[PARAM_LIMIT..], expected);
                s.rollback().unwrap();
            }
        }
    }
}

#[cfg(test)]
mod functions;
