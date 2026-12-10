//! The `dissect` processor, as `libs/dissect`'s `DissectParser`, `DissectKey`
//! and `DissectMatch` run it ([ingest-dissect](../../../../docs/specs/ingest-dissect/SPEC.md)).
//! The input is walked byte by byte against each key's delimiter, as Java does,
//! quirks included (the leading delimiter's UTF-16 length is used as a byte
//! offset; a consecutive delimiter reuses the delimiter of the key before).

use oss_doc::mapping::json::Json;
use regex::Regex;

use super::compile::{allow, flag, text};
use super::run::{find, kind, missing, put};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modifier {
    None,
    AppendOrder,
    Append,
    FieldName,
    FieldValue,
    NamedSkip,
}

#[derive(Debug, Clone)]
struct Key {
    modifier: Modifier,
    skip: bool,
    skip_right: bool,
    order: i32,
    name: String,
}

/// A compiled `dissect`.
#[derive(Debug, Clone)]
pub(crate) struct Dissect {
    field: String,
    pattern: String,
    separator: String,
    ignore_missing: bool,
    leading: String,
    pairs: Vec<(Key, String)>,
    max_results: usize,
}

fn terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn key_error(key: &str, reason: &str) -> String {
    // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
    format!("Unable to parse key: {key} Reason: {reason}")
}

fn pattern_error(pattern: &str, reason: &str) -> String {
    // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
    format!("Unable to parse pattern: {pattern} Reason: {reason}")
}

/// `DissectKey`'s constructor over the text between `%{` and `}`.
fn parse_key(raw: &str) -> Result<Key, String> {
    if raw.ends_with(terminator) {
        return Err(key_error(raw, "a key may not end in a line terminator."));
    }
    let mut modifier = Modifier::None;
    let mut seen = 0_u32;
    for c in raw.chars() {
        let next = match c {
            '/' => Modifier::AppendOrder,
            '+' => Modifier::Append,
            '*' => Modifier::FieldName,
            '&' => Modifier::FieldValue,
            '?' => Modifier::NamedSkip,
            _ => continue,
        };
        seen = seen.saturating_add(1);
        if seen > 1 && !(modifier == Modifier::Append && next == Modifier::AppendOrder) {
            return Err(key_error(raw, "multiple modifiers are not allowed."));
        }
        modifier = next;
    }
    let strip = |s: &str| -> (String, bool) {
        match s.strip_suffix("->") {
            // ALLOC: one name a key, bounded by the definition.
            Some(name) => (name.to_owned(), true),
            None => (s.to_owned(), false), // ALLOC: one name a key, bounded by the definition.
        }
    };
    let mut key = Key {
        modifier,
        skip: raw.is_empty(),
        skip_right: false,
        order: 0,
        // ALLOC: one small value, bounded by the definition or the line.
        name: String::new(),
    };
    let mut named = true;
    match modifier {
        Modifier::None => {
            (key.name, key.skip_right) = strip(raw);
            key.skip = key.name.is_empty();
        }
        Modifier::AppendOrder => {
            let order = Regex::new(r"(?s)\+(.*?)/([0-9]+)(->)?$")
                // ALLOC: one small value, bounded by the definition or the line.
                .map_err(|e| key_error(raw, &e.to_string()))?;
            match order.captures(raw) {
                Some(c) => {
                    key.name = c.get(1).map_or("", |m| m.as_str()).to_owned(); // ALLOC: one name a key.
                    key.order = match c.get(2).map_or("", |m| m.as_str()).parse::<i16>() {
                        Ok(n) => i32::from(n),
                        Err(_) => {
                            return Err(key_error(raw, "the append order is not a short."));
                        }
                    };
                    key.skip_right = c.get(3).is_some();
                }
                None => named = false,
            }
        }
        _ => {
            let at = raw
                .find(['+', '*', '&', '?'])
                .map_or(0, |i| i.saturating_add(1));
            (key.name, key.skip_right) = strip(raw.get(at..).unwrap_or(""));
            key.skip = modifier == Modifier::NamedSkip;
        }
    }
    if !named || (key.name.is_empty() && !key.skip) {
        return Err(key_error(raw, "The key name could be determined"));
    }
    Ok(key)
}

/// The leading delimiter and the `%{key}delimiter` pairs of `pattern`.
fn split_pattern(pattern: &str) -> (String, Vec<(&str, &str)>) {
    let leading = match pattern.find('%') {
        Some(at) if !pattern.get(..at).unwrap_or("").contains(terminator) => {
            pattern.get(..at).unwrap_or("")
        }
        _ => "",
    };
    let rest = pattern.get(leading.len()..).unwrap_or("");
    // ALLOC: one small value, bounded by the definition or the line.
    let mut pairs = Vec::new();
    let mut from = 0;
    while let Some(found) = rest.get(from..).and_then(|s| s.find("%{")) {
        let open = from.saturating_add(found);
        let key_at = open.saturating_add(2);
        let Some(close) = rest.get(key_at..).and_then(|s| s.find('}')) else {
            break;
        };
        let key_end = key_at.saturating_add(close);
        let delim_at = key_end.saturating_add(1);
        let delim_end = rest
            .get(delim_at..)
            .and_then(|s| s.find('%'))
            .map_or(rest.len(), |i| delim_at.saturating_add(i));
        pairs.push((
            rest.get(key_at..key_end).unwrap_or(""),
            rest.get(delim_at..delim_end).unwrap_or(""),
        ));
        from = delim_end;
    }
    // ALLOC: one name a pattern, bounded by the definition.
    (leading.to_owned(), pairs)
}

pub(super) fn compile(name: &str, config: &Json) -> Result<Dissect, String> {
    allow(
        name,
        config,
        &["field", "pattern", "append_separator", "ignore_missing"],
    )?;
    let need = |key: &str| -> Result<String, String> {
        text(config, key)
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            .map(str::to_owned)
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            .ok_or_else(|| format!("[{key}] required property is missing for processor [{name}]"))
    };
    let field = need("field")?;
    let pattern = need("pattern")?;
    let separator = match config.get("append_separator") {
        // ALLOC: one small value, bounded by the definition or the line.
        None => String::new(),
        Some(Json::Str(s)) => s.clone(), // ALLOC: one string a definition.
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        Some(_) => return Err("[append_separator] property isn't a string".to_owned()),
    };
    let (leading, raw) = split_pattern(&pattern);
    let mut pairs = Vec::with_capacity(raw.len()); // ALLOC: one pair a key, bounded by the definition.
    for (k, d) in raw {
        // ALLOC: one delimiter a key, bounded by the definition.
        pairs.push((parse_key(k)?, d.to_owned()));
    }
    let mut names: Vec<&str> = pairs
        .iter()
        .filter(|(k, _)| !k.skip)
        .map(|(k, _)| k.name.as_str())
        .collect(); // ALLOC: one name a key, bounded by the definition.
    names.sort_unstable();
    names.dedup();
    let max_results = names.len();
    if pairs.is_empty() || max_results == 0 {
        return Err(pattern_error(
            &pattern,
            "Unable to find any keys or delimiters.",
        ));
    }
    let appended: Vec<String> = pairs
        .iter()
        .filter(|(k, _)| matches!(k.modifier, Modifier::Append | Modifier::AppendOrder))
        .map(|(k, _)| k.name.clone())
        .collect(); // ALLOC: one name a key, bounded by the definition.
    for (k, _) in &mut pairs {
        if k.modifier == Modifier::None && appended.contains(&k.name) {
            k.modifier = Modifier::Append;
        }
    }
    references(&pattern, &pairs)?;
    Ok(Dissect {
        field,
        pattern,
        separator,
        ignore_missing: flag(config, "ignore_missing", false)?,
        leading,
        pairs,
        max_results,
    })
}

/// Every `*name` has exactly one `&name` beside it, as Java requires.
fn references(pattern: &str, pairs: &[(Key, String)]) -> Result<(), String> {
    for (key, _) in pairs {
        if !matches!(key.modifier, Modifier::FieldName | Modifier::FieldValue) {
            continue;
        }
        let of = |m: Modifier| {
            pairs
                .iter()
                .filter(|(k, _)| k.modifier == m && k.name == key.name)
                .count()
        };
        let others = pairs
            .iter()
            .filter(|(k, _)| {
                matches!(k.modifier, Modifier::FieldName | Modifier::FieldValue)
                    && k.name == key.name
            })
            .count();
        if others != 2 || of(Modifier::FieldName) != 1 || of(Modifier::FieldValue) != 1 {
            return Err(pattern_error(
                pattern,
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                &format!(
                    "Found invalid key/reference associations: '{}' Please ensure each '*<key>' is matched with a matching '&<key>",
                    vec![key.name.as_str(); others].join(",")
                ),
            ));
        }
    }
    Ok(())
}

/// What a parse has found so far (`DissectMatch`).
struct Found<'a> {
    dissect: &'a Dissect,
    matches: usize,
    implicit: i32,
    simple: Vec<(String, String)>,
    refs: Vec<(String, Option<String>, Option<String>)>,
    appends: Vec<(String, Vec<(i32, String)>)>,
}

impl Found<'_> {
    fn add(&mut self, key: &Key, value: String) {
        self.matches = self.matches.saturating_add(1);
        if key.skip {
            return;
        }
        let name = &key.name;
        match key.modifier {
            Modifier::None => replace(&mut self.simple, name, value),
            Modifier::Append | Modifier::AppendOrder => {
                let order = if key.modifier == Modifier::Append {
                    let o = self.implicit;
                    self.implicit = self.implicit.saturating_add(1);
                    o
                } else {
                    key.order
                };
                let at = match self.appends.iter().position(|(n, _)| n == name) {
                    Some(i) => i,
                    None => {
                        // ALLOC: one entry a distinct append name, at most one a key.
                        self.appends.push((name.clone(), Vec::new()));
                        self.appends.len().saturating_sub(1)
                    }
                };
                if let Some((_, values)) = self.appends.get_mut(at) {
                    values.push((order, value)); // ALLOC: one value a matched key.
                }
            }
            Modifier::FieldName | Modifier::FieldValue => {
                let at = match self.refs.iter().position(|(n, _, _)| n == name) {
                    Some(i) => i,
                    None => {
                        // ALLOC: one entry a reference name, at most one a key.
                        self.refs.push((name.clone(), None, None));
                        self.refs.len().saturating_sub(1)
                    }
                };
                if let Some(entry) = self.refs.get_mut(at) {
                    if key.modifier == Modifier::FieldName {
                        entry.1 = Some(value);
                    } else {
                        entry.2 = Some(value);
                    }
                }
            }
            Modifier::NamedSkip => {}
        }
    }

    /// The results, or `None` when the match was not whole and valid.
    fn results(self) -> Option<Vec<(String, String)>> {
        if self.matches != self.dissect.pairs.len() {
            return None;
        }
        let mut out = self.simple; // ALLOC: moved, not copied.
        for (_, k, v) in self.refs {
            if let (Some(k), Some(v)) = (k, v) {
                replace(&mut out, &k, v);
            }
        }
        for (name, mut values) in self.appends {
            values.sort_by_key(|(order, _)| *order);
            let joined = values
                .into_iter()
                .map(|(_, v)| v)
                .collect::<Vec<_>>() // ALLOC: one list a append name, at most one value a key.
                .join(&self.dissect.separator);
            replace(&mut out, &name, joined);
        }
        (out.len() == self.dissect.max_results).then_some(out)
    }
}

/// `Map.put`: a later value for a name replaces the earlier.
fn replace(into: &mut Vec<(String, String)>, name: &str, value: String) {
    match into.iter_mut().find(|(n, _)| n == name) {
        Some(slot) => slot.1 = value,
        None => into.push((name.to_owned(), value)), // ALLOC: one entry a result.
    }
}

fn text_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned() // ALLOC: one value, at most the input.
}

/// Whether `delimiter` starts at `at` in `input`.
fn at_delimiter(input: &[u8], at: usize, delimiter: &[u8]) -> bool {
    input
        .get(at..)
        .is_some_and(|rest| rest.starts_with(delimiter))
}

impl Dissect {
    /// `DissectParser.parse`.
    fn parse(&self, source: &str) -> Result<Vec<(String, String)>, String> {
        let mut found = Found {
            dissect: self,
            matches: 0,
            implicit: -1000,
            // ALLOC: one small value, bounded by the definition or the line.
            simple: Vec::new(),
            // ALLOC: one small value, bounded by the definition or the line.
            refs: Vec::new(),
            // ALLOC: one small value, bounded by the definition or the line.
            appends: Vec::new(),
        };
        let lead = self.leading.encode_utf16().count();
        if source.encode_utf16().count() > lead && source.starts_with(&self.leading) {
            self.walk(source.as_bytes(), lead, &mut found);
        }
        found.results().ok_or_else(|| {
            // ALLOC: one message.
            format!(
                "Unable to find match for dissect pattern: {} against source: {source}",
                self.pattern
            )
        })
    }

    fn walk(&self, input: &[u8], lead: usize, found: &mut Found<'_>) {
        let mut pairs = self.pairs.iter();
        let Some((first, first_delimiter)) = pairs.next() else {
            return;
        };
        let mut key = first;
        let mut delimiter = first_delimiter.as_bytes();
        let mut i = lead;
        let mut value_start = lead;
        while input.get(i).is_some() {
            if !delimiter.is_empty() && at_delimiter(input, i, delimiter) {
                found.add(key, text_of(input.get(value_start..i).unwrap_or(&[])));
                i = i.saturating_add(delimiter.len());
                // Consecutive delimiters (a,,,,d,e).
                while at_delimiter(input, i, delimiter) {
                    i = i.saturating_add(delimiter.len());
                    if !key.skip_right {
                        let Some((next, _)) = pairs.next() else {
                            break;
                        };
                        key = next;
                        // ALLOC: one small value, bounded by the definition or the line.
                        found.add(key, String::new());
                    }
                }
                let Some((next, next_delimiter)) = pairs.next() else {
                    break;
                };
                key = next;
                delimiter = next_delimiter.as_bytes();
                value_start = i;
            } else {
                i = i.saturating_add(1);
            }
        }
        if found.matches != self.pairs.len() && delimiter.is_empty() {
            found.add(key, text_of(input.get(value_start..).unwrap_or(&[])));
        }
    }
}

pub(super) fn run(d: &Dissect, doc: &mut Json) -> Result<(), String> {
    let path = &d.field;
    let line = match find(doc, path) {
        None if d.ignore_missing => return Ok(()),
        None => return Err(missing(path)),
        Some(Json::Null) if d.ignore_missing => return Ok(()),
        // ALLOC: one message.
        Some(Json::Null) => return Err(format!("field [{path}] is null, cannot process it.")),
        // ALLOC: one copy of the line, at most the body limit.
        Some(Json::Str(s)) => s.clone(),
        Some(other) => {
            // ALLOC: one message.
            return Err(format!(
                "field [{path}] of type [{}] cannot be cast to [java.lang.String]",
                kind(other)
            ));
        }
    };
    for (name, value) in d.parse(&line)? {
        put(doc, &name, Json::Str(value))?;
    }
    Ok(())
}
