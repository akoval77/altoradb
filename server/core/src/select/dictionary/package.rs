//! Представления пакетов используют одно поколение каждой части.
//! Координаты считаем с единицы. В TEXT включаем исходный разделитель.
use super::Kind;
use crate::table_catalog::DictionaryPackage;
use crate::{
    execution::BATCH,
    BindDirection, Checkpoint, ColumnType, Error, Execution, PackageInfo, PackageMember,
    PackagePartInfo, PackageSpecification, PackageStatus,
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
    for (index, (info, interface)) in packages.iter().enumerate() {
        if index > 0 && index % BATCH == 0 {
            execution.check(Checkpoint::Scan)?;
        }
        if matches!(kind, Kind::Procedures | Kind::Arguments) {
            if let Some(spec) = interface {
                if kind == Kind::Procedures {
                    count += spec.members().len();
                } else {
                    for &member in spec.members() {
                        let (_, params, result) = spec.signature(member);
                        count += params.len() + usize::from(result.is_some());
                    }
                }
            }
            continue;
        }
        for (_, part) in parts(info) {
            count += match kind {
                Kind::Objects => 1,
                Kind::Source => {
                    for _ in pieces(&part.source) {
                        count += 1;
                        if count % BATCH == 0 {
                            execution.check(Checkpoint::Scan)?;
                        }
                    }
                    continue;
                }
                Kind::Errors => usize::from(part.diagnostic.is_some()),
                _ => 0,
            };
        }
    }
    Ok(count)
}

type Row<'a> = Result<(Vec<Value>, Option<&'a str>), Error>;

pub(super) fn rows(kind: Kind, packages: &[DictionaryPackage]) -> impl Iterator<Item = Row<'_>> {
    packages.iter().flat_map(
        move |(info, interface)| -> Box<dyn Iterator<Item = Row<'_>> + '_> {
            if matches!(kind, Kind::Procedures | Kind::Arguments) {
                // Порядок задаёт опубликованная спецификация. Замена тела,
                // в том числе неудачная, не меняет публичные сигнатуры.
                return Box::new(interface.iter().flat_map(move |spec| {
                    spec.members()
                        .iter()
                        .flat_map(move |&member| signature(kind, info, spec, member))
                }));
            }
            Box::new(parts(info).flat_map(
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
            ))
        },
    )
}

fn signature<'a>(
    kind: Kind,
    info: &'a PackageInfo,
    spec: &'a PackageSpecification,
    member: PackageMember,
) -> impl Iterator<Item = Row<'a>> {
    let (name, params, result) = spec.signature(member);
    let prefix = move || {
        vec![
            Text(info.schema.clone()),
            Text(info.name.clone()),
            Text(name.into()),
        ]
    };
    let procedure = (kind == Kind::Procedures).then(|| Ok((prefix(), None)));
    let (result, args) = if kind == Kind::Arguments {
        (result, params)
    } else {
        (None, &[][..])
    };
    // Служебное имя сохраняет обязательность ARGUMENT_NAME. Результат
    // занимает позицию 0, нумерация формальных параметров остаётся с 1.
    let result: Option<(&'a str, usize, BindDirection, ColumnType)> =
        result.map(|ty| ("RETURN", 0, BindDirection::Out, ty));
    let args = args
        .iter()
        .enumerate()
        .map(|(i, arg)| (arg.name.as_str(), i + 1, arg.direction, arg.column_type));
    procedure
        .into_iter()
        .chain(
            result
                .into_iter()
                .chain(args)
                .map(move |(arg, position, direction, ty)| {
                    let mode = match direction {
                        BindDirection::In => "IN",
                        BindDirection::Out => "OUT",
                        BindDirection::InOut => "IN OUT",
                    };
                    let (ty, length) = match ty {
                        ColumnType::Number => ("NUMBER", Value::Null),
                        ColumnType::Varchar2(n) => ("VARCHAR2", Number(n as i64)),
                        ColumnType::Decimal(_) | ColumnType::Date => {
                            return Err(crate::result::INVALID_PLAN)
                        }
                    };
                    let mut row = prefix();
                    row.extend([
                        Text(arg.into()),
                        Number(position as i64),
                        Text(mode.into()),
                        Text(ty.into()),
                        length,
                    ]);
                    Ok((row, None))
                }),
        )
}
