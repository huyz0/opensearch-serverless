//! The `csv` processor, as `ingest-common`'s `CsvProcessor` and `CsvParser`
//! run it ([ingest-csv](../../../../docs/specs/ingest-csv/SPEC.md)). The parser
//! is a state machine over UTF-16 units, as Java's is, so its indexes (and the
//! ones its messages name) are the same.

use oss_doc::mapping::json::Json;

use super::compile::{allow, flag, required};
use super::run::{find, kind, missing, put};

/// The most `target_fields` a definition may name.
const HEADERS: usize = 4_096;

/// A compiled `csv`.
#[derive(Debug, Clone)]
pub(crate) struct Csv {
    field: String,
    headers: Vec<String>,
    trim: bool,
    quote: u16,
    separator: u16,
    ignore_missing: bool,
    empty_value: Option<Json>,
}

pub(super) fn compile(name: &str, config: &Json) -> Result<Csv, String> {
    allow(
        name,
        config,
        &[
            "field",
            "target_fields",
            "quote",
            "separator",
            "trim",
            "empty_value",
            "ignore_missing",
        ],
    )?;
    let one = |key: &str, default: char, hint: &str| -> Result<u16, String> {
        let Some(given) = (match config.get(key) {
            None => None,
            Some(Json::Str(s)) => Some(s.as_str()),
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            Some(_) => return Err(format!("[{key}] property isn't a string")),
        }) else {
            return Ok(default as u16);
        };
        let mut units = given.encode_utf16();
        match (units.next(), units.next()) {
            (Some(unit), None) => Ok(unit),
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            _ => Err(format!(
                "[{key}] {key} has to be single character like {hint}"
            )),
        }
    };
    let headers = match config.get("target_fields") {
        None => {
            return Err(
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                "[target_fields] required property is missing for processor [csv]".to_owned(),
            );
        }
        Some(Json::Arr(items)) if items.is_empty() => {
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            return Err("[target_fields] target fields list can't be empty".to_owned());
        }
        Some(Json::Arr(items)) if items.len() <= HEADERS => items
            .iter()
            .map(|i| match i {
                Json::Str(s) if !s.is_empty() => Ok(s.clone()), // ALLOC: one name a header.
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                _ => Err("[target_fields] must be a list of non-empty strings".to_owned()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        Some(_) => {
            return Err(format!(
                "[target_fields] must be a list of at most {HEADERS} strings"
            ));
        }
    };
    let empty_value = match config.get("empty_value") {
        None => None,
        Some(Json::Null) => {
            return Err(
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                "[empty_value] required property is missing for processor [csv]".to_owned(),
            );
        }
        Some(v) => Some(v.clone()), // ALLOC: one value a definition.
    };
    Ok(Csv {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        field: required(name, config, "field")?.to_owned(),
        headers,
        trim: flag(config, "trim", false)?,
        quote: one("quote", '"', "\" or '")?,
        separator: one("separator", ',', ", or ;")?,
        ignore_missing: flag(config, "ignore_missing", false)?,
        empty_value,
    })
}

pub(super) fn run(csv: &Csv, doc: &mut Json) -> Result<(), String> {
    let path = &csv.field;
    let line = match find(doc, path) {
        None if csv.ignore_missing => return Ok(()),
        None => return Err(missing(path)),
        Some(Json::Null) if csv.ignore_missing => return Ok(()),
        // ALLOC: one message.
        Some(Json::Null) => return Err(format!("field [{path}] is null, cannot process it.")),
        // ALLOC: one copy of the line as UTF-16 units, at most the body limit.
        Some(Json::Str(s)) => s.encode_utf16().collect::<Vec<u16>>(),
        Some(other) => {
            // ALLOC: one message.
            return Err(format!(
                "field [{path}] of type [{}] cannot be cast to [java.lang.String]",
                kind(other)
            ));
        }
    };
    Parser {
        csv,
        line: &line,
        state: State::Start,
        // ALLOC: the value being built, at most the line.
        builder: Vec::new(),
        header: 0,
        start: 0,
        at: 0,
    }
    .process(doc)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Start,
    Unquoted,
    Quoted,
    QuotedEnd,
}

struct Parser<'a> {
    csv: &'a Csv,
    line: &'a [u16],
    state: State,
    builder: Vec<u16>,
    header: usize,
    start: usize,
    at: usize,
}

const LF: u16 = b'\n' as u16;
const CR: u16 = b'\r' as u16;

fn is_space(c: u16) -> bool {
    c == u16::from(b' ') || c == u16::from(b'\t')
}

impl Parser<'_> {
    fn process(&mut self, doc: &mut Json) -> Result<(), String> {
        let length = self.line.len();
        self.at = 0;
        while self.at < length {
            let stop = match self.state {
                State::Start => self.start_state(doc)?,
                State::Unquoted => self.unquoted(doc)?,
                State::Quoted => {
                    self.quoted();
                    false
                }
                State::QuotedEnd => self.quoted_end(doc)?,
            };
            if stop {
                return Ok(());
            }
            self.at = self.at.saturating_add(1);
        }
        match self.state {
            State::Unquoted => self.set_field(doc, length).map(|_| ()),
            State::QuotedEnd => self.set_field(doc, length.saturating_sub(1)).map(|_| ()),
            // ALLOC: one message.
            State::Quoted => Err("Unmatched quote".to_owned()),
            State::Start => Ok(()),
        }
    }

    fn start_state(&mut self, doc: &mut Json) -> Result<bool, String> {
        while let Some(&c) = self.line.get(self.at) {
            if c == self.csv.quote {
                self.state = State::Quoted;
                self.builder.clear();
                self.start = self.at.saturating_add(1);
                return Ok(false);
            } else if c == self.csv.separator {
                self.start = self.start.saturating_add(1);
                self.builder.clear();
                if self.set_field(doc, self.start)? {
                    return Ok(true);
                }
            } else if is_space(c) {
                if self.csv.trim {
                    self.start = self.start.saturating_add(1);
                }
            } else {
                self.state = State::Unquoted;
                self.builder.clear();
                return Ok(false);
            }
            self.at = self.at.saturating_add(1);
        }
        Ok(true)
    }

    fn unquoted(&mut self, doc: &mut Json) -> Result<bool, String> {
        let mut spaces = 0_usize;
        while let Some(&c) = self.line.get(self.at) {
            if c == LF || c == CR || c == self.csv.quote {
                // ALLOC: one message.
                return Err(format!(
                    "Illegal character inside unquoted field at {}",
                    self.at
                ));
            } else if c == self.csv.separator {
                self.state = State::Start;
                if self.set_field(doc, self.at.saturating_sub(spaces))? {
                    return Ok(true);
                }
                self.start = self.at.saturating_add(1);
                return Ok(false);
            } else if self.csv.trim && is_space(c) {
                spaces = spaces.saturating_add(1);
            } else {
                spaces = 0;
            }
            self.at = self.at.saturating_add(1);
        }
        Ok(false)
    }

    fn quoted(&mut self) {
        while let Some(&c) = self.line.get(self.at) {
            if c == self.csv.quote {
                self.state = State::QuotedEnd;
                break;
            }
            self.at = self.at.saturating_add(1);
        }
    }

    fn quoted_end(&mut self, doc: &mut Json) -> Result<bool, String> {
        if self.line.get(self.at) == Some(&self.csv.quote) {
            let from = self.start;
            let to = self.at.saturating_sub(1);
            self.append(from, to)?;
            self.builder.push(self.csv.quote);
            self.start = self.at.saturating_add(1);
            self.state = State::Quoted;
            return Ok(false);
        }
        let mut should_set = true;
        while let Some(&c) = self.line.get(self.at) {
            if c == self.csv.separator {
                if should_set && self.set_field(doc, self.at.saturating_sub(1))? {
                    return Ok(true);
                }
                self.start = self.at.saturating_add(1);
                self.state = State::Start;
                return Ok(false);
            } else if is_space(c) {
                if should_set {
                    if self.set_field(doc, self.at.saturating_sub(1))? {
                        return Ok(true);
                    }
                    should_set = false;
                }
            } else {
                // ALLOC: one message.
                return Err(format!(
                    "character '{}' after quoted field at {}",
                    String::from_utf16_lossy(&[c]),
                    self.at
                ));
            }
            self.at = self.at.saturating_add(1);
        }
        Ok(true)
    }

    /// `line.substring(from, to)`, as Java refuses a bad range.
    fn slice(&self, from: usize, to: usize) -> Result<&[u16], String> {
        self.line.get(from..to).ok_or_else(|| {
            // ALLOC: one message.
            format!("begin {from}, end {to}, length {}", self.line.len())
        })
    }

    fn append(&mut self, from: usize, to: usize) -> Result<(), String> {
        let piece = self.slice(from, to)?.to_vec(); // ALLOC: one piece, at most the line.
        self.builder.extend_from_slice(&piece);
        Ok(())
    }

    /// Sets the next header to the field ending at `end`; whether that was the
    /// last header.
    fn set_field(&mut self, doc: &mut Json, end: usize) -> Result<bool, String> {
        let piece = self.slice(self.start, end)?.to_vec(); // ALLOC: one piece, at most the line.
        let value = if self.builder.is_empty() {
            piece
        } else {
            let mut whole = self.builder.clone(); // ALLOC: one value, at most the line.
            whole.extend_from_slice(&piece);
            whole
        };
        let Some(name) = self.csv.headers.get(self.header) else {
            return Ok(true);
        };
        if !value.is_empty() {
            put(doc, name, Json::Str(String::from_utf16_lossy(&value)))?;
        } else if let Some(empty) = &self.csv.empty_value {
            put(doc, name, empty.clone())?; // ALLOC: one value a definition.
        }
        self.header = self.header.saturating_add(1);
        Ok(self.header == self.csv.headers.len())
    }
}
