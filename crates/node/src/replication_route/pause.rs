//! `POST /_plugins/_replication/{index}/_pause` and `_resume`
//! (`docs/specs/replication` AC-24): a paused follow keeps its follower's
//! write block and mark, steps nothing and costs nothing until resumed.
//!
//! Each moves the record by compare-and-swap, raising its epoch so no step
//! that asks the record after it lands, and marks the registry entry so a
//! read of its bucket skips a paused follow without reading its record. A
//! pause writes the record and then the entry; a resume the entry, the
//! record, and the entry again (see `mark` for why neither order leaves a
//! syncing follow's entry paused). A mark that fails answers 503, and the
//! same call asked again finishes it before it is refused.
//!
//! Cost: a pause, one GET and one swap of the record, the entry's page walk
//! and write, and one GET of the record; a resume, the entry's page walk
//! and write twice (the second writes nothing when the first held) and one
//! GET and one swap of the record. The registry's bucket count is read
//! once a node; each nudges its follow's server over transport.

use oss_doc::mapping::json::{Json, parse};
use oss_rest::{JSON, Request, Response, RestError};

use super::{ReplicationService, not_following, refuse, unavailable};
use crate::route_util::read_body;
use crate::writer::migrate::follow::{self, Follow, State, Why};

/// The most bytes of a pause or resume body.
const MAX_BODY_BYTES: usize = 16 << 10;
/// The tries at a record another write moved first.
const TRIES: usize = 4;
/// A pause's reason when its body names none, as the stock plugin says it.
pub(super) const USER_INITIATED: &str = "User initiated";

/// The reason a pause body names, if any.
fn asked_reason(body: &[u8]) -> Result<Option<String>, RestError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let doc = parse(body).map_err(|e| RestError::illegal_argument(e.reason))?;
    let Json::Obj(fields) = &doc else {
        return Err(RestError::illegal_argument("the body is not an object"));
    };
    let mut reason = None;
    for (key, value) in fields {
        match (key.as_str(), value) {
            ("reason", Json::Str(text)) => reason = Some(text.clone()),
            ("reason", _) => {
                return Err(RestError::illegal_argument("[reason] is not a string"));
            }
            _ => {
                return Err(RestError::illegal_argument(
                    // ALLOC: error path; one message.
                    format!("[{key}] is not a field of a replication pause"),
                ));
            }
        }
    }
    Ok(reason)
}

/// A move refused: the record refused, when one was read, and why.
type Refused = (Option<Box<Follow>>, RestError);

/// Why a follow in `state` cannot be resumed: one running is "already
/// running", as the stock plugin says it; one stopped or failed names its
/// state.
fn not_resumable(index: &str, state: State) -> RestError {
    if state.is_active() {
        return refuse(
            400,
            "resource_already_exists_exception",
            // ALLOC: error path; one message.
            format!("Replication on Index {index} is already running"),
        );
    }
    // ALLOC: error path; one message.
    RestError::illegal_argument(format!(
        "Cannot resume when in {} state",
        state.name().to_ascii_uppercase()
    ))
}

/// Why a follow paused because its leader was replaced cannot be resumed:
/// its files are another index's, so it is stopped and started again.
fn replaced(index: &str) -> RestError {
    // ALLOC: error path; one message.
    RestError::illegal_argument(format!(
        "the leader index of [{index}] was replaced: stop the replication and start it again"
    ))
}

/// Why a follow in `state` cannot be paused, as the stock plugin says it.
fn not_pausable(index: &str, state: State) -> RestError {
    match state {
        State::Paused => refuse(
            400,
            "resource_already_exists_exception",
            // ALLOC: error path; one message.
            format!("Index {index} is already paused"),
        ),
        State::Bootstrapping => RestError::illegal_argument(
            // ALLOC: error path; one message.
            format!(
                "Index is in restore phase currently for index: {index}. You can pause after restore completes."
            ),
        ),
        // ALLOC: error path; one message.
        state => RestError::illegal_argument(format!(
            "Cannot pause when in {} state",
            state.name().to_ascii_uppercase()
        )),
    }
}

impl ReplicationService {
    /// `_pause`: a syncing follow is written paused, then its entry. A
    /// pause asked again of a paused follow marks its entry and nudges its
    /// server again before it is refused, so a retry finishes a pause whose
    /// mark failed.
    pub(super) fn pause(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let index = Self::follower(req)?;
        let body = read_body(req, MAX_BODY_BYTES, "the body is larger than 16 KiB")?;
        let text = asked_reason(&body)?.unwrap_or_else(|| USER_INITIATED.to_owned());
        let moved = self.move_asked(&index, |record| match record.state {
            State::Syncing => {
                Ok(record.moved(State::Paused, Some((Why::UserPaused, text.clone()))))
            }
            state => Err((Some(Box::new(record.clone())), not_pausable(&index, state))),
        });
        let (paused, refused) = match moved {
            Ok(paused) => (paused, None),
            Err((Some(record), refused)) if record.state == State::Paused => {
                (*record, Some(refused))
            }
            Err((_, refused)) => return Err(refused),
        };
        let marked = self.mark_paused(&paused, true);
        // Its server drops it at once, not at its next landing.
        self.nudge_server(&index);
        marked.map_err(unavailable)?;
        if let Some(refused) = refused {
            return Err(refused);
        }
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// `_resume`: a paused follow's entry is marked active, its record
    /// written syncing, and its entry marked active again. A resume asked
    /// of a follow already running marks its entry active before it is
    /// refused, so a retry finishes a resume whose last mark failed.
    pub(super) fn resume(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let index = Self::follower(req)?;
        // A resume body is empty in the stock plugin; one is not read.
        let Some((record, _)) =
            follow::read(&*self.store, &self.base, &index).map_err(unavailable)?
        else {
            return Err(not_following(&index));
        };
        if record.state == State::Paused && record.reason_kind == Some(Why::LeaderReplaced) {
            return Err(replaced(&index));
        }
        if matches!(record.state, State::Paused | State::Syncing) {
            self.mark_paused(&record, false).map_err(unavailable)?;
        }
        if record.state == State::Syncing {
            // A resume whose last mark or nudge did not reach: its server
            // reads the record now, not at its backstop.
            self.nudge_server(&index);
        }
        let resumed = self
            .move_asked(&index, |record| match record.state {
                State::Paused if record.reason_kind == Some(Why::LeaderReplaced) => {
                    Err((None, replaced(&index)))
                }
                State::Paused => Ok(record.moved(State::Syncing, None)),
                state => Err((None, not_resumable(&index, state))),
            })
            .map_err(|(_, refused)| refused)?;
        self.mark_paused(&resumed, false).map_err(unavailable)?;
        self.nudge_server(&index);
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// Moves the record of the follow into `index` to what `next` makes of
    /// it, at the next epoch, by compare-and-swap: the record written, or
    /// the refusal and, when `next` refused it, the record it refused.
    fn move_asked(
        &self,
        index: &str,
        next: impl Fn(&Follow) -> Result<Follow, Refused>,
    ) -> Result<Follow, Refused> {
        for _ in 0..TRIES {
            let Some((record, generation)) = follow::read(&*self.store, &self.base, index)
                .map_err(|e| (None, unavailable(e)))?
            else {
                return Err((None, not_following(index)));
            };
            let mut moved = next(&record)?;
            moved.epoch = record.epoch.saturating_add(1);
            if follow::swap(&*self.store, &self.base, generation, &moved)
                .map_err(|e| (None, unavailable(e)))?
                .is_some()
            {
                return Ok(moved);
            }
        }
        Err((
            None,
            refuse(
                409,
                "replication_exception",
                // ALLOC: error path; one message.
                format!("the replication record of [{index}] kept changing"),
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{asked_reason, not_pausable, not_resumable};
    use crate::writer::migrate::follow::State;

    #[test]
    fn a_pause_body_names_a_reason_or_nothing() {
        assert_eq!(asked_reason(b"").unwrap(), None);
        assert_eq!(asked_reason(b" \n").unwrap(), None);
        assert_eq!(asked_reason(b"{}").unwrap(), None);
        assert_eq!(
            asked_reason(br#"{"reason":"maintenance"}"#).unwrap(),
            Some("maintenance".to_owned())
        );
        assert!(asked_reason(br#"{"reason":3}"#).is_err());
        assert!(asked_reason(br#"{"other":"x"}"#).is_err());
        assert!(asked_reason(b"[]").is_err());
        assert!(asked_reason(b"{").is_err());
    }

    #[test]
    fn a_pause_is_refused_as_stock_refuses_it() {
        let status = |state| not_pausable("f", state).status();
        assert_eq!(status(State::Paused), 400);
        assert_eq!(status(State::Bootstrapping), 400);
        assert_eq!(status(State::Failed), 400);
        let text = format!("{:?}", not_pausable("f", State::Paused));
        assert!(text.contains("resource_already_exists_exception"), "{text}");
        let text = format!("{:?}", not_pausable("f", State::Failed));
        assert!(text.contains("FAILED"), "{text}");
        let text = format!("{:?}", not_resumable("f", State::Syncing));
        assert!(text.contains("already running"), "{text}");
        let text = format!("{:?}", not_resumable("f", State::Stopped));
        assert!(text.contains("STOPPED"), "{text}");
        assert_eq!(super::replaced("f").status(), 400);
    }
}
