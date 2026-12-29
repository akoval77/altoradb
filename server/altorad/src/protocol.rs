use altora_core::{Cursor, Statement};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const VERSION: u8 = 1;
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
    ready: bool,
    statement: Option<Statement>,
    cursor: Option<Cursor>,
}

impl Session {
    fn handle(&mut self, request: &[u8]) -> Result<Vec<u8>, &'static str> {
        let (&op, payload) = request.split_first().ok_or("BAD_REQUEST")?;
        let mut reply = vec![0];
        match op {
            b'H' if self.ready => return Err("ALREADY_OPEN"),
            b'H' if payload == [VERSION] => {
                self.ready = true;
                reply.push(VERSION);
            }
            b'H' => return Err("BAD_VERSION"),
            _ if !self.ready => return Err("HANDSHAKE_REQUIRED"),
            b'P' => {
                self.cursor = None;
                self.statement = None;
                let sql = std::str::from_utf8(payload).map_err(|_| "BAD_ENCODING")?;
                let statement = altora_core::prepare(sql).map_err(|e| e.code())?;
                names(&mut reply, statement.columns());
                names(&mut reply, statement.params());
                self.statement = Some(statement);
            }
            b'E' => {
                self.cursor = None;
                let statement = self.statement.as_ref().ok_or("NO_STATEMENT")?;
                let values = binds(payload)?;
                self.cursor = Some(statement.execute(&values).map_err(|e| e.code())?);
            }
            b'F' => {
                let cursor = self.cursor.as_mut().ok_or("NO_CURSOR")?;
                let limit = u32::from_le_bytes(payload.try_into().map_err(|_| "BAD_REQUEST")?);
                let rows = cursor.fetch(limit as usize).map_err(|e| e.code())?;
                reply.extend_from_slice(&(rows.len() as u32).to_le_bytes());
                for value in rows.into_iter().flatten() {
                    reply.extend_from_slice(&value.to_le_bytes());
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
