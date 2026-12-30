use super::*;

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
        let mut values = Vec::with_capacity(PARAM_LIMIT + plan.code.local_types.len());
        for (param, bind) in plan.params.iter().zip(binds) {
            values.push(bind.initial(param).map_err(initial)?);
        }
        values.resize(PARAM_LIMIT + plan.code.local_types.len(), Value::Null);
        let output = self.dbms_output().clone();
        let mut frame = Frame {
            session: self,
            plan,
            execution,
            binds,
            output,
            values,
            lines: Vec::new(),
            remaining: SESSION_BYTES,
            offset: 0,
        };
        let result = frame.run(&plan.code.actions).or_else(|error| {
            let Some((_, steps)) = plan.handlers.iter().find(|h| h.0 == error) else {
                return Err(error);
            };
            frame.run(steps)
        });
        result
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

struct Frame<'a> {
    session: &'a Session,
    plan: &'a OutputPlan,
    execution: &'a Execution<'a>,
    binds: &'a [OutputBind],
    values: Vec<Value>,
    output: DbmsOutput,
    lines: Vec<String>,
    remaining: usize,
    offset: usize,
}

impl Frame<'_> {
    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(Error("OUTPUT_LIMIT"))?;
        Ok(())
    }

    fn check(&mut self, target: usize, value: &Value) -> Result<(), Error> {
        let bytes = match value {
            Value::Text(text) => text.len(),
            Value::Number(n) if i32::try_from(*n).is_err() => 8,
            Value::Number(_) => 4,
            Value::Null => 0,
        };
        if target < PARAM_LIMIT {
            if bytes > self.binds[target].capacity() {
                return Err(Error("OUT_CAPACITY"));
            }
        } else if let ColumnType::Varchar2(limit) = self.plan.code.local_types[target - PARAM_LIMIT]
        {
            if bytes > limit {
                return Err(Error("STRING_LENGTH"));
            }
        }
        if let Value::Text(_) = value {
            self.charge(bytes)?;
        }
        Ok(())
    }

    fn select(&mut self, query: &SelectInto) -> Result<(), Error> {
        let params = query
            .inputs
            .iter()
            .map(|i| match self.values[*i] {
                Value::Number(n) => Ok(n),
                _ => Err(TYPE_MISMATCH),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let row = self
            .session
            .select_into(&query.plan, &params, self.execution)?;
        for (&(target, offset), value) in query.targets.iter().zip(&row) {
            self.offset = offset;
            self.check(target, value)?;
        }
        for (&(target, _), value) in query.targets.iter().zip(row) {
            self.values[target] = value;
        }
        Ok(())
    }

    fn run(&mut self, steps: &[Step]) -> Result<(), Error> {
        for step in steps {
            self.offset = step.offset;
            self.execution.check(Checkpoint::Output)?;
            match &step.action {
                Action::Assign { target, expr } => {
                    let value = expr.eval(&self.values)?;
                    self.check(*target, &value)?;
                    self.values[*target] = value;
                }
                Action::Select(query) => self.select(query)?,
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
                Action::If {
                    lhs,
                    op,
                    rhs,
                    yes,
                    no,
                } => {
                    let condition = op.matches(&lhs.eval(&self.values)?, &rhs.eval(&self.values)?);
                    self.run(if condition { yes } else { no })?;
                }
            }
        }
        Ok(())
    }
}
