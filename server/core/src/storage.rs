//! Формат и владение каталогом описаны в storage.md.
use crate::{journal::file::Journal, table_catalog::TableCatalog, Error, OpenError};
use fs2::FileExt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const HEADER: &str = "altora.db";
const MAGIC: &[u8; 8] = b"AltoraDB";
const VERSION: u16 = 2;
const TYPED_VERSION: u16 = 3;
const SIZE: usize = 32;
const INVALID: Error = Error("INVALID_DATABASE_HEADER");
const IO: Error = Error("STORAGE_IO");

pub(super) fn random_id() -> Result<[u8; 16], Error> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|_| Error("RANDOM_UNAVAILABLE"))?;
    Ok(id)
}

fn encode(id: [u8; 16], version: u16) -> [u8; SIZE] {
    let mut bytes = [0; SIZE];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..10].copy_from_slice(&version.to_le_bytes());
    bytes[10..12].copy_from_slice(&(SIZE as u16).to_le_bytes());
    bytes[12..28].copy_from_slice(&id);
    let crc = crc32fast::hash(&bytes[..28]);
    bytes[28..].copy_from_slice(&crc.to_le_bytes());
    bytes
}

fn decode(bytes: &[u8; SIZE], typed: bool) -> Result<([u8; 16], u16), Error> {
    if &bytes[..8] != MAGIC
        || bytes[10..12] != (SIZE as u16).to_le_bytes()
        || bytes[28..] != crc32fast::hash(&bytes[..28]).to_le_bytes()
    {
        return Err(INVALID);
    }
    let version = u16::from_le_bytes(bytes[8..10].try_into().unwrap());
    if !matches!(
        (typed, version),
        (false, 1 | VERSION) | (true, TYPED_VERSION)
    ) {
        return Err(Error("UNSUPPORTED_DATABASE_FORMAT"));
    }
    Ok((bytes[12..28].try_into().unwrap(), version))
}

pub(super) enum Phase {
    Ready,
    Writing,
    RecoveryRequired,
}

pub(super) struct Writer {
    pub(super) journal: Journal,
    pub(super) phase: Phase,
}

impl Writer {
    fn new(journal: Journal) -> Mutex<Self> {
        Mutex::new(Self {
            journal,
            phase: Phase::Ready,
        })
    }

    pub(super) fn require_writable(&self) -> Result<(), Error> {
        if !matches!(self.phase, Phase::Ready) {
            return Err(crate::journal::file::RECOVERY);
        }
        if matches!(self.journal, Journal::Legacy) {
            return Err(Error("DATABASE_UPGRADE_REQUIRED"));
        }
        Ok(())
    }

    pub(super) fn metadata(lock: &Mutex<Self>) -> Result<std::sync::MutexGuard<'_, Self>, Error> {
        let writer = lock.lock().map_err(|_| crate::journal::file::RECOVERY)?;
        writer.require_writable()?;
        if matches!(&writer.journal, Journal::Disk(file) if file.version == crate::journal::codec::WalVersion::V1)
        {
            return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
        }
        Ok(writer)
    }
}

// Файл заголовка служит общей точкой блокировки для всех путей к каталогу.
// Дескриптор закрывает сама ОС, в том числе при аварийном выходе процесса.
pub(super) struct Storage {
    pub(super) id: [u8; 16],
    // Порядок полей важен. Закрываем журнал до снятия блокировки.
    pub(super) writer: Mutex<Writer>,
    pub(super) dir: Option<PathBuf>,
    _header: Option<LockedHeader>,
}

impl Storage {
    pub(super) fn temporary() -> Result<Self, Error> {
        Ok(Self {
            id: random_id()?,
            writer: Writer::new(Journal::Temporary),
            dir: None,
            _header: None,
        })
    }

    pub(super) fn create(dir: &Path) -> Result<Self, Error> {
        Self::create_version(dir, crate::journal::codec::WalVersion::V2)
    }
    pub(super) fn create_version(
        dir: &Path,
        version: crate::journal::codec::WalVersion,
    ) -> Result<Self, Error> {
        // Рабочий каталог общий для всех потоков процесса. Привязываем
        // относительное имя один раз до первой операции с файлами базы.
        let target = std::path::absolute(dir).map_err(|_| IO)?;
        let id = random_id()?;
        fs::create_dir(&target).map_err(|err| match err.kind() {
            ErrorKind::AlreadyExists => Error("DATABASE_EXISTS"),
            _ => IO,
        })?;

        let absolute = fs::canonicalize(target).map_err(|_| IO)?;
        let dir = absolute.as_path();
        // До публикации заголовка другой процесс не может его открыть.
        let pending = dir.join("altora.tmp");
        let file = File::create_new(&pending).map_err(|_| IO)?;
        let header = lock(file)?;
        let journal = Journal::create(dir, id, version)?;
        #[cfg(unix)]
        sync_dir(dir)?;
        let mut file = &header.0;
        let db_version = if version.typed() {
            TYPED_VERSION
        } else {
            VERSION
        };
        file.write_all(&encode(id, db_version)).map_err(|_| IO)?;
        file.sync_all().map_err(|_| IO)?;
        fs::rename(pending, dir.join(HEADER)).map_err(|_| IO)?;
        #[cfg(unix)]
        {
            let parent = dir.parent().ok_or(IO)?;
            sync_dir(dir)?;
            sync_dir(parent)?;
        }
        Ok(Self {
            id,
            writer: Writer::new(journal),
            dir: Some(absolute),
            _header: Some(header),
        })
    }

    pub(super) fn open(dir: &Path) -> Result<(Self, TableCatalog), OpenError> {
        Self::open_profile(dir, false)
    }

    pub(super) fn open_typed(dir: &Path) -> Result<(Self, TableCatalog), OpenError> {
        Self::open_profile(dir, true)
    }

    fn open_profile(dir: &Path, typed: bool) -> Result<(Self, TableCatalog), OpenError> {
        let target = std::path::absolute(dir).map_err(|_| IO)?;
        let absolute = fs::canonicalize(target).map_err(|err| match err.kind() {
            ErrorKind::NotFound => Error("DATABASE_NOT_FOUND"),
            _ => IO,
        })?;
        let file = File::options()
            .read(true)
            .write(true)
            .open(absolute.join(HEADER))
            .map_err(|err| match err.kind() {
                ErrorKind::NotFound => Error("DATABASE_NOT_FOUND"),
                _ => IO,
            })?;
        let header = lock(file)?;
        let mut file = &header.0;
        let metadata = file.metadata().map_err(|_| IO)?;
        if !metadata.is_file() || metadata.len() != SIZE as u64 {
            return Err(INVALID.into());
        }
        let mut bytes = [0; SIZE];
        file.read_exact(&mut bytes).map_err(|_| IO)?;
        let (id, version) = decode(&bytes, typed)?;
        let mut journal = Journal::open(&absolute, id, version == 1, typed)?;
        let snapshot = crate::checkpoint::load(&absolute, id)?;
        let tables = crate::session::initial_catalog(id);
        let tables = match &mut journal {
            Journal::Disk(file) => file.recover(tables, snapshot)?,
            Journal::Legacy if snapshot.is_some() => return Err(crate::checkpoint::INVALID.into()),
            Journal::Legacy => tables,
            Journal::Temporary => unreachable!(),
        };
        Ok((
            Self {
                id,
                writer: Writer::new(journal),
                dir: Some(absolute),
                _header: Some(header),
            },
            tables,
        ))
    }
}

#[cfg(unix)]
pub(super) fn sync_dir(path: &Path) -> Result<(), Error> {
    File::open(path).and_then(|d| d.sync_all()).map_err(|_| IO)
}

struct LockedHeader(File);

impl Drop for LockedHeader {
    fn drop(&mut self) {
        // На Unix копия дескриптора у другого процесса между fork и exec
        // продлевает flock после close. Явно снимаем его и при ошибке чтения.
        let _ = FileExt::unlock(&self.0);
    }
}

fn lock(file: File) -> Result<LockedHeader, Error> {
    file.try_lock_exclusive().map_err(|err| {
        if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            Error("DATABASE_BUSY")
        } else {
            IO
        }
    })?;
    Ok(LockedHeader(file))
}

#[cfg(test)]
pub(crate) fn with_test_disk(check: impl FnOnce(crate::Database)) {
    struct Dir(std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let dir =
        Dir(std::env::temp_dir().join(format!("altora-core-{:016x}", getrandom::u64().unwrap())));
    check(crate::Database::create(&dir.0).unwrap());
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn duplicate_descriptor_does_not_extend_database_lock() {
        let dir =
            std::env::temp_dir().join(format!("altora-lock-{:016x}", getrandom::u64().unwrap()));
        let storage = Storage::create(&dir).unwrap();
        // try_clone разделяет открытое описание файла точно так же, как fork.
        let duplicate = storage._header.as_ref().unwrap().0.try_clone().unwrap();
        assert_eq!(
            Storage::open(&dir).err().unwrap().error.code(),
            "DATABASE_BUSY"
        );
        drop(storage);
        let reopened = Storage::open(&dir).unwrap();
        drop(duplicate);
        assert_eq!(
            Storage::open(&dir).err().unwrap().error.code(),
            "DATABASE_BUSY"
        );
        drop(reopened);
        fs::remove_file(dir.join(HEADER)).unwrap();
        fs::remove_file(dir.join("altora.wal")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
