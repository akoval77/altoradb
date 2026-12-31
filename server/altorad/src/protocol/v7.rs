//! TCP v7 меняет только описание и выдачу SELECT. Входные ячейки остаются прежними.
use super::{encode_cell, names, Reply, Value, CELL_NUMBER, CELL_TEXT, MAX_BINDS};
use altora_core::{
    CursorId, Descriptor, Nullability, ResultDescription, ResultType, ResultValue, Session,
};

const CELL_DECIMAL: u8 = 3;
const CELL_DATE: u8 = 4;
const FETCH_HEADER: usize = 1 + 8 + 4; // статус, request_id, число строк

fn valid_name(name: &str, column: bool) -> bool {
    (1..=30).contains(&name.len())
        && name.as_bytes()[0].is_ascii_uppercase()
        && name.bytes().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || (column && b == b'$')
        })
}

pub(super) fn describe(reply: &mut Vec<u8>, result: ResultDescription<'_>) -> Reply<()> {
    let ResultDescription {
        columns,
        params,
        descriptors,
    } = result;
    if !(1..=32).contains(&columns.len())
        || columns.len() != descriptors.len()
        || columns.iter().any(|n| !valid_name(n, true))
        || params.len() > MAX_BINDS
        || params
            .iter()
            .enumerate()
            .any(|(i, n)| !valid_name(n, false) || params[..i].contains(n))
    {
        return Err("INVALID_PLAN");
    }
    names(reply, columns);
    names(reply, params);
    for d in descriptors {
        let tag = match d.data_type {
            ResultType::Number => CELL_NUMBER,
            ResultType::Varchar2(1..=4000) => CELL_TEXT,
            ResultType::Varchar2(_) => return Err("INVALID_PLAN"),
            ResultType::Decimal { .. } => CELL_DECIMAL,
            ResultType::Date => CELL_DATE,
        };
        let nulls = match d.nullability {
            Nullability::Unknown => 0,
            Nullability::NotNull => 1,
            Nullability::Nullable => 2,
        };
        reply.extend_from_slice(&[tag, nulls, d.precision(), d.scale()]);
        reply.extend_from_slice(&(d.size() as u32).to_le_bytes());
    }
    Ok(())
}

// Даже для NULL и коротких строк резервируем полный размер поля по описанию.
// Нельзя уменьшать порцию молча: клиент примет короткий ответ за конец выборки.
fn check_limit(columns: &[Descriptor], limit: usize, max: usize) -> Reply<()> {
    let row_size = columns
        .iter()
        .try_fold(0usize, |sum, d| {
            let overhead = if matches!(d.data_type, ResultType::Varchar2(_)) {
                5
            } else {
                1
            };
            sum.checked_add(overhead)?.checked_add(d.size())
        })
        .ok_or("INVALID_PLAN")?;
    let capacity = max
        .saturating_sub(FETCH_HEADER)
        .checked_div(row_size)
        .ok_or("INVALID_PLAN")?;
    if !(1..=capacity.min(1024)).contains(&limit) {
        return Err("FETCH_LIMIT");
    }
    Ok(())
}

pub(super) fn fetch(
    session: &mut Session,
    id: CursorId,
    limit: usize,
    reply: &mut Vec<u8>,
    max: usize,
) -> Reply<()> {
    let result = session.describe_cursor_result(id).map_err(|e| e.code())?;
    check_limit(result.descriptors, limit, max)?;
    let rows = session.fetch_result(id, limit).map_err(|e| e.code())?;
    encode_rows(reply, rows)?;
    if reply.len() > max {
        session.close_cursor(id);
        return Err("FRAME_SIZE");
    }
    Ok(())
}

fn encode_rows(reply: &mut Vec<u8>, rows: Vec<Vec<ResultValue>>) -> Reply<()> {
    reply.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for value in rows.into_iter().flatten() {
        match value {
            ResultValue::Null => encode_cell(reply, Value::Null)?,
            ResultValue::Number(n) => encode_cell(reply, Value::Number(n))?,
            ResultValue::Text(s) => encode_cell(reply, Value::Text(s))?,
            ResultValue::Decimal(n) => {
                reply.push(CELL_DECIMAL);
                reply.extend_from_slice(&n.to_le_bytes());
            }
            ResultValue::Date(date) => {
                reply.push(CELL_DATE);
                reply.extend_from_slice(&date.year().to_le_bytes());
                reply.extend_from_slice(&[
                    date.month(),
                    date.day(),
                    date.hour(),
                    date.minute(),
                    date.second(),
                ]);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MAX_FRAME;
    use altora_core::Date;

    #[test]
    fn v7_wire_names_allow_duplicate_columns_but_only_unique_parameters() {
        let columns = ["V$".into(), "V$".into()];
        let descriptors = [Descriptor::from(altora_core::ColumnType::Number); 2];
        let prepare = |params: &[String]| {
            describe(
                &mut Vec::new(),
                ResultDescription {
                    columns: &columns,
                    descriptors: &descriptors,
                    params,
                },
            )
        };
        assert_eq!(prepare(&["A".into(), "B_1".into()]), Ok(()));
        assert_eq!(prepare(&["A".into(), "A".into()]), Err("INVALID_PLAN"));
        for invalid in ["A$", "a", "1", "ё", "", &"X".repeat(31)] {
            assert_eq!(prepare(&[invalid.into()]), Err("INVALID_PLAN"));
        }
        let params: Vec<_> = (0..33).map(|i| format!("B{i:029}")).collect();
        assert_eq!(prepare(&params[..32]), Ok(()));
        assert_eq!(prepare(&params), Err("INVALID_PLAN"));
    }

    #[test]
    fn v7_synthetic_nine_rows_fit_exactly_at_332_bytes() {
        // Новые константы разрешены только для одиночной строки DUAL.
        let date = Date::new(2024, 2, 29, 23, 59, 59).unwrap();
        for (width, limit, bytes) in [(332, 9, MAX_FRAME), (333, 8, 932077)] {
            let text = |w| Descriptor::from(altora_core::ColumnType::Varchar2(w));
            let mut columns = vec![text(4000); 29];
            columns.extend([
                Descriptor {
                    data_type: ResultType::Decimal {
                        precision: 5,
                        scale: 2,
                    },
                    nullability: Nullability::NotNull,
                },
                Descriptor {
                    data_type: ResultType::Date,
                    nullability: Nullability::NotNull,
                },
                text(width),
            ]);
            let mut rows = (0..9).map(|i| {
                let mut row = vec![ResultValue::Text("a".repeat(4000)); 29];
                row.extend([
                    ResultValue::Decimal(-1231),
                    ResultValue::Date(date),
                    ResultValue::Text(i.to_string().repeat(width)),
                ]);
                row
            });
            let mut fetch = |n| {
                check_limit(&columns, n, MAX_FRAME)?;
                let mut body = vec![0, 3, 0, 0, 0, 0, 0, 0, 0];
                encode_rows(&mut body, rows.by_ref().take(n).collect()).unwrap();
                Ok::<_, &'static str>(body)
            };
            for bad in [0, limit + 1] {
                assert_eq!(fetch(bad).unwrap_err(), "FETCH_LIMIT");
            }
            let body = fetch(limit).unwrap();
            assert_eq!(body.len(), bytes);
            assert_eq!(&body[9..13], &(limit as u32).to_le_bytes());
            for (i, row) in body[13..].chunks_exact(116175 + width).enumerate() {
                assert_eq!(
                    &row[row.len() - width..],
                    i.to_string().repeat(width).as_bytes()
                );
            }
            if limit == 8 {
                assert!(fetch(1).unwrap().ends_with("8".repeat(width).as_bytes()));
            }
            assert_eq!(&fetch(1).unwrap()[9..], &[0; 4]);
        }
    }
}
