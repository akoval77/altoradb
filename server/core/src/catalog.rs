//! Данные встроенных источников. У DUAL есть одна строка без доступных полей.
//! USER определяется при подготовке для конкретной сессии и не входит в SELECT *.
pub(super) const LOCAL_USER: &str = "ALTORA";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Column {
    pub name: &'static str,
    pub values: &'static [&'static str],
}

pub(super) const BANNER: Column = Column {
    name: "BANNER",
    values: &["AltoraDB Database 0.15.0"],
};

pub(super) struct Relation {
    pub name: &'static str,
    pub columns: &'static [Column],
    pub row_count: usize,
}

pub(super) const DUAL: Relation = Relation {
    name: "SYS.DUAL",
    columns: &[],
    row_count: 1,
};

pub(super) const VERSION: Relation = Relation {
    name: "SYS.V$VERSION",
    columns: &[BANNER],
    row_count: BANNER.values.len(),
};
