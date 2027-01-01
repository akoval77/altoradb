//! Контекст одного исполнения. Его ссылки не переживают вызов Session.
use crate::Error;

pub(crate) const BATCH: usize = 256;

/// При работе со строками Pin, Change и Apply находятся под блокировкой
/// каталога. Словарь проверяет Pin после освобождения блокировки и, как
/// на остальных границах вне каталога, проверяет также разрыв соединения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checkpoint {
    Begin,
    Pin,
    Scan,
    Sort,
    Merge,
    Change,
    Apply,
    Wait,
    Output,
    Publish,
}

pub struct Execution<'a> {
    cancelled: &'a dyn Fn(Checkpoint) -> bool,
    disconnected: &'a dyn Fn() -> bool,
}

impl Default for Execution<'_> {
    fn default() -> Self {
        Self::new(&|_| false, &|| false)
    }
}

impl<'a> Execution<'a> {
    /// Внутри каталога cancelled должна только читать флаг, без ожиданий,
    /// обращения к базе или ввода-вывода. disconnected вызывается вне каталога.
    pub fn new(
        cancelled: &'a dyn Fn(Checkpoint) -> bool,
        disconnected: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            cancelled,
            disconnected,
        }
    }

    pub(crate) fn check_flag(&self, point: Checkpoint) -> Result<(), Error> {
        if (self.cancelled)(point) {
            return Err(Error("CANCELLED"));
        }
        Ok(())
    }

    pub(crate) fn check(&self, point: Checkpoint) -> Result<(), Error> {
        self.check_flag(point)?;
        if (self.disconnected)() {
            return Err(Error("CANCELLED"));
        }
        Ok(())
    }
}
