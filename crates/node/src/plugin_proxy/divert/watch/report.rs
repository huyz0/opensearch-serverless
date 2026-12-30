//! What a health check found, as its register keeps it and as
//! `_cluster/health` shows it under `serverless_warnings`.

use oss_doc::mapping::json::{Json, parse, write_str};

/// The most names a warning keeps; the count is exact past it.
pub(crate) const MAX_NAMES: usize = 256;
/// The most bytes of names a warning keeps, so the register's six kinds
/// fit it.
pub(crate) const NAME_BYTES: usize = 9 << 10;
/// The most names a warning shows in `_cluster/health`.
pub(crate) const SHOWN_NAMES: usize = 10;
/// The most bytes a reason takes, cut past it.
const MAX_REASON_BYTES: usize = 1 << 10;
/// The register's format; a register of another format is not read.
const FORMAT: &str = "1";

/// One kind of warning: how many names, and the first of them by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Kind {
    /// How many names it holds.
    pub count: u64,
    /// The first [`MAX_NAMES`] of them, sorted.
    pub names: Vec<String>,
}

impl Kind {
    /// The kind holding `names`, sorted, the first of them kept up to
    /// [`MAX_NAMES`] names and [`NAME_BYTES`] bytes.
    pub(crate) fn of(mut names: Vec<String>) -> Self {
        names.sort_unstable();
        names.dedup();
        let count = u64::try_from(names.len()).unwrap_or(u64::MAX);
        let mut bytes = 0_usize;
        let kept = names
            .iter()
            .take(MAX_NAMES)
            .take_while(|name| {
                bytes = bytes.saturating_add(name.len());
                bytes <= NAME_BYTES
            })
            .count();
        names.truncate(kept);
        Self { count, names }
    }

    fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// What a check found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Report {
    /// The node that checked.
    pub owner: String,
    /// When the warnings last changed, on the checking node's clock.
    pub changed_millis: i64,
    /// Names both the catalog and the stock cluster hold, with no release
    /// of the name recorded.
    pub shadowed: Kind,
    /// Hybrid indices still listed in the stock cluster past
    /// `serverless.stock.placeholder_warn_seconds`.
    pub placeholders: Kind,
    /// Names whose release is stuck, or whose runner's claim lapsed past
    /// the grace with no takeover.
    pub stuck: Kind,
    /// Release fence templates in the stock cluster no live release holds.
    pub fences: Kind,
    /// Stock indices carrying a release mark no live release set.
    pub marks: Kind,
    /// Stock indices with a default pipeline, reported while
    /// `serverless.stock.forward_default_pipeline` forwards writes to them.
    pub pipelines: Kind,
    /// Why the last check could not finish, when it could not.
    pub failed: Option<String>,
}

impl Report {
    /// Whether it says the same as `other`, whoever checked and when.
    pub(crate) fn same_warnings(&self, other: &Self) -> bool {
        self.kind_list() == other.kind_list() && self.failed == other.failed
    }

    /// Whether it warns of anything.
    pub(crate) fn warns(&self) -> bool {
        self.kind_list().iter().any(|(_, k)| !k.is_empty()) || self.failed.is_some()
    }

    /// Every kind with its key, in the order the register and health
    /// print them.
    fn kind_list(&self) -> [(&'static str, &Kind); 6] {
        [
            ("shadowed", &self.shadowed),
            ("placeholders", &self.placeholders),
            ("stuck_releases", &self.stuck),
            ("leftover_fences", &self.fences),
            ("stale_release_marks", &self.marks),
            ("default_pipelines", &self.pipelines),
        ]
    }

    /// The register's text.
    pub(crate) fn to_json(&self) -> String {
        // ALLOC: one register's text, at most MAX_NAMES names a kind.
        let mut out = String::with_capacity(256);
        out.push_str("{\"format\":");
        write_str(&mut out, FORMAT);
        out.push_str(",\"owner\":");
        write_str(&mut out, &self.owner);
        out.push_str(",\"changed_millis\":");
        out.push_str(&self.changed_millis.to_string());
        self.kinds(&mut out, MAX_NAMES);
        out.push('}');
        out
    }

    /// The `serverless_warnings` object of `_cluster/health`, without its
    /// key: the kinds that hold a name, each with its count and first
    /// [`SHOWN_NAMES`] names. `None` when it warns of nothing.
    pub(crate) fn health(&self) -> Option<String> {
        if !self.warns() {
            return None;
        }
        // ALLOC: one health answer's object, at most SHOWN_NAMES a kind.
        let mut out = String::with_capacity(128);
        out.push_str("{\"checked_by\":");
        write_str(&mut out, &self.owner);
        out.push_str(",\"changed_millis\":");
        out.push_str(&self.changed_millis.to_string());
        self.kinds(&mut out, SHOWN_NAMES);
        out.push('}');
        Some(out)
    }

    fn kinds(&self, out: &mut String, most: usize) {
        for (key, kind) in self.kind_list() {
            if kind.is_empty() {
                continue;
            }
            out.push_str(",\"");
            out.push_str(key);
            out.push_str("\":{\"count\":");
            out.push_str(&kind.count.to_string());
            out.push_str(",\"names\":[");
            for (i, name) in kind.names.iter().take(most).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(out, name);
            }
            out.push_str("]}");
        }
        if let Some(why) = &self.failed {
            out.push_str(",\"failed\":");
            write_str(out, cut(why));
        }
    }

    /// The report `text` holds.
    ///
    /// # Errors
    ///
    /// Text that is not a report of this format.
    pub(crate) fn parse(text: &[u8]) -> Result<Self, String> {
        let doc = parse(text).map_err(|e| format!("a health report is not JSON: {}", e.reason))?;
        if !matches!(doc.get("format"), Some(Json::Str(f)) if f == FORMAT) {
            return Err("a health report of another format".to_owned());
        }
        let owner = match doc.get("owner") {
            Some(Json::Str(s)) => s.clone(),
            _ => return Err("a health report names no owner".to_owned()),
        };
        let changed_millis = match doc.get("changed_millis") {
            Some(Json::Num(n)) => n.parse().map_err(|_| "a health report's time")?,
            _ => return Err("a health report has no time".to_owned()),
        };
        let failed = match doc.get("failed") {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        };
        Ok(Self {
            owner,
            changed_millis,
            shadowed: kind(doc.get("shadowed"))?,
            placeholders: kind(doc.get("placeholders"))?,
            stuck: kind(doc.get("stuck_releases"))?,
            fences: kind(doc.get("leftover_fences"))?,
            marks: kind(doc.get("stale_release_marks"))?,
            pipelines: kind(doc.get("default_pipelines"))?,
            failed,
        })
    }
}

fn kind(value: Option<&Json>) -> Result<Kind, String> {
    let Some(value) = value else {
        return Ok(Kind::default());
    };
    let count = match value.get("count") {
        Some(Json::Num(n)) => n.parse().map_err(|_| "a warning's count")?,
        _ => return Err("a warning has no count".to_owned()),
    };
    let names = match value.get("names") {
        // ALLOC: one name a kept name, at most MAX_NAMES.
        Some(Json::Arr(items)) => items
            .iter()
            .take(MAX_NAMES)
            .filter_map(|item| match item {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => return Err("a warning has no names".to_owned()),
    };
    Ok(Kind { count, names })
}

/// `why`, cut to [`MAX_REASON_BYTES`] on a character boundary.
fn cut(why: &str) -> &str {
    let mut end = why.len().min(MAX_REASON_BYTES);
    while !why.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    why.get(..end).unwrap_or_default()
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
