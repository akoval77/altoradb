//! Представления пакетов используют одно поколение каждой части.
//! Координаты считаем с единицы. В TEXT включаем исходный разделитель.
use super::Kind;
use crate::table_catalog::DictionaryPackage;
use crate::{
    execution::BATCH,
    Checkpoint, Error, Execution, PackageInfo, PackagePartInfo, PackageStatus,
    Value::{self, Number, Text},
};

pub(super) const WIDTH: usize = 4000;
pub(super) const TEXT: usize = 5;

fn parts(info: &PackageInfo) -> impl Iterator<Item = (&'static str, &PackagePartInfo)> {
    std::iter::once(("PACKAGE", &info.specification))
        .chain(info.body.as_ref().map(|part| ("PACKAGE BODY", part)))
}

// Сначала отделяем строку вместе с CR, LF или CRLF, затем делим её
// по границам UTF-8. Обход длинной строки не повторяет поиск конца.
fn pieces(mut source: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut number = 0;
    std::iter::from_fn(move || {
        if source.is_empty() {
            return None;
        }
        let end = source.find(['\r', '\n']).map_or(source.len(), |i| {
            i + if source[i..].starts_with("\r\n") {
                2
            } else {
                1
            }
        });
        let (line, tail) = source.split_at(end);
        source = tail;
        number += 1;
        Some((number, line))
    })
    .flat_map(|(n, mut line)| {
        let mut piece = 0;
        std::iter::from_fn(move || {
            if line.is_empty() {
                return None;
            }
            let mut end = line.len().min(WIDTH);
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            let (text, tail) = line.split_at(end);
            line = tail;
            piece += 1;
            Some((n, piece, text))
        })
    })
}

pub(super) fn count(
    kind: Kind,
    packages: &[DictionaryPackage],
    execution: &Execution<'_>,
) -> Result<usize, Error> {
    let mut count = 0;
    for (index, (info, _)) in packages.iter().enumerate() {
        if index > 0 && index % BATCH == 0 {
            execution.check(Checkpoint::Scan)?;
        }
        for (_, part) in parts(info) {
            count += match kind {
                Kind::Objects => 1,
                Kind::Source => pieces(&part.source).count(),
                Kind::Errors => usize::from(part.diagnostic.is_some()),
                _ => 0,
            };
        }
    }
    Ok(count)
}

type Row<'a> = Result<(Vec<Value>, Option<&'a str>), Error>;

pub(super) fn rows(kind: Kind, packages: &[DictionaryPackage]) -> impl Iterator<Item = Row<'_>> {
    packages.iter().flat_map(move |(info, _)| {
        parts(info).flat_map(
            move |(ty, part)| -> Box<dyn Iterator<Item = Row<'_>> + '_> {
                let prefix = move || {
                    vec![
                        Text(info.schema.clone()),
                        Text(info.name.clone()),
                        Text(ty.into()),
                    ]
                };
                match kind {
                    Kind::Objects => {
                        let mut row = prefix();
                        let status = match part.status {
                            PackageStatus::Valid => "VALID",
                            PackageStatus::Invalid => "INVALID",
                        };
                        row.push(Text(status.into()));
                        Box::new(std::iter::once(Ok((row, None))))
                    }
                    Kind::Errors => Box::new(part.diagnostic.into_iter().map(move |error| {
                        let mut row = prefix();
                        row.extend([
                            Number(error.line as i64),
                            Number(error.column as i64),
                            Text(error.error.code().into()),
                        ]);
                        Ok((row, None))
                    })),
                    Kind::Source => {
                        Box::new(pieces(&part.source).map(move |(line, piece, text)| {
                            let mut row = prefix();
                            row.extend([
                                Number(line as i64),
                                Number(piece as i64),
                                Text(text.into()),
                            ]);
                            Ok((row, Some(text)))
                        }))
                    }
                    _ => Box::new(std::iter::empty()),
                }
            },
        )
    })
}
