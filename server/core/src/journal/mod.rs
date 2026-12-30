//! Формат и границы проверки описаны в journal.md.

// До ALT-78 группы записывают только тесты, до ALT-46 нет восстановления.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod codec;
pub(crate) mod file;
#[cfg(any(test, feature = "journal-test"))]
pub mod probe;
