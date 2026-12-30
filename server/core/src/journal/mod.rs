//! Формат и границы проверки описаны в journal.md.

// До подключения файлового слоя и публикации кодек вызывают только тесты.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod codec;
