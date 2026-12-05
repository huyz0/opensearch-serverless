//! A `date` field's `java.time` pattern, read as `DateTimeFormatter.ofPattern`
//! with the strict resolver reads it (`DateFormatters.forPattern`, OpenSearch
//! 3.10), for the letters this writer serves: `y` and `u` (one, two or four),
//! `M`, `d`, `H`, `m` and `s` (one or two), `S` (a fraction of that many
//! digits), quoted and punctuation literals, and the offset the named formats
//! end in. A letter outside them (a zone name, an am/pm marker, a month name)
//! leaves the pattern unserved, so its field is refused as unsupported.
//!
//! A field the pattern lacks takes the value `DateFormatters.from` gives it:
//! month and day 1, time midnight, UTC. A value the pattern does not match, or
//! with a field out of range, is not read.

use super::date_text::{digits, eat, fraction_millis, offset, to_millis};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Literal(u8),
    /// The year, in this many letters (one, two or four).
    Year(u8),
    Month(u8),
    Day(u8),
    Hour(u8),
    Minute(u8),
    Second(u8),
    /// A fraction of this many digits.
    Fraction(u8),
    /// `Z` or `+HH:mm`, as the named formats end.
    Offset,
}

/// A pattern this writer reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern(Vec<Part>, bool);

/// The pattern each served named format stands for.
pub(super) fn named(name: &str) -> Option<&'static str> {
    Some(match name {
        "strict_date" | "strict_year_month_day" => "yyyy-MM-dd",
        "strict_year_month" => "yyyy-MM",
        "strict_year" => "yyyy",
        "basic_date" => "yyyyMMdd",
        "strict_date_hour" => "yyyy-MM-dd'T'HH",
        "strict_date_hour_minute" => "yyyy-MM-dd'T'HH:mm",
        "strict_date_hour_minute_second" => "yyyy-MM-dd'T'HH:mm:ss",
        "strict_date_hour_minute_second_millis" | "strict_date_hour_minute_second_fraction" => {
            "yyyy-MM-dd'T'HH:mm:ss.SSS"
        }
        "strict_date_time" => "yyyy-MM-dd'T'HH:mm:ss.SSSZ",
        "strict_date_time_no_millis" => "yyyy-MM-dd'T'HH:mm:ssZ",
        _ => return None,
    })
}

/// The run of `letter` at the front of `chars`, taken off.
fn run(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, letter: char) -> u8 {
    let mut n = 0u8;
    while chars.next_if_eq(&letter).is_some() {
        n = n.saturating_add(1);
    }
    n
}

impl Pattern {
    /// The pattern `text` is, or `None` when it uses what this writer does not.
    pub fn parse(text: &str) -> Option<Self> {
        let source = named(text).unwrap_or(text);
        // ALLOC: one part a letter run of the pattern, bounded by its length.
        let mut parts = Vec::new();
        let mut chars = source.chars().peekable();
        while let Some(&c) = chars.peek() {
            let part = match c {
                'y' | 'u' => match run(&mut chars, c) {
                    n @ (1 | 2 | 4) => Part::Year(n),
                    _ => return None,
                },
                'M' | 'd' | 'H' | 'm' | 's' => {
                    let n = run(&mut chars, c);
                    if !(1..=2).contains(&n) {
                        return None;
                    }
                    match c {
                        'M' => Part::Month(n),
                        'd' => Part::Day(n),
                        'H' => Part::Hour(n),
                        'm' => Part::Minute(n),
                        _ => Part::Second(n),
                    }
                }
                'S' => match run(&mut chars, 'S') {
                    n @ 1..=9 => Part::Fraction(n),
                    _ => return None,
                },
                // The offset only ends a named format; `Z` alone is the pattern's zone letter.
                'Z' if named(text).is_some() => {
                    chars.next();
                    Part::Offset
                }
                '\'' => {
                    chars.next();
                    if chars.next_if_eq(&'\'').is_some() {
                        parts.push(Part::Literal(b'\''));
                        continue;
                    }
                    loop {
                        match chars.next()? {
                            '\'' if chars.next_if_eq(&'\'').is_some() => {
                                parts.push(Part::Literal(b'\''));
                            }
                            '\'' => break,
                            q if q.is_ascii() => parts.push(Part::Literal(u8::try_from(q).ok()?)),
                            _ => return None,
                        }
                    }
                    continue;
                }
                c if c.is_ascii_alphabetic() => return None,
                c if c.is_ascii() => {
                    chars.next();
                    Part::Literal(u8::try_from(c).ok()?)
                }
                _ => return None,
            };
            parts.push(part);
        }
        Self::checked(parts, named(text).is_some())
    }

    /// The parts when each field is read once and there is a year.
    fn checked(parts: Vec<Part>, is_named: bool) -> Option<Self> {
        let kind = |p: &Part| std::mem::discriminant(p);
        let fields: Vec<_> = parts
            .iter()
            .filter(|p| !matches!(p, Part::Literal(_)))
            .map(kind)
            .collect();
        let has_year = parts.iter().any(|p| matches!(p, Part::Year(_)));
        let each_once = (0..fields.len()).all(|i| {
            fields
                .get(i)
                .is_some_and(|f| fields.iter().filter(|g| *g == f).count() == 1)
        });
        (has_year && each_once).then_some(Pattern(parts, is_named))
    }

    /// Milliseconds since the epoch for `text`, or `None`.
    pub fn parse_millis(&self, text: &str) -> Option<i64> {
        self.parse_bound(text, false)
    }

    /// As [`Pattern::parse_millis`] for a range bound: with `round_up`, a time
    /// field the pattern lacks takes its largest value (the round-up parser's
    /// defaults), as an `lte` bound reads.
    pub fn parse_bound(&self, text: &str, round_up: bool) -> Option<i64> {
        let has = |f: fn(&Part) -> bool| self.0.iter().any(f);
        let mut f = self.fields(text)?;
        if round_up {
            if !has(|p| matches!(p, Part::Hour(_))) {
                f.hour = 23;
            }
            if !has(|p| matches!(p, Part::Minute(_))) {
                f.minute = 59;
            }
            if !has(|p| matches!(p, Part::Second(_))) {
                f.second = 59;
            }
            if !has(|p| matches!(p, Part::Fraction(_))) {
                f.millis = 999;
            }
        }
        to_millis(
            f.year, f.month, f.day, f.hour, f.minute, f.second, f.millis, f.offset,
        )
    }

    /// Whether the pattern carries its own offset, so a `time_zone` does not apply.
    pub fn has_offset(&self) -> bool {
        self.0.iter().any(|p| matches!(p, Part::Offset))
    }

    /// The year, month and day of `text` when every field is in range but a
    /// day the month may lack: the date a failed day check is reported for.
    pub(super) fn date_in_range(&self, text: &str) -> Option<(i64, i64, i64)> {
        // A named format reports its own failure, not a pattern's.
        let f = self.fields(text).filter(|_| !self.1)?;
        let ok = (1..=12).contains(&f.month)
            && (1..=31).contains(&f.day)
            && (0..=23).contains(&f.hour)
            && (0..=59).contains(&f.minute)
            && (0..=59).contains(&f.second);
        ok.then_some((f.year, f.month, f.day))
    }

    /// Reads each field of `text`, unchecked for range.
    fn fields(&self, text: &str) -> Option<Fields> {
        let mut s = text.as_bytes();
        let (mut year, mut month, mut day) = (None, 1, 1);
        let (mut hour, mut minute, mut second, mut millis, mut off) = (0, 0, 0, 0, 0);
        for part in &self.0 {
            match *part {
                Part::Literal(b) => {
                    if !eat(&mut s, b) {
                        return None;
                    }
                }
                Part::Year(1) => year = Some(digits(&mut s, 1, 9)?),
                // A two-letter year is the last two digits, based at 2000.
                Part::Year(2) => year = Some(digits(&mut s, 2, 2)?.checked_add(2000)?),
                Part::Year(_) => year = Some(digits(&mut s, 4, 4)?),
                Part::Month(n) => month = digits(&mut s, n.into(), 2)?,
                Part::Day(n) => day = digits(&mut s, n.into(), 2)?,
                Part::Hour(n) => hour = digits(&mut s, n.into(), 2)?,
                Part::Minute(n) => minute = digits(&mut s, n.into(), 2)?,
                Part::Second(n) => second = digits(&mut s, n.into(), 2)?,
                Part::Fraction(n) => {
                    let before = s.len();
                    millis = fraction_millis(&mut s, n.into())?;
                    if before.checked_sub(s.len())? != usize::from(n) {
                        return None;
                    }
                }
                Part::Offset => off = offset(&mut s)?,
            }
        }
        if !s.is_empty() {
            return None;
        }
        Some(Fields {
            year: year?,
            month,
            day,
            hour,
            minute,
            second,
            millis,
            offset: off,
        })
    }
}

/// The fields a pattern read from a text.
struct Fields {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millis: i64,
    offset: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pattern: &str, text: &str) -> Option<i64> {
        Pattern::parse(pattern)?.parse_millis(text)
    }

    #[test]
    fn a_date_and_time_pattern_reads_its_text() {
        assert_eq!(
            read("yyyy-MM-dd HH:mm:ss", "2024-01-02 03:04:05"),
            Some(1_704_164_645_000)
        );
        assert_eq!(read("yyyy-MM-dd", "2024-02-29"), Some(1_709_164_800_000));
        assert_eq!(read("dd/MM/yyyy", "02/01/2024"), Some(1_704_153_600_000));
        assert_eq!(read("yyyy", "2024"), Some(1_704_067_200_000));
        assert_eq!(read("yyyyMMdd", "20240102"), Some(1_704_153_600_000));
        assert_eq!(
            read("yyyy-MM-dd'T'HH:mm:ss.SSS", "2024-01-02T03:04:05.123"),
            Some(1_704_164_645_123)
        );
        assert_eq!(read("d/M/yy", "2/1/24"), Some(1_704_153_600_000));
        assert_eq!(
            read("yyyy-MM-dd HH:mm:ss.SSSSSS", "2024-01-02 03:04:05.123456"),
            Some(1_704_164_645_123)
        );
    }

    #[test]
    fn a_round_up_bound_fills_the_time_it_lacks_with_its_largest() {
        let p = Pattern::parse("yyyy-MM-dd").unwrap();
        assert_eq!(p.parse_bound("2024-01-02", false), Some(1_704_153_600_000));
        assert_eq!(p.parse_bound("2024-01-02", true), Some(1_704_239_999_999));
        let t = Pattern::parse("yyyy-MM-dd HH").unwrap();
        assert_eq!(
            t.parse_bound("2024-01-02 03", true),
            Some(1_704_167_999_999)
        );
        assert!(!p.has_offset() && Pattern::parse("strict_date_time").unwrap().has_offset());
    }

    #[test]
    fn a_named_format_reads_as_its_pattern() {
        assert_eq!(
            read("strict_date_time", "2024-01-02T03:04:05.123+01:00"),
            Some(1_704_161_045_123)
        );
        assert_eq!(
            read("strict_date_time_no_millis", "2024-01-02T03:04:05Z"),
            Some(1_704_164_645_000)
        );
        assert_eq!(
            read("strict_date_hour", "2024-01-02T03"),
            Some(1_704_164_400_000)
        );
        assert_eq!(read("basic_date", "20240102"), Some(1_704_153_600_000));
    }

    #[test]
    fn text_the_pattern_does_not_match_is_not_read() {
        for (pattern, text) in [
            ("yyyy-MM-dd", "2023-02-29"),
            ("yyyy-MM-dd", "2024-1-02"),
            ("yyyy-MM-dd", "2024-01-02 "),
            ("yyyy-MM-dd HH:mm:ss", "2024-01-02 25:00:00"),
            ("yyyy-MM-dd'T'HH:mm:ss.SSS", "2024-01-02T03:04:05.12"),
            ("yyyy", "24"),
            ("yyyy-MM-dd", "x"),
        ] {
            assert_eq!(read(pattern, text), None, "{pattern} {text}");
        }
    }

    #[test]
    fn a_pattern_with_an_unserved_letter_is_not_a_pattern() {
        for p in [
            "",
            "MMM yyyy",
            "yyyy-MM-dd hh:mm a",
            "yyyy-MM-dd'T'HH:mm:ssXXX",
            "yyyy-MM-ddZ",
            "HH:mm",
            "yyyy yyyy",
            "yyyyy",
            "EEE",
            "MMdd",
            "yyyy-MM-dd é",
        ] {
            let parsed = Pattern::parse(p);
            // `MMdd` has no year; the rest use a letter or width this writer lacks.
            assert_eq!(parsed, None, "{p}");
        }
        assert_eq!(read("yyyy-MM-dd''", "2024-01-02'"), Some(1_704_153_600_000));
    }
}
