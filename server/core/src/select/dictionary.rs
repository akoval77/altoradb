//! Словарь хранит в плане только форму запроса. Видимость определяется
//! заново для EXECUTE, EXPLAIN и ANALYZE до оценок и пользовательских условий.
use super::{Filter, TablePlan};
use crate::table_catalog::DictionarySnapshot;
use crate::{
    execution::BATCH, explain::Node, Checkpoint, ColumnType, Error, Execution, Operation, Order,
    PlanNode, Session, Table, TableColumn, TypedCursor, Value,
};

mod package;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Source,
    Errors,
    Procedures,
    Arguments,
    Objects,
    Tables,
    Columns,
}

#[derive(Clone, Copy)]
pub(crate) struct View {
    name: &'static str,
    owned_only: bool,
    kind: Kind,
    typed: bool,
    packages: bool,
}

impl View {
    pub(crate) fn lookup(name: &str, packages: bool) -> Option<Self> {
        let (name, owned_only, kind) = match name {
            "USER_OBJECTS" => ("SYS.USER_OBJECTS", true, Kind::Objects),
            "USER_TABLES" => ("SYS.USER_TABLES", true, Kind::Tables),
            "USER_TAB_COLUMNS" => ("SYS.USER_TAB_COLUMNS", true, Kind::Columns),
            "ALL_OBJECTS" => ("SYS.ALL_OBJECTS", false, Kind::Objects),
            "ALL_TABLES" => ("SYS.ALL_TABLES", false, Kind::Tables),
            "ALL_TAB_COLUMNS" => ("SYS.ALL_TAB_COLUMNS", false, Kind::Columns),
            "USER_SOURCE" if packages => ("SYS.USER_SOURCE", true, Kind::Source),
            "ALL_SOURCE" if packages => ("SYS.ALL_SOURCE", false, Kind::Source),
            "USER_ERRORS" if packages => ("SYS.USER_ERRORS", true, Kind::Errors),
            "ALL_ERRORS" if packages => ("SYS.ALL_ERRORS", false, Kind::Errors),
            "USER_PROCEDURES" if packages => ("SYS.USER_PROCEDURES", true, Kind::Procedures),
            "ALL_PROCEDURES" if packages => ("SYS.ALL_PROCEDURES", false, Kind::Procedures),
            "USER_ARGUMENTS" if packages => ("SYS.USER_ARGUMENTS", true, Kind::Arguments),
            "ALL_ARGUMENTS" if packages => ("SYS.ALL_ARGUMENTS", false, Kind::Arguments),
            _ => return None,
        };
        Some(Self {
            name,
            owned_only,
            kind,
            typed: false,
            packages: false,
        })
    }

    pub(crate) fn for_profile(self, typed: bool, packages: bool) -> Self {
        Self {
            typed,
            packages: packages && !matches!(self.kind, Kind::Tables | Kind::Columns),
            ..self
        }
    }

    pub(crate) fn columns(self) -> Vec<TableColumn> {
        use ColumnType::{Number, Varchar2};
        let schema = if self.owned_only {
            "SCHEMA_NAME"
        } else {
            "OWNER"
        };
        let mut fields = vec![(schema, Varchar2(30))];
        match self.kind {
            Kind::Source | Kind::Errors => {
                fields.extend([
                    ("NAME", Varchar2(30)),
                    ("TYPE", Varchar2(12)),
                    ("LINE", Number),
                ]);
                if self.kind == Kind::Source {
                    fields.extend([("PIECE", Number), ("TEXT", Varchar2(package::WIDTH))]);
                } else {
                    fields.extend([("POSITION", Number), ("TEXT", Varchar2(64))]);
                }
            }
            Kind::Procedures => fields.extend([
                ("OBJECT_NAME", Varchar2(30)),
                ("PROCEDURE_NAME", Varchar2(30)),
            ]),
            Kind::Arguments => fields.extend([
                ("PACKAGE_NAME", Varchar2(30)),
                ("OBJECT_NAME", Varchar2(30)),
                ("ARGUMENT_NAME", Varchar2(30)),
                ("POSITION", Number),
                ("IN_OUT", Varchar2(6)),
                ("DATA_TYPE", Varchar2(8)),
                ("DATA_LENGTH", Number),
            ]),
            Kind::Objects if self.packages => fields.extend([
                ("OBJECT_NAME", Varchar2(30)),
                ("OBJECT_TYPE", Varchar2(12)),
                ("STATUS", Varchar2(7)),
            ]),
            Kind::Objects => {
                fields.extend([("OBJECT_NAME", Varchar2(30)), ("OBJECT_TYPE", Varchar2(5))])
            }
            Kind::Tables => fields.push(("TABLE_NAME", Varchar2(30))),
            Kind::Columns => fields.extend([
                ("TABLE_NAME", Varchar2(30)),
                ("COLUMN_NAME", Varchar2(30)),
                ("COLUMN_ID", Number),
                ("DATA_TYPE", Varchar2(8)),
                ("DATA_LENGTH", Number),
                ("NULLABLE", Varchar2(1)),
                ("PRIMARY_KEY", Varchar2(1)),
            ]),
        }
        if self.typed && matches!(self.kind, Kind::Columns) {
            fields.extend([("DATA_PRECISION", Number), ("DATA_SCALE", Number)]);
        }
        fields
            .into_iter()
            .map(|(name, column_type)| TableColumn {
                name: name.into(),
                column_type,
                nullable: matches!(name, "DATA_LENGTH" | "DATA_PRECISION" | "DATA_SCALE"),
                primary_key: false,
            })
            .collect()
    }

    fn count(self, table: &Table) -> usize {
        match self.kind {
            Kind::Columns => table.columns.len(),
            Kind::Source | Kind::Errors | Kind::Procedures | Kind::Arguments => 0,
            Kind::Objects | Kind::Tables => 1,
        }
    }

    fn row(self, table: &Table, index: usize) -> Result<Vec<Value>, Error> {
        use Value::{Null, Number, Text};
        let mut row = vec![Text(table.schema.clone()), Text(table.name.clone())];
        match self.kind {
            Kind::Source | Kind::Errors | Kind::Procedures | Kind::Arguments => {
                return Err(crate::result::INVALID_PLAN)
            }
            Kind::Tables => {}
            Kind::Objects => {
                row.push(Text("TABLE".into()));
                if self.packages {
                    row.push(Text("VALID".into()));
                }
            }
            Kind::Columns => {
                let column = &table.columns[index];
                let (ty, length, precision, scale) = match column.column_type {
                    ColumnType::Number => ("NUMBER", Null, Null, Null),
                    ColumnType::Varchar2(width) => ("VARCHAR2", Number(width as i64), Null, Null),
                    ColumnType::Decimal(d) if self.typed => (
                        "NUMBER",
                        Null,
                        Number(d.precision().into()),
                        Number(d.scale().into()),
                    ),
                    ColumnType::Date if self.typed => ("DATE", Null, Null, Null),
                    ColumnType::Date | ColumnType::Decimal(_) => {
                        return Err(Error("UNSUPPORTED_COLUMN_TYPE"))
                    }
                };
                let flag = |yes| Text(if yes { "Y" } else { "N" }.into());
                row.extend([
                    Text(column.name.clone()),
                    Number(index as i64 + 1),
                    Text(ty.into()),
                    length,
                    flag(column.nullable),
                    flag(column.primary_key),
                ]);
                if self.typed {
                    row.extend([precision, scale]);
                }
            }
        }
        Ok(row)
    }
}

pub(crate) struct DictionaryPlan<'a> {
    snapshot: DictionarySnapshot,
    scan: Node<&'a TablePlan<View>>,
    filter: Option<Node<&'a Filter>>,
    sort: Option<Node<&'a Order>>,
    project: Node<&'a [usize]>,
}

impl TablePlan<View> {
    pub(crate) fn dictionary(
        &self,
        session: &Session,
        execution: &Execution<'_>,
    ) -> Result<DictionaryPlan<'_>, Error> {
        let super::Projection::Columns(projection) = &self.projection else {
            return Err(crate::result::INVALID_PLAN);
        };
        let snapshot = session.tables().dictionary_snapshot(
            session.principal_id(),
            self.table.owned_only,
            self.table.packages,
            execution,
        )?;
        let count = snapshot
            .tables
            .iter()
            .map(|t| self.table.count(t))
            .sum::<usize>()
            + package::count(self.table.kind, &snapshot.packages, execution)?;
        let estimate = if self.filter.is_some() {
            count.div_ceil(2)
        } else {
            count
        };
        Ok(DictionaryPlan {
            snapshot,
            scan: Node::new(self, count),
            filter: self
                .filter
                .as_ref()
                .map(|filter| Node::new(filter, estimate)),
            sort: self.order.as_ref().map(|order| Node::new(order, estimate)),
            project: Node::new(projection, estimate),
        })
    }
}

impl DictionaryPlan<'_> {
    pub(crate) fn report(self) -> Vec<PlanNode> {
        let name = self.scan.op.table.name;
        let mut nodes = vec![self.scan.into_report(Operation::BuiltinScan(name))];
        if let Some(filter) = self.filter {
            nodes.push(filter.into_report(Operation::Filter));
        }
        if let Some(sort) = self.sort {
            nodes.push(sort.into_report(Operation::Sort));
        }
        nodes.push(self.project.into_report(Operation::Project));
        nodes
    }

    pub(crate) fn execute(
        &mut self,
        values: &[i64],
        budget: usize,
        execution: &Execution<'_>,
    ) -> Result<(TypedCursor, usize), Error> {
        let view = self.scan.op.table;
        let rhs = self.scan.op.bind(values.into())?;
        let mut predicate = self
            .filter
            .as_mut()
            .zip(rhs)
            .map(|(node, rhs)| (node.op, rhs, node.start()));
        let scan = self.scan.start();
        let projection = self.project.op;
        let mut remaining = budget;
        let mut rows = Vec::new();
        let tables = self
            .snapshot
            .tables
            .iter()
            .flat_map(|table| (0..view.count(table)).map(move |i| view.row(table, i)));
        let packages = package::rows(view.kind, &self.snapshot.packages);
        for item in tables.map(|t| t.map(|v| (v, None))).chain(packages) {
            if scan.reads > 0 && scan.reads % BATCH == 0 {
                execution.check(Checkpoint::Scan)?;
            }
            let (mut row, piece) = item?;
            scan.reads += 1;
            scan.rows += 1;
            if let Some((filter, rhs, stats)) = &mut predicate {
                stats.reads += 1;
                if !filter.matches(&row, rhs) {
                    continue;
                }
                stats.rows += 1;
            }
            super::reserve_projection(&mut remaining, projection.iter().map(|&i| &row[i]))?;
            // Даже при ORDER BY TEXT держим ссылку на исходник до проекции.
            if piece.is_some() {
                row[package::TEXT] = Value::Null;
            }
            rows.push((row, piece));
        }
        if let Some(sort) = &mut self.sort {
            let order = sort.op;
            let counters = sort.start();
            counters.reads += rows.len();
            crate::explain::sort_by(&mut rows, execution, |a, b| {
                if view.kind == Kind::Source && order.column == package::TEXT {
                    let cmp = a.1.cmp(&b.1);
                    if order.descending {
                        cmp.reverse()
                    } else {
                        cmp
                    }
                } else {
                    order.compare(&a.0, &b.0)
                }
            })?;
            counters.rows += rows.len();
        }
        // Ключ ORDER BY может отсутствовать в выдаче. После сортировки
        // в курсоре остаются только запрошенные значения, включая повторы.
        let project = self.project.start();
        let mut output = Vec::with_capacity(rows.len());
        for (row, piece) in rows {
            if project.reads > 0 && project.reads % BATCH == 0 {
                execution.check(Checkpoint::Scan)?;
            }
            output.push(
                projection
                    .iter()
                    .map(|&i| match (i, piece) {
                        (package::TEXT, Some(text)) => Value::Text(text.into()),
                        _ => row[i].clone(),
                    })
                    .collect(),
            );
            project.reads += 1;
            project.rows += 1;
        }
        Ok((
            TypedCursor {
                rows: output.into_iter(),
            },
            budget - remaining,
        ))
    }
}
