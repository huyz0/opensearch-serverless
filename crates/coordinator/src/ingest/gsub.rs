//! The `gsub` and `urldecode` processors, as `ingest-common`'s
//! `GsubProcessor` (`Pattern.matcher(value).replaceAll(replacement)`) and
//! `URLDecodeProcessor` (`URLDecoder.decode(value, UTF_8)`) run them
//! ([ingest-gsub-urldecode](../../../../docs/specs/ingest-gsub-urldecode/SPEC.md)).

use regex::Regex;

/// The longest `pattern` and `replacement` a stored definition may carry.
const TEXT_BYTES: usize = 4 << 10;
/// The most a compiled pattern may take.
const REGEX_BYTES: usize = 256 << 10;
/// The most bytes one `gsub` may write.
const OUT_BYTES: usize = 8 << 20;

/// One part of a parsed replacement, as `Matcher.appendReplacement` reads it.
#[derive(Debug, Clone)]
enum Piece {
    Text(String),
    Group(usize),
    /// A `${name}` reference: no group here is named (named groups are refused).
    Named(String),
}

/// A compiled `gsub`.
#[derive(Debug, Clone)]
pub(crate) struct Gsub {
    pattern: Regex,
    /// The replacement parsed, or why a match would fail on it.
    pieces: Result<Vec<Piece>, String>,
}

/// Compiles `pattern` and `replacement`; the replacement's faults are Java's
/// runtime ones, so they surface when a match is replaced.
pub(super) fn compile(pattern: &str, replacement: &str) -> Result<Gsub, String> {
    if pattern.len() > TEXT_BYTES || replacement.len() > TEXT_BYTES {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!(
            "[pattern] and [replacement] are at most {TEXT_BYTES} bytes"
        ));
    }
    let flagged = pattern
        .match_indices("(?")
        .any(|(i, _)| !pattern[i..].starts_with("(?:"));
    if flagged || pattern.contains("\\v") || pattern.contains("\\b") || pattern.contains("\\B") {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("[pattern] is not a pattern this node runs: inline flags, named groups, \\v and word boundaries differ from Java's".to_owned());
    }
    let regex = regex::RegexBuilder::new(pattern)
        .size_limit(REGEX_BYTES)
        .build()
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        .map_err(|e| format!("[pattern] Invalid regex pattern. {e}"))?;
    if regex.is_match("") {
        // Java also replaces an empty match beside a non-empty one, which this engine does not.
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err("[pattern] must not match the empty string".to_owned());
    }
    let groups = regex.captures_len().saturating_sub(1);
    Ok(Gsub {
        pieces: parse_replacement(replacement, groups),
        pattern: regex,
    })
}

/// `Matcher.appendReplacement`'s reading of `replacement` for a pattern of
/// `groups` groups: `\` escapes, `$n` takes more digits while the number stays
/// within the groups, `${name}` names a group.
fn parse_replacement(replacement: &str, groups: usize) -> Result<Vec<Piece>, String> {
    // ALLOC: the pieces of one replacement, bounded by TEXT_BYTES.
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(next) => text.push(next),
                // ALLOC: compiled once a pipeline a bulk; one short message.
                None => return Err("character to be escaped is missing".to_owned()),
            },
            '$' => {
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                match chars.peek().copied() {
                    Some('{') => {
                        chars.next();
                        // ALLOC: compiled once a pipeline a bulk; one short message.
                        let mut name = String::new();
                        loop {
                            match chars.next() {
                                Some('}') => break,
                                Some(n) if n.is_ascii_alphanumeric() => name.push(n),
                                _ => {
                                    return Err(
                                        // ALLOC: compiled once a pipeline a bulk; one short message.
                                        "named capturing group is missing trailing '}'".to_owned(),
                                    );
                                }
                            }
                        }
                        if name.is_empty() {
                            // ALLOC: compiled once a pipeline a bulk; one short message.
                            return Err("named capturing group has 0 length name".to_owned());
                        }
                        pieces.push(Piece::Named(name));
                    }
                    Some(d) if d.is_ascii_digit() => {
                        chars.next();
                        let mut number = d
                            .to_digit(10)
                            .map_or(0, |n| usize::try_from(n).unwrap_or(0));
                        if number > groups {
                            // ALLOC: one message.
                            return Err(format!("No group {number}"));
                        }
                        while let Some(next) = chars.peek().copied().filter(char::is_ascii_digit) {
                            let more = number.saturating_mul(10).saturating_add(
                                next.to_digit(10)
                                    .map_or(0, |n| usize::try_from(n).unwrap_or(0)),
                            );
                            if more > groups {
                                break;
                            }
                            number = more;
                            chars.next();
                        }
                        pieces.push(Piece::Group(number));
                    }
                    // ALLOC: compiled once a pipeline a bulk; one short message.
                    _ => return Err("Illegal group reference".to_owned()),
                }
            }
            other => text.push(other),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    Ok(pieces)
}

impl Gsub {
    /// `value` with every match replaced.
    pub(super) fn apply(&self, value: &str) -> Result<String, String> {
        // ALLOC: one replaced string, cut off at OUT_BYTES.
        let mut out = String::new();
        let mut last = 0;
        for caps in self.pattern.captures_iter(value) {
            let Some(whole) = caps.get(0) else { continue };
            let pieces = self.pieces.as_ref().map_err(Clone::clone)?;
            out.push_str(&value[last..whole.start()]);
            for piece in pieces {
                match piece {
                    Piece::Text(t) => out.push_str(t),
                    Piece::Group(n) => out.push_str(caps.get(*n).map_or("", |m| m.as_str())),
                    // ALLOC: one message.
                    Piece::Named(name) => return Err(format!("No group with name {{{name}}}")),
                }
            }
            last = whole.end();
            if out.len() > OUT_BYTES {
                // ALLOC: one message.
                return Err(format!("the replaced text is over {OUT_BYTES} bytes"));
            }
        }
        out.push_str(&value[last..]);
        Ok(out)
    }
}

/// `URLDecoder.decode(value, UTF_8)`: `+` is a space, `%XX` a byte, and bytes
/// that are not UTF-8 become U+FFFD.
pub(super) fn url_decode(value: &str) -> Result<String, String> {
    // ALLOC: one decoded value, never longer than the source.
    let mut out: Vec<u8> = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'+' => out.push(b' '),
            b'%' => {
                let (Some(high), Some(low)) = (bytes.next(), bytes.next()) else {
                    // ALLOC: one message.
                    return Err("URLDecoder: Incomplete trailing escape (%) pattern".to_owned());
                };
                let pair = [high, low];
                let hex = std::str::from_utf8(&pair)
                    .ok()
                    .filter(|_| pair.iter().all(u8::is_ascii_hexdigit))
                    .and_then(|p| u8::from_str_radix(p, 16).ok());
                let Some(byte) = hex else {
                    // ALLOC: one message.
                    return Err(format!(
                        "URLDecoder: Illegal hex characters in escape (%) pattern - Error at index 0 in: \"{}\"",
                        String::from_utf8_lossy(&pair)
                    ));
                };
                out.push(byte);
            }
            other => out.push(other),
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}
