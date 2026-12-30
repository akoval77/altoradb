//! Формат и границы проверки описаны в journal.md.

pub(crate) mod checksum;
pub(crate) mod codec;
pub(crate) mod file;
#[cfg(any(test, feature = "journal-test"))]
pub mod probe;
