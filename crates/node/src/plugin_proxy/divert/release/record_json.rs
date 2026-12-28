//! A release record's JSON: what [`Record::to_json`] writes and
//! [`Record::parse`] reads.

use oss_doc::mapping::json::{Json, parse, write_str};

use super::{Record, Step};

/// The most bytes a reason takes in a record, escaped; a longer one is cut.
pub(super) const MAX_REASON_BYTES: usize = 4 << 10;

/// The record's format; a record of another format is not read.
const FORMAT: &str = "1";

impl Record {
    /// The record as JSON.
    pub fn to_json(&self) -> String {
        // ALLOC: one record's text, the size of its fields; written only
        // when it fits MAX_RECORD_BYTES.
        let mut out = String::with_capacity(256);
        for (key, value) in [
            ("{\"format\":", FORMAT),
            (",\"name\":", &self.name),
            (",\"uuid\":", &self.uuid),
            (",\"id\":", &self.id),
            (",\"stock_base\":", &self.stock_base),
            (",\"step\":", self.step.name()),
            (",\"runner\":", &self.runner),
        ] {
            out.push_str(key);
            write_str(&mut out, value);
        }
        for (key, value) in [(",\"reason\":", &self.reason), (",\"stuck\":", &self.stuck)] {
            if let Some(value) = value {
                out.push_str(key);
                write_str(&mut out, cut(value));
            }
        }
        if let Some([mapping, settings, aliases]) = self.versions {
            // ALLOC: one short line of numbers.
            out.push_str(&format!(",\"versions\":[{mapping},{settings},{aliases}]"));
        }
        // ALLOC: one short line of numbers.
        out.push_str(&format!(
            ",\"landed\":{},\"takeovers\":{},\"started_millis\":{},\"expires_millis\":{}}}",
            self.landed, self.takeovers, self.started_millis, self.expires_millis
        ));
        out
    }

    /// The record `text` holds.
    ///
    /// # Errors
    ///
    /// Text that is not a record of this format.
    pub fn parse(text: &[u8]) -> Result<Self, String> {
        let doc = parse(text).map_err(|e| format!("a release record is not JSON: {}", e.reason))?;
        let text_of = |key: &str| match doc.get(key) {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let need = |key: &str| {
            // ALLOC: error path; one message.
            text_of(key).ok_or_else(|| format!("a release record has no [{key}]"))
        };
        let number = |key: &str| {
            match doc.get(key) {
                Some(Json::Num(n)) => n.parse::<u64>().ok(),
                _ => None,
            }
            // ALLOC: error path; one message.
            .ok_or_else(|| format!("a release record has no [{key}]"))
        };
        let small = |key: &str| {
            // ALLOC: error path; one message.
            u32::try_from(number(key)?).map_err(|_| format!("[{key}] is out of range"))
        };
        let format = need("format")?;
        if format != FORMAT {
            return Err(format!("a release record of format [{format}] is not read"));
        }
        let step = need("step")?;
        Ok(Self {
            name: need("name")?,
            uuid: need("uuid")?,
            id: need("id")?,
            stock_base: need("stock_base")?,
            versions: versions(doc.get("versions"))?,
            step: Step::of(&step)
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("a release record has an unknown step [{step}]"))?,
            landed: small("landed")?,
            runner: need("runner")?,
            takeovers: small("takeovers")?,
            started_millis: number("started_millis")?,
            expires_millis: number("expires_millis")?,
            reason: text_of("reason"),
            stuck: text_of("stuck"),
        })
    }
}

fn versions(value: Option<&Json>) -> Result<Option<[i64; 3]>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let read = |n: &Json| match n {
        Json::Num(n) => n.parse::<i64>().ok(),
        _ => None,
    };
    match value {
        Json::Arr(items) => match items.as_slice() {
            [a, b, c] => match (read(a), read(b), read(c)) {
                (Some(a), Some(b), Some(c)) => Ok(Some([a, b, c])),
                _ => Err("a release record's [versions] are not numbers".to_owned()),
            },
            _ => Err("a release record's [versions] are not three".to_owned()),
        },
        _ => Err("a release record's [versions] are not a list".to_owned()),
    }
}

/// `reason` cut so that, escaped, it takes at most [`MAX_REASON_BYTES`],
/// on a character boundary.
pub(super) fn cut(reason: &str) -> &str {
    let mut room = MAX_REASON_BYTES;
    for (at, c) in reason.char_indices() {
        let escaped = match c {
            '"' | '\\' => 2,
            c if u32::from(c) < 0x20 => 6,
            c => c.len_utf8(),
        };
        let Some(left) = room.checked_sub(escaped) else {
            return reason.get(..at).unwrap_or_default();
        };
        room = left;
    }
    reason
}
