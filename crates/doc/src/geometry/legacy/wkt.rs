//! `GeoWKTParser`: a WKT shape read with Java's `StreamTokenizer` set up as
//! the parser sets it up: words of letters, digits, `-`, `+`, `.` and any
//! character from U+00A0 up; every character up to the space a blank; `#` a
//! comment to the end of the line; any other character a token of its own.
//! The whole string must be the shape.

use super::{
    Coord, MAX_NESTING, Ring, Shape, Type, add, empty_member, line, not_empty, parse_error,
};
use crate::mapping::MappingError;

/// A token as `StreamTokenizer` returns it.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    Char(char),
    Eof,
}

/// What `nextWord` makes of a token.
#[derive(Clone, Debug, PartialEq)]
enum Next {
    Word(String),
    Empty,
    Open,
    Close,
    Comma,
}

impl Next {
    /// The string `nextWord` returns.
    fn text(&self) -> &str {
        match self {
            Next::Word(w) => w,
            Next::Empty => "EMPTY",
            Next::Open => "(",
            Next::Close => ")",
            Next::Comma => ",",
        }
    }
}

struct Tokenizer {
    chars: Vec<char>,
    at: usize,
    current: Token,
    pushed_back: bool,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.') || u32::from(c) >= 160
}

impl Tokenizer {
    fn new(text: &str) -> Self {
        Self {
            // ALLOC: one char a char of the value, bounded by its bytes.
            chars: text.chars().collect(),
            at: 0,
            current: Token::Eof,
            pushed_back: false,
        }
    }

    /// `StreamTokenizer.nextToken`.
    fn next_token(&mut self) -> &Token {
        if self.pushed_back {
            self.pushed_back = false;
            return &self.current;
        }
        loop {
            let Some(&c) = self.chars.get(self.at) else {
                self.current = Token::Eof;
                return &self.current;
            };
            self.at = self.at.saturating_add(1);
            match c {
                c if c <= ' ' => {}
                '#' => {
                    while self
                        .chars
                        .get(self.at)
                        .is_some_and(|&c| c != '\n' && c != '\r')
                    {
                        self.at = self.at.saturating_add(1);
                    }
                }
                c if is_word(c) => {
                    let start = self.at.saturating_sub(1);
                    while self.chars.get(self.at).is_some_and(|&c| is_word(c)) {
                        self.at = self.at.saturating_add(1);
                    }
                    let word = self.chars.get(start..self.at).unwrap_or_default();
                    // ALLOC: one word, bounded by the value's length.
                    self.current = Token::Word(word.iter().collect());
                    return &self.current;
                }
                c => {
                    self.current = Token::Char(c);
                    return &self.current;
                }
            }
        }
    }

    /// `tokenString`: the current token as the messages name it.
    fn token_string(&self) -> String {
        // ALLOC: error path; one token.
        match &self.current {
            Token::Word(w) => w.clone(),
            Token::Eof => "END-OF-STREAM".to_owned(),
            Token::Char(c) => format!("'{c}'"),
        }
    }

    /// An `OpenSearchParseException` naming what was expected and the
    /// current token.
    fn expected(&self, what: &str) -> MappingError {
        // ALLOC: error path; one message.
        parse_error(&format!(
            "expected {what} but found: {}",
            self.token_string()
        ))
    }

    /// `nextWord`: a word (`EMPTY` in any case as `EMPTY`), or a bracket or
    /// comma.
    fn next_word(&mut self) -> Result<Next, MappingError> {
        // ALLOC: one word a token, bounded by the value's length.
        match self.next_token().clone() {
            Token::Word(w) if w.eq_ignore_ascii_case("EMPTY") => Ok(Next::Empty),
            Token::Word(w) => Ok(Next::Word(w)),
            Token::Char('(') => Ok(Next::Open),
            Token::Char(')') => Ok(Next::Close),
            Token::Char(',') => Ok(Next::Comma),
            _ => Err(self.expected("word")),
        }
    }

    /// `nextNumber`: a word read as `Double.parseDouble` reads it, `NaN` in
    /// any case.
    fn next_number(&mut self) -> Result<f64, MappingError> {
        // ALLOC: one word a token, bounded by the value's length.
        let Token::Word(w) = self.next_token().clone() else {
            return Err(self.expected("number"));
        };
        if w.eq_ignore_ascii_case("NaN") {
            return Ok(f64::NAN);
        }
        crate::mapping::java_parse_double(&w).ok_or_else(|| {
            // ALLOC: error path; one message.
            parse_error(&format!("invalid number found: {w}"))
        })
    }

    /// `isNumberNext`: whether the next token is a word, left unread.
    fn is_number_next(&mut self) -> bool {
        let word = matches!(self.next_token(), Token::Word(_));
        self.pushed_back = true;
        word
    }

    /// `nextEmptyOrOpen`: true for `EMPTY`.
    fn next_empty_or_open(&mut self) -> Result<bool, MappingError> {
        match self.next_word()? {
            Next::Empty => Ok(true),
            Next::Open => Ok(false),
            _ => Err(self.expected("EMPTY or (")),
        }
    }

    /// `nextCloser`.
    fn next_closer(&mut self) -> Result<(), MappingError> {
        match self.next_word()? {
            Next::Close => Ok(()),
            _ => Err(self.expected(")")),
        }
    }

    /// `nextComma`.
    fn next_comma(&mut self) -> Result<(), MappingError> {
        match self.next_word()? {
            Next::Comma => Ok(()),
            _ => Err(self.expected(",")),
        }
    }

    /// `nextCloserOrComma`: true for a comma.
    fn next_closer_or_comma(&mut self) -> Result<bool, MappingError> {
        match self.next_word()? {
            Next::Comma => Ok(true),
            Next::Close => Ok(false),
            _ => Err(self.expected(", or )")),
        }
    }
}

/// `GeoWKTParser.parse`: the shape, or `None` for `EMPTY`, then the end.
pub(super) fn parse(text: &str) -> Result<Option<Shape>, MappingError> {
    let mut t = Tokenizer::new(text);
    let shape = geometry(&mut t, 0)?;
    if t.next_token() != &Token::Eof {
        return Err(t.expected_end());
    }
    Ok(shape)
}

impl Tokenizer {
    /// `checkEOF`'s refusal.
    fn expected_end(&self) -> MappingError {
        // ALLOC: error path; one message.
        parse_error(&format!(
            "expected end of WKT string but found additional text: {}",
            self.token_string()
        ))
    }
}

/// `parseGeometry`: the type's name, then its body. A circle has none.
fn geometry(t: &mut Tokenizer, depth: usize) -> Result<Option<Shape>, MappingError> {
    let ty = Type::for_name(t.next_word()?.text())?;
    match ty {
        Type::Point => point(t),
        Type::MultiPoint => multi_point(t).map(Some),
        Type::LineString => Ok(line_string(t)?.map(Shape::Line)),
        Type::MultiLineString => multi_line(t).map(Some),
        Type::Polygon => Ok(polygon(t)?.map(|(shell, holes)| Shape::Polygon(shell, holes))),
        Type::MultiPolygon => multi_polygon(t),
        Type::Envelope => bbox(t),
        Type::GeometryCollection => collection(t, depth),
        Type::Circle => Err(MappingError::illegal_argument(
            "Unknown geometry type: circle",
        )),
    }
}

/// `parseBBox`: min lon, max lon, max lat, min lat.
fn bbox(t: &mut Tokenizer) -> Result<Option<Shape>, MappingError> {
    if t.next_empty_or_open()? {
        return Ok(None);
    }
    let min_lon = t.next_number()?;
    t.next_comma()?;
    let max_lon = t.next_number()?;
    t.next_comma()?;
    let max_lat = t.next_number()?;
    t.next_comma()?;
    let min_lat = t.next_number()?;
    t.next_closer()?;
    let corner = |x, y| Coord { x, y, z: f64::NAN };
    Ok(Some(Shape::Envelope(
        corner(min_lon, max_lat),
        corner(max_lon, min_lat),
    )))
}

/// `parsePoint`: an altitude is read and dropped.
fn point(t: &mut Tokenizer) -> Result<Option<Shape>, MappingError> {
    if t.next_empty_or_open()? {
        return Ok(None);
    }
    let x = t.next_number()?;
    let y = t.next_number()?;
    if t.is_number_next() {
        t.next_number()?;
    }
    t.next_closer()?;
    Ok(Some(Shape::Point(Coord { x, y, z: f64::NAN })))
}

/// `parseCoordinate`: longitude, latitude and an optional altitude.
fn coordinate(t: &mut Tokenizer) -> Result<Coord, MappingError> {
    let x = t.next_number()?;
    let y = t.next_number()?;
    let z = if t.is_number_next() {
        t.next_number()?
    } else {
        f64::NAN
    };
    Ok(Coord { x, y, z })
}

/// `parseCoordinateList`: points split by commas, each bare or in
/// brackets, to the closing bracket; a list may be empty.
fn coordinate_list(t: &mut Tokenizer) -> Result<Vec<Coord>, MappingError> {
    // ALLOC: one point a coordinate of the shape, bounded by the value's bytes.
    let mut points = Vec::new();
    loop {
        let mut open = false;
        if t.is_number_next() || {
            open = t.next_word()? == Next::Open;
            open
        } {
            add(&mut points, coordinate(t)?)?;
        }
        // A bracketed point must close; `nextCloser` refuses anything else.
        if open {
            t.next_closer()?;
        }
        if !t.next_closer_or_comma()? {
            return Ok(points);
        }
    }
}

/// `parseMultiPoint`: `EMPTY` is an empty multipoint.
fn multi_point(t: &mut Tokenizer) -> Result<Shape, MappingError> {
    if t.next_empty_or_open()? {
        // ALLOC: an empty list.
        return Ok(Shape::MultiPoint(Vec::new()));
    }
    let points = coordinate_list(t)?;
    not_empty(&points)?;
    Ok(Shape::MultiPoint(points))
}

/// `parseLine`.
fn line_string(t: &mut Tokenizer) -> Result<Option<Vec<Coord>>, MappingError> {
    if t.next_empty_or_open()? {
        return Ok(None);
    }
    line(coordinate_list(t)?).map(Some)
}

/// `parseLinearRing` with `coerce` off: four points or more, closed.
fn linear_ring(t: &mut Tokenizer) -> Result<Option<Ring>, MappingError> {
    if t.next_empty_or_open()? {
        return Ok(None);
    }
    let points = coordinate_list(t)?;
    if let (true, Some(first), Some(last)) = (points.len() >= 4, points.first(), points.last())
        && !first.same_2d(*last)
    {
        return Err(parse_error(
            "invalid LinearRing found (coordinates are not closed)",
        ));
    }
    if points.len() < 4 {
        // ALLOC: error path; one message.
        return Err(parse_error(&format!(
            "invalid number of points in LinearRing (found [{}] - must be >= 4)",
            points.len()
        )));
    }
    Ok(Some(points))
}

/// `parseMultiLine`: `EMPTY` is an empty multiline; an `EMPTY` member is
/// kept, and fails the build.
fn multi_line(t: &mut Tokenizer) -> Result<Shape, MappingError> {
    // ALLOC: one line a member of the shape, bounded by the value's bytes.
    let mut lines = Vec::new();
    if t.next_empty_or_open()? {
        return Ok(Shape::MultiLine(lines));
    }
    lines.push(line_string(t)?);
    while t.next_closer_or_comma()? {
        lines.push(line_string(t)?);
    }
    Ok(Shape::MultiLine(lines))
}

/// `parsePolygon`: the shell, then each hole. `PolygonBuilder` checks each
/// ring again, and passes every ring `parseLinearRing` returns.
fn polygon(t: &mut Tokenizer) -> Result<Option<(Ring, Vec<Ring>)>, MappingError> {
    if t.next_empty_or_open()? {
        return Ok(None);
    }
    let ring = |t: &mut Tokenizer| linear_ring(t)?.ok_or_else(|| empty_member(Type::Polygon));
    let shell = ring(t)?;
    // ALLOC: one ring a hole of the shape, bounded by the value's bytes.
    let mut holes = Vec::new();
    while t.next_closer_or_comma()? {
        holes.push(ring(t)?);
    }
    Ok(Some((shell, holes)))
}

/// `parseMultiPolygon`.
fn multi_polygon(t: &mut Tokenizer) -> Result<Option<Shape>, MappingError> {
    if t.next_empty_or_open()? {
        return Ok(None);
    }
    let member = |t: &mut Tokenizer| polygon(t)?.ok_or_else(|| empty_member(Type::MultiPolygon));
    // ALLOC: one polygon a member of the shape, bounded by the value's bytes.
    let mut polygons = vec![member(t)?];
    while t.next_closer_or_comma()? {
        polygons.push(member(t)?);
    }
    Ok(Some(Shape::MultiPolygon(polygons)))
}

/// `parseGeometryCollection`: an `EMPTY` member is kept, and fails the
/// build.
fn collection(t: &mut Tokenizer, depth: usize) -> Result<Option<Shape>, MappingError> {
    if t.next_empty_or_open()? {
        return Ok(None);
    }
    let deeper = depth.saturating_add(1);
    if deeper > MAX_NESTING {
        return Err(MappingError::unsupported(
            "a geo_shape nested more than 100 levels deep",
        ));
    }
    // ALLOC: one shape a member, bounded by the value's bytes.
    let mut members = vec![geometry(t, deeper)?];
    while t.next_closer_or_comma()? {
        members.push(geometry(t, deeper)?);
    }
    Ok(Some(Shape::Collection(members)))
}

#[cfg(test)]
mod tests {
    use super::{Token, Tokenizer};

    /// Java's escapes, as `LegacyWktTokens.java` decodes them.
    fn unescape(s: &str) -> String {
        let mut units: Vec<u16> = Vec::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                let mut buf = [0u16; 2];
                units.extend_from_slice(c.encode_utf16(&mut buf));
                continue;
            }
            match chars.next() {
                Some('n') => units.push(u16::from(b'\n')),
                Some('t') => units.push(u16::from(b'\t')),
                Some('r') => units.push(u16::from(b'\r')),
                Some('\\') => units.push(u16::from(b'\\')),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    units.push(u16::from_str_radix(&hex, 16).expect("hex"));
                }
                other => panic!("bad escape {other:?} in {s}"),
            }
        }
        String::from_utf16(&units).expect("utf-16")
    }

    /// The fixture's escape of a word.
    fn escape(word: &str) -> String {
        let mut out = String::new();
        for unit in word.encode_utf16() {
            match char::from_u32(u32::from(unit)) {
                Some(c) if ('\u{21}'..'\u{7f}').contains(&c) && c != '\\' => out.push(c),
                _ => out.push_str(&format!("\\u{unit:04x}")),
            }
        }
        out
    }

    #[test]
    fn tokens_are_java_s_stream_tokenizer_s() {
        let fixture = include_str!("../../../tests/fixtures/geometry/legacy-wkt-tokens.tsv");
        let mut rows = 0;
        for row in fixture.lines() {
            let mut cols = row.split('\t');
            let input = cols.next().expect("input");
            let expected: Vec<&str> = cols.collect();
            let mut t = Tokenizer::new(&unescape(input));
            let mut got = Vec::new();
            loop {
                match t.next_token().clone() {
                    Token::Eof => {
                        got.push("EOF".to_owned());
                        break;
                    }
                    Token::Word(w) => got.push(format!("W:{}", escape(&w))),
                    Token::Char(c) => got.push(format!("C:{}", u32::from(c))),
                }
            }
            assert_eq!(got, expected, "{input}");
            rows += 1;
        }
        assert_eq!(rows, 39);
    }
}
