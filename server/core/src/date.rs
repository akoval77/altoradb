use crate::Error;
use std::{fmt, str::FromStr};

const MASK: &str = "YYYY-MM-DD HH24:MI:SS";
const INVALID_DATE: Error = Error("INVALID_DATE");

/// DATE с точностью до секунды по пролептическому григорианскому календарю.
/// Все шесть полей хранятся без смещения и часового пояса.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
}

impl Date {
    pub fn new(
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Result<Self, Error> {
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => return Err(INVALID_DATE),
        };
        if !(1..=9999).contains(&year)
            || !(1..=days).contains(&day)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return Err(INVALID_DATE);
        }
        Ok(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }

    /// При разборе TO_DATE ошибку маски проверяем до значения.
    pub fn parse(value: &str, mask: &str) -> Result<Self, Error> {
        if mask != MASK {
            return Err(Error("SYNTAX"));
        }
        let b = value.as_bytes();
        if b.len() != 19 || !value.is_ascii() || [b[4], b[7], b[10], b[13], b[16]] != *b"-- ::" {
            return Err(INVALID_DATE);
        }
        Self::new(
            digits(&value[..4])?,
            digits(&value[5..7])?,
            digits(&value[8..10])?,
            digits(&value[11..13])?,
            digits(&value[14..16])?,
            digits(&value[17..])?,
        )
    }

    pub fn year(self) -> u16 {
        self.year
    }

    pub fn month(self) -> u8 {
        self.month
    }

    pub fn day(self) -> u8 {
        self.day
    }

    pub fn hour(self) -> u8 {
        self.hour
    }

    pub fn minute(self) -> u8 {
        self.minute
    }

    pub fn second(self) -> u8 {
        self.second
    }
}

fn digits<T: FromStr>(field: &str) -> Result<T, Error> {
    // Сам parse допускает ведущий плюс.
    if !field.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID_DATE);
    }
    field.parse().map_err(|_| INVALID_DATE)
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_preserves_calendar_and_clock_fields() {
        for (value, expected) in [
            ("0001-01-01 00:00:00", (1, 1, 1, 0, 0, 0)),
            ("1582-10-10 12:34:56", (1582, 10, 10, 12, 34, 56)),
            ("2000-02-28 23:59:59", (2000, 2, 28, 23, 59, 59)),
            ("2000-02-29 00:00:00", (2000, 2, 29, 0, 0, 0)),
            ("2000-02-29 23:59:59", (2000, 2, 29, 23, 59, 59)),
            ("2000-03-01 00:00:00", (2000, 3, 1, 0, 0, 0)),
            ("2024-03-10 02:30:00", (2024, 3, 10, 2, 30, 0)),
            ("2024-11-03 01:30:00", (2024, 11, 3, 1, 30, 0)),
            ("9999-12-31 23:59:59", (9999, 12, 31, 23, 59, 59)),
        ] {
            let d = Date::parse(value, "YYYY-MM-DD HH24:MI:SS").unwrap();
            assert_eq!(
                (
                    d.year(),
                    d.month(),
                    d.day(),
                    d.hour(),
                    d.minute(),
                    d.second()
                ),
                expected
            );
            assert_eq!(d.to_string(), value);
        }
    }

    #[test]
    fn constructor_checks_all_six_fields() {
        for bad in [
            Date::new(0, 1, 1, 0, 0, 0),
            Date::new(10000, 1, 1, 0, 0, 0),
            Date::new(2024, 0, 1, 0, 0, 0),
            Date::new(2024, 13, 1, 0, 0, 0),
            Date::new(2024, 1, 0, 0, 0, 0),
            Date::new(2024, 1, 1, 24, 0, 0),
            Date::new(2024, 1, 1, 0, 60, 0),
            Date::new(2024, 1, 1, 0, 0, 60),
        ] {
            assert_eq!(bad, Err(INVALID_DATE));
        }
    }

    #[test]
    fn last_day_of_each_month_obeys_gregorian_rules() {
        for (year, feb) in [(1500, 28), (1900, 28), (2000, 29), (2024, 29), (2100, 28)] {
            let lengths = [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
            for (month, last) in (1..=12).zip(lengths) {
                assert!(Date::new(year, month, last, 23, 59, 59).is_ok());
                assert_eq!(Date::new(year, month, last + 1, 0, 0, 0), Err(INVALID_DATE));
            }
        }
    }

    #[test]
    fn literal_requires_exact_ascii_shape_and_valid_fields() {
        for value in [
            "0000-01-01 00:00:00",
            "10000-01-01 00:00:00",
            "1900-02-29 00:00:00",
            "2100-02-29 00:00:00",
            "2024-02-29 24:00:00",
            "2024-02-29 00:60:00",
            "2024-02-29 00:00:60",
            "2024-2-29 00:00:00",
            "٢٠24-02-29 00:00:00",
            "20٢-02-29 00:00:00",
            "2024/02/29 00:00:00",
            "2024-02-29T00:00:00",
            "2024-02-29 00:00:+1",
            "2024-02-29 00:00:00.0",
            "2024-02-29 00:00:00Z",
            "2024-02-29 00:00:00\n",
        ] {
            assert_eq!(
                Date::parse(value, MASK),
                Err(Error("INVALID_DATE")),
                "{value:?}"
            );
        }
    }

    #[test]
    fn exact_mask_precedes_value_validation() {
        for mask in [
            "",
            "yyyy-mm-dd hh24:mi:ss",
            "YYYY-MM-DD HH24:MI:SS ",
            "YYYY-MM-DD",
            "YYYY-MM-DD HH24:MM:SS",
        ] {
            for value in ["2000-02-29 12:34:56", ""] {
                assert_eq!(Date::parse(value, mask), Err(Error("SYNTAX")));
            }
        }
    }
}
