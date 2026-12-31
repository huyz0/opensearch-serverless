//! Forwarding a bulk to the node that owns its shard, and the one place a
//! refused connect to that node can revoke its lease early.
//!
//! The send side of the shell's forwarded bulk: the owner's lease comes from
//! the leases this node already holds, so a forward makes no request to the
//! store. A connect refused (nothing listens on the owner's port) is the
//! signal `serverless.lease.early_revoke` acts on; any other failure is not.

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::{EarlyRevoke, LeaseClock, Verdict};
use oss_transport::actions::leader_poll::{
    LEADER_POLL_ACTION, LeaderPollRequest, LeaderPollResponse,
};
use oss_transport::actions::migrate::{
    COUNT_ACTION, CountRequest, CountResponse, IDS_ACTION, IdsRequest, IdsResponse, NudgeRequest,
    NudgeResponse,
};
use oss_transport::actions::placement::{
    HANDED_ACTION, HandedRequest, HandedResponse, PREPARE_ACTION, PrepareRequest, PrepareResponse,
};
use oss_transport::actions::slot_seal::{SEAL_ACTION, SealRequest, SealResponse};
use oss_transport::actions::write::{BULK_ACTION, BULK_EXTENDED_ACTION, BulkRequest, BulkResponse};
use oss_transport::auth::Authenticator;
use oss_transport::client::{CallError, Client};
use oss_transport::stream::Input;

use crate::forward_call::{owner_of, signed_call, signed_call_until};
use crate::push_link::Leases;

#[path = "forward_lapse.rs"]
pub mod lapse;

/// The buffer a seal request starts with: an index name of up to 255
/// bytes, its uuid and a shard.
const SEAL_HINT_BYTES: usize = 512;

/// How long a forwarded bulk waits for its owner.
pub const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest forwarded request message. The bulk's own size limits keep a
/// request far below it; it bounds the one buffer a forward builds.
pub const MAX_FORWARD_BYTES: usize = 32 << 20;

/// Why a bulk did not come back from its owner.
#[derive(Debug)]
pub enum ForwardError {
    /// No unrevoked lease names the node, its address does not parse, or the
    /// request could not be signed: nothing was sent.
    NoPeer,
    /// The request is larger than [`MAX_FORWARD_BYTES`] or cannot be
    /// encoded: it can never succeed, so it is not retried.
    TooLarge,
    /// The owner's answer did not decode.
    BadAnswer,
    /// The owner refused the connection and its lease is now revoked or
    /// gone: look the owner up again; the normal takeover applies.
    Gone,
    /// The owner's lease ran out by this node's clock, past the skew
    /// margin, and the view has not dropped it yet: nothing was sent, and
    /// the normal takeover applies.
    Lapsed,
    /// The request carries what the owner's build cannot read (a client
    /// version or a migration run, to a Java node): nothing was sent.
    Unread,
    /// The call failed.
    Failed(CallError),
}

impl std::fmt::Display for ForwardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPeer => f.write_str("no live lease names the owner"),
            Self::TooLarge => f.write_str("the forwarded bulk is too large to send"),
            Self::BadAnswer => f.write_str("the owner's answer did not decode"),
            Self::Gone => f.write_str("the owner refused the connection and its lease is gone"),
            Self::Lapsed => f.write_str("the owner's lease ran out"),
            Self::Unread => {
                f.write_str("the owner's build cannot apply a write's version or a migration run")
            }
            Self::Failed(e) => write!(f, "the forward failed: {e:?}"),
        }
    }
}

impl std::error::Error for ForwardError {}

/// The word that shard `shard` of the index named and of the uuid given was
/// handed from node `from` as `head` (its bytes), with the register at
/// `generation`: `None` for a shard number past the wire's range.
#[must_use]
pub fn handed_word(
    from: &str,
    (index_name, index_uuid): (&str, &str),
    shard: u32,
    head: &[u8],
    generation: i64,
) -> Option<HandedRequest> {
    let number = i32::try_from(shard).ok()?;
    Some(HandedRequest {
        parent: oss_transport::stream::TaskId::default(),
        shard: oss_transport::actions::tail::ShardRef {
            // ALLOC: one request's strings and head, once a shard handed over.
            index_name: index_name.to_owned(),
            index_uuid: index_uuid.to_owned(),
            shard: number,
        },
        // ALLOC: as above.
        from: from.to_owned(),
        // ALLOC: as above.
        head: head.to_vec(),
        generation,
    })
}

/// The longest the holder waits for the new owner's answer to its word that
/// a head was handed over, with the shard's writes held back: the new
/// owner's open from its standby is one descriptor read and a copy in
/// memory, and a shard it did not open in time opens on its first write.
pub const HANDED_TIMEOUT: Duration = Duration::from_secs(1);

/// The size a prepare request is encoded into at first: names and numbers.
const PREPARE_HINT_BYTES: usize = 256;

/// The size a migration's count request is expected to stay within: the
/// shard's index name and uuid, and a flag.
const COUNT_HINT_BYTES: usize = 256;

/// The size a leader poll is expected to stay within: a bucket's members,
/// each a uuid and a digest.
const LEADER_POLL_HINT_BYTES: usize = 4_096;

/// The longest a leader poll waits for its poller: past it the asker reads
/// the bucket itself rather than hold its stream worker.
const LEADER_POLL_TIMEOUT: Duration = Duration::from_secs(2);

thread_local! {
    static CAP: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// Runs `send` with every forwarded bulk it makes on this thread waiting no
/// longer than `limit`: a group placed again inside a hold window must not
/// run past the window's end.
pub fn capped<T>(limit: Duration, send: impl FnOnce() -> T) -> T {
    /// Restores the earlier cap when the send ends, a panic included: the
    /// thread is a pooled worker that serves the next request.
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CAP.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(CAP.with(|c| c.replace(Some(limit))));
    send()
}

/// The wait for an owner: `timeout`, cut to the cap [`capped`] set.
fn wait_for(timeout: Duration) -> Duration {
    CAP.with(|c| c.get())
        .map_or(timeout, |cap| cap.min(timeout))
}

/// Sends bulks to shard owners over the transport client, signed.
pub struct BulkForwarder<L> {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    leases: L,
    early: Arc<EarlyRevoke>,
    clock: Arc<dyn LeaseClock>,
    timeout: Duration,
    /// Whether to give up on a lost owner; `None` follows the setting.
    give_up: Option<bool>,
}

impl<L: Leases> BulkForwarder<L> {
    /// A forwarder calling through `client`, signing with `auth`, finding
    /// owners in `leases`, and asking `early` about a refused connect
    /// (`clock` stamps the refusal).
    pub fn new(
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        leases: L,
        early: Arc<EarlyRevoke>,
        clock: Arc<dyn LeaseClock>,
    ) -> Self {
        Self {
            client,
            auth,
            leases,
            early,
            clock,
            timeout: FORWARD_TIMEOUT,
            give_up: None,
        }
    }

    /// The same, giving up on a lost owner or never, whatever the setting.
    #[must_use]
    pub fn with_give_up(mut self, on: bool) -> Self {
        self.give_up = Some(on);
        self
    }

    /// The same, waiting `timeout` for an owner.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sends `request` to node `node_id` and reads its answer.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the owner gone, or the call failed.
    pub fn bulk(
        &self,
        node_id: &str,
        request: &BulkRequest<'_>,
    ) -> Result<BulkResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        // A Java peer refuses a message it did not read whole; a Rust one
        // too old to read the extension knows no action for it.
        let extended = request.extended();
        if extended && !crate::read_forward::same_build(&lease) {
            return Err(ForwardError::Unread);
        }
        let action = if extended {
            BULK_EXTENDED_ACTION
        } else {
            BULK_ACTION
        };
        let on = self.give_up.unwrap_or_else(lapse::on);
        if on && lapse::lapsed(&lease, self.clock.now_millis()) {
            return Err(ForwardError::Lapsed);
        }
        // The owner's process gone from this node's view: the answer would
        // not come, and the client's next try goes to its successor.
        let give_up = || on && lapse::gone_from(&self.leases, &lease, self.clock.now_millis());
        match signed_call_until(
            &self.client,
            &self.auth,
            (action, &give_up),
            (&lease, address),
            wait_for(self.timeout),
            request.encoded_size_hint(),
            |out| request.write(out),
        ) {
            Ok(answer) => BulkResponse::read(&mut Input::new(answer.message()))
                .map_err(|_| ForwardError::BadAnswer),
            Err(ForwardError::Failed(CallError::Refused)) => {
                let refused_at = self.clock.now_millis();
                match self.early.on_refused(
                    &lease.node_id,
                    &lease.ephemeral_id,
                    address,
                    refused_at,
                ) {
                    Verdict::Revoked | Verdict::Gone => Err(ForwardError::Gone),
                    Verdict::Off | Verdict::Declined(_) => {
                        Err(ForwardError::Failed(CallError::Refused))
                    }
                }
            }
            // An older build has no handler for the extended bulk: nothing
            // was applied.
            Err(ForwardError::Failed(CallError::Remote(e)))
                if extended && e.is_action_not_found() =>
            {
                Err(ForwardError::Unread)
            }
            Err(e) => Err(e),
        }
    }

    /// Asks node `node_id` to prepare a shard about to be handed to it, and
    /// reads its answer.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    pub fn prepare(
        &self,
        node_id: &str,
        request: &PrepareRequest,
    ) -> Result<PrepareResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            PREPARE_ACTION,
            (&lease, address),
            self.timeout,
            PREPARE_HINT_BYTES,
            |out| request.write(out),
        )?;
        PrepareResponse::read(&mut Input::new(answer.message()))
            .map_err(|_| ForwardError::BadAnswer)
    }

    /// Tells node `node_id` a shard's head was handed to it, and reads
    /// whether it opened the shard.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    pub fn handed(
        &self,
        node_id: &str,
        request: &HandedRequest,
    ) -> Result<HandedResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            HANDED_ACTION,
            (&lease, address),
            self.timeout.min(HANDED_TIMEOUT),
            PREPARE_HINT_BYTES.saturating_add(request.head.len()),
            |out| request.write(out),
        )?;
        HandedResponse::read(&mut Input::new(answer.message())).map_err(|_| ForwardError::BadAnswer)
    }

    /// Asks node `node_id` for the live documents of a shard it holds, as
    /// a migration's check, waiting at most `wait`.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    pub fn count(
        &self,
        node_id: &str,
        request: &CountRequest,
        wait: Duration,
    ) -> Result<CountResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            COUNT_ACTION,
            (&lease, address),
            self.timeout.min(wait),
            COUNT_HINT_BYTES,
            |out| request.write(out),
        )?;
        CountResponse::read(&mut Input::new(answer.message())).map_err(|_| ForwardError::BadAnswer)
    }

    /// Asks node `node_id` for a page of a shard it holds, as a resumed
    /// migration's sweep, waiting at most `wait`.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    pub fn ids(
        &self,
        node_id: &str,
        request: &IdsRequest,
        wait: Duration,
    ) -> Result<IdsResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            IDS_ACTION,
            (&lease, address),
            self.timeout.min(wait),
            COUNT_HINT_BYTES,
            |out| request.write(out),
        )?;
        IdsResponse::read(&mut Input::new(answer.message())).map_err(|_| ForwardError::BadAnswer)
    }

    /// Tells node `node_id` that a migration's record changed, by
    /// `action`: `NUDGE_ACTION`, or `ADOPT_ACTION` to resume it there.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    pub fn nudge(
        &self,
        node_id: &str,
        action: &'static str,
        request: &NudgeRequest,
    ) -> Result<NudgeResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            action,
            (&lease, address),
            self.timeout,
            COUNT_HINT_BYTES,
            |out| request.write(out),
        )?;
        NudgeResponse::read(&mut Input::new(answer.message())).map_err(|_| ForwardError::BadAnswer)
    }

    /// Asks node `node_id`, the poller of a leader bucket, for the members
    /// that moved.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    pub fn leader_poll(
        &self,
        node_id: &str,
        request: &LeaderPollRequest,
    ) -> Result<LeaderPollResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            LEADER_POLL_ACTION,
            (&lease, address),
            self.timeout.min(LEADER_POLL_TIMEOUT),
            LEADER_POLL_HINT_BYTES,
            |out| request.write(out),
        )?;
        LeaderPollResponse::read(&mut Input::new(answer.message()))
            .map_err(|_| ForwardError::BadAnswer)
    }

    /// Asks node `node_id` to seal a shard it holds for a slot move, or to
    /// lift its seal, waiting at most `wait`.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the node gone, or the call failed.
    pub fn seal(
        &self,
        node_id: &str,
        request: &SealRequest,
        wait: Duration,
    ) -> Result<SealResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            SEAL_ACTION,
            (&lease, address),
            self.timeout.min(wait),
            SEAL_HINT_BYTES,
            |out| request.write(out),
        )?;
        SealResponse::read(&mut Input::new(answer.message())).map_err(|_| ForwardError::BadAnswer)
    }
}

#[cfg(test)]
mod cap_tests {
    use super::*;

    #[test]
    fn a_cap_cuts_the_wait_inside_its_scope_only() {
        let full = Duration::from_secs(30);
        assert_eq!(wait_for(full), full);
        let cut = capped(Duration::from_secs(2), || wait_for(full));
        assert_eq!(cut, Duration::from_secs(2));
        let longer = capped(Duration::from_secs(90), || wait_for(full));
        assert_eq!(longer, full, "a cap never lengthens the wait");
        assert_eq!(wait_for(full), full, "and is gone after");
        let panicked = std::panic::catch_unwind(|| capped(Duration::from_secs(1), || panic!("x")));
        assert!(panicked.is_err());
        assert_eq!(wait_for(full), full, "and after a panic");
    }
}
