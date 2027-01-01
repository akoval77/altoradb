//! Эталон на исходных позициях строк, без представлений и предикатов ядра.
//! Поля даты от года до секунды сравниваем лексикографически.
pub type Calendar = (u16, u8, u8, u8, u8, u8);

#[derive(Clone, Copy)]
pub enum Deadline {
    Any,
    Through(Option<Calendar>),
}

#[derive(Clone, Copy)]
pub enum Mode {
    Exists,
    NotExists,
}

/// Возвращает позиции внешних строк до проекции и сортировки.
pub fn positions<K: Eq>(
    outer: &[Option<K>],
    inner: &[(Option<K>, Option<Calendar>)],
    deadline: Deadline,
    mode: Mode,
) -> Vec<usize> {
    let mut result = Vec::new();
    for (i, key) in outer.iter().enumerate() {
        let found = inner.iter().any(|(other, date)| {
            if key.is_none() || key != other {
                return false;
            }
            match deadline {
                Deadline::Any => true,
                Deadline::Through(bound) => {
                    matches!((*date, bound), (Some(d), Some(limit)) if d <= limit)
                }
            }
        });
        if found == matches!(mode, Mode::Exists) {
            result.push(i);
        }
    }
    result
}
