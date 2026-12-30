use crate::Error;
use std::collections::VecDeque;

pub(crate) const LINE_LIMIT: usize = 32_767;
const DEFAULT_BUFFER: usize = 20_000;
pub(crate) const SESSION_BYTES: usize = 2 << 20;
pub(crate) const SESSION_LINES: usize = 65_536;

/// Состояние пакета SYS.DBMS_OUTPUT одной сессии. По умолчанию вывод отключён.
#[derive(Clone, Default)]
pub struct DbmsOutput {
    limit: Option<usize>,
    partial: String,
    lines: VecDeque<String>,
    // После начала чтения следующая запись заменит всю очередь готовых строк.
    // До этого момента счётчик включает и уже выданные строки.
    queued_bytes: usize,
    reading: bool,
}

impl DbmsOutput {
    /// ENABLE без параметра. Повторный вызов меняет только лимит.
    pub fn enable(&mut self) {
        self.limit = Some(DEFAULT_BUFFER);
    }

    /// ENABLE с числом байт или NULL. Защитные пределы сессии действуют всегда.
    pub fn enable_with_size(&mut self, size: Option<i64>) {
        self.limit = Some(match size {
            Some(n) => n.clamp(2_000, 1_000_000) as usize,
            None => SESSION_BYTES,
        });
    }

    /// Отключает вывод и освобождает очередь вместе с незавершённой строкой.
    pub fn disable(&mut self) {
        *self = Self::default();
    }

    pub fn put(&mut self, item: &str) -> Result<(), Error> {
        self.write(item, false)
    }

    pub fn put_line(&mut self, item: &str) -> Result<(), Error> {
        self.write(item, true)
    }

    pub fn new_line(&mut self) -> Result<(), Error> {
        self.write("", true)
    }

    fn write(&mut self, item: &str, terminate: bool) -> Result<(), Error> {
        let Some(limit) = self.limit else {
            return Ok(());
        };
        if item.len() > LINE_LIMIT - self.partial.len() {
            return Err(Error("ORU-10028"));
        }
        let used = if self.reading { 0 } else { self.queued_bytes };
        let bytes = used + self.partial.len() + item.len() + usize::from(terminate);
        if bytes > limit || (terminate && !self.reading && self.lines.len() >= SESSION_LINES) {
            return Err(Error("ORU-10027"));
        }

        // Сбрасываем остаток только после проверки обоих лимитов.
        if self.reading {
            self.lines.clear();
            self.queued_bytes = 0;
            self.reading = false;
        }
        self.partial.push_str(item);
        if terminate {
            self.lines.push_back(std::mem::take(&mut self.partial));
            self.queued_bytes = bytes;
        }
        Ok(())
    }

    /// Просмотр без перехода в режим чтения и извлечения первой строки.
    pub(crate) fn next_line_bytes(&self) -> usize {
        self.lines.front().map_or(0, String::len)
    }

    /// Возвращает текст и статус 0 для любой готовой строки, включая пустую.
    /// При отсутствии готовых строк возвращает (None, 1).
    pub fn get_line(&mut self) -> (Option<String>, u8) {
        self.reading = true;
        let line = self.lines.pop_front();
        let status = u8::from(line.is_none());
        (line, status)
    }

    /// Число выданных строк равно длине вектора. Размер ограничен самой очередью.
    pub fn get_lines(&mut self, count: usize) -> Vec<String> {
        self.reading = true;
        self.lines.drain(..count.min(self.lines.len())).collect()
    }
}
