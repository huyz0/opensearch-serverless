//! A release's record: one register under this cluster's base,
//! `<base>releases/<name>`, created once before anything in Java changes
//! and moved on by compare-and-swap. It names the runner and when its
//! claim runs out: the runner renews before each step and each shard, and
//! another node takes the release over only after the claim ran out.
//!
//! The swap fences writes of the record only. The claim gives liveness,
//! never safety: a runner that renewed and then paused past its claim can
//! still act in Java or the store after a takeover, and the claim is
//! compared across two nodes' clocks. So every step a runner takes must be
//! safe when a runner whose claim lapsed takes it too, and a runner starts
//! a step only with [`Held::left`] well above the step's length.

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse, write_str};

/// The most bytes of a record.
pub const MAX_RECORD_BYTES: usize = 16 << 10;

/// The most bytes a reason takes in a record, escaped; a longer one is cut.
const MAX_REASON_BYTES: usize = 4 << 10;

/// The record's format; a record of another format is not read.
const FORMAT: &str = "1";

/// Where a release is. Steps only move forward.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// Recorded after its dry run; nothing in Java changed yet.
    Planned,
    /// Java's index carries the release's pack-hold mark.
    Marked,
    /// Java's index carries a verified write block.
    Blocked,
    /// Every shard landed under this cluster's base.
    Copied,
    /// This cluster's catalog holds the index, still write-blocked.
    Created,
    /// Written before Java's index is deleted: from here the release only
    /// finishes, never gives up, since this cluster's copy may be the
    /// only one.
    Deleting,
    /// Giving up: the target's shards are reclaimed and the mark cleared
    /// before the record is deleted. Reached only by [`Held::give_up`].
    GivingUp,
}

impl Step {
    const ALL: [Step; 7] = [
        Step::Planned,
        Step::Marked,
        Step::Blocked,
        Step::Copied,
        Step::Created,
        Step::Deleting,
        Step::GivingUp,
    ];

    /// The step's name in the record.
    pub fn name(self) -> &'static str {
        match self {
            Step::Planned => "planned",
            Step::Marked => "marked",
            Step::Blocked => "blocked",
            Step::Copied => "copied",
            Step::Created => "created",
            Step::Deleting => "deleting",
            Step::GivingUp => "giving_up",
        }
    }

    fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// One release, as its record holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The index's name, in both clusters.
    pub name: String,
    /// The index's uuid in Java, kept in this cluster.
    pub uuid: String,
    /// This release's id, the second half of the pack-hold mark.
    pub id: String,
    /// The stock members' base the release reads from, fixed at its start.
    pub stock_base: String,
    /// Java's mapping, settings and aliases versions as planned once the
    /// index was blocked, which the create's check compares; none before.
    pub versions: Option<[i64; 3]>,
    /// Where it is.
    pub step: Step,
    /// Shards landed, in shard order.
    pub landed: u32,
    /// The runner: a node id and a nonce of its process.
    pub runner: String,
    /// Runners that took the release over.
    pub takeovers: u32,
    /// When it started, in milliseconds since the epoch.
    pub started_millis: u64,
    /// When the runner's claim runs out, in milliseconds since the epoch on
    /// the runner's clock.
    pub expires_millis: u64,
    /// Why it is giving up, when it is.
    pub reason: Option<String>,
}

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
        if let Some(reason) = &self.reason {
            out.push_str(",\"reason\":");
            write_str(&mut out, cut(reason));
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
fn cut(reason: &str) -> &str {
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

/// The register of the release of `name` under `base`.
pub fn key(base: &str, name: &str) -> String {
    // ALLOC: one key a call.
    format!("{base}releases/{name}")
}

/// A record this runner holds, at the generation it last wrote.
#[derive(Debug)]
pub struct Held {
    /// The record as last written.
    pub record: Record,
    generation: u64,
}

/// What a write of the record found.
#[derive(Debug, PartialEq, Eq)]
pub enum Lost {
    /// Another write moved or deleted the record first: this runner no
    /// longer holds it and must stop.
    Moved,
    /// The store failed, the record would not fit, or the step would not
    /// move forward.
    Failed(String),
}

impl Held {
    /// How long the claim has left at `now_millis`, on this runner's clock.
    pub fn left(&self, now_millis: u64) -> u64 {
        self.record.expires_millis.saturating_sub(now_millis)
    }

    /// Writes the record moved to `step` with `landed` shards, the claim
    /// running to `expires_millis`: one conditional PUT. A step never moves
    /// back, and [`Step::GivingUp`] is reached only by [`Held::give_up`].
    ///
    /// # Errors
    ///
    /// [`Lost::Moved`] when another write came first; a step that does not
    /// move forward; the store failing.
    pub fn renew(
        &mut self,
        store: &dyn BlobStore,
        base: &str,
        (step, landed): (Step, u32),
        expires_millis: u64,
    ) -> Result<(), Lost> {
        let from = self.record.step;
        if step < from || (step == Step::GivingUp) != (from == Step::GivingUp) {
            return Err(Lost::Failed(format!(
                "a release does not move from [{}] to [{}]",
                from.name(),
                step.name()
            )));
        }
        let record = Record {
            step,
            landed,
            expires_millis,
            ..self.record.clone()
        };
        self.write(store, base, record)
    }

    /// Writes Java's versions as planned once the index was blocked: one
    /// conditional PUT.
    ///
    /// # Errors
    ///
    /// As [`Held::renew`].
    pub fn plan(
        &mut self,
        store: &dyn BlobStore,
        base: &str,
        versions: [i64; 3],
        expires_millis: u64,
    ) -> Result<(), Lost> {
        let record = Record {
            versions: Some(versions),
            expires_millis,
            ..self.record.clone()
        };
        self.write(store, base, record)
    }

    /// Writes the record as giving up for `reason`: one conditional PUT.
    ///
    /// # Errors
    ///
    /// A release deleting Java's index, which only finishes; as
    /// [`Held::renew`].
    pub fn give_up(
        &mut self,
        store: &dyn BlobStore,
        base: &str,
        reason: &str,
        expires_millis: u64,
    ) -> Result<(), Lost> {
        if self.record.step == Step::Deleting {
            return Err(Lost::Failed(
                "a release deleting Java's index does not give up".to_owned(),
            ));
        }
        let record = Record {
            step: Step::GivingUp,
            reason: Some(cut(reason).to_owned()),
            expires_millis,
            ..self.record.clone()
        };
        self.write(store, base, record)
    }

    /// Deletes the record, the release over: one conditional DELETE. A
    /// delete whose answer was lost is done when the record is gone.
    ///
    /// # Errors
    ///
    /// As [`Held::renew`].
    pub fn finish(self, store: &dyn BlobStore, base: &str) -> Result<(), Lost> {
        let key = key(base, &self.record.name);
        match store.delete_register(&key, self.generation) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Lost::Moved),
            Err(e) => match read_held(store, base, &self.record.name) {
                Ok(None) => Ok(()),
                _ => Err(Lost::Failed(e.to_string())),
            },
        }
    }

    /// Writes `record` over the generation last written. A write whose
    /// answer was lost is read back: when the register holds exactly
    /// `record`, the write landed and this runner still holds it.
    fn write(&mut self, store: &dyn BlobStore, base: &str, record: Record) -> Result<(), Lost> {
        let text = fits(&record).map_err(Lost::Failed)?;
        let key = key(base, &record.name);
        match store.swap_register(&key, self.generation, text.as_bytes()) {
            Ok(SwapOutcome::Applied(generation)) => {
                self.generation = generation;
                self.record = record;
                Ok(())
            }
            Ok(SwapOutcome::Conflict(_)) => Err(Lost::Moved),
            Err(e) => match read_held(store, base, &record.name) {
                Ok(Some(back)) if back.record == record => {
                    *self = back;
                    Ok(())
                }
                _ => Err(Lost::Failed(e.to_string())),
            },
        }
    }
}

fn fits(record: &Record) -> Result<String, String> {
    let text = record.to_json();
    if text.len() > MAX_RECORD_BYTES {
        return Err("the release record is too large".to_owned());
    }
    Ok(text)
}

/// Records a new release: one conditional create. Its record, or none when
/// the name already has a release recorded. A create whose answer was lost
/// is read back, and is this release's when the register holds exactly
/// `record` (whose id is this release's own).
///
/// # Errors
///
/// The store failing, or a record past [`MAX_RECORD_BYTES`].
pub fn begin(store: &dyn BlobStore, base: &str, record: Record) -> Result<Option<Held>, String> {
    let text = fits(&record)?;
    match store.create_register(&key(base, &record.name), text.as_bytes()) {
        Ok(SwapOutcome::Applied(generation)) => Ok(Some(Held { record, generation })),
        Ok(SwapOutcome::Conflict(_)) => Ok(None),
        Err(e) => match read_held(store, base, &record.name) {
            Ok(Some(back)) if back.record == record => Ok(Some(back)),
            _ => Err(e.to_string()),
        },
    }
}

/// The release of `name`, or none: one GET.
///
/// # Errors
///
/// The store failing, or a register that is not a record.
pub fn read(store: &dyn BlobStore, base: &str, name: &str) -> Result<Option<Record>, String> {
    Ok(read_held(store, base, name)?.map(|held| held.record))
}

/// The release of `name` as recorded, with its generation: one GET.
///
/// # Errors
///
/// As [`read`].
pub fn read_held(store: &dyn BlobStore, base: &str, name: &str) -> Result<Option<Held>, String> {
    // ALLOC: one buffer a read, MAX_RECORD_BYTES.
    let mut buf = vec![0_u8; MAX_RECORD_BYTES];
    let Some(read) = store
        .read_register(&key(base, name), &mut buf)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let text = buf.get(..read.len).unwrap_or_default();
    Ok(Some(Held {
        record: Record::parse(text)?,
        generation: read.generation,
    }))
}

/// Takes over the release of `name` for `runner` when its claim ran out
/// by `now_millis`: one GET and, when it did, one conditional PUT moving
/// the claim to `expires_millis` and counting the takeover. None when no
/// release is recorded, its claim still runs, or another runner took it
/// first. A takeover is asked for by a caller; no node scans for
/// releases.
///
/// # Errors
///
/// The store failing, or a register that is not a record.
pub fn take_over(
    store: &dyn BlobStore,
    base: &str,
    name: &str,
    runner: &str,
    now_millis: u64,
    expires_millis: u64,
) -> Result<Option<Held>, String> {
    match read_held(store, base, name)? {
        Some(held) => claim(store, base, held, runner, now_millis, expires_millis),
        None => Ok(None),
    }
}

/// Claims `held`, read earlier, for `runner` when its claim ran out by
/// `now_millis`: one conditional PUT. None when the claim still runs or
/// the record moved since it was read.
///
/// # Errors
///
/// The store failing.
pub fn claim(
    store: &dyn BlobStore,
    base: &str,
    mut held: Held,
    runner: &str,
    now_millis: u64,
    expires_millis: u64,
) -> Result<Option<Held>, String> {
    if held.record.expires_millis > now_millis {
        return Ok(None);
    }
    let record = Record {
        runner: runner.to_owned(),
        takeovers: held.record.takeovers.saturating_add(1),
        expires_millis,
        ..held.record.clone()
    };
    match held.write(store, base, record) {
        Ok(()) => Ok(Some(held)),
        Err(Lost::Moved) => Ok(None),
        Err(Lost::Failed(e)) => Err(e),
    }
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
