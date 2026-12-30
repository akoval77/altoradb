//! Литерал не проходит через i64 или float. Сначала проверяем всю форму,
//! затем собираем только те разряды, которые останутся после округления.
use super::{Parser, Token, SYNTAX};
use crate::{Error, OVERFLOW};
use Token::{Number, Symbol, Word};

struct Literal<'a> {
    negative: bool,
    whole: &'a str,
    fraction: &'a str,
}

impl Literal<'_> {
    fn coefficient(self, precision: u8, scale: u8) -> Result<i128, Error> {
        let whole = self.whole.trim_start_matches('0');
        if whole.len() > usize::from(precision - scale) {
            return Err(OVERFLOW);
        }
        let mut fraction = self.fraction.bytes();
        let digits = whole
            .bytes()
            .chain((0..scale).map(|_| fraction.next().unwrap_or(b'0')));
        let mut value = digits.fold(0i128, |v, digit| v * 10 + i128::from(digit - b'0'));
        if fraction.next().is_some_and(|d| d >= b'5') {
            value += 1;
        }
        // Даже перенос в 10^38 помещается в i128.
        if value >= 10i128.pow(precision.into()) {
            return Err(OVERFLOW);
        }
        Ok(if self.negative { -value } else { value })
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

    // После CAST(, включая закрывающую скобку.
    pub(super) fn decimal(&mut self) -> Result<crate::result::dual::Item, Error> {
        let literal = if self.consume(Word("NULL"))? {
            None
        } else {
            Some(self.decimal_literal()?)
        };
        self.expect(Word("AS"))?;
        self.expect(Word("NUMBER"))?;
        self.expect(Symbol(b'('))?;
        let p = self.dimension()?;
        self.expect(Symbol(b','))?;
        let s = self.dimension()?;
        self.expect(Symbol(b')'))?;
        self.expect(Symbol(b')'))?;
        if !(1..=38).contains(&p) {
            return Err(Error("DECIMAL_PRECISION"));
        }
        if !(0..=p).contains(&s) {
            return Err(Error("DECIMAL_SCALE"));
        }
        let (precision, scale) = (p as u8, s as u8);
        let value = literal
            .map(|n| n.coefficient(precision, scale))
            .transpose()?;
        Ok(crate::result::dual::Item::Decimal {
            precision,
            scale,
            value,
        })
    }
}
