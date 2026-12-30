//! Данные встроенных источников. У DUAL есть одна строка без доступных полей.
//! USER относится ко всему локальному сеансу и не входит в SELECT *.
pub(super) const LOCAL_USER: &str = "ALTORA";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Column {
    pub name: &'static str,
    pub values: &'static [&'static str],
}

pub(super) const BANNER: Column = Column {
    name: "BANNER",
    values: &["AltoraDB Database 0.13.0"],
};

pub(super) struct Relation {
    pub columns: &'static [Column],
    pub row_count: usize,
}

pub(super) const DUAL: Relation = Relation {
    columns: &[],
    row_count: 1,
};

pub(super) const VERSION: Relation = Relation {
    columns: &[BANNER],
    row_count: BANNER.values.len(),
};
