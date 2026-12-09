//! The grammar of one `masked_fields` entry, shared by the node that checks a
//! stored role and the reader that masks a returned source.
//!
//! An entry is `field`, `field::ALGORITHM` or `field::/regex/::replacement`.
//! The field is a dotted path that may hold `*` and `?`. Parsing is syntactic:
//! compiling the regex is the caller's, under the limits here.

/// The longest regex, in bytes.
pub const MAX_PATTERN_BYTES: usize = 256;
/// The longest replacement, in bytes.
pub const MAX_REPLACEMENT_BYTES: usize = 256;
/// The most entries one permission may hold.
pub const MAX_ENTRIES: usize = 100;
/// The compiled size limit of one regex, in bytes.
pub const REGEX_SIZE_LIMIT: usize = 256 * 1024;

/// How a masked value is rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// BLAKE2b-256 over the salt then the value: the default.
    Blake2b,
    /// SHA-224 over the salt then the value.
    Sha224,
    /// SHA-256 over the salt then the value.
    Sha256,
    /// SHA-384 over the salt then the value.
    Sha384,
    /// SHA-512 over the salt then the value.
    Sha512,
}

/// What an entry does to a field's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<'a> {
    /// Replace the value by its digest.
    Digest(Algorithm),
    /// Replace every match of `pattern` in the value's text by `replacement`.
    Regex {
        /// The regex source.
        pattern: &'a str,
        /// The replacement text (`$1` names a group).
        replacement: &'a str,
    },
}

/// One parsed entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry<'a> {
    /// The field path pattern (`*` any run, `?` one character).
    pub field: &'a str,
    /// What is done to its value.
    pub action: Action<'a>,
}

/// The algorithm named `name` (case and `-` ignored), if supported.
#[must_use]
pub fn algorithm(name: &str) -> Option<Algorithm> {
    let key: String = name
        .chars()
        .filter(|c| *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    match key.as_str() {
        "BLAKE2B" | "BLAKE2B256" => Some(Algorithm::Blake2b),
        "SHA224" => Some(Algorithm::Sha224),
        "SHA256" => Some(Algorithm::Sha256),
        "SHA384" => Some(Algorithm::Sha384),
        "SHA512" => Some(Algorithm::Sha512),
        _ => None,
    }
}

/// The field part of an entry, without parsing the rest.
#[must_use]
pub fn field_of(entry: &str) -> &str {
    entry.split_once("::").map_or(entry, |(f, _)| f)
}

/// Reads `entry`; `None` for an empty field, an unknown algorithm, or a regex
/// form that is malformed or over the limits.
#[must_use]
pub fn parse(entry: &str) -> Option<Entry<'_>> {
    let Some((field, rest)) = entry.split_once("::") else {
        return (!entry.is_empty()).then_some(Entry {
            field: entry,
            action: Action::Digest(Algorithm::Blake2b),
        });
    };
    if field.is_empty() {
        return None;
    }
    if let Some(body) = rest.strip_prefix('/') {
        let (pattern, replacement) = body.rsplit_once("/::")?;
        if pattern.is_empty()
            || pattern.len() > MAX_PATTERN_BYTES
            || replacement.len() > MAX_REPLACEMENT_BYTES
        {
            return None;
        }
        return Some(Entry {
            field,
            action: Action::Regex {
                pattern,
                replacement,
            },
        });
    }
    Some(Entry {
        field,
        action: Action::Digest(algorithm(rest)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_name_is_the_default_digest() {
        let e = parse("ssn").expect("parses");
        assert_eq!(e.field, "ssn");
        assert_eq!(e.action, Action::Digest(Algorithm::Blake2b));
    }

    #[test]
    fn algorithms_ignore_case_and_dashes() {
        assert_eq!(
            parse("a::SHA-256").map(|e| e.action),
            Some(Action::Digest(Algorithm::Sha256))
        );
        assert_eq!(
            parse("a::sha512").map(|e| e.action),
            Some(Action::Digest(Algorithm::Sha512))
        );
        assert!(parse("a::MD5").is_none());
        assert!(parse("a::").is_none());
    }

    #[test]
    fn a_regex_entry_splits_at_the_last_closing_marker() {
        let e = parse(r"card::/\d{4}$/::XXXX").expect("parses");
        assert_eq!(e.field, "card");
        assert_eq!(
            e.action,
            Action::Regex {
                pattern: r"\d{4}$",
                replacement: "XXXX"
            }
        );
        // The replacement may be empty, and the pattern may hold `::`.
        let e = parse("a::/x::y/::").expect("parses");
        assert_eq!(
            e.action,
            Action::Regex {
                pattern: "x::y",
                replacement: ""
            }
        );
    }

    #[test]
    fn malformed_and_oversized_entries_are_refused() {
        for bad in ["", "::SHA-256", "a::/x/", "a::/::y", "a::/x"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        let long = format!("a::/{}/::z", "x".repeat(MAX_PATTERN_BYTES + 1));
        assert!(parse(&long).is_none());
        let long = format!("a::/x/::{}", "z".repeat(MAX_REPLACEMENT_BYTES + 1));
        assert!(parse(&long).is_none());
    }

    #[test]
    fn the_field_is_found_without_parsing_the_rest() {
        assert_eq!(field_of("a.b::SHA-256"), "a.b");
        assert_eq!(field_of("a.*"), "a.*");
    }
}
