//! Файл принадлежит Storage, который удерживает блокировку заголовка базы.
use super::codec::{self, Group, Position, HEADER_LEN};
#[cfg(any(test, feature = "journal-test"))]
use super::probe::{JournalProbe, Step};
use crate::Error;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

const NAME: &str = "altora.wal";
const INVALID: Error = Error("INVALID_JOURNAL_HEADER");
const IO: Error = Error("STORAGE_IO");
const WRITE: Error = Error("JOURNAL_WRITE_FAILED");
const SYNC: Error = Error("JOURNAL_SYNC_FAILED");
const RECOVERY: Error = Error("RECOVERY_REQUIRED");

pub(crate) enum Journal {
    Temporary,
    Legacy,
    Disk(JournalFile),
}

pub(crate) struct JournalFile {
    file: File,
    // Только синхронизированная граница. None запрещает следующую запись,
    // в том числе при раскрутке стека после начала попытки.
    end: Option<Position>,
    #[cfg(any(test, feature = "journal-test"))]
    pub(crate) probe: JournalProbe,
}

impl Journal {
    pub(crate) fn create(dir: &Path, id: [u8; 16]) -> Result<Self, Error> {
        let mut file = File::options()
            .create_new(true)
            .append(true)
            .open(dir.join(NAME))
            .map_err(|_| IO)?;
        file.write_all(&codec::encode_header(id))
            .map_err(|_| WRITE)?;
        file.sync_all().map_err(|_| SYNC)?;
        Ok(Self::disk(file))
    }

    pub(crate) fn open(dir: &Path, id: [u8; 16], legacy: bool) -> Result<Self, Error> {
        let path = dir.join(NAME);
        let info = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound && legacy => return Ok(Self::Legacy),
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(Error("JOURNAL_NOT_FOUND")),
            Err(_) => return Err(IO),
            Ok(_) if legacy => return Err(Error("UNEXPECTED_JOURNAL")),
            Ok(info) => info,
        };
        // Две копии с одинаковым DatabaseId могут иметь независимые блокировки.
        // Не допускаем общий файл через ссылку или открытие устройства/канала.
        if !info.is_file() {
            return Err(INVALID);
        }
        let mut file = File::options()
            .read(true)
            .append(true)
            .open(path)
            .map_err(|_| IO)?;
        let info = file.metadata().map_err(|_| IO)?;
        if !info.is_file() || info.len() < HEADER_LEN as u64 {
            return Err(INVALID);
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&info) != 1 {
            return Err(INVALID);
        }
        let mut header = [0; HEADER_LEN];
        file.read_exact(&mut header).map_err(|_| IO)?;
        codec::check_header(&header, id)?;
        if info.len() != HEADER_LEN as u64 {
            return Err(RECOVERY);
        }
        Ok(Self::disk(file))
    }

    fn disk(file: File) -> Self {
        Self::Disk(JournalFile {
            file,
            end: Some(Position::START),
            #[cfg(any(test, feature = "journal-test"))]
            probe: JournalProbe::default(),
        })
    }

    pub(crate) fn require_writable(&self) -> Result<(), Error> {
        match self {
            Self::Temporary => Ok(()),
            Self::Legacy => Err(Error("DATABASE_UPGRADE_REQUIRED")),
            // До ALT-78 сессия не должна подтвердить изменение только в памяти.
            Self::Disk(journal) if journal.end.is_none() => Err(RECOVERY),
            Self::Disk(_) => Err(Error("JOURNAL_NOT_CONNECTED")),
        }
    }
}

impl JournalFile {
    /// Возвращает позицию для последующей публикации. Не меняет каталог.
    #[cfg_attr(not(test), allow(dead_code))] // Координатор подключается в ALT-78.
    pub(crate) fn append(&mut self, group: &Group) -> Result<Position, Error> {
        let start = self.end.take().ok_or(RECOVERY)?;
        #[cfg(any(test, feature = "journal-test"))]
        let attempt = self.probe.attempt(group.tx, start.seq.saturating_add(1));
        #[cfg(any(test, feature = "journal-test"))]
        let encoded = codec::encode_group(start, group, &mut attempt.writer(&mut self.file));
        #[cfg(not(any(test, feature = "journal-test")))]
        let encoded = codec::encode_group(start, group, &mut self.file);

        let end = match encoded {
            Ok(end) => end,
            Err(WRITE) => {
                #[cfg(any(test, feature = "journal-test"))]
                attempt.record(Step::WriteFailed);
                return Err(WRITE);
            }
            Err(error) => {
                // Кодек проверяет пакет целиком до первого write_all.
                self.end = Some(start);
                return Err(error);
            }
        };
        if !self.file.metadata().is_ok_and(|info| info.len() == end.lsn) {
            #[cfg(any(test, feature = "journal-test"))]
            attempt.record(Step::WriteFailed);
            return Err(WRITE);
        }

        let sync = || self.file.sync_all();
        #[cfg(any(test, feature = "journal-test"))]
        let sync = || attempt.sync(sync);
        sync().map_err(|_| SYNC)?;
        self.end = Some(end);
        Ok(end)
    }
}

#[cfg(test)]
mod tests;
