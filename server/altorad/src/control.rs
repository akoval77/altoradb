//! Только выполняющиеся запросы. Мьютекс не удерживается во время сетевого
//! обмена или исполнения. Владелец регистрации удаляет её до отправки ответа.
use crate::protocol::{error, send};
use std::collections::HashMap;
use std::io::{self, Read};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::Duration;

pub type Secret = [u8; 16];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    session: u64,
    request: u64,
    secret: Secret,
}

struct Signal {
    cancelled: AtomicBool,
    worker: Thread,
}

#[derive(Clone)]
pub struct Control {
    pub port: u16,
    active: Arc<Mutex<HashMap<Key, Arc<Signal>>>>,
}

impl Control {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            active: Arc::default(),
        }
    }

    pub fn register(&self, session: u64, request: u64, secret: Secret) -> Registration<'_> {
        let signal = Arc::new(Signal {
            cancelled: AtomicBool::new(false),
            worker: thread::current(),
        });
        let key = Key {
            session,
            request,
            secret,
        };
        self.active.lock().unwrap().insert(key, Arc::clone(&signal));
        Registration {
            control: self,
            key,
            signal,
        }
    }

    pub fn serve(&self, stream: &mut TcpStream) -> io::Result<()> {
        let timeout = Some(Duration::from_secs(10));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        let mut length = [0; 4];
        stream.read_exact(&mut length)?;
        let mut frame = [0; 1 + 8 + 8 + 16];
        if u32::from_le_bytes(length) as usize != frame.len() {
            return send(stream, &error("FRAME_SIZE"));
        }
        stream.read_exact(&mut frame)?;
        let key = Key {
            request: u64::from_le_bytes(frame[1..9].try_into().unwrap()),
            session: u64::from_le_bytes(frame[9..17].try_into().unwrap()),
            secret: frame[17..].try_into().unwrap(),
        };
        let mut reply = if frame[0] != b'K' {
            error("UNKNOWN_OPCODE")
        } else if let Some(signal) = self.active.lock().unwrap().get(&key) {
            signal.cancelled.store(true, Ordering::Relaxed);
            signal.worker.unpark();
            vec![0]
        } else {
            error("NO_REQUEST")
        };
        reply.splice(1..1, key.request.to_le_bytes());
        send(stream, &reply)
    }

    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.active.lock().unwrap().len()
    }
}

pub struct Registration<'a> {
    control: &'a Control,
    key: Key,
    signal: Arc<Signal>,
}

impl Registration<'_> {
    pub fn cancelled(&self) -> bool {
        self.signal.cancelled.load(Ordering::Relaxed)
    }
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.control.active.lock().unwrap().remove(&self.key);
    }
}
