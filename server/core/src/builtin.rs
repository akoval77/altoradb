//! Физические операции над встроенными источниками. COUNT(*) имеет
//! прямой доступ к числу строк, UNION ALL дописывает ветви в общий буфер.
use crate::{
    catalog::Relation, evaluate, execution::BATCH, explain::Node, Branch, Checkpoint, Error,
    Execution, Operation, Order, PlanNode, Projection, Statement, TypedCursor, Value,
};

// Индексы в обоих срезах совпадают с позициями параметров плана.
// Только CAST читает исходную строку. Числовые выражения читают numbers.
pub(crate) struct Inputs<'a> {
    pub numbers: &'a [i64],
    pub typed: &'a [Value],
}

impl<'a> From<&'a [i64]> for Inputs<'a> {
    fn from(numbers: &'a [i64]) -> Self {
        Self {
            numbers,
            typed: &[],
        }
    }
}

enum PhysicalBranch<'a> {
    Project {
        scan: Node<&'a Relation>,
        project: Node<&'a [Projection]>,
    },
    MetadataCount(Node<&'a Relation>),
}

pub(crate) struct BuiltinPlan<'a> {
    result: &'a crate::result::ResultColumns,
    params: usize,
    branches: Vec<PhysicalBranch<'a>>,
    union: Option<Node<usize>>,
    sort: Option<Node<&'a Order>>,
}

impl Statement {
    pub(crate) fn physical(&self) -> BuiltinPlan<'_> {
        let mut estimate = 0;
        let branches = self
            .branches
            .iter()
            .map(|(source, branch)| match branch {
                Branch::Project(items) => {
                    estimate += source.row_count;
                    PhysicalBranch::Project {
                        scan: Node::new(source, source.row_count),
                        project: Node::new(items, source.row_count),
                    }
                }
                Branch::CountStar => {
                    estimate += 1;
                    PhysicalBranch::MetadataCount(Node::new(source, 1))
                }
            })
            .collect::<Vec<_>>();
        BuiltinPlan {
            result: &self.result,
            params: self.params.len(),
            union: (branches.len() > 1).then(|| Node::new(branches.len(), estimate)),
            branches,
            sort: self.order.as_ref().map(|order| Node::new(order, estimate)),
        }
    }
}

impl BuiltinPlan<'_> {
    pub(crate) fn execute(
        &mut self,
        inputs: Inputs<'_>,
        mut remaining: usize,
        execution: &Execution<'_>,
    ) -> Result<TypedCursor, Error> {
        let desc = self.result.describe(&[])?;
        for branch in &self.branches {
            desc.check_width(match branch {
                PhysicalBranch::Project { project, .. } => project.op.len(),
                PhysicalBranch::MetadataCount(_) => 1,
            })?;
        }
        let values = inputs.numbers;
        if values.len() != self.params {
            return Err(Error("BIND_COUNT"));
        }
        let mut stack = Vec::new();
        let mut rows = Vec::with_capacity(self.branches.len());
        let mut union = self.union.as_mut().map(Node::start);
        for branch in &mut self.branches {
            let before = rows.len();
            if before > 0 && before % BATCH == 0 {
                execution.check(Checkpoint::Scan)?;
            }
            match branch {
                PhysicalBranch::Project { scan, project } => {
                    let count = scan.op.row_count;
                    let items = project.op;
                    let source = scan.start();
                    let output = project.start();
                    for index in 0..count {
                        source.reads += 1;
                        source.rows += 1;
                        output.reads += 1;
                        let mut row = Vec::with_capacity(items.len());
                        for item in items {
                            row.push(match item {
                                Projection::Number(expr) => {
                                    Value::Number(evaluate(expr, values, &mut stack)?)
                                }
                                Projection::TextParam(slot, _) => match inputs.typed.get(*slot) {
                                    Some(Value::Null) => Value::Null,
                                    Some(Value::Text(s)) if s.is_empty() => Value::Null,
                                    Some(Value::Text(s)) => {
                                        // UNION ALL может многократно копировать один вход.
                                        remaining = remaining
                                            .checked_sub(s.len())
                                            .ok_or(Error("RESULT_LIMIT"))?;
                                        Value::Text(s.clone())
                                    }
                                    _ => return Err(crate::TYPE_MISMATCH),
                                },
                                Projection::Text(text) if text.is_empty() => Value::Null,
                                Projection::Text(text) => Value::Text(text.clone()),
                                Projection::Column(column) => {
                                    Value::Text(column.values[index].into())
                                }
                            });
                        }
                        rows.push(row);
                        output.rows += 1;
                    }
                }
                PhysicalBranch::MetadataCount(count) => {
                    let n = count.op.row_count;
                    let stats = count.start();
                    rows.push(vec![Value::Number(n as i64)]);
                    stats.rows += 1;
                }
            }
            if let Some(stats) = &mut union {
                stats.reads += rows.len() - before;
                stats.rows += rows.len() - before;
            }
        }
        desc.check_rows(&rows)?;
        if let Some(sort) = &mut self.sort {
            sort.sort(&mut rows, execution)?;
        }
        Ok(TypedCursor {
            rows: rows.into_iter(),
        })
    }

    pub(crate) fn report(self) -> Vec<PlanNode> {
        let mut result = Vec::new();
        for branch in self.branches {
            match branch {
                PhysicalBranch::Project { scan, project } => {
                    let name = scan.op.name;
                    result.push(scan.into_report(Operation::BuiltinScan(name)));
                    result.push(project.into_report(Operation::Project));
                }
                PhysicalBranch::MetadataCount(count) => {
                    let name = count.op.name;
                    result.push(count.into_report(Operation::MetadataCount(name)));
                }
            }
        }
        if let Some(union) = self.union {
            let inputs = union.op;
            result.push(union.into_report(Operation::UnionAll(inputs)));
        }
        if let Some(sort) = self.sort {
            result.push(sort.into_report(Operation::Sort));
        }
        result
    }
}
