//! Разбираем команду целиком до изменения транзакции.
use super::{parser, Token, SYNTAX};
use crate::Error;
use Token::{End, Symbol, Word};

pub(crate) enum Command {
    Commit,
    Rollback,
    Savepoint(String),
    RollbackTo(String),
}

pub(crate) fn name(input: &str) -> Result<String, Error> {
    let name = parser(input)?.ddl_name()?;
    if input.len() != name.len() {
        return Err(SYNTAX);
    }
    Ok(name)
}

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
