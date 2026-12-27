//! A release's record: one register under this cluster's base,
//! `<base>releases/<name>`, created once before anything is blocked and
//! moved on by compare-and-swap. It names the runner and when its claim
//! runs out, so two runners never both move one release: the runner
//! renews before each step and each shard, and another node takes the
//! release over only after the claim ran out. The record is deleted when
//! the release finishes or has given up.

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse, write_str};

/// The most bytes of a record.
pub const MAX_RECORD_BYTES: usize = 16 << 10;

/// The most bytes of a reason kept in a record; a longer one is cut.
const MAX_REASON_BYTES: usize = 4 << 10;

/// Where a release is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// Giving up: the target's shards are reclaimed and the mark cleared
    /// before the record is deleted.
    GivingUp,
}

impl Step {
    /// The step's name in the record.
    pub fn name(self) -> &'static str {
        match self {
            Step::Planned => "planned",
            Step::Marked => "marked",
            Step::Blocked => "blocked",
            Step::Copied => "copied",
            Step::Created => "created",
            Step::GivingUp => "giving_up",
        }
    }

    fn of(name: &str) -> Option<Self> {
        [
            Step::Planned,
            Step::Marked,
            Step::Blocked,
            Step::Copied,
            Step::Created,
            Step::GivingUp,
        ]
        .into_iter()
        .find(|s| s.name() == name)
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
    /// Where it is.
    pub step: Step,
    /// The node running it.
    pub runner: String,
    /// When the runner's claim runs out, in milliseconds since the epoch.
    pub expires_millis: u64,
    /// Why it is giving up, when it is.
    pub reason: Option<String>,
}

impl Record {
    /// The record as JSON.
    pub fn to_json(&self) -> String {
        // ALLOC: one record's text, bounded by MAX_RECORD_BYTES.
        let mut out = String::with_capacity(256);
        for (key, value) in [
            ("{\"name\":", self.name.as_str()),
            (",\"uuid\":", &self.uuid),
            (",\"id\":", &self.id),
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
        out.push_str(&format!(",\"expires_millis\":{}}}", self.expires_millis));
        out
    }

    /// The record `text` holds.
    ///
    /// # Errors
    ///
    /// Text that is not a record.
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
        let step = need("step")?;
        let expires_millis = match doc.get("expires_millis") {
            Some(Json::Num(n)) => n.parse::<u64>().ok(),
            _ => None,
        }
        .ok_or("a release record has no [expires_millis]")?;
        Ok(Self {
            name: need("name")?,
            uuid: need("uuid")?,
            id: need("id")?,
            step: Step::of(&step)
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("a release record has an unknown step [{step}]"))?,
            runner: need("runner")?,
            expires_millis,
            reason: text_of("reason"),
        })
    }
}

/// `reason` cut to at most [`MAX_REASON_BYTES`], on a character boundary.
fn cut(reason: &str) -> &str {
    let end = (0..=reason.len().min(MAX_REASON_BYTES))
        .rev()
        .find(|&end| reason.is_char_boundary(end))
        .unwrap_or(0);
    reason.get(..end).unwrap_or_default()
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
    /// The store failed, or the record would not fit.
    Failed(String),
}

impl Held {
    /// Writes the record moved to `step`, the claim running to
    /// `expires_millis`: one conditional PUT.
    ///
    /// # Errors
    ///
    /// [`Lost::Moved`] when another write came first; the store failing.
    pub fn renew(
        &mut self,
        store: &dyn BlobStore,
        base: &str,
        step: Step,
        expires_millis: u64,
    ) -> Result<(), Lost> {
        let record = Record {
            step,
            expires_millis,
            ..self.record.clone()
        };
        self.write(store, base, record)
    }

    /// Writes the record as giving up for `reason`: one conditional PUT.
    ///
    /// # Errors
    ///
    /// As [`Held::renew`].
    pub fn give_up(
        &mut self,
        store: &dyn BlobStore,
        base: &str,
        reason: &str,
        expires_millis: u64,
    ) -> Result<(), Lost> {
        let record = Record {
            step: Step::GivingUp,
            reason: Some(cut(reason).to_owned()),
            expires_millis,
            ..self.record.clone()
        };
        self.write(store, base, record)
    }

    /// Deletes the record, the release over: one conditional DELETE.
    ///
    /// # Errors
    ///
    /// As [`Held::renew`].
    pub fn finish(self, store: &dyn BlobStore, base: &str) -> Result<(), Lost> {
        match store.delete_register(&key(base, &self.record.name), self.generation) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Lost::Moved),
            Err(e) => Err(Lost::Failed(e.to_string())),
        }
    }

    fn write(&mut self, store: &dyn BlobStore, base: &str, record: Record) -> Result<(), Lost> {
        let text = fits(&record).map_err(Lost::Failed)?;
        match store.swap_register(&key(base, &record.name), self.generation, text.as_bytes()) {
            Ok(SwapOutcome::Applied(generation)) => {
                self.generation = generation;
                self.record = record;
                Ok(())
            }
            Ok(SwapOutcome::Conflict(_)) => Err(Lost::Moved),
            Err(e) => Err(Lost::Failed(e.to_string())),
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
/// the name already has a release recorded.
///
/// # Errors
///
/// The store failing, or a record past [`MAX_RECORD_BYTES`].
pub fn begin(store: &dyn BlobStore, base: &str, record: Record) -> Result<Option<Held>, String> {
    let text = fits(&record)?;
    match store
        .create_register(&key(base, &record.name), text.as_bytes())
        .map_err(|e| e.to_string())?
    {
        SwapOutcome::Applied(generation) => Ok(Some(Held { record, generation })),
        SwapOutcome::Conflict(_) => Ok(None),
    }
}

/// The release of `name` and its generation, or none: one GET.
///
/// # Errors
///
/// The store failing, or a register that is not a record.
pub fn read(store: &dyn BlobStore, base: &str, name: &str) -> Result<Option<Record>, String> {
    Ok(read_held(store, base, name)?.map(|held| held.record))
}

fn read_held(store: &dyn BlobStore, base: &str, name: &str) -> Result<Option<Held>, String> {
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
/// the claim to `expires_millis`. None when no release is recorded, its
/// claim still runs, or another runner took it first.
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
    let Some(mut held) = read_held(store, base, name)? else {
        return Ok(None);
    };
    if held.record.expires_millis > now_millis {
        return Ok(None);
    }
    let record = Record {
        runner: runner.to_owned(),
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
