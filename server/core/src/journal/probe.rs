//! Стенд одной базы для тестов ядра и протокола. В обычной сборке отсутствует.
use std::fs::File;
use std::io::{self, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    WriteFailed,
    BeforeSync,
    SyncFailed,
    Synced,
    Published,
    Replied,
    ReplyFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Event {
    pub ordinal: usize,
    pub tx: u64,
    pub seq: u64,
    pub step: Step,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    /// Максимум байтов за один write. Ноль проверяет WriteZero.
    ShortWrite(usize),
    /// Смещение относительно первого байта данной группы.
    WriteAfter(usize),
    BeforeSync,
    AfterSync,
    Reply,
}

#[derive(Default)]
struct State {
    events: Vec<Event>,
    fault: Option<(u64, Fault)>,
    stops: Vec<Stop>,
}

struct Stop {
    seq: u64,
    step: Step,
    reached: mpsc::Sender<Event>,
    resume: mpsc::Receiver<()>,
}

/// Освобождает остановленный поток и при выходе теста по панике.
pub struct Pause {
    reached: mpsc::Receiver<Event>,
    _resume: mpsc::Sender<()>,
}

impl Pause {
    pub fn wait(&self) -> Event {
        self.reached
            .recv_timeout(TIMEOUT)
            .expect("этап журнала не достигнут")
    }
}

#[derive(Clone, Default)]
pub struct JournalProbe(Arc<Mutex<State>>);

impl JournalProbe {
    pub fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().events.clone()
    }

    pub fn set_fault(&self, fault: Option<(u64, Fault)>) {
        self.0.lock().unwrap().fault = fault;
    }

    pub fn pause(&self, seq: u64, step: Step) -> Pause {
        let (reached, receiver) = mpsc::channel();
        let (sender, resume) = mpsc::channel();
        self.0.lock().unwrap().stops.push(Stop {
            seq,
            step,
            reached,
            resume,
        });
        Pause {
            reached: receiver,
            _resume: sender,
        }
    }

    pub fn attempt(&self, tx: u64, seq: u64) -> Attempt<'_> {
        let fault = self
            .0
            .lock()
            .unwrap()
            .fault
            .filter(|(target, _)| *target == seq)
            .map(|(_, fault)| fault);
        Attempt {
            probe: self,
            tx,
            seq,
            fault,
        }
    }
}

pub struct Attempt<'a> {
    probe: &'a JournalProbe,
    tx: u64,
    seq: u64,
    fault: Option<Fault>,
}

impl Attempt<'_> {
    pub fn record(&self, step: Step) {
        let mut state = self.probe.0.lock().unwrap();
        let event = Event {
            ordinal: state.events.len() + 1,
            tx: self.tx,
            seq: self.seq,
            step,
        };
        state.events.push(event);
        if let Some(index) = state
            .stops
            .iter()
            .position(|s| s.seq == self.seq && s.step == step)
        {
            let stop = state.stops.remove(index);
            drop(state);
            if stop.reached.send(event).is_ok() {
                // Drop(Pause) закрывает канал, в том числе при панике теста.
                if let Err(mpsc::RecvTimeoutError::Timeout) = stop.resume.recv_timeout(TIMEOUT) {
                    panic!("тест не освободил этап {step:?}");
                }
            }
        }
    }

    pub(super) fn writer<'a>(&self, file: &'a mut File) -> impl Write + 'a {
        Writer {
            file,
            fault: self.fault,
        }
    }

    pub(super) fn sync(&self, sync: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.record(Step::BeforeSync);
        let result = match self.fault {
            Some(Fault::BeforeSync) => Err(io::Error::other("before sync")),
            Some(Fault::AfterSync) => sync().and(Err(io::Error::other("after sync"))),
            _ => sync(),
        };
        self.record(if result.is_ok() {
            Step::Synced
        } else {
            Step::SyncFailed
        });
        result
    }

    /// Оборачивает отправку целого успешного ответа после публикации.
    pub fn reply(&self, send: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let result = if self.fault == Some(Fault::Reply) {
            Err(io::ErrorKind::BrokenPipe.into())
        } else {
            send()
        };
        self.record(if result.is_ok() {
            Step::Replied
        } else {
            Step::ReplyFailed
        });
        result
    }
}

struct Writer<'a> {
    file: &'a mut File,
    fault: Option<Fault>,
}

impl Write for Writer<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let limit = match self.fault {
            Some(Fault::WriteAfter(0)) => return Err(io::Error::other("write")),
            Some(Fault::ShortWrite(n) | Fault::WriteAfter(n)) => n.min(bytes.len()),
            _ => bytes.len(),
        };
        let written = self.file.write(&bytes[..limit])?;
        if let Some(Fault::WriteAfter(remaining)) = &mut self.fault {
            *remaining -= written;
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
