//! Публикация одного поколения рядом с журналом. Блокировка заголовка
//! принадлежит Storage на всём пути записи и восстановления.
#[cfg(any(test, feature = "journal-test"))]
use crate::journal_test::{Fault, Step};
use crate::{
    journal::file::{Journal, RECOVERY},
    storage::Storage,
    table_catalog::{snapshot::Snapshot, TableCatalog},
    Error, Value,
};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, ErrorKind, Write},
    path::Path,
};

pub(crate) mod codec;

const NAME: &str = "altora.ckp";
pub(crate) const INVALID: Error = Error("INVALID_CHECKPOINT");
const IO: Error = Error("STORAGE_IO");
const UNSUPPORTED: Error = Error("CHECKPOINT_UNSUPPORTED");

pub(crate) struct Loaded {
    pub snapshot: Snapshot<Vec<Value>>,
    pub wal_crc: u32,
}

pub(crate) fn load(dir: &Path, id: [u8; 16]) -> Result<Option<Loaded>, Error> {
    let path = dir.join(NAME);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(IO),
        Ok(info) if !info.is_file() => return Err(INVALID),
        Ok(_) => {}
    }
    let file = File::open(path).map_err(|_| IO)?;
    let info = file.metadata().map_err(|_| IO)?;
    if !info.is_file() {
        return Err(INVALID);
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&info) != 1 {
        return Err(INVALID);
    }
    codec::decode(BufReader::new(file), info.len(), id).map(Some)
}

pub(crate) fn publish(storage: &Storage, tables: &TableCatalog) -> Result<(), Error> {
    let mut writer = storage.writer.lock().map_err(|_| RECOVERY)?;
    writer.require_writable()?;
    let Journal::Disk(wal) = &writer.journal else {
        return Err(UNSUPPORTED);
    };
    // Без синхронизации каталога нельзя подтвердить долговечность замены.
    if !cfg!(unix) {
        return Err(UNSUPPORTED);
    }
    let dir = storage.dir.as_deref().ok_or(UNSUPPORTED)?;
    let snapshot = tables.snapshot(wal.version)?;
    let Ok(crc) = wal.checkpoint_crc(snapshot.position) else {
        writer.require_recovery(tables);
        return Err(RECOVERY);
    };
    #[cfg(any(test, feature = "journal-test"))]
    let attempt = wal.probe.attempt(0, snapshot.position.seq);
    let random = getrandom::u64().map_err(|_| Error("RANDOM_UNAVAILABLE"))?;
    let pending = dir.join(format!("{NAME}.{random:016x}.tmp"));
    let mut file = File::create_new(&pending).map_err(|_| IO)?;
    let result = (|| {
        let n = {
            #[cfg(any(test, feature = "journal-test"))]
            let out = attempt.writer(&mut file);
            #[cfg(not(any(test, feature = "journal-test")))]
            let out = &mut file;
            let mut out = BufWriter::new(out);
            let n = codec::encode(&mut out, &snapshot, storage.id, crc)?;
            out.flush().map_err(|_| IO)?;
            n
        };
        if file.metadata().map_err(|_| IO)?.len() != n {
            return Err(IO);
        }
        let sync = || file.sync_all();
        #[cfg(any(test, feature = "journal-test"))]
        let sync = || attempt.sync(sync);
        sync().map_err(|_| IO)?;
        drop(file);
        #[cfg(any(test, feature = "journal-test"))]
        {
            attempt.record(Step::BeforeRename);
            if attempt.fault() == Some(Fault::Rename) {
                return Err(IO);
            }
        }
        Ok(())
    })();
    if let Err(error) = result.and_then(|_| fs::rename(&pending, dir.join(NAME)).map_err(|_| IO)) {
        let _ = fs::remove_file(pending);
        return Err(error);
    }
    // Имя уже указывает на целый новый файл. Откат после rename небезопасен.
    #[cfg(any(test, feature = "journal-test"))]
    {
        attempt.record(Step::Renamed);
        if attempt.fault() == Some(Fault::DirectorySync) {
            return Err(IO);
        }
    }
    #[cfg(unix)]
    crate::storage::sync_dir(dir)?;
    #[cfg(any(test, feature = "journal-test"))]
    attempt.record(Step::DirectorySynced);
    Ok(())
}
