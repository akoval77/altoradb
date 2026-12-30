//! Разбираем команду целиком до изменения транзакции.
use super::{parser, Token};
use crate::Error;
use Token::{End, Symbol, Word};

pub(crate) enum Command {
    Commit,
    Rollback,
    Savepoint(String),
    RollbackTo(String),
}

pub(crate) use super::ddl::identifier as name;

pub(crate) fn parse(sql: &str) -> Result<Command, Error> {
    let mut p = parser(sql)?;
    let cmd = if p.consume(Word("COMMIT"))? {
        Command::Commit
    } else if p.consume(Word("SAVEPOINT"))? {
        Command::Savepoint(p.ddl_name()?)
    } else {
        p.expect(Word("ROLLBACK"))?;
        if p.consume(Word("TO"))? {
            let first = p.ddl_name()?;
            // TO SAVEPOINT без второго слова ссылается на точку SAVEPOINT.
            let name = if first == "SAVEPOINT" && matches!(p.current, Word(_)) {
                p.ddl_name()?
            } else {
                first
            };
            Command::RollbackTo(name)
        } else {
            Command::Rollback
        }
    };
    p.consume(Symbol(b';'))?;
    p.expect(End)?;
    Ok(cmd)
}
