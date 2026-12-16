//! Turns a grok expression into the Oniguruma pattern it stands for, as
//! `Grok.toRegex` of the `grok` library does, and holds the pattern bank the
//! `grok` processor starts from ([ingest-grok](../../../../docs/specs/ingest-grok/SPEC.md)).

use std::collections::HashMap;
use std::sync::OnceLock;

/// The pattern files of the library, as `libs/grok` ships them.
const FILES: &[&str] = &[
    include_str!("patterns/aws"),
    include_str!("patterns/bacula"),
    include_str!("patterns/bind"),
    include_str!("patterns/bro"),
    include_str!("patterns/exim"),
    include_str!("patterns/firewalls"),
    include_str!("patterns/grok-patterns"),
    include_str!("patterns/haproxy"),
    include_str!("patterns/java"),
    include_str!("patterns/junos"),
    include_str!("patterns/linux-syslog"),
    include_str!("patterns/maven"),
    include_str!("patterns/mcollective-patterns"),
    include_str!("patterns/mongodb"),
    include_str!("patterns/nagios"),
    include_str!("patterns/postgresql"),
    include_str!("patterns/rails"),
    include_str!("patterns/redis"),
    include_str!("patterns/ruby"),
    include_str!("patterns/squid"),
];

/// The most references one expression may expand, over every nesting.
const MAX_REFERENCES: usize = 10_000;
/// The deepest nesting of references.
const MAX_DEPTH: usize = 500;
/// The most bytes the expanded pattern may take.
const MAX_PATTERN_BYTES: usize = 256 << 10;

/// The built-in patterns, by name.
pub(super) fn builtin() -> &'static HashMap<&'static str, &'static str> {
    static BANK: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    BANK.get_or_init(|| {
        FILES
            .iter()
            .flat_map(|file| file.lines())
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    return None;
                }
                let at = line.find(char::is_whitespace)?;
                let (name, rest) = line.split_at(at);
                Some((name, rest.trim_start()))
            })
            // ALLOC: built once a process; the pattern files are fixed (about 313 entries).
            .collect()
    })
}

/// One capture of an expanded expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Label {
    /// The field the capture is stored in.
    pub(super) name: String,
    /// The type the text is converted to: `int`, `long`, `float`, `double`,
    /// `boolean`, or anything else for a string.
    pub(super) kind: String,
}

/// An expression turned into a pattern.
pub(super) struct Expanded {
    pub(super) pattern: String,
    /// The label of each generated group name, by the number in the name.
    pub(super) labels: Vec<Label>,
}

/// The prefix of the group names the expansion generates.
pub(super) const GROUP: &str = "ossgrok_";

/// Where the expansion stands.
struct Walk<'a> {
    bank: &'a dyn Fn(&str) -> Option<&'a str>,
    out: String,
    labels: Vec<Label>,
    /// The reference texts already given a group, so a repeated one shares it.
    seen: HashMap<String, usize>,
    references: usize,
    /// The patterns being expanded, outermost first.
    stack: Vec<String>,
}

/// Expands `expression` against `bank`.
///
/// # Errors
///
/// A pattern name the bank lacks, a circular reference, a nesting or an
/// expansion over the limits.
pub(super) fn expand<'a>(
    expression: &str,
    bank: &'a dyn Fn(&str) -> Option<&'a str>,
) -> Result<Expanded, String> {
    let mut walk = Walk {
        bank,
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        out: String::new(),
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        labels: Vec::new(),
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        seen: HashMap::new(),
        references: 0,
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        stack: Vec::new(),
    };
    walk.text(expression)?;
    Ok(Expanded {
        pattern: walk.out,
        labels: walk.labels,
    })
}

/// A `%{NAME[:sub][=definition]}` reference at the start of `text`:
/// the name, the optional sub-name, and the bytes it spans.
fn reference(text: &str) -> Option<(&str, Option<&str>, usize)> {
    let body = text.strip_prefix("%{")?;
    let name_len = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || ('A'..='z').contains(&c)))
        .unwrap_or(body.len());
    if name_len == 0 {
        return None;
    }
    let (name, mut rest) = body.split_at(name_len);
    let mut sub = None;
    if let Some(after) = rest.strip_prefix(':') {
        let len = after
            .find(|c: char| {
                !(c.is_alphanumeric() || matches!(c, '@' | '[' | ']' | '_' | ':' | '.' | '-'))
            })
            .unwrap_or(after.len());
        if len > 0 {
            sub = Some(after.split_at(len).0);
            rest = after.split_at(len).1;
        }
    }
    if let Some(after) = rest.strip_prefix('=') {
        let len = after.find(['{', '}']).unwrap_or(after.len());
        if len == 0 {
            return None;
        }
        rest = after.split_at(len).1;
    }
    rest.strip_prefix('}')?;
    let used = text.len().saturating_sub(rest.len()).saturating_add(1);
    Some((name, sub, used))
}

impl<'a> Walk<'a> {
    fn text(&mut self, text: &str) -> Result<(), String> {
        let mut at = 0;
        while let Some(found) = text.get(at..).and_then(|t| t.find("%{")) {
            let start = at.saturating_add(found);
            let Some(tail) = text.get(start..) else { break };
            let Some((name, sub, used)) = reference(tail) else {
                // Not a reference: the two bytes stay as written.
                let next = start.saturating_add(2);
                self.push(text.get(at..next).unwrap_or_default())?;
                at = next;
                continue;
            };
            self.push(text.get(at..start).unwrap_or_default())?;
            self.reference(name, sub)?;
            at = start.saturating_add(used);
        }
        self.push(text.get(at..).unwrap_or_default())
    }

    fn push(&mut self, part: &str) -> Result<(), String> {
        if self.out.len().saturating_add(part.len()) > MAX_PATTERN_BYTES {
            // ALLOC: compile error path; one message.
            return Err(format!(
                "the expanded pattern is over {MAX_PATTERN_BYTES} bytes"
            ));
        }
        self.out.push_str(part);
        Ok(())
    }

    fn reference(&mut self, name: &str, sub: Option<&str>) -> Result<(), String> {
        self.references = self.references.saturating_add(1);
        if self.references > MAX_REFERENCES {
            // ALLOC: compile-time expansion; bounded by MAX_REFERENCES and MAX_PATTERN_BYTES.
            return Err("Can not convert grok patterns to regular expression".to_owned());
        }
        let Some(pattern) = (self.bank)(name) else {
            // ALLOC: compile error path; one message.
            return Err(format!(
                "Unable to find pattern [{name}] in Grok's pattern dictionary"
            ));
        };
        // ALLOC: compile-time expansion; bounded by MAX_REFERENCES and MAX_PATTERN_BYTES.
        if pattern.contains(&format!("%{{{name}}}")) || pattern.contains(&format!("%{{{name}:")) {
            // ALLOC: compile error path; one message.
            return Err(format!("circular reference in pattern back [{name}]"));
        }
        if let Some(from) = self.stack.iter().position(|s| s == name) {
            let current = self.stack.last().map_or(name, String::as_str);
            let body = (self.bank)(current).unwrap_or_default();
            let path = self.stack.get(from..).unwrap_or_default();
            // ALLOC: compile error path; one message.
            let mut why = format!(
                "circular reference in pattern [{current}][{body}] back to pattern [{name}]"
            );
            if path.len() > 1 {
                // ALLOC: compile error path; one message.
                why.push_str(&format!(" via patterns [{}]", path.join("=>")));
            }
            return Err(why);
        }
        if self.stack.len() >= MAX_DEPTH {
            // ALLOC: compile error path; one message.
            return Err(format!(
                "Pattern references exceeded maximum depth of {MAX_DEPTH}"
            ));
        }
        // ALLOC: bounded by MAX_DEPTH names, each at most one pattern name of the expression.
        self.stack.push(name.to_owned());
        if let Some(sub) = sub {
            let group = self.group(&format!("{name}:{sub}"));
            // ALLOC: compile-time expansion; bounded by MAX_REFERENCES and MAX_PATTERN_BYTES.
            self.push(&format!("(?<{GROUP}{group}>"))?;
            self.text(pattern)?;
            self.push(")")?;
        } else {
            self.push("(?:")?;
            self.text(pattern)?;
            self.push(")")?;
        }
        self.stack.pop();
        Ok(())
    }

    /// The group number for the reference text `whole` (`PAT:sub[:type]`).
    fn group(&mut self, whole: &str) -> usize {
        if let Some(n) = self.seen.get(whole) {
            return *n;
        }
        // ALLOC: compile-time expansion; bounded by MAX_REFERENCES and MAX_PATTERN_BYTES.
        let mut parts: Vec<&str> = whole.split(':').collect();
        while parts.len() > 1 && parts.last().is_some_and(|p| p.is_empty()) {
            parts.pop();
        }
        let name = parts.get(1).or(parts.first()).copied().unwrap_or_default();
        let kind = if parts.len() == 3 {
            parts.get(2).copied().unwrap_or_default()
        } else {
            ""
        };
        let n = self.labels.len();
        // ALLOC: one label a distinct capture of the expression; bounded by MAX_REFERENCES.
        self.labels.push(Label {
            name: name.to_owned(),
            kind: kind.to_owned(),
        });
        // ALLOC: one entry a distinct capture of the expression; bounded by MAX_REFERENCES.
        self.seen.insert(whole.to_owned(), n);
        n
    }
}
