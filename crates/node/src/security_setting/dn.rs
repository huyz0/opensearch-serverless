//! Certificate DNs written in settings: a list split on unescaped `;`, each entry checked to be
//! exactly as the edge prints a subject (Java's `X500Principal.getName()`), so a listed DN can
//! be compared byte for byte with a vouched one
//! ([ADR 0144](../../../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)).

/// The setting value of `OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE` that names certificate
/// users by their whole subject DN.
pub const DN_MODE: &str = "DN";

/// The longest DN the edge sends, in bytes.
const MAX_DN_BYTES: usize = 512;

/// The attribute types the edge prints by keyword.
const KEYWORDS: [&str; 9] = ["CN", "C", "L", "ST", "STREET", "O", "OU", "DC", "UID"];
/// The object identifiers of [`KEYWORDS`], which the edge never prints in dotted form.
const KEYWORD_OIDS: [&str; 9] = [
    "2.5.4.3",
    "2.5.4.6",
    "2.5.4.7",
    "2.5.4.8",
    "2.5.4.9",
    "2.5.4.10",
    "2.5.4.11",
    "0.9.2342.19200300.100.1.25",
    "0.9.2342.19200300.100.1.1",
];

/// `value` split on each `;` not escaped by `\`, entries trimmed, empty ones dropped.
#[must_use]
pub fn split_list(value: &str) -> Vec<&str> {
    // ALLOC: one slice per listed entry, read once at start.
    let mut out = Vec::new();
    let (mut start, mut escaped) = (0, false);
    for (i, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            ';' => {
                out.push(&value[start..i]);
                start = i.saturating_add(1);
            }
            _ => {}
        }
    }
    out.push(&value[start..]);
    out.into_iter()
        .map(|s| s.trim_matches(|c| c == ' ' || c == '\t'))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Whether `dn` is a DN exactly as the edge prints one: RDNs split on unescaped `,`, values
/// on unescaped `+`, each `type=value` with a keyword type or a dotted OID that has none, a
/// value either `#` and lowercase hex or escaped as Java escapes it, no control or
/// line-separator character, at most 512 bytes.
#[must_use]
pub fn is_printed(dn: &str) -> bool {
    !dn.is_empty()
        && dn.len() <= MAX_DN_BYTES
        && !dn
            .chars()
            .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
        && split(dn, ',').iter().all(|rdn| {
            split(rdn, '+')
                .iter()
                .all(|atv| atv.split_once('=').is_some_and(|(t, v)| ty(t) && value(v)))
        })
}

/// `s` split on each `sep` not escaped by `\`.
fn split(s: &str, sep: char) -> Vec<&str> {
    // ALLOC: one slice per part of a listed DN, read once at start.
    let mut out = Vec::new();
    let (mut start, mut escaped) = (0, false);
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            c if c == sep => {
                out.push(&s[start..i]);
                start = i.saturating_add(c.len_utf8());
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Whether `t` is an attribute type as the edge prints it.
fn ty(t: &str) -> bool {
    if KEYWORDS.contains(&t) {
        return true;
    }
    let arcs_ok = t.split('.').count() >= 2
        && t.split('.').all(|arc| {
            !arc.is_empty()
                && arc.bytes().all(|b| b.is_ascii_digit())
                && (arc == "0" || !arc.starts_with('0'))
        });
    arcs_ok && !KEYWORD_OIDS.contains(&t)
}

/// Whether `v` is a value as the edge prints it.
fn value(v: &str) -> bool {
    if let Some(hex) = v.strip_prefix('#') {
        return hex.len() >= 4
            && hex.len().is_multiple_of(2)
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    }
    unescape(v).is_some_and(|raw| {
        // ALLOC: one value of a listed DN, read once at start.
        let mut again = String::with_capacity(v.len());
        escape(&raw, &mut again);
        again == v
    })
}

/// The raw value of an escaped `v`: `\` before one character keeps that character, `\00` is
/// NUL; any other escape, or a `\` at the end, is not a printed value.
fn unescape(v: &str) -> Option<String> {
    // ALLOC: one value of a listed DN, read once at start.
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '0' => {
                if chars.next()? != '0' {
                    return None;
                }
                out.push('\0');
            }
            e @ (',' | '=' | '+' | '<' | '>' | '#' | ';' | '"' | '\\' | ' ') => out.push(e),
            _ => return None,
        }
    }
    Some(out)
}

/// `value` with the edge's (Java's) escapes; the same rules as `oss-edge`'s printer, both
/// pinned by `fixtures/x500-names/names.tsv`.
fn escape(value: &str, out: &mut String) {
    let edge = |c: char| c == ' ' || c == '\r';
    let total = value.chars().count();
    let trail_from = total.saturating_sub(value.chars().rev().take_while(|c| edge(*c)).count());
    let mut in_lead = true;
    for (i, c) in value.chars().enumerate() {
        in_lead = in_lead && edge(c);
        match c {
            ',' | '=' | '+' | '<' | '>' | '#' | ';' | '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\0' => out.push_str("\\00"),
            c if edge(c) && (in_lead || i >= trail_from) => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
}

#[cfg(test)]
#[path = "dn_tests.rs"]
mod tests;
