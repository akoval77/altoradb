//! Файл принадлежит Storage, который удерживает блокировку заголовка базы.
use super::codec::{self, Group, Position, WalVersion, HEADER_LEN};
#[cfg(any(test, feature = "journal-test"))]
use super::probe::{JournalProbe, Step};
use crate::{storage::DatabaseFormat, Error};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

mod recovery;

const NAME: &str = "altora.wal";
const INVALID: Error = Error("INVALID_JOURNAL_HEADER");
const IO: Error = Error("STORAGE_IO");
const WRITE: Error = Error("JOURNAL_WRITE_FAILED");
const SYNC: Error = Error("JOURNAL_SYNC_FAILED");
pub(crate) const RECOVERY: Error = Error("RECOVERY_REQUIRED");

pub(crate) enum Journal {
    Temporary,
    Legacy,
    Disk(JournalFile),
}

pub(crate) struct JournalFile {
    file: File,
    pub(crate) version: WalVersion,
    // Контрольная сумма групп [HEADER_LEN, end.lsn), без заголовка.
    crc: crc32fast::Hasher,
    // Только синхронизированная граница. None запрещает следующую запись,
    // в том числе при раскрутке стека после начала попытки.
    end: Option<Position>,
    #[cfg(any(test, feature = "journal-test"))]
    pub(crate) probe: JournalProbe,
}

impl Journal {
    pub(crate) fn create(dir: &Path, id: [u8; 16], version: WalVersion) -> Result<Self, Error> {
        let mut file = File::options()
            .create_new(true)
            .append(true)
            .open(dir.join(NAME))
            .map_err(|_| IO)?;
        file.write_all(&codec::encode_header(version, id))
            .map_err(|_| WRITE)?;
        file.sync_all().map_err(|_| SYNC)?;
        Ok(Self::disk(file, version, Some(Position::START)))
    }

    pub(crate) fn open(dir: &Path, id: [u8; 16], format: DatabaseFormat) -> Result<Self, Error> {
        let legacy = format == DatabaseFormat::Legacy;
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
        let version = codec::check_header(&header, id, format)?;
        // До успешной проверки групп и синхронизации добавление запрещено.
        Ok(Self::disk(file, version, None))
    }

    fn disk(file: File, version: WalVersion, end: Option<Position>) -> Self {
        Self::Disk(JournalFile {
            file,
            version,
            crc: crc32fast::Hasher::new(),
            end,
            #[cfg(any(test, feature = "journal-test"))]
            probe: JournalProbe::default(),
        })
    }
}

impl JournalFile {
    pub(crate) fn position(&self) -> Option<Position> {
        self.end
    }

    pub(crate) fn checkpoint_crc(&self, position: Position) -> Result<u32, Error> {
        if self.position() != Some(position)
            || !self
                .file
                .metadata()
                .is_ok_and(|info| info.len() == position.lsn)
        {
            return Err(RECOVERY);
        }
        Ok(self.crc.clone().finalize())
    }

    /// Возвращает позицию для последующей публикации. Не меняет каталог.
    pub(crate) fn append(
        &mut self,
        group: &Group,
        #[cfg(any(test, feature = "journal-test"))] request: Option<(u64, u64)>,
    ) -> Result<Position, Error> {
        let start = self.end.take().ok_or(RECOVERY)?;
        #[cfg(any(test, feature = "journal-test"))]
        let attempt = self
            .probe
            .attempt(group.tx, start.seq.saturating_add(1))
            .for_request(request);
        let (encoded, crc) = {
            #[cfg(any(test, feature = "journal-test"))]
            let out = attempt.writer(&mut self.file);
            #[cfg(not(any(test, feature = "journal-test")))]
            let out = &mut self.file;
            let mut checked = super::checksum::Checked {
                inner: out,
                crc: self.crc.clone(),
            };
            let encoded = codec::encode_group(self.version, start, group, &mut checked);
            (encoded, checked.crc)
        };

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
        self.crc = crc;
        self.end = Some(end);
        Ok(end)
    }
}

#[cfg(test)]
mod tests;
