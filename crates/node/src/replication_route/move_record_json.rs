//! The move record's JSON: one entry, as the open register and an ended
//! move's register hold it.

use std::fmt::Write as _;

use oss_doc::mapping::json::{Json, parse, write_str};

use super::{Entry, FORMAT, KEPT_FORMAT, Manifest, Progress, Step};

impl Entry {
    /// The entry as JSON.
    pub(in super::super) fn to_json(&self) -> String {
        // ALLOC: one entry's text, under a kilobyte.
        let mut out = String::with_capacity(256);
        out.push_str("{\"id\":");
        write_str(&mut out, &self.id());
        let format = if self.kept() { KEPT_FORMAT } else { FORMAT };
        push_number(&mut out, "format", Some(format));
        for (key, value) in [("lo", u64::from(self.lo)), ("hi", u64::from(self.hi))] {
            push_number(&mut out, key, Some(value));
        }
        for (key, value) in [
            ("source", self.source.as_str()),
            ("target", &self.target),
            ("run", &self.run),
            ("step", self.step.name()),
        ] {
            out.push(',');
            write_str(&mut out, key);
            out.push(':');
            write_str(&mut out, value);
        }
        for (key, value) in [
            ("start_epoch", Some(self.start_epoch)),
            ("started_millis", Some(self.started_ms)),
            ("frozen_millis", self.frozen_ms),
            ("flip_epoch", self.flip_epoch),
            ("flip_millis", self.flip_ms),
            ("ended_millis", self.ended_ms),
        ] {
            push_number(&mut out, key, value);
        }
        if self.names != Manifest::default() {
            let _ = write!(
                out,
                ",\"names\":{{\"parts\":{},\"done\":{}}}",
                self.names.parts, self.names.done
            );
        }
        let retire = &self.retire;
        if *retire != Progress::default() {
            out.push_str(",\"retire\":{\"cursor\":");
            match &retire.cursor {
                Some(cursor) => write_str(&mut out, cursor),
                None => out.push_str("null"),
            }
            let _ = write!(
                out,
                ",\"retired\":{},\"left\":{},\"sealed_left\":{},\"walked\":{},\"left_names\":[",
                retire.retired, retire.left, retire.sealed_left, retire.walked
            );
            for (i, name) in retire.left_names.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(&mut out, name);
            }
            out.push_str("]}");
        }
        out.push('}');
        out
    }

    /// The entry `doc` holds.
    fn of(doc: &Json) -> Result<Self, String> {
        let text_of = |key: &str| match doc.get(key) {
            Some(Json::Str(s)) => Ok(s.clone()),
            // ALLOC: error path; one message.
            _ => Err(format!("a slot move record has no [{key}]")),
        };
        let number = |key: &str| match doc.get(key) {
            Some(Json::Num(n)) => n.parse::<u64>().ok(),
            _ => None,
        };
        let slot = |key: &str| {
            number(key)
                .and_then(|n| u16::try_from(n).ok())
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("a slot move record has no [{key}]"))
        };
        if !matches!(number("format").unwrap_or(1), FORMAT | KEPT_FORMAT) {
            return Err(
                "a slot move record of a format this build does not know: a newer build wrote it"
                    .to_owned(),
            );
        }
        let step = text_of("step")?;
        Ok(Self {
            lo: slot("lo")?,
            hi: slot("hi")?,
            source: text_of("source")?,
            target: text_of("target")?,
            run: text_of("run")?,
            step: Step::of(&step)
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("a slot move record has an unknown step [{step}]"))?,
            start_epoch: number("start_epoch").ok_or("a slot move record has no start epoch")?,
            started_ms: number("started_millis").unwrap_or(0),
            frozen_ms: number("frozen_millis"),
            flip_epoch: number("flip_epoch"),
            flip_ms: number("flip_millis"),
            ended_ms: number("ended_millis"),
            retire: doc.get("retire").map(progress_of).unwrap_or_default(),
            names: doc.get("names").map(manifest_of).unwrap_or_default(),
        })
    }

    /// The entry `text` holds, as an ended move's register holds it.
    pub(in super::super) fn parse(text: &[u8]) -> Result<Self, String> {
        let doc =
            parse(text).map_err(|e| format!("a slot move record is not JSON: {}", e.reason))?;
        Self::of(&doc)
    }
}

/// The posted names `doc` holds; what does not read is none.
fn manifest_of(doc: &Json) -> Manifest {
    let parts = match doc.get("parts") {
        Some(Json::Num(n)) => n.parse::<u32>().unwrap_or(0),
        _ => 0,
    };
    Manifest {
        parts,
        done: parts > 0 && matches!(doc.get("done"), Some(Json::Bool(true))),
    }
}

/// The retire progress `doc` holds; what does not read is left at its default.
fn progress_of(doc: &Json) -> Progress {
    let count = |key: &str| match doc.get(key) {
        Some(Json::Num(n)) => n.parse::<u64>().unwrap_or(0),
        _ => 0,
    };
    let left_names = match doc.get("left_names") {
        Some(Json::Arr(names)) => names
            .iter()
            .filter_map(|n| match n {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            // ALLOC: the names an entry keeps, within MAX_LEFT_NAMES_BYTES.
            .collect(),
        _ => Vec::new(),
    };
    Progress {
        cursor: match doc.get("cursor") {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        },
        retired: count("retired"),
        left: count("left"),
        sealed_left: count("sealed_left"),
        left_names,
        walked: matches!(doc.get("walked"), Some(Json::Bool(true))),
    }
}

fn push_number(out: &mut String, key: &str, value: Option<u64>) {
    if let Some(value) = value {
        out.push(',');
        write_str(out, key);
        out.push(':');
        out.push_str(&value.to_string());
    }
}

/// The moves open from this cluster, as the open register holds them.
///
/// # Errors
///
/// Text that is not an open register.
pub(in super::super) fn parse_open(text: &[u8]) -> Result<Vec<Entry>, String> {
    let doc = parse(text).map_err(|e| format!("the open slot moves are not JSON: {}", e.reason))?;
    let Some(Json::Arr(moves)) = doc.get("moves") else {
        return Err("the open slot moves have no [moves]".to_owned());
    };
    moves.iter().map(Entry::of).collect()
}

/// The open register's text for `open`.
pub(in super::super) fn open_json(open: &[Entry]) -> String {
    // ALLOC: one register's text, bounded by MAX_OPEN entries.
    let mut out = String::from("{\"format\":1,\"moves\":[");
    for (i, entry) in open.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&entry.to_json());
    }
    out.push_str("]}");
    out
}
