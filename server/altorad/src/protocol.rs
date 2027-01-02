use crate::control::{Control, Secret};
use altora_core::{
    Checkpoint, ColumnType, DecimalInput, Execution, Outcome, PackagePart, PackageStatus,
    Parameter, PredicateOptions, Session, StatementId, StatementKind, Value,
};
use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

mod output;
mod v7;

const V1: u8 = 1;
const V2: u8 = 2;
const V3: u8 = 3;
const V4: u8 = 4;
const V5: u8 = 5;
const V6: u8 = 6;
const V7: u8 = 7;
const V8: u8 = 8;
const V9: u8 = 9;
const V10: u8 = 10;
const V11: u8 = 11;
const V12: u8 = 12;
const MULTI_STATEMENT: u32 = 1;
const CANCEL_SIGNAL: u32 = 2;
const USER_TABLES: u32 = 4;
const TRANSACTIONS: u32 = 8;
const OUTPUT_BLOCKS: u32 = 16;
const RESULT_DESCRIPTORS: u32 = 32;
const TYPED_COLUMNS: u32 = 64;
const DATE_BINDS: u32 = 128;
const DECIMAL_BINDS: u32 = 256;
const DATE_PREDICATES: u32 = 512;
const NUMBER_PREDICATES: u32 = 1024;
const PACKAGE_DDL: u32 = 2048;
const CELL_NULL: u8 = 0;
const CELL_NUMBER: u8 = 1;
const CELL_TEXT: u8 = 2;
const CELL_DATE: u8 = 4;
const CELL_DECIMAL_INPUT: u8 = 5;
const MAX_FRAME: usize = 1 << 20;
const MAX_BINDS: usize = 32;
struct ReadTimeouts {
    frame: Duration,
    idle: Duration,
}

const READ_TIMEOUTS: ReadTimeouts = ReadTimeouts {
    frame: Duration::from_secs(300),
    idle: Duration::from_secs(3600),
};
type Reply<T> = Result<T, &'static str>;

pub(crate) fn send(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    stream.write_all(&(data.len() as u32).to_le_bytes())?;
    stream.write_all(data)
}

pub(crate) fn error(code: &'static str) -> Vec<u8> {
    let mut reply = vec![1];
    reply.extend_from_slice(code.as_bytes());
    reply
}

fn request_error(id: u64, code: &'static str) -> Vec<u8> {
    let mut reply = vec![1];
    reply.extend_from_slice(&id.to_le_bytes());
    reply.extend_from_slice(code.as_bytes());
    reply
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PackageMode {
    Disabled,
    Ddl {
        dictionary: bool,
        insert: bool,
        update: bool,
        delete: bool,
    },
}

pub fn serve(
    stream: &mut TcpStream,
    session: Session,
    control: &Control,
    packages: PackageMode,
) -> io::Result<()> {
    serve_with(
        stream,
        session,
        control,
        packages,
        READ_TIMEOUTS,
        send,
        |_| {},
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Progress {
    Prepared,
    Check(Checkpoint),
    Completed,
}

fn serve_with(
    stream: &mut TcpStream,
    session: Session,
    control: &Control,
    packages: PackageMode,
    timeouts: ReadTimeouts,
    mut send: impl FnMut(&mut TcpStream, &[u8]) -> io::Result<()>,
    observe: impl Fn(Progress),
) -> io::Result<()> {
    stream.set_read_timeout(Some(timeouts.frame))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.set_nodelay(true)?;
    let mut connection = Connection::new(session, packages, &observe);
    loop {
        let idle = timeouts.header(&connection);
        if idle != timeouts.frame {
            stream.set_read_timeout(Some(idle))?;
        }
        let len = read_length(stream, |socket| {
            if idle != timeouts.frame {
                socket.set_read_timeout(Some(timeouts.frame))?;
            }
            Ok(())
        })?;
        if !(1..=MAX_FRAME).contains(&len) {
            return send(stream, &error("FRAME_SIZE"));
        }
        let mut request = vec![0; len];
        stream.read_exact(&mut request)?;
        let op = request[0];
        let mut payload = &request[1..];
        let mut reply = vec![0];
        let multi = connection.version >= V3;
        if multi {
            let Ok((id, rest)) = read_id(payload) else {
                send(stream, &request_error(0, "BAD_REQUEST"))?;
                continue;
            };
            if id <= connection.last_request {
                send(stream, &request_error(id, "BAD_REQUEST_ID"))?;
                continue;
            }
            connection.last_request = id;
            payload = rest;
            reply.extend_from_slice(&id.to_le_bytes());
        }

        #[cfg(test)]
        connection
            .session
            .begin_journal_request(connection.last_request);
        let registration = if multi && op == b'E' {
            // Обработчик может проверить обрыв через peek без чтения следующего кадра.
            stream.set_nonblocking(true)?;
            Some(control.register(
                connection.session.id().number(),
                connection.last_request,
                connection.secret,
            ))
        } else {
            None
        };
        let disconnected = std::cell::Cell::new(false);
        let cancelled = |point| {
            observe(Progress::Check(point));
            registration
                .as_ref()
                .is_some_and(|running| running.cancelled())
        };
        let probe = || {
            let closed = registration.is_some()
                && match stream.peek(&mut [0]) {
                    Ok(n) => n == 0,
                    Err(e) => !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
                };
            disconnected.set(closed);
            closed
        };
        let execution = Execution::new(&cancelled, &probe);
        let result = connection.handle(op, payload, &mut reply, control.port, &execution);
        if registration.is_some() {
            observe(Progress::Completed);
            drop(registration);
            if disconnected.get() {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            stream.set_nonblocking(false)?;
        }
        let close = op == b'C' && result.is_ok();
        if let Err(code) = result {
            reply = if multi {
                request_error(connection.last_request, code)
            } else {
                error(code)
            };
        }
        // In tests, tie the whole successful frame to the final publication
        // of this exact request. A DDL precommit alone has no success reply.
        #[cfg(test)]
        let sent = match connection.session.journal_attempt() {
            Some(attempt) if result.is_ok() => attempt.reply(|| send(stream, &reply)),
            _ => send(stream, &reply),
        };
        #[cfg(not(test))]
        let sent = send(stream, &reply);
        sent?;
        if close {
            return Ok(());
        }
    }
}

impl ReadTimeouts {
    fn header(&self, connection: &Connection<'_>) -> Duration {
        if connection.version != 0 && connection.session.has_pending_writes() == Ok(false) {
            self.idle
        } else {
            self.frame
        }
    }
}

// После тайм-аута Winsock не гарантирует пригодность соединения.
// Ожидание продлевается только до чтения, без повторов после тайм-аута.
fn read_length<R: Read>(
    stream: &mut R,
    resume: impl FnOnce(&mut R) -> io::Result<()>,
) -> io::Result<usize> {
    let mut header = [0; 4];
    let received = loop {
        match stream.read(&mut header) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => break n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    };
    resume(stream)?;
    stream.read_exact(&mut header[received..])?;
    Ok(u32::from_le_bytes(header) as usize)
}

struct Connection<'a> {
    observe: &'a dyn Fn(Progress),
    session: Session,
    packages: PackageMode,
    version: u8,
    extensions: u32,
    legacy: Option<StatementId>,
    last_request: u64,
    secret: Secret,
}

impl<'a> Connection<'a> {
    fn new(session: Session, packages: PackageMode, observe: &'a dyn Fn(Progress)) -> Self {
        Self {
            observe,
            session,
            packages,
            version: 0,
            extensions: 0,
            legacy: None,
            last_request: 0,
            secret: [0; 16],
        }
    }

    fn handle(
        &mut self,
        op: u8,
        payload: &[u8],
        reply: &mut Vec<u8>,
        port: u16,
        execution: &Execution<'_>,
    ) -> Reply<()> {
        match op {
            b'H' if self.version != 0 => return Err("ALREADY_OPEN"),
            b'H' => {
                let (version, extensions) = match (self.session.typed_columns(), payload) {
                    (false, [v @ V1..=V7]) => (*v, 0),
                    (true, [v @ V8..=V10]) => (*v, 0),
                    (true, [V11, a, b, c, d]) => {
                        let requested = u32::from_le_bytes([*a, *b, *c, *d]);
                        if requested & !(DATE_PREDICATES | NUMBER_PREDICATES) != 0 {
                            return Err("BAD_VERSION");
                        }
                        (V11, requested)
                    }
                    (true, [V12]) if self.packages != PackageMode::Disabled => {
                        (V12, DATE_PREDICATES | NUMBER_PREDICATES | PACKAGE_DDL)
                    }
                    _ => return Err("BAD_VERSION"),
                };
                reply.push(version);
                if version >= V3 {
                    getrandom::fill(&mut self.secret).map_err(|_| "NO_ENTROPY")?;
                    let mut capabilities = MULTI_STATEMENT | CANCEL_SIGNAL | extensions;
                    if version >= V4 {
                        capabilities |= USER_TABLES;
                    }
                    if version >= V5 {
                        self.session.enable_transactions();
                        capabilities |= TRANSACTIONS;
                    }
                    if version >= V6 {
                        capabilities |= OUTPUT_BLOCKS;
                    }
                    if version >= V7 {
                        capabilities |= RESULT_DESCRIPTORS;
                    }
                    if version >= V8 {
                        capabilities |= TYPED_COLUMNS;
                    }
                    if version >= V9 {
                        capabilities |= DATE_BINDS;
                    }
                    if version >= V10 {
                        capabilities |= DECIMAL_BINDS;
                    }
                    reply.extend_from_slice(&capabilities.to_le_bytes());
                    reply.extend_from_slice(&self.session.id().number().to_le_bytes());
                    reply.extend_from_slice(&port.to_le_bytes());
                    reply.extend_from_slice(&self.secret);
                }
                if let (
                    V12,
                    PackageMode::Ddl {
                        dictionary,
                        insert,
                        update,
                        delete,
                    },
                ) = (version, self.packages)
                {
                    self.session.enable_package_functions();
                    if dictionary {
                        self.session.enable_package_dictionary();
                    }
                    if insert {
                        self.session.enable_package_insert();
                    }
                    if update {
                        self.session.enable_package_update();
                    }
                    if delete {
                        self.session.enable_package_delete();
                    }
                }
                self.version = version;
                self.extensions = extensions;
            }
            _ if self.version == 0 => return Err("HANDSHAKE_REQUIRED"),
            b'D' if self.version >= V4 => {
                let sql = std::str::from_utf8(payload).map_err(|_| "BAD_ENCODING")?;
                self.session.execute_ddl(sql).map_err(|e| e.code())?;
            }
            b'G' if self.version == V12 => self.package_ddl(payload, reply)?,
            b'T' if self.version >= V5 => {
                let sql = std::str::from_utf8(payload).map_err(|_| "BAD_ENCODING")?;
                self.session.execute_tx(sql).map_err(|e| e.code())?;
            }
            b'P' => self.prepare(payload, reply)?,
            b'E' => {
                let (id, args) = if self.version >= V3 {
                    let (number, rest) = read_id(payload)?;
                    (
                        self.session.statement_id(number).map_err(|e| e.code())?,
                        rest,
                    )
                } else {
                    (self.legacy.ok_or("NO_STATEMENT")?, payload)
                };
                if self.version >= V6 {
                    if let Some(params) = self.session.output_params(id).map_err(|e| e.code())? {
                        let binds = output::decode(params, args, reply.len())?;
                        let values = self
                            .session
                            .execute_output_prepared_with(id, &binds, execution)
                            .map_err(|e| e.code())?;
                        reply.push(3);
                        reply.extend_from_slice(&(values.len() as u32).to_le_bytes());
                        for value in values {
                            encode_cell(reply, value)?;
                        }
                        return Ok(());
                    }
                }
                if let Some(cursor) = self.session.current_cursor(id) {
                    self.session.close_cursor(cursor);
                }
                if self.version >= V4 {
                    let allow_date = self.version >= V9
                        && match self.session.statement_kind(id).map_err(|e| e.code())? {
                            StatementKind::Insert | StatementKind::Update => true,
                            StatementKind::Select | StatementKind::Delete => {
                                self.extensions & DATE_PREDICATES != 0
                            }
                            _ => false,
                        };
                    let outcome = if self.version >= V10 {
                        let values = read_binds(args, |bytes| decode_parameter(bytes, allow_date))?;
                        self.session.execute_parameters_with(id, &values, execution)
                    } else {
                        let values = typed_binds(args, allow_date)?;
                        if self.v7_select(id)? {
                            self.session
                                .execute_result_with(id, &values, execution)
                                .map(Outcome::Cursor)
                        } else {
                            self.session.execute_prepared_with(id, &values, execution)
                        }
                    }
                    .map_err(|e| e.code())?;
                    let (tag, value) = match outcome {
                        Outcome::Cursor(cursor) => (1, cursor.number()),
                        Outcome::Affected(rows) => (2, rows),
                    };
                    reply.push(tag);
                    reply.extend_from_slice(&value.to_le_bytes());
                } else {
                    let values = binds(args)?;
                    let cursor = self
                        .session
                        .execute_with(id, &values, execution)
                        .map_err(|e| e.code())?;
                    if self.version == V3 {
                        reply.extend_from_slice(&cursor.number().to_le_bytes());
                    }
                }
            }
            b'F' => self.fetch(payload, reply, MAX_FRAME)?,
            b'R' if self.version >= V3 => {
                if let Ok(id) = self.session.statement_id(exact_id(payload)?) {
                    self.session.release_stmt(id);
                }
            }
            b'X' if self.version >= V3 => {
                if let Ok(id) = self.session.cursor_id(exact_id(payload)?) {
                    self.session.close_cursor(id);
                }
            }
            b'C' if !payload.is_empty() => return Err("BAD_REQUEST"),
            b'C' => {
                if self.version >= V5 {
                    self.session.close_transaction();
                }
            }
            _ => return Err("UNKNOWN_OPCODE"),
        }
        Ok(())
    }

    fn package_ddl(&mut self, payload: &[u8], reply: &mut Vec<u8>) -> Reply<()> {
        let sql = std::str::from_utf8(payload).map_err(|_| "BAD_ENCODING")?;
        let publication = self
            .session
            .execute_package_ddl_status(sql)
            .map_err(|e| e.code())?;
        reply.push(match publication.part {
            PackagePart::Specification => 1,
            PackagePart::Body => 2,
        });
        match publication.status {
            PackageStatus::Valid => reply.push(0),
            PackageStatus::Invalid => {
                let diagnostic = publication.diagnostic.ok_or("CATALOG_UNAVAILABLE")?;
                reply.push(1);
                // Обе координаты ограничены размером исходника (65 536 байт).
                reply.extend_from_slice(&(diagnostic.line as u32).to_le_bytes());
                reply.extend_from_slice(&(diagnostic.column as u32).to_le_bytes());
                reply.extend_from_slice(diagnostic.error.code().as_bytes());
            }
        }
        Ok(())
    }

    fn v7_select(&self, id: StatementId) -> Reply<bool> {
        Ok(self.version >= V7
            && self.session.statement_kind(id).map_err(|e| e.code())? == StatementKind::Select)
    }

    fn prepare(&mut self, payload: &[u8], reply: &mut Vec<u8>) -> Reply<()> {
        if let Some(id) = self.legacy.take() {
            self.session.release_stmt(id);
        }
        let sql = std::str::from_utf8(payload).map_err(|_| "BAD_ENCODING")?;
        let id = if self.version >= V4 {
            let (id, kind) = if self.extensions != 0 {
                self.session.prepare_with_predicates(
                    sql,
                    PredicateOptions {
                        date: self.extensions & DATE_PREDICATES != 0,
                        number: self.extensions & NUMBER_PREDICATES != 0,
                    },
                )
            } else if self.version >= V7 {
                self.session.prepare_v7(sql)
            } else if self.version >= V6 {
                self.session.prepare_with_output(sql)
            } else {
                self.session.prepare_statement(sql)
            }
            .map_err(|e| e.code())?;
            reply.extend_from_slice(&id.number().to_le_bytes());
            reply.push(match kind {
                StatementKind::Select => 1,
                StatementKind::Insert => 2,
                StatementKind::Update => 3,
                StatementKind::Delete => 4,
                StatementKind::Output => 5,
            });
            id
        } else if self.version == V3 {
            let id = self
                .session
                .prepare_additional_builtin(sql)
                .map_err(|e| e.code())?;
            reply.extend_from_slice(&id.number().to_le_bytes());
            id
        } else {
            self.session.prepare_builtin(sql).map_err(|e| e.code())?
        };
        (self.observe)(Progress::Prepared);
        if let Err(code) = self.describe(id, reply) {
            self.session.release_stmt(id);
            return Err(code);
        }
        if self.version < V3 {
            self.legacy = Some(id);
        }
        Ok(())
    }

    fn describe(&self, id: StatementId, reply: &mut Vec<u8>) -> Reply<()> {
        if self.v7_select(id)? {
            let result = self.session.describe_result(id).map_err(|e| e.code())?;
            return v7::describe(reply, result);
        }
        let description = self.session.describe(id).map_err(|e| e.code())?;
        names(reply, description.columns);
        names(reply, description.params);
        for ty in description.column_types {
            let width = match ty {
                ColumnType::Number => 0,
                ColumnType::Varchar2(_) if self.version == V1 => return Err("TYPE_MISMATCH"),
                ColumnType::Varchar2(n) => *n as u32,
                ColumnType::Decimal(_) | ColumnType::Date => return Err("TYPE_MISMATCH"),
            };
            if self.version >= V2 {
                reply.extend_from_slice(&width.to_le_bytes());
            }
        }
        if self.version >= V6 {
            if let Some(params) = self.session.output_params(id).map_err(|e| e.code())? {
                output::describe(reply, params)?;
            }
        }
        Ok(())
    }

    fn fetch(&mut self, payload: &[u8], reply: &mut Vec<u8>, max: usize) -> Reply<()> {
        let (id, args) = if self.version >= V3 {
            let (number, rest) = read_id(payload)?;
            (self.session.cursor_id(number).map_err(|e| e.code())?, rest)
        } else {
            let cursor = self
                .legacy
                .and_then(|id| self.session.current_cursor(id))
                .ok_or("NO_CURSOR")?;
            (cursor, payload)
        };
        let limit = u32::from_le_bytes(args.try_into().map_err(|_| "BAD_REQUEST")?);
        if self.version >= V7 {
            return v7::fetch(&mut self.session, id, limit as usize, reply, max);
        }
        let rows = self
            .session
            .fetch(id, limit as usize)
            .map_err(|e| e.code())?;
        reply.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for value in rows.into_iter().flatten() {
            match value {
                Value::Number(n) if self.version == V1 => reply.extend_from_slice(&n.to_le_bytes()),
                _ => encode_cell(reply, value)?,
            }
            if reply.len() > max {
                self.session.close_cursor(id);
                return Err("FRAME_SIZE");
            }
        }
        Ok(())
    }
}

fn read_id(bytes: &[u8]) -> Reply<(u64, &[u8])> {
    let (number, rest) = bytes.split_first_chunk().ok_or("BAD_REQUEST")?;
    Ok((u64::from_le_bytes(*number), rest))
}

fn exact_id(bytes: &[u8]) -> Reply<u64> {
    Ok(u64::from_le_bytes(
        bytes.try_into().map_err(|_| "BAD_REQUEST")?,
    ))
}

fn names(reply: &mut Vec<u8>, names: &[String]) {
    reply.extend_from_slice(&(names.len() as u32).to_le_bytes());
    for name in names {
        reply.push(name.len() as u8);
        reply.extend_from_slice(name.as_bytes());
    }
}

fn binds(payload: &[u8]) -> Result<Vec<i64>, &'static str> {
    let (count, bytes) = payload.split_first_chunk::<4>().ok_or("BAD_REQUEST")?;
    let count = u32::from_le_bytes(*count) as usize;
    let (values, tail) = bytes.as_chunks::<8>();
    if count > MAX_BINDS || count != values.len() || !tail.is_empty() {
        return Err("BAD_REQUEST");
    }
    Ok(values.iter().copied().map(i64::from_le_bytes).collect())
}

// Весь пакет проверяем до входа в ядро, включая хвост за последней привязкой.
fn typed_binds(payload: &[u8], allow_date: bool) -> Reply<Vec<Value>> {
    read_binds(payload, |bytes| decode_scalar(bytes, allow_date))
}

fn decode_scalar(bytes: &mut &[u8], allow_date: bool) -> Reply<Value> {
    if !allow_date || bytes.first() != Some(&CELL_DATE) {
        return decode_cell(bytes, 4000);
    }
    let ([_, lo, hi, month, day, hour, minute, second], rest) =
        bytes.split_first_chunk::<8>().ok_or("BAD_REQUEST")?;
    let date = altora_core::Date::new(
        u16::from_le_bytes([*lo, *hi]),
        *month,
        *day,
        *hour,
        *minute,
        *second,
    )
    .map_err(|_| "BAD_REQUEST")?;
    *bytes = rest;
    Ok(Value::Date(date))
}

// Only scalar E in v10 and later carries the source scale. Blocks keep their own decoder.
fn decode_parameter(bytes: &mut &[u8], allow_date: bool) -> Reply<Parameter> {
    if bytes.first() != Some(&CELL_DECIMAL_INPUT) {
        return decode_scalar(bytes, allow_date).map(Parameter::Value);
    }
    let (coefficient, rest) = bytes[1..].split_first_chunk::<16>().ok_or("BAD_REQUEST")?;
    let (scale, rest) = rest.split_first_chunk::<4>().ok_or("BAD_REQUEST")?;
    let number = DecimalInput::new(
        i128::from_le_bytes(*coefficient),
        i32::from_le_bytes(*scale),
    )
    .map_err(|_| "BAD_REQUEST")?;
    *bytes = rest;
    Ok(Parameter::Decimal(number))
}

fn read_binds<T>(payload: &[u8], decode: impl Fn(&mut &[u8]) -> Reply<T>) -> Reply<Vec<T>> {
    let (count, mut bytes) = payload.split_first_chunk::<4>().ok_or("BAD_REQUEST")?;
    let count = u32::from_le_bytes(*count) as usize;
    if count > MAX_BINDS {
        return Err("BAD_REQUEST");
    }
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        values.push(decode(&mut bytes)?);
    }
    if !bytes.is_empty() {
        return Err("BAD_REQUEST");
    }
    Ok(values)
}

fn encode_cell(reply: &mut Vec<u8>, value: Value) -> Reply<()> {
    match value {
        Value::Date(_) | Value::Decimal(_) => return Err("TYPE_MISMATCH"),
        Value::Null => reply.push(CELL_NULL),
        Value::Number(n) => {
            reply.push(CELL_NUMBER);
            reply.extend_from_slice(&n.to_le_bytes());
        }
        Value::Text(text) => {
            reply.push(CELL_TEXT);
            reply.extend_from_slice(&(text.len() as u32).to_le_bytes());
            reply.extend_from_slice(text.as_bytes());
        }
    }
    Ok(())
}

fn read_u32(bytes: &mut &[u8]) -> Reply<usize> {
    let (number, rest) = bytes.split_first_chunk().ok_or("BAD_REQUEST")?;
    *bytes = rest;
    Ok(u32::from_le_bytes(*number) as usize)
}

fn decode_cell(bytes: &mut &[u8], max_text: usize) -> Reply<Value> {
    let (&tag, rest) = bytes.split_first().ok_or("BAD_REQUEST")?;
    *bytes = rest;
    match tag {
        CELL_NULL => Ok(Value::Null),
        CELL_NUMBER => {
            let (number, rest) = bytes.split_first_chunk().ok_or("BAD_REQUEST")?;
            *bytes = rest;
            Ok(Value::Number(i64::from_le_bytes(*number)))
        }
        CELL_TEXT => {
            let len = read_u32(bytes)?;
            if !(1..=max_text).contains(&len) {
                return Err("BAD_REQUEST");
            }
            let (text, rest) = bytes.split_at_checked(len).ok_or("BAD_REQUEST")?;
            *bytes = rest;
            let text = std::str::from_utf8(text).map_err(|_| "BAD_ENCODING")?;
            if text.contains('\0') {
                return Err("BAD_REQUEST");
            }
            Ok(Value::Text(text.to_owned()))
        }
        _ => Err("BAD_REQUEST"),
    }
}

#[cfg(test)]
mod tests;
