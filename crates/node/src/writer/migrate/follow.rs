//! A follow's record (ADR 0085 as amended, `docs/specs/replication` AC-10):
//! one register, `<base>replications/<follower>`, created once by `_start`
//! and moved by compare-and-swap. It holds what was asked and where the
//! follow is, never per-shard progress: that is the follower manifest's
//! file set.

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse, write_str};

/// The most bytes of a record.
pub const MAX_RECORD_BYTES: usize = 16 << 10;

/// Where a follow is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Copying each shard of the leader for the first time.
    Bootstrapping,
    /// Every shard copied once; following the leader's commits.
    Syncing,
    /// Stopped by `_stop`: the follower is a plain writable index.
    Stopped,
    /// Stopped by a failure, named in the record's reason.
    Failed,
    /// Paused by `_pause` or by a step that could not go on: the follower
    /// keeps its block and nothing steps until `_resume`.
    Paused,
}

impl State {
    /// The state's name in the record and in `_status`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Bootstrapping => "bootstrapping",
            Self::Syncing => "syncing",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::Paused => "paused",
        }
    }

    fn of(name: &str) -> Option<Self> {
        [
            Self::Bootstrapping,
            Self::Syncing,
            Self::Stopped,
            Self::Failed,
            Self::Paused,
        ]
        .into_iter()
        .find(|s| s.name() == name)
    }

    /// Whether the follow steps: copies and lands. A paused follow does
    /// not, though it holds its follower's write block as a failed one
    /// does until `_stop`.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Bootstrapping | Self::Syncing)
    }
}

/// Why a follow is where it is: a stable code the record keeps beside
/// its reason's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Retrying: the object store failed.
    RetryingStore,
    /// Retrying: another step moved the follower first.
    RetryingConflict,
    /// Retrying: the follow's record could not be read.
    RetryingRecord,
    /// Retrying: no memory for a copy's buffers.
    RetryingMemory,
    /// Retrying: the leader's remote cannot be read.
    RetryingRemote,
    /// Not served: its bucket's node is at its cap.
    PastCap,
    /// The first copy failed.
    FirstCopyFailed,
    /// A step could not go on: the follow was paused.
    StepFailed,
    /// The follower index was deleted or replaced.
    FollowerGone,
    /// Paused by `_pause`.
    UserPaused,
    /// The leader index was deleted.
    LeaderDeleted,
    /// The leader index was deleted and another created under its name.
    LeaderReplaced,
}

impl Why {
    const ALL: [Self; 12] = [
        Self::RetryingStore,
        Self::RetryingConflict,
        Self::RetryingRecord,
        Self::RetryingMemory,
        Self::RetryingRemote,
        Self::PastCap,
        Self::FirstCopyFailed,
        Self::StepFailed,
        Self::FollowerGone,
        Self::UserPaused,
        Self::LeaderDeleted,
        Self::LeaderReplaced,
    ];

    /// The code a record names it by.
    pub fn code(self) -> &'static str {
        match self {
            Self::RetryingStore => "retrying_store",
            Self::RetryingConflict => "retrying_conflict",
            Self::RetryingRecord => "retrying_record",
            Self::RetryingMemory => "retrying_memory",
            Self::RetryingRemote => "retrying_remote",
            Self::PastCap => "past_cap",
            Self::FirstCopyFailed => "first_copy_failed",
            Self::StepFailed => "step_failed",
            Self::FollowerGone => "follower_gone",
            Self::UserPaused => "user_paused",
            Self::LeaderDeleted => "leader_deleted",
            Self::LeaderReplaced => "leader_replaced",
        }
    }

    /// The kind `code` names; none for a code a later build wrote.
    fn of(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.code() == code)
    }
}

/// A reason a record is written with: its kind and its text.
pub type Reason = Option<(Why, String)>;

/// One follow, as its record holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Follow {
    /// The follower index's name.
    pub follower: String,
    /// The follower index's uuid.
    pub follower_uuid: String,
    /// The remote the leader is read from.
    pub leader_alias: String,
    /// The leader index's name.
    pub leader_index: String,
    /// The leader index's uuid at `_start`: a leader recreated under the
    /// name is another index.
    pub leader_uuid: String,
    /// The shared bucket the leader index is a member of, read from its
    /// descriptor at `_start`: its commit is its entry in that bucket's
    /// manifest.
    pub leader_bucket: Option<String>,
    /// The shard count of both.
    pub shards: u32,
    /// Where the follow is.
    pub state: State,
    /// Why it failed or paused, or the last passing failure.
    pub reason: Option<String>,
    /// The kind of `reason`, when a build that names kinds wrote it.
    pub reason_kind: Option<Why>,
    /// Raised by each pause and resume: a step lands only into the epoch
    /// it was held at. 0 in a record an older build wrote.
    pub epoch: u64,
    /// When `_start` was asked.
    pub started_millis: u64,
    /// The node copying the follow's first copy: its starter, or the
    /// bucket server that took it over. None in a record an older build
    /// wrote.
    pub node: Option<String>,
    /// That node's process (its lease's ephemeral id).
    pub ephemeral: Option<String>,
    /// When a bucket server took the first copy over, if one did.
    pub claimed_millis: Option<u64>,
}

impl Follow {
    /// This record with `state` and `reason`, its kind beside it.
    #[must_use]
    pub fn moved(&self, state: State, reason: Reason) -> Self {
        let (reason_kind, reason) = match reason {
            Some((why, text)) => (Some(why), Some(text)),
            None => (None, None),
        };
        Self {
            state,
            reason,
            reason_kind,
            // ALLOC: one record a write, as its record is.
            ..self.clone()
        }
    }

    /// The record as JSON.
    pub fn to_json(&self) -> String {
        // ALLOC: one record's text, bounded by MAX_RECORD_BYTES.
        let mut out = String::with_capacity(256);
        for (key, value) in [
            ("follower", &self.follower),
            ("follower_uuid", &self.follower_uuid),
            ("leader_alias", &self.leader_alias),
            ("leader_index", &self.leader_index),
            ("leader_uuid", &self.leader_uuid),
        ] {
            out.push(if out.is_empty() { '{' } else { ',' });
            write_str(&mut out, key);
            out.push(':');
            write_str(&mut out, value);
        }
        if let Some(bucket) = &self.leader_bucket {
            out.push_str(",\"leader_bucket\":");
            write_str(&mut out, bucket);
        }
        out.push_str(",\"shards\":");
        out.push_str(&self.shards.to_string());
        out.push_str(",\"state\":");
        write_str(&mut out, self.state.name());
        if let Some(reason) = &self.reason {
            out.push_str(",\"reason\":");
            write_str(&mut out, reason);
        }
        if let Some(why) = self.reason_kind {
            out.push_str(",\"reason_kind\":");
            write_str(&mut out, why.code());
        }
        out.push_str(",\"epoch\":");
        out.push_str(&self.epoch.to_string());
        out.push_str(",\"started_millis\":");
        out.push_str(&self.started_millis.to_string());
        if let Some(claimed) = self.claimed_millis {
            out.push_str(",\"claimed_millis\":");
            out.push_str(&claimed.to_string());
        }
        for (key, value) in [("node", &self.node), ("ephemeral", &self.ephemeral)] {
            if let Some(value) = value {
                out.push(',');
                write_str(&mut out, key);
                out.push(':');
                write_str(&mut out, value);
            }
        }
        out.push('}');
        out
    }

    /// The record `text` holds.
    ///
    /// # Errors
    ///
    /// Text that is not a record.
    pub fn parse(text: &[u8]) -> Result<Self, String> {
        let doc = parse(text).map_err(|e| format!("a follow record is not JSON: {}", e.reason))?;
        let text_of = |key: &str| match doc.get(key) {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let need = |key: &str| {
            // ALLOC: error path; one message.
            text_of(key).ok_or_else(|| format!("a follow record has no [{key}]"))
        };
        let number = |key: &str| match doc.get(key) {
            Some(Json::Num(n)) => n.parse::<u64>().ok(),
            _ => None,
        };
        let state = need("state")?;
        Ok(Self {
            follower: need("follower")?,
            follower_uuid: need("follower_uuid")?,
            leader_alias: need("leader_alias")?,
            leader_index: need("leader_index")?,
            leader_uuid: need("leader_uuid")?,
            leader_bucket: text_of("leader_bucket"),
            shards: number("shards")
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("a follow record has no [shards]")?,
            state: State::of(&state)
                // ALLOC: error path; one message.
                .ok_or_else(|| format!("a follow record has an unknown state [{state}]"))?,
            reason: text_of("reason"),
            reason_kind: text_of("reason_kind").and_then(|code| Why::of(&code)),
            epoch: number("epoch").unwrap_or(0),
            started_millis: number("started_millis").unwrap_or(0),
            node: text_of("node"),
            ephemeral: text_of("ephemeral"),
            claimed_millis: number("claimed_millis"),
        })
    }
}

/// The register of the follow into `follower` under `base`.
pub fn key(base: &str, follower: &str) -> String {
    // ALLOC: one key a call.
    format!("{base}replications/{follower}")
}

fn bytes_of(follow: &Follow) -> Result<String, String> {
    let text = follow.to_json();
    if text.len() > MAX_RECORD_BYTES {
        return Err("the follow record is too large".to_owned());
    }
    Ok(text)
}

/// Creates the record of a new follow: one conditional create. `None` when
/// one for its follower exists.
///
/// # Errors
///
/// The store failing, or a record past [`MAX_RECORD_BYTES`].
pub fn create(store: &dyn BlobStore, base: &str, follow: &Follow) -> Result<Option<u64>, String> {
    let text = bytes_of(follow)?;
    match store
        .create_register(&key(base, &follow.follower), text.as_bytes())
        .map_err(|e| e.to_string())?
    {
        SwapOutcome::Applied(generation) => Ok(Some(generation)),
        SwapOutcome::Conflict(_) => Ok(None),
    }
}

/// The record of the follow into `follower` and its generation, or none:
/// one GET.
///
/// # Errors
///
/// The store failing, or a register that is not a record.
pub fn read(
    store: &dyn BlobStore,
    base: &str,
    follower: &str,
) -> Result<Option<(Follow, u64)>, String> {
    // ALLOC: one buffer a read, MAX_RECORD_BYTES.
    let mut buf = vec![0u8; MAX_RECORD_BYTES];
    let Some(read) = store
        .read_register(&key(base, follower), &mut buf)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    Ok(Some((
        Follow::parse(buf.get(..read.len).unwrap_or_default())?,
        read.generation,
    )))
}

/// Moves the record from `generation` to `follow`: one conditional PUT. The
/// new generation, or none when another write moved it first.
///
/// # Errors
///
/// The store failing, or a record past [`MAX_RECORD_BYTES`].
pub fn swap(
    store: &dyn BlobStore,
    base: &str,
    generation: u64,
    follow: &Follow,
) -> Result<Option<u64>, String> {
    let text = bytes_of(follow)?;
    match store
        .swap_register(&key(base, &follow.follower), generation, text.as_bytes())
        .map_err(|e| e.to_string())?
    {
        SwapOutcome::Applied(next) => Ok(Some(next)),
        SwapOutcome::Conflict(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follow() -> Follow {
        Follow {
            follower: "logs-copy".into(),
            follower_uuid: "Fu1".into(),
            leader_alias: "east".into(),
            leader_index: "logs".into(),
            leader_uuid: "Lu1".into(),
            leader_bucket: None,
            shards: 3,
            state: State::Bootstrapping,
            reason: Some("a \"quoted\" reason".into()),
            reason_kind: Some(Why::StepFailed),
            epoch: 4,
            started_millis: 17,
            node: Some("n1".into()),
            ephemeral: Some("e1".into()),
            claimed_millis: Some(23),
        }
    }

    #[test]
    fn a_record_reads_back_as_written() {
        let f = follow();
        assert_eq!(Follow::parse(f.to_json().as_bytes()).unwrap(), f);
        let plain = Follow {
            reason: None,
            reason_kind: None,
            epoch: 0,
            state: State::Stopped,
            node: None,
            ephemeral: None,
            claimed_millis: None,
            ..follow()
        };
        assert_eq!(Follow::parse(plain.to_json().as_bytes()).unwrap(), plain);
        let bucketed = Follow {
            leader_bucket: Some("b7".into()),
            shards: 1,
            ..follow()
        };
        assert_eq!(
            Follow::parse(bucketed.to_json().as_bytes()).unwrap(),
            bucketed
        );
    }

    #[test]
    fn a_record_with_an_unknown_state_or_no_shards_is_refused() {
        let text = follow().to_json().replace("bootstrapping", "flying");
        assert!(
            Follow::parse(text.as_bytes())
                .unwrap_err()
                .contains("flying")
        );
        let text = follow().to_json().replace("\"shards\":3,", "");
        assert!(Follow::parse(text.as_bytes()).is_err());
    }

    #[test]
    fn only_bootstrapping_and_syncing_step() {
        assert!(State::Bootstrapping.is_active() && State::Syncing.is_active());
        assert!(!State::Stopped.is_active() && !State::Failed.is_active());
        assert!(!State::Paused.is_active());
    }

    #[test]
    fn a_paused_record_and_every_reason_kind_read_back() {
        for why in Why::ALL {
            let f = Follow {
                state: State::Paused,
                reason_kind: Some(why),
                ..follow()
            };
            assert_eq!(Follow::parse(f.to_json().as_bytes()).unwrap(), f);
        }
    }

    #[test]
    fn an_older_record_reads_at_epoch_0_and_an_unknown_kind_as_none() {
        let text = follow()
            .to_json()
            .replace(",\"epoch\":4", "")
            .replace("step_failed", "a_later_kind");
        let read = Follow::parse(text.as_bytes()).unwrap();
        assert_eq!((read.epoch, read.reason_kind), (0, None));
    }

    #[test]
    fn create_refuses_a_second_and_swap_moves_from_the_generation_read() {
        let store = oss_blob::Emulator::new(1 << 20, 1);
        let generation = create(&store, "", &follow()).unwrap().unwrap();
        assert!(create(&store, "", &follow()).unwrap().is_none());
        let syncing = Follow {
            state: State::Syncing,
            ..follow()
        };
        assert!(swap(&store, "", generation, &syncing).unwrap().is_some());
        assert!(swap(&store, "", generation, &syncing).unwrap().is_none());
        assert_eq!(read(&store, "", "logs-copy").unwrap().unwrap().0, syncing);
    }
}
