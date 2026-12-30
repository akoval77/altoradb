use altora_core::{ColumnType, Statement, TypedCursor, Value};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const V1: u8 = 1;
const V2: u8 = 2;
const CELL_NULL: u8 = 0;
const CELL_NUMBER: u8 = 1;
const CELL_TEXT: u8 = 2;
const MAX_FRAME: usize = 1 << 20;
const MAX_BINDS: usize = 32;

fn send(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    stream.write_all(&(data.len() as u32).to_le_bytes())?;
    stream.write_all(data)
}

fn error(code: &'static str) -> Vec<u8> {
    let mut reply = vec![1];
    reply.extend_from_slice(code.as_bytes());
    reply
}

pub fn serve(mut stream: TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(300)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.set_nodelay(true)?;
    let mut session = Session::default();
    loop {
        let mut header = [0; 4];
        stream.read_exact(&mut header)?;
        let len = u32::from_le_bytes(header) as usize;
        if !(1..=MAX_FRAME).contains(&len) {
            return send(&mut stream, &error("FRAME_SIZE"));
        }
        let mut request = vec![0; len];
        stream.read_exact(&mut request)?;
        let reply = session.handle(&request);
        let close = request == b"C" && reply.is_ok();
        send(&mut stream, &reply.unwrap_or_else(error))?;
        if close {
            return Ok(());
        }
    }
}

#[derive(Default)]
struct Session {
    version: u8,
    statement: Option<Statement>,
    cursor: Option<TypedCursor>,
}

impl Session {
    fn handle(&mut self, request: &[u8]) -> Result<Vec<u8>, &'static str> {
        let (&op, payload) = request.split_first().ok_or("BAD_REQUEST")?;
        let mut reply = vec![0];
        match op {
            b'H' if self.version != 0 => return Err("ALREADY_OPEN"),
            b'H' if matches!(payload, [V1 | V2]) => {
                self.version = payload[0];
                reply.push(self.version);
            }
            b'H' => return Err("BAD_VERSION"),
            _ if self.version == 0 => return Err("HANDSHAKE_REQUIRED"),
            b'P' => {
                self.cursor = None;
                self.statement = None;
                let sql = std::str::from_utf8(payload).map_err(|_| "BAD_ENCODING")?;
                let statement = altora_core::prepare(sql).map_err(|e| e.code())?;
                names(&mut reply, statement.columns());
                names(&mut reply, statement.params());
                for ty in statement.column_types() {
                    let width = match ty {
                        ColumnType::Number => 0,
                        ColumnType::Varchar2(_) if self.version == V1 => {
                            return Err("TYPE_MISMATCH")
                        }
                        ColumnType::Varchar2(n) => *n as u32,
                    };
                    if self.version == V2 {
                        reply.extend_from_slice(&width.to_le_bytes());
                    }
                }
                self.statement = Some(statement);
            }
            b'E' => {
                self.cursor = None;
                let statement = self.statement.as_ref().ok_or("NO_STATEMENT")?;
                let values = binds(payload)?;
                self.cursor = Some(statement.execute_typed(&values).map_err(|e| e.code())?);
            }
            b'F' => {
                let cursor = self.cursor.as_mut().ok_or("NO_CURSOR")?;
                let limit = u32::from_le_bytes(payload.try_into().map_err(|_| "BAD_REQUEST")?);
                let rows = cursor.fetch(limit as usize).map_err(|e| e.code())?;
                reply.extend_from_slice(&(rows.len() as u32).to_le_bytes());
                for value in rows.into_iter().flatten() {
                    match value {
                        Value::Number(n) => {
                            if self.version == V2 {
                                reply.push(CELL_NUMBER);
                            }
                            reply.extend_from_slice(&n.to_le_bytes());
                        }
                        Value::Text(text) => {
                            reply.push(CELL_TEXT);
                            reply.extend_from_slice(&(text.len() as u32).to_le_bytes());
                            reply.extend_from_slice(text.as_bytes());
                        }
                        Value::Null => reply.push(CELL_NULL),
                    }
                    // A future data source might exceed the current SQL literal limits.
                    // Never publish a partial frame or continue after discarded rows.
                    if reply.len() > MAX_FRAME {
                        self.cursor = None;
                        return Err("FRAME_SIZE");
                    }
                }
            }
            b'C' if payload.is_empty() => {}
            b'C' => return Err("BAD_REQUEST"),
            _ => return Err("UNKNOWN_OPCODE"),
        }
        Ok(reply)
    }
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
