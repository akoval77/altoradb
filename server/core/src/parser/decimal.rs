//! Литерал не проходит через i64 или float. Сначала проверяем всю форму,
//! затем собираем только те разряды, которые останутся после округления.
use super::{Parser, Token, SYNTAX};
use crate::{
    exact::{Coeff, DecimalType},
    Error, OVERFLOW,
};
use Token::{Number, Symbol, Word};

struct Literal<'a> {
    negative: bool,
    whole: &'a str,
    fraction: &'a str,
}

impl Literal<'_> {
    fn coefficient(self, ty: DecimalType) -> Result<Coeff, Error> {
        let whole = self.whole.trim_start_matches('0');
        if whole.len() > ty.whole_digits() {
            return Err(OVERFLOW);
        }
        let mut fraction = self.fraction.bytes();
        let digits = whole
            .bytes()
            .chain((0..ty.scale()).map(|_| fraction.next().unwrap_or(b'0')));
        let mut value = digits.fold(0i128, |v, digit| v * 10 + i128::from(digit - b'0'));
        if fraction.next().is_some_and(|d| d >= b'5') {
            value += 1;
        }
        // Даже перенос в 10^38 помещается в i128.
        ty.coefficient(if self.negative { -value } else { value })
    }
}

impl<'a> Parser<'a> {
    fn digits(&mut self) -> Result<&'a str, Error> {
        let Number(s) = self.current else {
            return Err(SYNTAX);
        };
        self.advance()?;
        Ok(s)
    }

    fn adjacent(&mut self) -> Result<(), Error> {
        let next = self.rest.len();
        self.advance()?;
        if next != self.start.len() {
            return Err(SYNTAX);
        }
        Ok(())
    }

    fn decimal_literal(&mut self) -> Result<Literal<'a>, Error> {
        let negative = self.at(Symbol(b'-'));
        if negative || self.at(Symbol(b'+')) {
            self.adjacent()?;
        }
        let after_whole = self.rest.len();
        let whole = self.digits()?;
        let fraction = if self.at(Symbol(b'.')) {
            // scan оставляет хвост сразу за цифрами в исходной строке.
            if self.start.len() != after_whole {
                return Err(SYNTAX);
            }
            self.adjacent()?;
            self.digits()?
        } else {
            ""
        };
        Ok(Literal {
            negative,
            whole,
            fraction,
        })
    }

    fn dimension(&mut self) -> Result<i16, Error> {
        let negative = self.consume(Symbol(b'-'))?;
        if !negative {
            self.consume(Symbol(b'+'))?;
        }
        let n = self
            .digits()?
            .bytes()
            .fold(0i16, |v, d| (10 * v + i16::from(d - b'0')).min(39));
        Ok(if negative { -n } else { n })
    }

    // После NUMBER. Сначала проверяем синтаксис всей конструкции,
    // включая внешнюю скобку CAST, затем границы p и s.
    pub(super) fn dimensions(&mut self) -> Result<(i16, i16), Error> {
        self.expect(Symbol(b'('))?;
        let precision = self.dimension()?;
        self.expect(Symbol(b','))?;
        let scale = self.dimension()?;
        self.expect(Symbol(b')'))?;
        Ok((precision, scale))
    }

    // После CAST(, включая закрывающую скобку.
    pub(super) fn decimal(&mut self) -> Result<crate::result::dual::Item, Error> {
        let literal = if self.consume(Word("NULL"))? {
            None
        } else {
            Some(self.decimal_literal()?)
        };
        self.expect(Word("AS"))?;
        self.expect(Word("NUMBER"))?;
        let (p, s) = self.dimensions()?;
        self.expect(Symbol(b')'))?;
        let ty = DecimalType::new(p, s)?;
        let value = literal.map(|n| n.coefficient(ty)).transpose()?;
        Ok(crate::result::dual::Item::decimal(ty, value))
    }
}
