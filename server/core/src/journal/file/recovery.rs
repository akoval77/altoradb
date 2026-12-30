//! Открытие под исключительной блокировкой заголовка базы. Один и тот же
//! дескриптор остаётся у писателя после успешной проверки.
use super::{JournalFile, IO, SYNC};
use crate::{
    journal::codec::{scan, scan_checked, Position, Scan},
    table_catalog::{Pass, Replay, TableCatalog},
    Error, OpenError,
};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};

const INVALID: Error = Error("INVALID_JOURNAL");

trait Wal: Read + Seek {
    fn length(&self) -> io::Result<u64>;
    fn truncate(&mut self, boundary: u64) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
}

impl Wal for File {
    fn length(&self) -> io::Result<u64> {
        self.metadata().map(|info| info.len())
    }
    fn truncate(&mut self, boundary: u64) -> io::Result<()> {
        self.set_len(boundary)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

impl JournalFile {
    pub(crate) fn recover(&mut self, tables: TableCatalog) -> Result<TableCatalog, OpenError> {
        let mut position = Position::START;
        let recovered =
            rebuild(&mut self.file, tables, &mut position).map_err(|error| OpenError {
                error,
                group_lsn: Some(position.lsn),
            })?;
        self.end = Some(position);
        Ok(recovered)
    }
}

fn rebuild(
    wal: &mut impl Wal,
    tables: TableCatalog,
    position: &mut Position,
) -> Result<TableCatalog, Error> {
    let limit = wal.length().map_err(|_| IO)?;
    let mut replay = Replay::new(tables);
    let mut reader = BufReader::new(&mut *wal);
    reader.seek(SeekFrom::Start(position.lsn)).map_err(|_| IO)?;
    let tail = loop {
        let first = scan_checked(&mut reader, *position, limit, |change| {
            replay.validate(change)
        })?;
        let (tx, end) = match first {
            Scan::Eof => break false,
            Scan::Tail => break true,
            Scan::Complete { tx, end, .. } => (tx, end),
        };
        // Удаляем все старые ключи до установки новых. Обмен ключами
        // внутри группы не создаёт ложного конфликта уникальности.
        for pass in [Pass::Remove, Pass::Install { tx, seq: end.seq }] {
            if matches!(pass, Pass::Remove) && end.schema_version != position.schema_version {
                continue;
            }
            reader.seek(SeekFrom::Start(position.lsn)).map_err(|_| IO)?;
            let again = scan(&mut reader, *position, end.lsn, |change| {
                replay.visit(pass, change)
            })?;
            if again != first {
                return Err(INVALID);
            }
        }
        replay.commit(end)?;
        *position = end;
    };
    drop(reader);
    if replay.position()? != *position || wal.length().map_err(|_| IO)? != limit {
        return Err(INVALID);
    }
    // Никаких изменений файла при ошибке разбора, чтения или применения.
    if tail {
        wal.truncate(position.lsn).map_err(|_| IO)?;
    }
    // Предыдущий процесс мог записать все байты, но не завершить sync.
    wal.sync().map_err(|_| SYNC)?;
    if wal.length().map_err(|_| IO)? != position.lsn {
        return Err(INVALID);
    }
    Ok(replay.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::codec::{encode_group, Change, Group};
    use crate::{ColumnType, TableColumn};
    use std::io::Cursor;

    #[derive(PartialEq, Debug, Clone, Copy)]
    enum Fault {
        Read,
        Seek,
        Short,
        Resize,
        Sync,
        Changed,
        None,
    }

    struct Fake {
        file: Cursor<Vec<u8>>,
        fault: Fault,
        visits: usize,
        writes: Vec<&'static str>,
    }
    fn failed<T>() -> io::Result<T> {
        Err(io::Error::other("injected"))
    }

    impl Read for Fake {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.fault {
                Fault::Read => failed(),
                Fault::Short => Ok(0),
                _ => self.file.read(buf),
            }
        }
    }
    impl Seek for Fake {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.visits += 1;
            if self.visits == 2 && self.fault == Fault::Seek {
                return failed();
            }
            if self.visits == 2 && self.fault == Fault::Changed {
                // Подмена целой корректной группы с другим именем и обеими
                // обновлёнными CRC должна выявляться между проходами.
                self.file = Cursor::new(group("U"));
            }
            self.file.seek(pos)
        }
    }
    impl Wal for Fake {
        fn length(&self) -> io::Result<u64> {
            Ok(self.file.get_ref().len() as u64)
        }
        fn truncate(&mut self, n: u64) -> io::Result<()> {
            self.writes.push("truncate");
            if self.fault == Fault::Resize {
                return failed();
            }
            self.file.get_mut().truncate(n as usize);
            Ok(())
        }
        fn sync(&mut self) -> io::Result<()> {
            self.writes.push("sync");
            if self.fault == Fault::Sync {
                return failed();
            }
            Ok(())
        }
    }
    fn group(table: &str) -> Vec<u8> {
        let mut bytes = vec![0; 32];
        let g = Group {
            tx: 1,
            last_tx: 1,
            changes: vec![Change::Create {
                object_id: 1,
                schema: "ALTORA".into(),
                table: table.into(),
                columns: vec![TableColumn {
                    name: "N".into(),
                    column_type: ColumnType::Number,
                    nullable: false,
                    primary_key: true,
                }],
            }],
        };
        encode_group(Position::START, &g, &mut bytes).unwrap();
        bytes
    }
    fn run(file: &mut Fake) -> Result<Position, Error> {
        let mut pos = Position::START;
        rebuild(file, crate::session::initial_catalog([1; 16]), &mut pos)?;
        Ok(pos)
    }
    #[test]
    fn no_repairs_after_io_error_or_inconsistent_second_read() {
        for fault in [Fault::Read, Fault::Short, Fault::Seek, Fault::Changed] {
            let mut file = Fake {
                file: Cursor::new(group("T")),
                fault,
                visits: 0,
                writes: vec![],
            };
            let expected = if fault == Fault::Changed { INVALID } else { IO };
            assert_eq!(run(&mut file), Err(expected));
            assert!(file.writes.is_empty());
        }
    }
    #[test]
    fn failed_finalization_never_admits_a_writer_and_next_open_rechecks_the_file() {
        for fault in [Fault::Resize, Fault::Sync] {
            for torn in [true, false] {
                if !torn && fault == Fault::Resize {
                    continue;
                }
                let valid = group("T");
                let mut bytes = valid.clone();
                if torn {
                    bytes.push(40);
                }
                let mut file = Fake {
                    file: Cursor::new(bytes.clone()),
                    fault,
                    visits: 0,
                    writes: vec![],
                };
                if fault == Fault::Resize {
                    assert_eq!(run(&mut file), Err(IO));
                    assert_eq!(file.writes, ["truncate"]);
                    assert_eq!(file.file.get_ref(), &bytes);
                } else {
                    assert_eq!(run(&mut file), Err(SYNC));
                    assert_eq!(file.file.get_ref(), &valid);
                    if torn {
                        assert_eq!(file.writes, ["truncate", "sync"]);
                    } else {
                        assert_eq!(file.writes, ["sync"]);
                    }
                }
                file.fault = Fault::None;
                file.writes.clear();
                let pos = run(&mut file).unwrap();
                assert_eq!(pos.lsn, valid.len() as u64);
                assert_eq!(file.file.get_ref(), &valid);
                assert_eq!(file.writes.last(), Some(&"sync"));
            }
        }
    }
}
