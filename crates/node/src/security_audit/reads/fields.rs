//! The watched fields of one returned document, kept within fixed caps, and
//! the event body they render to.

/// The most bytes of field names and values one document keeps.
pub const FIELDS_CAP: usize = 3072;

/// The most fields one document keeps.
pub const FIELDS_MAX: usize = 64;

fn at(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The watched fields one returned document held.
#[derive(Debug, Default)]
pub struct Fields {
    buf: Vec<u8>,
    /// Path start, path end, value start, value end (equal when none) in `buf`.
    pub(super) entries: Vec<[u32; 4]>,
}

impl Fields {
    /// Whether no watched field was seen.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.buf.clear();
        self.entries.clear();
    }

    fn slice(&self, from: u32, to: u32) -> &[u8] {
        self.buf.get(from as usize..to as usize).unwrap_or_default()
    }

    /// Keeps `path`, with `value` (raw JSON) when one is given, within the caps.
    pub(super) fn add(&mut self, path: &[u8], value: Option<&[u8]>) {
        let named = self.entries.iter().any(|e| self.slice(e[0], e[1]) == path);
        if named && value.is_none() {
            return;
        }
        let more = path.len().saturating_add(value.map_or(0, <[u8]>::len));
        if self.entries.len() >= FIELDS_MAX || self.buf.len().saturating_add(more) > FIELDS_CAP {
            return;
        }
        let p0 = at(self.buf.len());
        // ALLOC: within FIELDS_CAP, reserved once by the scan.
        self.buf.extend_from_slice(path);
        let p1 = at(self.buf.len());
        if let Some(value) = value {
            self.buf.extend_from_slice(value);
        }
        let v1 = at(self.buf.len());
        // ALLOC: within FIELDS_MAX, reserved once by the scan.
        self.entries.push([p0, p1, p1, v1]);
    }

    /// Writes the event body: `{"field_names":[...]}` without values, or
    /// `{"path":value,...}` with them, a path seen more than once (in an
    /// array) taking an array of its values.
    pub fn render(&self, values: bool, out: &mut String) {
        out.clear();
        out.push_str(if values { "{" } else { "{\"field_names\":[" });
        let mut first = true;
        for (i, e) in self.entries.iter().enumerate() {
            let path = self.slice(e[0], e[1]);
            if self.entries[..i]
                .iter()
                .any(|p| self.slice(p[0], p[1]) == path)
            {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            out.push_str(&String::from_utf8_lossy(path));
            out.push('"');
            if !values {
                continue;
            }
            out.push(':');
            let same = || {
                self.entries[i..]
                    .iter()
                    .filter(|p| self.slice(p[0], p[1]) == path)
                    .map(|p| self.slice(p[2], p[3]))
            };
            let many = same().nth(1).is_some();
            if many {
                out.push('[');
            }
            for (k, v) in same().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                if v.is_empty() {
                    out.push_str("null");
                } else {
                    out.push_str(&String::from_utf8_lossy(v));
                }
            }
            if many {
                out.push(']');
            }
        }
        out.push_str(if values { "}" } else { "]}" });
    }
}
