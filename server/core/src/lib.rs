#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod parser;
pub use parser::prepare;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(&'static str);

impl Error {
    pub fn code(&self) -> &'static str {
        self.0
    }
}

const OVERFLOW: Error = Error("NUMERIC_OVERFLOW");

/// Выражение в обратной польской записи. Длинные цепочки операций
/// исполняются и освобождаются без рекурсии.
type Expression = Vec<Op>;

enum Op {
    Literal(i64),
    Param(usize),
    Negate,
    Binary(Binary),
}

enum Binary {
    Add,
    Subtract,
    Multiply,
    Divide,
}

impl Binary {
    fn apply(&self, left: i64, right: i64) -> Result<i64, Error> {
        match self {
            Self::Add => left.checked_add(right),
            Self::Subtract => left.checked_sub(right),
            Self::Multiply => left.checked_mul(right),
            Self::Divide => {
                if right == 0 {
                    return Err(Error("DIVISION_BY_ZERO"));
                }
                if left.checked_rem(right).ok_or(OVERFLOW)? != 0 {
                    return Err(Error("FRACTIONAL_RESULT"));
                }
                left.checked_div(right)
            }
        }
        .ok_or(OVERFLOW)
    }
}

fn evaluate(expr: &Expression, values: &[i64], stack: &mut Vec<i64>) -> Result<i64, Error> {
    // Разбор добавляет операцию после всех её аргументов. В конце
    // выражения остаётся одно значение, и стек готов к повторному использованию.
    const INVALID_PLAN: Error = Error("INVALID_PLAN");
    for op in expr {
        let result = match op {
            Op::Literal(value) => *value,
            Op::Param(index) => values[*index],
            Op::Negate => stack
                .pop()
                .ok_or(INVALID_PLAN)?
                .checked_neg()
                .ok_or(OVERFLOW)?,
            Op::Binary(binary) => {
                let right = stack.pop().ok_or(INVALID_PLAN)?;
                let left = stack.pop().ok_or(INVALID_PLAN)?;
                binary.apply(left, right)?
            }
        };
        stack.push(result);
    }
    if stack.len() != 1 {
        return Err(INVALID_PLAN);
    }
    stack.pop().ok_or(INVALID_PLAN)
}

struct Order {
    column: usize,
    descending: bool,
}

// Для текущих выражений нужна только строка DUAL, без её полей.
const DUAL: [(); 1] = [()];

enum Branch {
    Project(Vec<Expression>),
    CountStar,
}

impl Branch {
    fn width(&self) -> usize {
        match self {
            Self::Project(expressions) => expressions.len(),
            Self::CountStar => 1,
        }
    }
}

/// План запроса. Каждая ветвь читает DUAL независимо.
pub struct Statement {
    columns: Vec<String>,
    params: Vec<String>,
    branches: Vec<Branch>,
    order: Option<Order>,
}

impl Statement {
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// Имена без двоеточия, в порядке первого появления в запросе.
    pub fn params(&self) -> &[String] {
        &self.params
    }

    /// Значения соответствуют params(). Каждый запуск возвращает новый курсор.
    pub fn execute(&self, values: &[i64]) -> Result<Cursor, Error> {
        if values.len() != self.params.len() {
            return Err(Error("BIND_COUNT"));
        }
        let mut stack = Vec::new();
        let mut rows = Vec::with_capacity(self.branches.len());
        for branch in &self.branches {
            match branch {
                Branch::Project(expressions) => {
                    for _ in DUAL {
                        let mut row = Vec::with_capacity(expressions.len());
                        for expr in expressions {
                            row.push(evaluate(expr, values, &mut stack)?);
                        }
                        rows.push(row);
                    }
                }
                Branch::CountStar => rows.push(vec![DUAL.len() as i64]),
            }
        }
        if let Some(order) = &self.order {
            rows.sort_by(|a, b| {
                let cmp = a[order.column].cmp(&b[order.column]);
                if order.descending {
                    cmp.reverse()
                } else {
                    cmp
                }
            });
        }
        Ok(Cursor {
            rows: rows.into_iter(),
        })
    }
}

/// Владеет оставшимися строками. Для досрочного закрытия достаточно drop.
pub struct Cursor {
    rows: std::vec::IntoIter<Vec<i64>>,
}

impl Cursor {
    /// Пустая порция означает конец данных. Ошибка не сдвигает курсор.
    pub fn fetch(&mut self, limit: usize) -> Result<Vec<Vec<i64>>, Error> {
        if !(1..=1024).contains(&limit) {
            return Err(Error("FETCH_LIMIT"));
        }
        Ok(self.rows.by_ref().take(limit).collect())
    }
}
