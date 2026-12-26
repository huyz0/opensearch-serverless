//! A stock reclaim intent: what a deleted `hybrid` index left in the bucket,
//! filed under `<base>stock-reclaim/<due>/<uuid>` and purged once due. The
//! key carries when it falls due (epoch milliseconds, thirteen digits, so
//! keys sort by it) and the index uuid; the body names the index, its shard
//! count and the settings records it named. The due time comes from the
//! tombstone's delete time, the same on every member, so two members that
//! file the same delete write the same key, and the create is conditional.

/// The intents' prefix under the base.
pub(crate) const PREFIX: &str = "stock-reclaim/";

/// The longest body read: a name, a count and a few record ids.
pub(crate) const MAX_BODY: usize = 4096;

/// The most shards an intent names: Java's own bound on an index.
pub(crate) const MAX_SHARDS: u32 = 1024;

/// A deleted index's storage to reclaim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Intent {
    /// When it falls due, epoch milliseconds.
    pub(crate) due: i64,
    /// The deleted incarnation's uuid.
    pub(crate) uuid: String,
    /// The index's name: its shard heads are keyed by it.
    pub(crate) name: String,
    /// Its shard count.
    pub(crate) shards: u32,
    /// The settings records it named, kept for a later sweep: a snapshot
    /// taken before the delete still names them.
    pub(crate) records: Vec<String>,
}

impl Intent {
    /// The intent's key under `base`; `None` for a uuid that is not one
    /// path segment.
    pub(crate) fn key(&self, base: &str) -> Option<String> {
        let plain = !self.uuid.is_empty() && !self.uuid.contains('/') && self.due >= 0;
        // ALLOC: one key, once an intent filed or read.
        plain.then(|| format!("{base}{PREFIX}{:013}/{}", self.due, self.uuid))
    }

    /// The body: name, shard count and record ids, one a line.
    pub(crate) fn body(&self) -> String {
        // ALLOC: one body, a few hundred bytes, once an intent filed.
        let mut body = format!("{}\n{}\n", self.name, self.shards);
        for record in &self.records {
            body.push_str(record);
            body.push('\n');
        }
        body
    }

    /// The intent stored under `key` (below `base`) with `body`; `None` for
    /// one this build cannot read.
    pub(crate) fn parse(base: &str, key: &str, body: &str) -> Option<Self> {
        let (due, uuid) = due_of(base, key)?;
        let mut lines = body.lines();
        let name = lines.next().filter(|n| valid_name(n))?;
        let shards = lines
            .next()?
            .parse()
            .ok()
            .filter(|n| (1..=MAX_SHARDS).contains(n))?;
        Some(Self {
            due,
            // ALLOC: the intent read, once a reclaim.
            uuid: uuid.to_owned(),
            name: name.to_owned(),
            shards,
            records: lines
                .filter(|r| valid_record(r))
                .map(str::to_owned)
                .collect(),
        })
    }
}

/// When the intent under `key` falls due, and its uuid.
pub(crate) fn due_of<'a>(base: &str, key: &'a str) -> Option<(i64, &'a str)> {
    let rest = key.strip_prefix(base)?.strip_prefix(PREFIX)?;
    let (due, uuid) = rest.split_once('/')?;
    if due.len() != 13 || uuid.is_empty() || uuid.contains('/') {
        return None;
    }
    Some((due.parse().ok()?, uuid))
}

/// An index name as Java allows one, so a corrupt body never names a
/// path outside the index's own: no separator, not `.` or `..`, at most
/// 255 bytes.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '#'])
}

/// A settings record id a member wrote: one path segment of safe
/// characters, so a corrupt body never names a key outside the records.
pub(crate) fn valid_record(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
