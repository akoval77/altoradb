//! Описание и привязки блоков DBMS_OUTPUT в v6. SQL и состояние пакета принадлежат ядру.
use super::{decode_cell, read_u32, ColumnType, Reply, MAX_BINDS, MAX_FRAME};
use altora_core::{BindDirection, OutputBind, OutputParam};

fn direction(tag: BindDirection) -> u8 {
    match tag {
        BindDirection::In => 1,
        BindDirection::Out => 2,
        BindDirection::InOut => 3,
    }
}

pub(super) fn describe(reply: &mut Vec<u8>, params: &[OutputParam]) -> Reply<()> {
    for param in params {
        reply.push(direction(param.direction));
        let width = match param.column_type {
            ColumnType::Number => 0,
            ColumnType::Varchar2(n) => n as u32,
            ColumnType::Decimal(_) | ColumnType::Date => return Err("TYPE_MISMATCH"),
        };
        reply.extend_from_slice(&width.to_le_bytes());
    }
    Ok(())
}

// Проверяем верхнюю границу ответа до исполнения: GET_LINE извлекает строку.
// В header уже учтены статус и номер запроса, дальше идут тег и число значений.
pub(super) fn decode(
    params: &[OutputParam],
    mut bytes: &[u8],
    header: usize,
) -> Reply<Vec<OutputBind>> {
    let count = read_u32(&mut bytes)?;
    if count > MAX_BINDS || count != params.len() {
        return Err("BAD_REQUEST");
    }
    let mut remaining = MAX_FRAME
        .checked_sub(header)
        .and_then(|n| n.checked_sub(1 + 4))
        .ok_or("FRAME_SIZE")?;
    let mut binds = Vec::with_capacity(count);
    for param in params {
        let (&tag, rest) = bytes.split_first().ok_or("BAD_REQUEST")?;
        if tag != direction(param.direction) {
            return Err("BAD_REQUEST");
        }
        bytes = rest;
        let input = match param.direction {
            BindDirection::In => {
                binds.push(OutputBind::In(decode_cell(&mut bytes, 32_767)?));
                continue;
            }
            BindDirection::Out => None,
            BindDirection::InOut => Some(decode_cell(&mut bytes, 32_767)?),
        };
        let capacity = read_u32(&mut bytes)?;
        let size = match param.column_type {
            ColumnType::Number => 1 + 8,
            ColumnType::Decimal(_) | ColumnType::Date => return Err("TYPE_MISMATCH"),
            ColumnType::Varchar2(width) => {
                capacity.min(width).checked_add(1 + 4).ok_or("FRAME_SIZE")?
            }
        };
        remaining = remaining.checked_sub(size).ok_or("FRAME_SIZE")?;
        binds.push(match input {
            Some(value) => OutputBind::InOut(value, capacity),
            None => OutputBind::Out(capacity),
        });
    }
    if !bytes.is_empty() {
        return Err("BAD_REQUEST");
    }
    Ok(binds)
}
