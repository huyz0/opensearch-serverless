//! `span(field, n)` in a PPL `by` clause: a numeric field cut into buckets `n` wide.

use crate::Error;
use crate::lexer::Kind;
use crate::parser::Parser;

/// The width of a span: a count of whole units, or a bare number width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Width {
    /// A bucket this wide on a number field.
    Number(i64),
    /// A count of `s`, `m`, `h` or `d` on a date field: a fixed interval.
    Fixed(i64, char),
    /// One `M` or `y` on a date field: a calendar interval.
    Calendar(char),
}

impl Width {
    /// The interval as the search names it: `12h`, `1y`.
    pub(crate) fn interval(self) -> String {
        match self {
            Self::Number(n) => n.to_string(),
            Self::Fixed(n, u) => format!("{n}{u}"),
            Self::Calendar(u) => format!("1{u}"),
        }
    }
}

/// The field and width of a group name written `span(field,n)`, when it is one.
pub(crate) fn parse(group: &str) -> Option<(&str, Width)> {
    let inner = group.strip_prefix("span(")?.strip_suffix(')')?;
    let (field, width) = inner.rsplit_once(',')?;
    let unit = width.chars().last().filter(char::is_ascii_alphabetic);
    let n: i64 = width
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .parse()
        .ok()?;
    Some((
        field,
        match unit {
            None => Width::Number(n),
            Some(u @ ('M' | 'y')) if n == 1 => Width::Calendar(u),
            Some(u @ ('s' | 'm' | 'h' | 'd')) => Width::Fixed(n, u),
            Some(_) => return None,
        },
    ))
}

/// A bucket key in epoch milliseconds as the plugin prints a timestamp.
// ARITH: `ms` is within +/-253,402,300,799,000 (year 9999), so every step below stays far inside i64.
#[allow(clippy::arithmetic_side_effects)]
pub(crate) fn timestamp(ms: i64) -> Option<String> {
    // ALLOC: one cell.
    if ms.unsigned_abs() > 253_402_300_799_000 {
        return None;
    }
    let secs = ms.div_euclid(1000);
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (proleptic Gregorian), every step in range here.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Some(format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    ))
}

impl Parser {
    /// `span(field, n)` when the next tokens are one, as its group name.
    pub(crate) fn ppl_span(&mut self) -> Result<Option<String>, Error> {
        if !matches!(self.peek(), Some(Kind::Word(w)) if w.eq_ignore_ascii_case("span")) {
            return Ok(None);
        }
        let at = self.at;
        self.bump();
        if !self.eat_sym("(") {
            self.at = at;
            return Ok(None);
        }
        let field = self.path()?;
        self.expect_sym(",")?;
        let Some(Kind::Int(n)) = self.peek().cloned() else {
            return Err(Error::unsupported(
                "span takes a whole number width, with a time unit on a date",
            ));
        };
        self.bump();
        let unit = match self.peek().cloned() {
            Some(Kind::Word(u)) => {
                self.bump();
                u
            }
            _ => String::new(),
        };
        self.expect_sym(")")?;
        if n <= 0 {
            return Err(Error::semantic("span needs a width above zero"));
        }
        // ALLOC: one name, bounded by the identifier limit.
        let name = format!("span({field},{n}{unit})");
        if parse(&name).is_none() {
            return Err(Error::unsupported(
                "span takes seconds, minutes, hours and days, or one month or year",
            ));
        }
        Ok(Some(name))
    }

    /// A `by` list: names, and for a `span(...)` the name after `as`.
    pub(crate) fn ppl_group_names(&mut self) -> Result<Vec<(String, Option<String>)>, Error> {
        let mut out = vec![self.ppl_group_name()?];
        loop {
            let comma = self.eat_sym(",");
            if matches!(self.peek(), Some(Kind::Word(w)) if !comma && w.eq_ignore_ascii_case("by"))
            {
                break;
            }
            if matches!(self.peek(), Some(Kind::Word(_) | Kind::Quoted(_))) {
                out.push(self.ppl_group_name()?);
            } else if comma {
                return self.fail();
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn ppl_group_name(&mut self) -> Result<(String, Option<String>), Error> {
        match self.ppl_span()? {
            Some(s) => {
                let alias = if self.eat_word("as") {
                    Some(self.path()?)
                } else {
                    None
                };
                Ok((s, alias))
            }
            None => Ok((self.path()?, None)),
        }
    }
}
