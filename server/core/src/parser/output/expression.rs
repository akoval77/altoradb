//! Слоты 0..PARAM_LIMIT отведены привязкам. Локальные значения имеют
//! отдельные индексы и создаются заново при каждом исполнении.
use super::*;
use crate::{result::INVALID_PLAN, Binary, Expression, Op, OVERFLOW};

mod subprogram;

pub(super) const LOCAL_LIMIT: usize = 64;
// Число переменных кадра процедуры включает также закрытые и формальные.
const NULL_SLOT: usize = usize::MAX;

#[derive(Default)]
pub(super) struct Slot {
    name: String,
    offset: usize,
    ty: Option<ColumnType>,
    input: bool,
    output: bool,
    exclusive_out: bool,
    null_test: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeclarationType {
    Scalar(ColumnType),
    Row {
        table: crate::parser::ddl::TableName,
        table_offset: usize,
    },
    Column {
        table: crate::parser::ddl::TableName,
        table_offset: usize,
        column: String,
        column_offset: usize,
    },
}

pub(super) enum Binding {
    Scalar(usize),
    Record(usize),
}

pub(super) enum Expr {
    Literal(Value),
    Slot(usize),
    Arithmetic(Expression),
    Local(Vec<Instruction>),
}

impl Expr {
    pub(super) fn is_null(&self, values: &[Value]) -> Result<bool, Error> {
        let value = match self {
            Self::Literal(v) => v,
            Self::Slot(i) => &values[*i],
            Self::Arithmetic(_) | Self::Local(_) => {
                let value = self.eval(values)?;
                return Ok(
                    matches!(value, Value::Null) || matches!(value, Value::Text(s) if s.is_empty())
                );
            }
        };
        Ok(matches!(value, Value::Null) || matches!(value, Value::Text(s) if s.is_empty()))
    }

    pub(super) fn eval(&self, values: &[Value]) -> Result<Value, Error> {
        let expr = match self {
            Self::Literal(v) => return Ok(v.clone()),
            Self::Slot(i) => return Ok(values[*i].clone()),
            Self::Arithmetic(expr) => expr,
            Self::Local(code) => return evaluate_local(code, values, |_, _| Err(INVALID_PLAN)),
        };
        let mut stack: Vec<Option<i64>> = Vec::new();
        for op in expr {
            let value = match op {
                Op::Literal(n) => Some(*n),
                Op::Param(i) if *i == NULL_SLOT => None,
                Op::Param(i) => match values[*i] {
                    Value::Null => None,
                    Value::Number(n) => Some(n),
                    _ => return Err(TYPE_MISMATCH),
                },
                Op::Negate => stack
                    .pop()
                    .ok_or(INVALID_PLAN)?
                    .map(|n| n.checked_neg().ok_or(OVERFLOW))
                    .transpose()?,
                Op::Binary(binary) => {
                    let right = stack.pop().ok_or(INVALID_PLAN)?;
                    stack
                        .pop()
                        .ok_or(INVALID_PLAN)?
                        .zip(right)
                        .map(|(l, r)| binary.apply(l, r))
                        .transpose()?
                }
            };
            stack.push(value);
        }
        Ok(stack
            .pop()
            .ok_or(INVALID_PLAN)?
            .map_or(Value::Null, Value::Number))
    }
}

impl<'a> BlockParser<'a> {
    pub(super) fn scalar_type(&mut self) -> Result<ColumnType, Error> {
        let ty = if self.p.consume(Word("NUMBER"))? {
            Number
        } else if self.p.consume(Word("VARCHAR2"))? {
            self.p.expect(Symbol(b'('))?;
            let Token::Number(n) = self.p.current else {
                return Err(SYNTAX);
            };
            let width = n
                .parse()
                .ok()
                .filter(|n| (1..=LINE_LIMIT).contains(n))
                .ok_or(Error("STRING_LENGTH"))?;
            self.p.advance()?;
            self.p.expect(Symbol(b')'))?;
            ColumnType::Varchar2(width)
        } else {
            return Err(SYNTAX);
        };
        Ok(ty)
    }

    pub(super) fn declaration_type(&mut self) -> Result<DeclarationType, Error> {
        if self.p.at(Word("NUMBER")) || self.p.at(Word("VARCHAR2")) {
            return self.scalar_type().map(DeclarationType::Scalar);
        }
        self.p.percent_suffix = true;
        let reference = self.table_type_reference();
        self.p.percent_suffix = false;
        reference
    }

    fn table_type_reference(&mut self) -> Result<DeclarationType, Error> {
        let table_offset = self.offset();
        let table = self.p.table_name()?;
        let column = if self.p.consume(Symbol(b'.'))? {
            let offset = self.offset();
            Some((self.p.ddl_name()?, offset))
        } else {
            None
        };
        self.p.expect(Symbol(b'%'))?;
        if column.is_none() && table.has_schema() && self.p.consume(Word("TYPE"))? {
            // В t.c%TYPE оба имени уже поглощены table_name.
            return Err(Error("TABLE_SCHEMA_REQUIRED"));
        }
        self.p.expect(if column.is_some() {
            Word("TYPE")
        } else {
            Word("ROWTYPE")
        })?;
        if !table.has_schema() {
            return Err(Error("TABLE_SCHEMA_REQUIRED"));
        }
        if table.is_builtin_source() {
            self.error_offset = Some(table_offset);
            return Err(SYNTAX);
        }
        if let Some((column, column_offset)) = column {
            Ok(DeclarationType::Column {
                table,
                table_offset,
                column,
                column_offset,
            })
        } else {
            // Запись не допускает инициализатора в обоих проходах.
            if self.p.at(Token::Assign) {
                return Err(SYNTAX);
            }
            self.rowtype_syntax = true;
            Ok(DeclarationType::Row {
                table,
                table_offset,
            })
        }
    }

    fn declaration_dependency(&mut self, table: &crate::Table) -> Result<(), Error> {
        if table.has_exact_columns() {
            return Err(Error("UNSUPPORTED_COLUMN_TYPE"));
        }
        self.procedure.as_mut().unwrap().depend_on(table)
    }

    // Для записи сразу добавляем поля. Только скаляр может иметь инициализатор.
    fn bind_declaration(&mut self, name: &'a str) -> Result<Option<ColumnType>, Error> {
        if self.procedure.is_none() {
            return self.scalar_type().map(Some);
        }
        match self.declaration_type()? {
            DeclarationType::Scalar(ty) => Ok(Some(ty)),
            DeclarationType::Row {
                table,
                table_offset,
            } => {
                self.error_offset = Some(table_offset);
                if !self.bind_rowtype {
                    return Err(SYNTAX);
                }
                let table = self.context.lookup_select_table(table)?;
                self.declaration_dependency(&table)?;
                let first = PARAM_LIMIT + self.locals.len();
                let mut fields = Vec::with_capacity(table.columns.len());
                for column in &table.columns {
                    self.check_local_limit()?;
                    fields.push(column.name.clone());
                    self.locals.push(Local {
                        name: "",
                        ty: column.column_type,
                        write_error: None,
                    });
                }
                self.records.push(Record {
                    name,
                    first,
                    fields,
                });
                self.error_offset = None;
                Ok(None)
            }
            DeclarationType::Column {
                table,
                table_offset,
                column,
                column_offset,
            } => {
                self.error_offset = Some(table_offset);
                let table = self.context.lookup_select_table(table)?;
                let field = table
                    .columns
                    .iter()
                    .find(|c| c.name == column)
                    .ok_or_else(|| {
                        self.error_offset = Some(column_offset);
                        Error("UNKNOWN_NAME")
                    })?;
                self.declaration_dependency(&table)?;
                self.error_offset = None;
                Ok(Some(field.column_type))
            }
        }
    }

    pub(super) fn check_local_limit(&self) -> Result<(), Error> {
        let first_local = self.procedure.as_ref().map_or(0, |s| s.first_local);
        if self.locals.len() - first_local == LOCAL_LIMIT {
            return Err(Error("LOCAL_LIMIT"));
        }
        Ok(())
    }

    pub(super) fn declarations(
        &mut self,
        steps: &mut Vec<Step>,
        nested: bool,
    ) -> Result<(), Error> {
        // Внешний список процедуры по-прежнему общий с параметрами и закрытыми именами.
        let first = if nested { self.locals.len() } else { 0 };
        loop {
            let offset = self.offset();
            let Word(name) = self.p.current else {
                return Err(SYNTAX);
            };
            let upper = name.to_ascii_uppercase();
            if matches!(
                upper.as_str(),
                "DECLARE" | "BEGIN" | "END" | "IF" | "THEN" | "ELSE" | "NULL"
            ) {
                return Err(SYNTAX);
            }
            if self.binding(name).is_some_and(|binding| {
                let slot = match binding {
                    Binding::Scalar(slot) => slot,
                    Binding::Record(index) => self.records[index].first,
                };
                slot >= PARAM_LIMIT + first
            }) {
                return Err(Error("DUPLICATE_NAME"));
            }
            self.check_local_limit()?;
            if self.procedure.is_some() {
                self.member_name()?;
            } else {
                self.p.advance()?;
            }
            // Для CHARARR сохраняем прежний список запрещённых имён.
            if !nested
                && self.procedure.is_none()
                && self.locals.is_empty()
                && (self.p.at(Word("SYS")) || self.p.at(Word("DBMS_OUTPUT")))
            {
                self.package()?;
                self.p.expect(Word("CHARARR"))?;
                self.array = Some(name);
                return self.p.expect(Symbol(b';'));
            }
            if matches!(
                upper.as_str(),
                "SELECT"
                    | "INTO"
                    | "FROM"
                    | "WHERE"
                    | "EXCEPTION"
                    | "WHEN"
                    | "SYS"
                    | "DBMS_OUTPUT"
                    | "NUMBER"
                    | "VARCHAR2"
            ) {
                self.error_offset = Some(offset);
                return Err(SYNTAX);
            }
            if let Some(ty) = self.bind_declaration(name)? {
                if self.p.consume(Token::Assign)? {
                    let expr = self.input(ty)?;
                    let target = PARAM_LIMIT + self.locals.len();
                    steps.push(Step {
                        offset,
                        action: Action::Assign { target, expr },
                    });
                }
                self.locals.push(Local {
                    name,
                    ty,
                    write_error: None,
                });
            }
            self.p.expect(Symbol(b';'))?;
            if self.p.at(Word("BEGIN"))
                || (!nested
                    && self.procedure.is_some()
                    && !self.subprograms
                    && self.starts_subprogram())
            {
                return Ok(());
            }
        }
    }

    // Порядок слотов общий для скаляров и полей. У ближайшего
    // объявления первый слот больше, даже при затенении другим видом имени.
    pub(super) fn binding(&self, name: &str) -> Option<Binding> {
        let scalar = self
            .locals
            .iter()
            .rposition(|l| l.name.eq_ignore_ascii_case(name))
            .map(|i| PARAM_LIMIT + i);
        if let Some(index) = self.records.iter().rposition(|r| {
            scalar.is_none_or(|slot| r.first > slot) && r.name.eq_ignore_ascii_case(name)
        }) {
            return Some(Binding::Record(index));
        }
        scalar.map(Binding::Scalar)
    }

    pub(super) fn local(&self, name: &str) -> Result<usize, Error> {
        match self.binding(name) {
            Some(Binding::Scalar(slot)) => Ok(slot),
            _ => Err(Error("UNKNOWN_NAME")),
        }
    }

    pub(super) fn slot(&mut self, name: &str) -> Result<usize, Error> {
        if let Some(i) = self
            .slots
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(name))
        {
            if self.slots[i].exclusive_out {
                return Err(Error("BIND_DIRECTION"));
            }
            return Ok(i);
        }
        let i = self.slots.len();
        if i == PARAM_LIMIT {
            return Err(Error("PARAM_LIMIT"));
        }
        self.slots.push(Slot {
            name: name.to_ascii_uppercase(),
            offset: self.offset(),
            ..Slot::default()
        });
        Ok(i)
    }

    pub(super) fn bind(&mut self) -> Result<usize, Error> {
        let Token::Bind(name) = self.p.current else {
            return Err(SYNTAX);
        };
        let index = self.slot(name)?;
        self.p.advance()?;
        Ok(index)
    }

    // При вызове процедуры OUT должен быть единственным вхождением
    // привязки. В обычном блоке остаётся прежний вывод IN OUT.
    pub(super) fn call_out(&mut self, ty: ColumnType) -> Result<usize, Error> {
        let next = self.slots.len();
        let index = self.bind()?;
        if index != next {
            return Err(Error("BIND_DIRECTION"));
        }
        self.slots[index].exclusive_out = true;
        self.write(index, ty)?;
        Ok(index)
    }

    // Оставляем парсер на последнем имени ссылки, как для обычной переменной.
    fn reference(&mut self, name: &str) -> Result<usize, Error> {
        let record = match self.binding(name).ok_or(Error("UNKNOWN_NAME"))? {
            Binding::Scalar(slot) => return Ok(slot),
            Binding::Record(index) => &self.records[index],
        };
        let offset = self.offset();
        self.p.advance()?;
        if !self.p.at(Symbol(b'.')) || self.p.rest.starts_with('.') {
            self.error_offset = Some(offset);
            return Err(Error("UNKNOWN_NAME"));
        }
        self.p.advance()?;
        let Word(field) = self.p.current else {
            return Err(SYNTAX);
        };
        record.field(field)
    }

    pub(super) fn target(&mut self) -> Result<usize, Error> {
        if let Word(name) = self.p.current {
            let offset = self.offset();
            let index = self.reference(name)?;
            if let Some(error) = self.locals[index - PARAM_LIMIT].write_error {
                self.error_offset = Some(offset);
                return Err(error);
            }
            self.p.advance()?;
            Ok(index)
        } else {
            self.bind()
        }
    }

    fn ty(&self, index: usize) -> Option<ColumnType> {
        if index < PARAM_LIMIT {
            self.slots[index].ty
        } else {
            Some(self.locals[index - PARAM_LIMIT].ty)
        }
    }

    fn constrain(&mut self, index: usize, ty: ColumnType) -> Result<(), Error> {
        if let Some(old) = self.ty(index) {
            old.merge(ty)?;
        } else {
            self.slots[index].ty = Some(match ty {
                Number => Number,
                ColumnType::Varchar2(_) => LINE,
                ColumnType::Date | ColumnType::Decimal(_) => return Err(crate::TYPE_MISMATCH),
            });
        }
        Ok(())
    }

    pub(super) fn read(&mut self, index: usize, ty: ColumnType) -> Result<(), Error> {
        self.constrain(index, ty)?;
        self.mark_input(index);
        Ok(())
    }

    fn mark_input(&mut self, index: usize) {
        if index < PARAM_LIMIT && self.assigned.is_some_and(|writes| !writes[index]) {
            self.slots[index].input = true;
        }
    }

    pub(super) fn write(&mut self, index: usize, ty: ColumnType) -> Result<(), Error> {
        self.constrain(index, ty)?;
        self.mark_output(index);
        Ok(())
    }

    fn mark_output(&mut self, index: usize) {
        if index < PARAM_LIMIT {
            self.slots[index].output = true;
            if let Some(writes) = &mut self.assigned {
                writes[index] = true;
            }
        }
    }

    pub(super) fn output(&mut self, ty: ColumnType) -> Result<usize, Error> {
        let index = self.bind()?;
        self.write(index, ty)?;
        // Сохраняем соглашение прежних BEGIN с GET_LINE и последующим чтением.
        if !self.extended && self.array.is_none() && self.locals.is_empty() {
            if let Some(writes) = &mut self.assigned {
                writes[index] = false;
            }
        }
        Ok(index)
    }

    fn propagate_types(&mut self) -> Result<(), Error> {
        // При :a := :b тип может определиться в другой ветви или обработчике.
        loop {
            let mut changed = false;
            for i in 0..self.links.len() {
                let (a, b, offset) = self.links[i];
                if let Some(ty) = self.ty(a).or(self.ty(b)) {
                    changed |= self.ty(a).is_none() || self.ty(b).is_none();
                    self.error_offset = Some(offset);
                    self.constrain(a, ty)?;
                    self.constrain(b, ty)?;
                    self.error_offset = None;
                }
            }
            if !changed {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn finish_params(&mut self) -> Result<Vec<OutputParam>, Error> {
        self.propagate_types()?;
        // Сначала учитываем даже косвенные ограничения от присваиваний.
        // NUMBER остаётся запасным типом для одной лишь проверки на NULL.
        let mut inferred = false;
        for slot in &mut self.slots {
            if slot.null_test && slot.ty.is_none() {
                slot.ty = Some(Number);
                inferred = true;
            }
        }
        if inferred {
            self.propagate_types()?;
        }
        let mut params = Vec::new();
        for slot in &self.slots {
            let Some(column_type) = slot.ty else {
                self.error_offset = Some(slot.offset);
                return Err(TYPE_MISMATCH);
            };
            let direction = match (slot.input, slot.output) {
                (true, true) => BindDirection::InOut,
                (_, true) => BindDirection::Out,
                _ => BindDirection::In,
            };
            params.push(OutputParam {
                name: slot.name.clone(),
                column_type,
                direction,
            });
        }
        Ok(params)
    }

    pub(super) fn assignment(&mut self, target: usize, offset: usize) -> Result<Action, Error> {
        if self.procedure.is_some() || (self.extended && target >= PARAM_LIMIT) {
            // Разрешаем тип входной привязки до выхода из области её цели.
            // Отложенная связь с локальным слотом пережила бы его повторное использование.
            let ty = self.ty(target).ok_or(TYPE_MISMATCH)?;
            let expr = self.input(ty)?;
            return Ok(Action::Assign { target, expr });
        }
        let (expr, ty) = self.expr()?;
        self.error_offset = Some(offset);
        if let Some(ty) = ty {
            self.constrain(target, ty)?;
        } else if let Expr::Slot(i) = expr {
            self.links.push((target, i, offset));
        }
        self.mark_output(target);
        self.error_offset = None;
        Ok(Action::Assign { target, expr })
    }

    pub(super) fn input(&mut self, ty: ColumnType) -> Result<Expr, Error> {
        let offset = self.offset();
        let (expr, actual) = self.expr()?;
        self.typed_input(offset, expr, actual, ty)
    }

    pub(super) fn condition_operand(&mut self) -> Result<Expr, Error> {
        let offset = self.offset();
        let (expr, actual) = self.expr()?;
        let ty = if self.supports_blocks() && self.p.at(Word("IS")) {
            if let (Expr::Slot(i), None) = (&expr, actual) {
                self.slots[*i].null_test = true;
                return Ok(expr);
            }
            actual.unwrap_or(Number)
        } else {
            Number
        };
        self.typed_input(offset, expr, actual, ty)
    }

    fn typed_input(
        &mut self,
        offset: usize,
        expr: Expr,
        actual: Option<ColumnType>,
        ty: ColumnType,
    ) -> Result<Expr, Error> {
        self.error_offset = Some(offset);
        if self.procedure.is_some() {
            match &expr {
                Expr::Literal(value) => package::check_literal(value, ty)?,
                Expr::Local(code) => check_local_literal(code, ty)?,
                _ => {}
            }
        }
        if let Some(actual) = actual {
            actual.merge(ty)?;
        } else if let Expr::Slot(i) = expr {
            self.constrain(i, ty)?;
        }
        self.error_offset = None;
        Ok(expr)
    }

    fn expr(&mut self) -> Result<(Expr, Option<ColumnType>), Error> {
        if self.local_expressions() {
            let mut code = Vec::new();
            let ty = self.local_expression(&mut code, 0, 0)?;
            return Ok((Expr::Local(code), ty));
        }
        if let Token::Text(raw) = self.p.current {
            let text = Value::Text(raw.replace("''", "'"));
            // Для процедуры input проверит литерал по ширине объявленной цели.
            if self.procedure.is_none() {
                check_type(&text, LINE)?;
            }
            self.p.advance()?;
            return Ok((Expr::Literal(text), Some(LINE)));
        }
        let offset = self.offset();
        // Тот же разбор приоритетов и границ i64, что у обычного SQL.
        self.p.locals = self.locals.iter().map(|l| l.name).chain(["NULL"]).collect();
        let mut ops = Vec::new();
        self.p.expression(&mut ops, 0, 0)?;
        let params = std::mem::take(&mut self.p.params);
        let single = ops.len() == 1;
        self.error_offset = Some(offset);
        for op in &mut ops {
            if let Op::Param(i) = op {
                *i = match params[*i].strip_prefix('$') {
                    Some("NULL") => NULL_SLOT,
                    Some(name) => self.local(name)?,
                    None => self.slot(&params[*i])?,
                };
                if *i != NULL_SLOT {
                    self.mark_input(*i);
                    if !single {
                        self.constrain(*i, Number)?;
                    }
                }
            }
        }
        self.error_offset = None;
        Ok(match ops.as_slice() {
            [Op::Param(NULL_SLOT)] => (Expr::Literal(Value::Null), None),
            [Op::Param(i)] => (Expr::Slot(*i), self.ty(*i)),
            [Op::Literal(n)] => (Expr::Literal(Value::Number(*n)), Some(Number)),
            _ => (Expr::Arithmetic(ops), Some(Number)),
        })
    }
}

// Для SUB аргументы IN вычисляются слева направо и остаются на стеке
// операндов. Перестановка в порядок сигнатуры нужна только при входе.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LocalCall {
    pub index: usize,
    pub offset: usize,
    pub inputs: Vec<usize>,
    // Номер формального параметра, слот и тип цели в вызывающем кадре.
    pub outputs: Vec<(usize, usize, ColumnType)>,
}

pub(super) enum Instruction {
    Literal(Value),
    Load(usize),
    Negate,
    Binary(Binary),
    Call(LocalCall),
}

impl Instruction {
    // Вызов приостанавливает вычисление. Операнды до его аргументов
    // сохраняются до возврата значения из нового кадра.
    pub(super) fn apply(
        &self,
        values: &[Value],
        stack: &mut Vec<Value>,
    ) -> Result<Option<&LocalCall>, Error> {
        fn number(stack: &mut Vec<Value>) -> Result<Option<i64>, Error> {
            match stack.pop().ok_or(INVALID_PLAN)? {
                Value::Number(n) => Ok(Some(n)),
                Value::Null => Ok(None),
                _ => Err(TYPE_MISMATCH),
            }
        }
        let value = match self {
            Self::Literal(value) => value.clone(),
            Self::Load(i) => values.get(*i).ok_or(INVALID_PLAN)?.clone(),
            Self::Negate => number(stack)?
                .map(|n| n.checked_neg().ok_or(OVERFLOW))
                .transpose()?
                .map_or(Value::Null, Value::Number),
            Self::Binary(op) => {
                let right = number(stack)?;
                number(stack)?
                    .zip(right)
                    .map(|(l, r)| op.apply(l, r))
                    .transpose()?
                    .map_or(Value::Null, Value::Number)
            }
            Self::Call(call) => return Ok(Some(call)),
        };
        stack.push(value);
        Ok(None)
    }
}

pub(super) fn evaluate_local(
    code: &[Instruction],
    values: &[Value],
    mut invoke: impl FnMut(&LocalCall, &mut Vec<Value>) -> Result<Value, Error>,
) -> Result<Value, Error> {
    let mut stack = Vec::new();
    for instruction in code {
        if let Some(call) = instruction.apply(values, &mut stack)? {
            let result = invoke(call, &mut stack)?;
            stack.push(result);
        }
    }
    if stack.len() != 1 {
        return Err(INVALID_PLAN);
    }
    stack.pop().ok_or(INVALID_PLAN)
}

fn check_local_literal(code: &[Instruction], ty: ColumnType) -> Result<(), Error> {
    if let [Instruction::Literal(value)] = code {
        package::check_literal(value, ty)?;
    }
    Ok(())
}
