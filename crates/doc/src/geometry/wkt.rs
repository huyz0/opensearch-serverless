//! `WellKnownText.fromWKT`: a geometry's WKT, read with Java's
//! `StreamTokenizer` set up as `fromWKT` sets it up: words of letters,
//! digits, `-`, `+`, `.` and any character from U+00A0 up; blanks, tabs and
//! line ends between tokens; `#` a comment to the end of the line; any other
//! character a token of its own. What follows the geometry is not read.

use super::{Circle, Geometry, Line, Point, Polygon, Rectangle, same};
use crate::mapping::MappingError;

const EMPTY: &str = "EMPTY";
const MAX_DEPTH_OF_GEO_COLLECTION: usize = 1000;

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
                ' ' | '\t' | '\r' | '\n' => {}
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

    /// `tokenString`: the last token read.
    fn token_string(&self) -> String {
        match &self.current {
            // ALLOC: error path; one word.
            Token::Word(w) => w.clone(),
            Token::Eof => "END-OF-STREAM".to_owned(),
            Token::Char(c) => format!("'{c}'"),
        }
    }

    fn parse_error(&self, what: &str) -> MappingError {
        // ALLOC: error path; one message.
        MappingError::java_parse(&format!("{what}{}", self.token_string()))
    }

    /// `nextWord`.
    fn next_word(&mut self) -> Result<Next, MappingError> {
        match self.next_token().clone() {
            Token::Word(w) if w.eq_ignore_ascii_case(EMPTY) => Ok(Next::Empty),
            Token::Word(w) => Ok(Next::Word(w)),
            Token::Char('(') => Ok(Next::Open),
            Token::Char(')') => Ok(Next::Close),
            Token::Char(',') => Ok(Next::Comma),
            _ => Err(self.parse_error("expected word but found: ")),
        }
    }

    /// `nextNumber`.
    fn next_number(&mut self) -> Result<f64, MappingError> {
        if let Token::Word(w) = self.next_token().clone() {
            if w.eq_ignore_ascii_case("NaN") {
                return Ok(f64::NAN);
            }
            return crate::mapping::java_parse_double(&w).ok_or_else(|| {
                // ALLOC: error path; one message.
                MappingError::java_parse(&format!("invalid number found: {w}"))
            });
        }
        Err(self.parse_error("expected number but found: "))
    }

    /// `isNumberNext`: whether the next token is a word, which stays unread.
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
            _ => Err(self.parse_error("expected EMPTY or ( but found: ")),
        }
    }

    fn expect(&mut self, want: Next, text: &str) -> Result<(), MappingError> {
        if self.next_word()? == want {
            Ok(())
        } else {
            Err(self.parse_error(&format!("expected {text} but found: ")))
        }
    }

    /// `nextCloserOrComma`: true for a comma.
    fn next_closer_or_comma(&mut self) -> Result<bool, MappingError> {
        match self.next_word()? {
            Next::Comma => Ok(true),
            Next::Close => Ok(false),
            _ => Err(self.parse_error("expected , or ) but found: ")),
        }
    }
}

/// Coordinates as `parseCoordinates` collects them.
#[derive(Default)]
struct Coords {
    lons: Vec<f64>,
    lats: Vec<f64>,
    alts: Vec<f64>,
}

impl Coords {
    fn line(self) -> Result<Line, MappingError> {
        let z = (!self.alts.is_empty()).then_some(self.alts);
        Line::new(self.lons, self.lats, z)
    }

    fn ring(self) -> Result<Line, MappingError> {
        let z = (!self.alts.is_empty()).then_some(self.alts);
        Line::ring(self.lons, self.lats, z)
    }

    /// `closeLinearRingIfCoerced`.
    fn close_if(&mut self, coerce: bool) {
        if !coerce {
            return;
        }
        let (Some(&lat0), Some(&lon0)) = (self.lats.first(), self.lons.first()) else {
            return;
        };
        let last = |v: &[f64]| v.last().copied().unwrap_or(f64::NAN);
        let alt_differs = self
            .alts
            .first()
            .is_some_and(|&a| !same(a, last(&self.alts)));
        if !same(lat0, last(&self.lats)) || !same(lon0, last(&self.lons)) || alt_differs {
            // ALLOC: one closing point a ring.
            self.lons.push(lon0);
            self.lats.push(lat0);
            if let Some(&a) = self.alts.first() {
                self.alts.push(a);
            }
        }
    }
}

struct Wkt {
    t: Tokenizer,
    coerce: bool,
}

/// `fromWKT`, before validation.
pub(super) fn parse(text: &str, coerce: bool) -> Result<Geometry, MappingError> {
    let mut wkt = Wkt {
        t: Tokenizer {
            // ALLOC: four bytes a character of the value, which the document bounds.
            chars: text.chars().collect(),
            at: 0,
            current: Token::Eof,
            pushed_back: false,
        },
        coerce,
    };
    let ty = wkt.word()?.to_lowercase();
    if ty == "geometrycollection" {
        wkt.collection()
    } else {
        wkt.simple(&ty)
    }
}

impl Wkt {
    /// `nextWord`'s text, the type of a geometry.
    fn word(&mut self) -> Result<String, MappingError> {
        Ok(match self.t.next_word()? {
            Next::Word(w) => w,
            Next::Empty => EMPTY.to_owned(),
            Next::Open => "(".to_owned(),
            Next::Close => ")".to_owned(),
            Next::Comma => ",".to_owned(),
        })
    }

    /// `parseSimpleGeometry`.
    fn simple(&mut self, ty: &str) -> Result<Geometry, MappingError> {
        match ty {
            "point" => self.point(),
            "multipoint" => self.multi_point(),
            "linestring" => self.line().map(Geometry::Line),
            "multilinestring" => self.multi_line(),
            "polygon" => self.polygon().map(Geometry::Polygon),
            "multipolygon" => self.multi_polygon(),
            "bbox" => self.bbox(),
            "circle" => self.circle(),
            // ALLOC: error path; one message.
            _ => Err(MappingError::illegal_argument(&format!(
                "Unknown geometry type: {ty}"
            ))),
        }
    }

    /// `parseGeometryCollection`, nested collections kept on a stack.
    fn collection(&mut self) -> Result<Geometry, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Geometry::Collection(Vec::new()));
        }
        // ALLOC: one list a nested collection, at most MAX_DEPTH_OF_GEO_COLLECTION.
        let mut stack: Vec<Vec<Geometry>> = vec![Vec::new()];
        let mut first = true;
        let mut current: Option<Vec<Geometry>> = None;
        while let Some(mut previous) = stack.pop() {
            if let Some(shapes) = current.take() {
                previous.push(Geometry::collection_of(shapes)?);
            }
            let mut level = previous;
            if first {
                first = false;
            } else if !self.t.next_closer_or_comma()? {
                current = Some(level);
                continue;
            }
            loop {
                let ty = self.word()?.to_lowercase();
                if ty == "geometrycollection" {
                    if !self.t.next_empty_or_open()? {
                        if stack.len() >= MAX_DEPTH_OF_GEO_COLLECTION.saturating_sub(2) {
                            // ALLOC: error path; one message.
                            return Err(MappingError::illegal_argument(&format!(
                                "a geometry collection with a depth greater than {MAX_DEPTH_OF_GEO_COLLECTION} is not supported"
                            )));
                        }
                        stack.push(level);
                        // ALLOC: as `stack`.
                        level = Vec::new();
                        continue;
                    }
                    level.push(Geometry::Collection(Vec::new()));
                } else {
                    level.push(self.simple(&ty)?);
                }
                if !self.t.next_closer_or_comma()? {
                    break;
                }
            }
            current = Some(level);
        }
        Geometry::collection_of(current.unwrap_or_default())
    }

    /// `parsePoint`.
    fn point(&mut self) -> Result<Geometry, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Geometry::Point(Point::EMPTY));
        }
        let lon = self.t.next_number()?;
        let lat = self.t.next_number()?;
        let z = if self.t.is_number_next() {
            self.t.next_number()?
        } else {
            f64::NAN
        };
        self.t.expect(Next::Close, ")")?;
        Ok(Geometry::Point(Point::new(lon, lat, z)))
    }

    /// `parseCoordinate`.
    fn coordinate(&mut self, c: &mut Coords) -> Result<(), MappingError> {
        // ALLOC: one value an axis a coordinate read, bounded by the value's length.
        c.lons.push(self.t.next_number()?);
        c.lats.push(self.t.next_number()?);
        if self.t.is_number_next() {
            c.alts.push(self.t.next_number()?);
        }
        if !c.alts.is_empty() && c.alts.len() != c.lons.len() {
            return Err(self.t.parse_error("coordinate dimensions do not match: "));
        }
        Ok(())
    }

    /// `parseCoordinates`: coordinates to the closing parenthesis.
    fn coordinates(&mut self) -> Result<Coords, MappingError> {
        let mut c = Coords::default();
        self.coordinate(&mut c)?;
        while self.t.next_closer_or_comma()? {
            self.coordinate(&mut c)?;
        }
        Ok(c)
    }

    /// `parseMultiPoint`.
    fn multi_point(&mut self) -> Result<Geometry, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Geometry::MultiPoint(Vec::new()));
        }
        let c = self.coordinates()?;
        let has_z = !c.alts.is_empty();
        // ALLOC: one point a coordinate read.
        let points = (0..c.lats.len())
            .map(|i| {
                let at = |v: &[f64]| v.get(i).copied().unwrap_or(f64::NAN);
                let z = if has_z { at(&c.alts) } else { f64::NAN };
                Point::new(at(&c.lons), at(&c.lats), z)
            })
            .collect();
        Geometry::multi_point(points)
    }

    /// `parseLine`.
    fn line(&mut self) -> Result<Line, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Line::empty());
        }
        self.coordinates()?.line()
    }

    /// `parseMultiLine`.
    fn multi_line(&mut self) -> Result<Geometry, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Geometry::MultiLine(Vec::new()));
        }
        // ALLOC: one line a member, bounded by the value's length.
        let mut lines = vec![self.line()?];
        while self.t.next_closer_or_comma()? {
            lines.push(self.line()?);
        }
        Geometry::multi_line(lines)
    }

    /// `parsePolygonHole`.
    fn hole(&mut self) -> Result<Line, MappingError> {
        self.t.expect(Next::Open, "(")?;
        let mut c = self.coordinates()?;
        c.close_if(self.coerce);
        c.ring()
    }

    /// `parsePolygon`: the shell's coordinates, its holes, then the shell.
    fn polygon(&mut self) -> Result<Polygon, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Polygon::empty());
        }
        self.t.expect(Next::Open, "(")?;
        let mut shell = self.coordinates()?;
        let mut holes = Vec::new();
        while self.t.next_closer_or_comma()? {
            // ALLOC: one ring a hole, bounded by the value's length.
            holes.push(self.hole()?);
        }
        shell.close_if(self.coerce);
        Polygon::new(shell.ring()?, holes)
    }

    /// `parseMultiPolygon`.
    fn multi_polygon(&mut self) -> Result<Geometry, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Geometry::MultiPolygon(Vec::new()));
        }
        // ALLOC: one polygon a member, bounded by the value's length.
        let mut polygons = vec![self.polygon()?];
        while self.t.next_closer_or_comma()? {
            polygons.push(self.polygon()?);
        }
        Geometry::multi_polygon(polygons)
    }

    /// `parseBBox`: west, east, north, south.
    fn bbox(&mut self) -> Result<Geometry, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Geometry::Rectangle(Rectangle::EMPTY));
        }
        let min_lon = self.t.next_number()?;
        self.t.expect(Next::Comma, ",")?;
        let max_lon = self.t.next_number()?;
        self.t.expect(Next::Comma, ",")?;
        let max_lat = self.t.next_number()?;
        self.t.expect(Next::Comma, ",")?;
        let min_lat = self.t.next_number()?;
        self.t.expect(Next::Close, ")")?;
        Ok(Geometry::Rectangle(Rectangle::new(
            min_lon, max_lon, max_lat, min_lat,
        )?))
    }

    /// `parseCircle`: longitude, latitude, radius, then an optional altitude.
    fn circle(&mut self) -> Result<Geometry, MappingError> {
        if self.t.next_empty_or_open()? {
            return Ok(Geometry::Circle(Circle {
                x: f64::NAN,
                y: f64::NAN,
                z: f64::NAN,
                radius_meters: f64::NAN,
                empty: true,
            }));
        }
        let lon = self.t.next_number()?;
        let lat = self.t.next_number()?;
        let radius = self.t.next_number()?;
        let alt = if self.t.is_number_next() {
            self.t.next_number()?
        } else {
            f64::NAN
        };
        let circle = Circle::new(lon, lat, alt, radius)?;
        self.t.expect(Next::Close, ")")?;
        Ok(Geometry::Circle(circle))
    }
}
