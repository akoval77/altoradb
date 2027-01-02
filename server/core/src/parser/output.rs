//! Анонимные блоки. Подготовка разрешает все имена и типы, в том числе
//! в пропускаемых ветвях IF и обработчиках исключений.
use super::{
    insert::Scalar,
    parser,
    select::{Comparison, Context},
    Parser, Token, PARAM_LIMIT, SYNTAX,
};
use crate::{
    dbms_output::{LINE_LIMIT, SESSION_BYTES, SESSION_LINES},
    Checkpoint, ColumnType, DbmsOutput, Error, Execution, Session, SessionId, Value, TYPE_MISMATCH,
};
use ColumnType::Number;
use Token::{Symbol, Word};

mod call;
mod condition;
use condition::Condition;
mod expression;
mod insert;
mod into;
pub(crate) mod package;
mod run;
mod update;
use expression::{Expr, Slot};
use into::{CursorFor, CursorSource, Record, SelectInto};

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

/// Координаты в исходном блоке, начиная с единицы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockError {
    pub error: Error,
    pub line: usize,
    pub column: usize,
}

impl BlockError {
    fn at(sql: &str, offset: usize, error: Error) -> Self {
        let mut line = 1;
        let mut column = 1;
        let mut prev_cr = false;
        for c in sql[..offset].chars() {
            if matches!(c, '\r' | '\n') {
                if c != '\n' || !prev_cr {
                    line += 1;
                }
                column = 1;
            } else {
                column += 1;
            }
            prev_cr = c == '\r';
        }
        Self {
            error,
            line,
            column,
        }
    }
}

pub struct OutputPlan {
    owner: SessionId,
    pub(crate) names: Vec<String>,
    params: Vec<OutputParam>,
    sql: String,
    program: Program,
}

enum Program {
    Block(BlockCode),
    Call(call::Call),
}

// У проверенного кода процедуры нет владельца-сессии и значений переменных.
struct BlockCode {
    has_cursor: bool,
    has_insert: bool,
    has_update: bool,
    has_delete: bool,
    local_types: Vec<ColumnType>,
    initializers: Vec<Step>,
    actions: Vec<Step>,
    handlers: Vec<(Error, Vec<Step>)>,
}

impl std::fmt::Debug for OutputPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputPlan")
            .field("owner", &self.owner)
            .field("params", &self.params)
            .finish_non_exhaustive()
    }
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

struct Step {
    offset: usize,
    action: Action,
}

struct Elsif {
    offset: usize,
    condition: Condition,
    actions: Vec<Step>,
}

enum Action {
    Block(Box<BlockCode>),
    Enable(Option<Expr>),
    Disable,
    Assign {
        target: usize,
        expr: Expr,
    },
    Call {
        inputs: Vec<expression::Instruction>,
        call: expression::LocalCall,
    },
    Return(Option<Expr>),
    Raise(Error),
    Reraise,
    Select(Box<SelectInto>),
    Insert {
        table: std::sync::Arc<crate::Table>,
        values: Vec<Expr>,
    },
    Change {
        table: std::sync::Arc<crate::Table>,
        // Пары индексов столбца и скалярной переменной.
        assignment: Option<(usize, usize)>, // None для DELETE.
        predicates: Vec<(usize, usize)>,
        count_slot: usize,
        count_offset: usize,
    },
    PutLine(Expr),
    GetLine {
        line: usize,
        status: usize,
    },
    GetLines {
        count: usize,
    },
    CopyLine {
        target: usize,
        index: usize,
    },
    For {
        index: usize,
        lower: Expr,
        upper: Expr,
        reverse: bool,
        body: Vec<Step>,
    },
    CursorFor(Box<CursorFor>),
    Continue,
    ExitWhen(Condition),
    While {
        condition: Condition,
        body: Vec<Step>,
    },
    If {
        condition: Condition,
        yes: Vec<Step>,
        elsif: Vec<Elsif>,
        no: Vec<Step>,
    },
}

struct Local<'a> {
    name: &'a str,
    ty: ColumnType,
    write_error: Option<Error>,
}

// Индексы путей принадлежат исключениям языка. Имя WHEN может
// отличаться от кода ядра, который возвращается вызывающему клиенту.
#[derive(Clone, Copy)]
enum Exception {
    NoDataFound,
    TooManyRows,
    DupValOnIndex,
}

impl Exception {
    fn error(self) -> Error {
        match self {
            Self::NoDataFound => Error("NO_DATA_FOUND"),
            Self::TooManyRows => Error("TOO_MANY_ROWS"),
            Self::DupValOnIndex => Error("DUPLICATE_KEY"),
        }
    }
}

type ExceptionPaths = [Path; 3];

// None — до этой точки нет пути. На достижимом пути отмечены привязки,
// которым уже гарантированно присвоили значение.
type Path = Option<[bool; PARAM_LIMIT]>;

fn merge_paths(to: &mut Path, from: Path) {
    if let Some(writes) = from {
        for (known, written) in to.get_or_insert(writes).iter_mut().zip(writes) {
            *known &= written;
        }
    }
}

// После END LOOP оставляем только форму r.поле для диагностики
// имени вне области видимости. Действует в пределах одной подпрограммы.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CursorSyntax {
    None,
    InLoop,
    AfterLoop,
}

struct BlockParser<'a> {
    context: Context<'a>,
    sql: &'a str,
    p: Parser<'a>,
    action_count: usize,
    procedure: Option<package::Scope>,
    // Тип результата локальной функции известен уже в проходе до DDL.
    returns: Option<ColumnType>,
    // Считаем команды и вызовы уже связанных пишущих процедур по виду записи.
    insert_count: usize,
    update_count: usize,
    delete_count: usize,
    // Только в текущей реализации с локальными FUNCTION / PROCEDURE.
    subprograms: bool,
    // Разность до и после разбора блока учитывает вложенные циклы и WHEN.
    cursor_count: usize,
    cursor_syntax: CursorSyntax,
    // В обоих проходах включаем грамматику полей с первого объявления
    // %ROWTYPE. Видимость конкретных имён проверяется при связывании.
    rowtype_syntax: bool,
    records: Vec<Record<'a>>,
    slots: Vec<Slot>,
    links: Vec<(usize, usize, usize)>,
    locals: Vec<Local<'a>>,
    extended: bool,
    array: Option<&'a str>,
    assigned: Path,
    on_continue: Path,
    on_error: ExceptionPaths,
    handling: Option<Exception>,
    error_offset: Option<usize>,
}

impl Session {
    /// Подготовка не меняет буфер, SQL-планы и курсоры. План принадлежит этой сессии.
    pub fn prepare_output(&self, sql: &str) -> Result<OutputPlan, Error> {
        self.prepare_output_with_diagnostics(sql)
            .map_err(|e| e.error)
    }

    /// Как prepare_output, с координатами ошибки в исходном блоке.
    pub fn prepare_output_with_diagnostics(&self, sql: &str) -> Result<OutputPlan, BlockError> {
        self.output_plan(sql, false)
    }

    /// Расширенный анонимный блок с вложенными DECLARE / BEGIN и диагностикой.
    /// Выполняется через execute_output. Обычная подготовка сохраняет свою грамматику.
    pub fn prepare_extended_output(&self, sql: &str) -> Result<OutputPlan, BlockError> {
        self.output_plan(sql, true)
    }

    fn output_plan(&self, sql: &str, extended: bool) -> Result<OutputPlan, BlockError> {
        let mut block = BlockParser::new(Context::Session(self), sql)?;
        block.extended = extended;
        block.parse(self).map_err(|error| block.diagnostic(error))
    }
}

impl<'a> BlockParser<'a> {
    fn new(context: Context<'a>, sql: &'a str) -> Result<Self, BlockError> {
        let p = parser(sql).map_err(|error| {
            let mut start = sql;
            let offset = if error == Error("SQL_LENGTH") {
                0
            } else {
                let _ = super::scan(&mut start, false);
                sql.find('\0').unwrap_or(sql.len() - start.len())
            };
            BlockError::at(sql, offset, error)
        })?;
        Ok(Self {
            context,
            procedure: None,
            returns: None,
            insert_count: 0,
            update_count: 0,
            delete_count: 0,
            subprograms: false,
            cursor_count: 0,
            cursor_syntax: CursorSyntax::None,
            rowtype_syntax: false,
            records: Vec::new(),
            sql,
            p,
            action_count: 0,
            slots: Vec::new(),
            links: Vec::new(),
            locals: Vec::new(),
            extended: false,
            array: None,
            assigned: Some([false; PARAM_LIMIT]),
            on_continue: None,
            on_error: ExceptionPaths::default(),
            handling: None,
            error_offset: None,
        })
    }

    fn diagnostic(&self, error: Error) -> BlockError {
        BlockError::at(
            self.sql,
            self.error_offset.unwrap_or_else(|| self.offset()),
            error,
        )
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
    fn offset(&self) -> usize {
        self.sql.len() - self.p.start.len()
    }

    fn parse(&mut self, session: &Session) -> Result<OutputPlan, Error> {
        self.p.comparisons = true;
        let mut actions = Vec::new();
        let declared = self.p.consume(Word("DECLARE"))?;
        if declared {
            self.declarations(&mut actions, false)?;
        }
        self.p.expect(Word("BEGIN"))?;
        let program = if !declared && (self.starts_package_call() || self.starts_function_call()) {
            Program::Call(self.package_call(session)?)
        } else {
            Program::Block(self.executable(actions, 0, 0, false)?)
        };
        self.p.expect(Word("END"))?;
        self.p.expect(Symbol(b';'))?;
        self.p.expect(Token::End)?;
        let params = self.finish_params()?;
        Ok(OutputPlan {
            owner: session.id(),
            names: params.iter().map(|p| p.name.clone()).collect(),
            params,
            sql: self.sql.to_owned(),
            program,
        })
    }

    fn executable(
        &mut self,
        initializers: Vec<Step>,
        first: usize,
        depth: usize,
        in_loop: bool,
    ) -> Result<BlockCode, Error> {
        let cursors = self.cursor_count;
        let inserts = self.insert_count;
        let updates = self.update_count;
        let deletes = self.delete_count;
        // Переходы из SELECT INTO, INSERT и RAISE относятся к обработчикам этого блока.
        let outer = std::mem::take(&mut self.on_error);
        let actions = self.actions(depth, in_loop)?;
        let mut success = self.assigned;
        // Исключения из WHEN идут сразу наружу, минуя соседние WHEN.
        let mut pending = std::mem::replace(&mut self.on_error, outer);
        let handlers = self.handlers(self.procedure.is_some(), |parser, index| {
            parser.assigned = pending[index].take();
            // Обычный анонимный блок учитывает чтения даже в WHEN без SELECT.
            if !parser.supports_blocks() {
                parser.assigned.get_or_insert([false; PARAM_LIMIT]);
            }
            let steps = parser.actions(depth, in_loop)?;
            merge_paths(&mut success, parser.assigned);
            Ok(steps)
        })?;
        for (outer, uncaught) in self.on_error.iter_mut().zip(pending) {
            merge_paths(outer, uncaught);
        }
        self.assigned = success;
        Ok(BlockCode {
            has_cursor: self.cursor_count != cursors,
            has_insert: self.insert_count != inserts,
            has_update: self.update_count != updates,
            has_delete: self.delete_count != deletes,
            local_types: self.locals[first..].iter().map(|l| l.ty).collect(),
            initializers,
            actions,
            handlers,
        })
    }

    fn supports_blocks(&self) -> bool {
        self.procedure.is_some() || (self.extended && self.array.is_none())
    }

    fn starts_block(&self) -> bool {
        self.p.at(Word("DECLARE")) || self.p.at(Word("BEGIN"))
    }

    fn nested_block(&mut self, depth: usize, in_loop: bool) -> Result<Action, Error> {
        let first = self.locals.len();
        let first_record = self.records.len();
        let mut initializers = Vec::new();
        if self.p.consume(Word("DECLARE"))? {
            self.declarations(&mut initializers, true)?;
        }
        self.p.expect(Word("BEGIN"))?;
        let code = self.executable(initializers, first, depth + 1, in_loop)?;
        self.p.expect(Word("END"))?;
        self.locals.truncate(first);
        self.records.truncate(first_record);
        Ok(Action::Block(Box::new(code)))
    }

    fn exception_name(&self, package: bool) -> Result<Exception, Error> {
        if self.p.at(Word("NO_DATA_FOUND")) {
            Ok(Exception::NoDataFound)
        } else if self.p.at(Word("TOO_MANY_ROWS")) {
            Ok(Exception::TooManyRows)
        } else if package && self.returns.is_none() && self.p.at(Word("DUP_VAL_ON_INDEX")) {
            Ok(Exception::DupValOnIndex)
        } else {
            Err(SYNTAX)
        }
    }

    fn handlers<T>(
        &mut self,
        package: bool,
        mut branch: impl FnMut(&mut Self, usize) -> Result<T, Error>,
    ) -> Result<Vec<(Error, T)>, Error> {
        let mut handlers = Vec::new();
        if self.array.is_some() || !self.p.consume(Word("EXCEPTION"))? {
            return Ok(handlers);
        }
        loop {
            self.p.expect(Word("WHEN"))?;
            let exception = self.exception_name(package)?;
            let code = exception.error();
            if handlers.iter().any(|(e, _)| *e == code) {
                return Err(SYNTAX);
            }
            self.p.advance()?;
            self.p.expect(Word("THEN"))?;
            // Область RAISE без имени — только тело этой ветви. Вложенный
            // WHEN временно заменяет исключение внешнего обработчика.
            let outer = self.handling.replace(exception);
            let actions = branch(self, exception as usize);
            self.handling = outer;
            handlers.push((code, actions?));
            if !self.p.at(Word("WHEN")) {
                return Ok(handlers);
            }
        }
    }

    fn package(&mut self) -> Result<(), Error> {
        if self.p.consume(Word("SYS"))? {
            self.p.expect(Symbol(b'.'))?;
        }
        self.p.expect(Word("DBMS_OUTPUT"))?;
        self.p.expect(Symbol(b'.'))
    }

    fn array_name(&mut self) -> Result<(), Error> {
        let name = self.array.ok_or(Error("UNKNOWN_NAME"))?;
        if !self.p.consume(Word(name))? {
            return Err(Error("UNKNOWN_NAME"));
        }
        Ok(())
    }

    fn integer(&mut self) -> Result<i64, Error> {
        let Scalar::Literal(Value::Number(n)) = self.p.scalar()? else {
            return Err(SYNTAX);
        };
        Ok(n)
    }

    fn array_assignment(&mut self) -> Result<Action, Error> {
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
            self.write(target, LINE)?;
            Ok(Action::CopyLine {
                target,
                index: index - 1,
            })
        } else {
            let number = self.integer()?;
            self.write(target, Number)?;
            Ok(Action::Assign {
                target,
                expr: Expr::Literal(Value::Number(number)),
            })
        }
    }

    fn named(&mut self, name: &str) -> Result<bool, Error> {
        let position = (self.p.current, self.p.start, self.p.rest);
        if !self.p.consume(Word(name))? {
            return Ok(false);
        }
        if self.p.consume(Token::Named)? {
            return Ok(true);
        }
        // Без => это может быть локальная переменная в позиционном аргументе.
        (self.p.current, self.p.start, self.p.rest) = position;
        Ok(false)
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
        self.read(count, Number)?;
        self.write(count, Number)?;
        Ok(Action::GetLines { count })
    }

    fn call(&mut self) -> Result<Action, Error> {
        self.package()?;
        if self.procedure.is_some() && !self.p.at(Word("PUT_LINE")) {
            return Err(Error("UNKNOWN_NAME"));
        }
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

    fn local_expressions(&self) -> bool {
        self.subprograms || self.rowtype_syntax || self.cursor_syntax == CursorSyntax::InLoop
    }

    fn allows_fields(&self) -> bool {
        self.rowtype_syntax || self.cursor_syntax != CursorSyntax::None
    }

    // RETURN доступен в функции без помощников. В прежней процедуре
    // без локальных подпрограмм это по-прежнему обычное имя.
    fn starts_return(&self) -> Result<bool, Error> {
        Ok((self.returns.is_some() || self.subprograms) && self.starts_statement("RETURN")?)
    }

    fn starts_statement(&self, keyword: &'static str) -> Result<bool, Error> {
        if !self.p.at(Word(keyword)) {
            return Ok(false);
        }
        let mut tail = self.p.rest;
        let (next, mut tail) = super::scan(&mut tail, true)?;
        if self.allows_fields() && next == Symbol(b'.') {
            return Ok(false);
        }
        if !self.subprograms || next != Symbol(b'(') {
            return Ok(next != Token::Assign);
        }
        // WHILE (условие) LOOP и ELSIF (условие) THEN продолжаются
        // после закрывающей скобки. Вызов с таким именем заканчивается ;.
        // Просматриваем токены, чтобы пропускать комментарии и литералы.
        let mut depth = 1;
        let mut single = true;
        let mut empty = true;
        while depth != 0 {
            let (token, rest) = super::scan(&mut tail, true)?;
            tail = rest;
            match token {
                Token::End | Symbol(b';') => return Err(SYNTAX),
                Symbol(b'(') => depth += 1,
                Symbol(b')') => depth -= 1,
                Token::Named | Symbol(b',') if depth == 1 => single = false,
                _ => {}
            }
            if depth != 0 {
                empty = false;
            }
        }
        if super::scan(&mut tail, true)?.0 != Symbol(b';') {
            return Ok(true);
        }
        // Только RETURN (выражение); допускает оба прочтения. В функции
        // приоритет имеет возврат значения. В процедуре — видимый помощник.
        Ok(keyword == "RETURN"
            && single
            && !empty
            && (self.returns.is_some() || self.local_routine(keyword).is_none()))
    }

    fn raise_statement(&mut self) -> Result<(Exception, Action), Error> {
        if self.returns.is_some() {
            return Err(SYNTAX);
        }
        self.p.expect(Word("RAISE"))?;
        if self.p.at(Symbol(b';')) {
            return Ok((self.handling.ok_or(SYNTAX)?, Action::Reraise));
        }
        let exception = self.exception_name(true)?;
        if matches!(exception, Exception::TooManyRows) {
            return Err(SYNTAX);
        }
        self.p.advance()?;
        Ok((exception, Action::Raise(exception.error())))
    }

    fn continue_statement(&mut self, in_loop: bool) -> Result<(), Error> {
        if !in_loop {
            return Err(SYNTAX);
        }
        self.p.advance()
    }

    // У FOR с двумя числовыми литералами известен факт входа в цикл.
    // Для остальных границ и WHILE учитываем оба пути.
    fn loop_body(&mut self, depth: usize, enters: Option<bool>) -> Result<Vec<Step>, Error> {
        let before = self.assigned;
        if enters == Some(false) {
            self.assigned = None;
        }
        let outer = self.on_continue.take();
        let body = self.actions(depth + 1, true)?;
        // До следующей итерации или конца цикла доходим через конец тела
        // и через любой CONTINUE, принадлежащий именно этому циклу.
        merge_paths(&mut self.assigned, self.on_continue);
        self.on_continue = outer;
        if enters != Some(true) {
            merge_paths(&mut self.assigned, before);
        }
        Ok(body)
    }

    // В проходе DDL связанных записей ещё нет. Общая граница тела
    // выбирает одну и ту же грамматику выражений в обоих проходах.
    fn cursor_body<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let outer = std::mem::replace(&mut self.cursor_syntax, CursorSyntax::InLoop);
        let result = parse(self);
        self.cursor_syntax = match outer {
            CursorSyntax::InLoop => CursorSyntax::InLoop,
            _ => CursorSyntax::AfterLoop,
        };
        result
    }

    fn for_action(&mut self, depth: usize) -> Result<Action, Error> {
        let header = self.for_header()?;
        if header.cursor {
            if self.procedure.is_none() {
                return Err(SYNTAX);
            }
            return self.cursor_for(header, depth);
        }
        let (lower, upper, reverse) = self.for_range(|s| s.input(Number))?;
        self.for_loop_start()?;
        self.check_index_name(&header)?;
        self.check_local_limit()
            .inspect_err(|_| self.error_offset = Some(header.offset))?;

        // Индекс виден только в теле. Соседние циклы делят один слот.
        let index = PARAM_LIMIT + self.locals.len();
        self.locals.push(Local {
            name: header.name,
            ty: Number,
            write_error: Some(Error("WRITE_TO_INDEX")),
        });
        let enters = match (&lower, &upper) {
            (Expr::Literal(Value::Number(lo)), Expr::Literal(Value::Number(hi))) => Some(lo <= hi),
            _ => None,
        };
        let body = self.loop_body(depth, enters)?;
        self.locals.pop();
        self.p.expect(Word("END"))?;
        self.p.expect(Word("LOOP"))?;
        Ok(Action::For {
            index,
            lower,
            upper,
            reverse,
            body,
        })
    }

    fn at_action_end(&self) -> bool {
        ["END", "ELSE", "EXCEPTION", "WHEN"]
            .iter()
            .any(|word| self.p.at(Word(word)))
    }

    fn count_action(&mut self) -> Result<(), Error> {
        if self.action_count == 1024 {
            return Err(Error("ACTION_LIMIT"));
        }
        self.action_count += 1;
        Ok(())
    }

    fn write_target(&mut self) -> Result<(usize, super::ddl::TableName), Error> {
        let target_offset = self.offset();
        let target = self.p.table_name()?;
        if !target.has_schema() {
            self.error_offset = Some(target_offset);
            return Err(Error("TABLE_SCHEMA_REQUIRED"));
        }
        if target.is_builtin_source() {
            self.error_offset = Some(target_offset);
            return Err(SYNTAX);
        }
        Ok((target_offset, target))
    }

    fn bind_write_target(
        &mut self,
        target_offset: usize,
        target: super::ddl::TableName,
        privilege: crate::Privilege,
    ) -> Result<std::sync::Arc<crate::Table>, Error> {
        let scope = self.procedure.as_mut().unwrap();
        if self.returns.is_some() {
            return Err(SYNTAX);
        }
        self.error_offset = Some(target_offset);
        let table = self
            .context
            .lookup_write_table(target, &scope.schema, privilege)?;
        if table.has_exact_columns() {
            return Err(Error("UNSUPPORTED_COLUMN_TYPE"));
        }
        scope.depend_on(&table)?;
        Ok(table)
    }

    fn actions(&mut self, depth: usize, in_loop: bool) -> Result<Vec<Step>, Error> {
        if self.supports_blocks() && (self.at_action_end() || self.starts_statement("ELSIF")?) {
            return Err(SYNTAX);
        }
        if depth > 32 {
            return Err(Error("NESTING_LIMIT"));
        }
        let mut actions = Vec::new();
        loop {
            let offset = self.offset();
            self.count_action()?;
            let action = if self.supports_blocks() && self.starts_block() {
                self.nested_block(depth, in_loop)?
            } else if self.p.consume(Word("IF"))? {
                let condition = self.condition()?;
                self.p.expect(Word("THEN"))?;
                let before = self.assigned;
                let yes = self.actions(depth + 1, in_loop)?;
                let mut branches = self.assigned;
                self.assigned = before;
                let mut elsif = Vec::new();
                while self.supports_blocks() && self.starts_statement("ELSIF")? {
                    let offset = self.offset();
                    self.count_action()?;
                    self.p.advance()?;
                    let condition = self.condition()?;
                    self.p.expect(Word("THEN"))?;
                    let actions = self.actions(depth + 1, in_loop)?;
                    merge_paths(&mut branches, self.assigned);
                    self.assigned = before;
                    elsif.push(Elsif {
                        offset,
                        condition,
                        actions,
                    });
                }
                let no = if self.p.consume(Word("ELSE"))? {
                    self.actions(depth + 1, in_loop)?
                } else {
                    Vec::new()
                };
                merge_paths(&mut self.assigned, branches);
                self.p.expect(Word("END"))?;
                self.p.expect(Word("IF"))?;
                Action::If {
                    condition,
                    yes,
                    elsif,
                    no,
                }
            } else if self.supports_blocks() && self.starts_statement("CONTINUE")? {
                self.continue_statement(in_loop)?;
                merge_paths(&mut self.on_continue, self.assigned.take());
                Action::Continue
            } else if self.procedure.is_some() && self.starts_statement("RAISE")? {
                let (exception, action) = self.raise_statement()?;
                // Оба варианта RAISE оставляют только один путь, без продолжения.
                merge_paths(&mut self.on_error[exception as usize], self.assigned.take());
                action
            } else if self.procedure.is_some() && self.starts_statement("EXIT")? {
                if !in_loop {
                    return Err(SYNTAX);
                }
                self.p.advance()?;
                self.p.expect(Word("WHEN"))?;
                Action::ExitWhen(self.condition()?)
            } else if self.procedure.is_some() && self.starts_statement("WHILE")? {
                self.p.advance()?;
                let condition = self.condition()?;
                self.p.expect(Word("LOOP"))?;
                let body = self.loop_body(depth, None)?;
                self.p.expect(Word("END"))?;
                self.p.expect(Word("LOOP"))?;
                Action::While { condition, body }
            } else if self.supports_blocks() && self.starts_statement("FOR")? {
                self.for_action(depth)?
            } else if self.p.at(Word("SYS")) || self.p.at(Word("DBMS_OUTPUT")) {
                self.call()?
            } else if self.array.is_some() {
                self.array_assignment()?
            } else if self.p.at(Word("SELECT")) {
                self.select_into()?
            } else if self.procedure.is_some() && self.starts_insert()? {
                let insert = self.insert_syntax()?;
                self.bind_insert(insert)?
            } else if self.procedure.is_some() && self.starts_change()? {
                let change = self.change_syntax()?;
                self.bind_change(change)?
            } else if self.starts_return()? {
                self.p.advance()?;
                let returns = self.returns;
                if returns.is_some() == self.p.at(Symbol(b';')) {
                    self.error_offset = Some(offset);
                    return Err(TYPE_MISMATCH);
                }
                let result = returns.map(|ty| self.input(ty)).transpose()?;
                self.assigned = None;
                Action::Return(result)
            } else if self.subprograms && self.starts_local_call()? {
                self.local_procedure_call()?
            } else {
                let target = self.target()?;
                self.p.expect(Token::Assign)?;
                self.assignment(target, offset)?
            };
            self.p.expect(Symbol(b';'))?;
            actions.push(Step { offset, action });
            if self.at_action_end() || (self.supports_blocks() && self.starts_statement("ELSIF")?) {
                return Ok(actions);
            }
        }
    }
}

struct ForHeader<'a> {
    name: &'a str,
    offset: usize,
    cursor: bool,
}

impl<'a> BlockParser<'a> {
    // Одинаковая грамматика до фиксации DDL и при связывании выражений.
    fn for_header(&mut self) -> Result<ForHeader<'a>, Error> {
        self.p.expect(Word("FOR"))?;
        let offset = self.offset();
        let Word(name) = self.p.current else {
            return Err(SYNTAX);
        };
        self.member_name()?;
        self.p.expect(Word("IN"))?;
        // Скобка сама по себе может открывать нижнюю границу (lo)..hi.
        let mut tail = self.p.rest;
        let cursor = self.p.at(Symbol(b'('))
            && matches!(super::scan(&mut tail, true)?.0, Word(w) if w.eq_ignore_ascii_case("SELECT"));
        Ok(ForHeader {
            name,
            offset,
            cursor,
        })
    }

    fn check_index_name(&mut self, header: &ForHeader<'_>) -> Result<(), Error> {
        if self.binding(header.name).is_some()
            || (header.cursor && self.local_routine(header.name).is_some())
        {
            self.error_offset = Some(header.offset);
            return Err(Error("DUPLICATE_NAME"));
        }
        Ok(())
    }

    fn for_range<T>(
        &mut self,
        bound: fn(&mut Self) -> Result<T, Error>,
    ) -> Result<(T, T, bool), Error> {
        // Перед .., * и / слово REVERSE само является операндом.
        let mut tail = self.p.rest;
        let reverse = self.p.at(Word("REVERSE"))
            && !matches!(super::scan(&mut tail, true)?.0, Symbol(b'.' | b'*' | b'/'));
        if reverse {
            self.p.advance()?;
        }
        let lower = bound(self)?;
        // Обычный scan пропускает пробелы и комментарии между токенами.
        if !self.p.at(Symbol(b'.')) || !self.p.rest.starts_with('.') {
            return Err(SYNTAX);
        }
        self.p.advance()?;
        self.p.expect(Symbol(b'.'))?;
        let upper = bound(self)?;
        Ok((lower, upper, reverse))
    }

    fn for_loop_start(&mut self) -> Result<(), Error> {
        self.p.expect(Word("LOOP"))?;
        if self.p.at(Word("END")) {
            return Err(SYNTAX);
        }
        Ok(())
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
