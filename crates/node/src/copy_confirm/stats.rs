//! What a holder answered and fetched, for the `holder` part of the
//! `serverless_copies` stats section (docs/specs/ebs-open-items, O4).

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_transport::actions::copy_confirm::{CopyConfirmResponse, Refusal};

/// Every refusal, in the order the section lists them.
const REFUSALS: [Refusal; 11] = [
    Refusal::Draining,
    Refusal::NotOwned,
    Refusal::NotValid,
    Refusal::Busy,
    Refusal::CopyFailed,
    Refusal::Off,
    Refusal::NoRoom,
    Refusal::Stale,
    Refusal::NeedWhole,
    Refusal::Expired,
    Refusal::NoPeerCopy,
];

/// A refusal's place in [`REFUSALS`].
const fn slot(refusal: Refusal) -> usize {
    match refusal {
        Refusal::Draining => 0,
        Refusal::NotOwned => 1,
        Refusal::NotValid => 2,
        Refusal::Busy => 3,
        Refusal::CopyFailed => 4,
        Refusal::Off => 5,
        Refusal::NoRoom => 6,
        Refusal::Stale => 7,
        Refusal::NeedWhole => 8,
        Refusal::Expired => 9,
        Refusal::NoPeerCopy => 10,
    }
}

/// A refusal's name in the section.
const fn name(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::Draining => "draining",
        Refusal::NotOwned => "not_owned",
        Refusal::NotValid => "not_valid",
        Refusal::Busy => "busy",
        Refusal::CopyFailed => "copy_failed",
        Refusal::Off => "off",
        Refusal::NoRoom => "no_room",
        Refusal::Stale => "stale",
        Refusal::NeedWhole => "need_whole",
        Refusal::Expired => "expired",
        Refusal::NoPeerCopy => "no_peer_copy",
    }
}

/// A holder's answers since start, by outcome and by class.
#[derive(Debug, Default)]
pub struct Answers {
    confirmed: AtomicU64,
    released: AtomicU64,
    release_failed: AtomicU64,
    refused: [AtomicU64; 11],
    publish: AtomicU64,
    bulk: AtomicU64,
}

impl Answers {
    /// Counts the answer to a copy ask of the bulk class or not.
    pub fn answered(&self, bulk: bool, response: &CopyConfirmResponse) {
        let class = if bulk { &self.bulk } else { &self.publish };
        class.fetch_add(1, Ordering::Relaxed);
        self.outcome(response, &self.confirmed);
    }

    /// Counts the answer to a writer's release, apart from copy asks.
    pub fn released(&self, response: &CopyConfirmResponse) {
        let counter = match response {
            CopyConfirmResponse::Confirmed { .. } => &self.released,
            CopyConfirmResponse::Refused(_) => &self.release_failed,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn outcome(&self, response: &CopyConfirmResponse, given: &AtomicU64) {
        let counter = match response {
            CopyConfirmResponse::Confirmed { .. } => given,
            CopyConfirmResponse::Refused(refusal) => match self.refused.get(slot(*refusal)) {
                Some(counter) => counter,
                None => return,
            },
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether anything was answered.
    #[must_use]
    pub fn any(&self) -> bool {
        self.publish.load(Ordering::Relaxed) > 0
            || self.bulk.load(Ordering::Relaxed) > 0
            || self.released.load(Ordering::Relaxed) > 0
            || self.release_failed.load(Ordering::Relaxed) > 0
            || self.refused.iter().any(|r| r.load(Ordering::Relaxed) > 0)
    }

    /// The `holder` object: these answers and `copies`, what the holder
    /// fetched for them.
    #[must_use]
    pub fn json(&self, copies: HolderCopies) -> String {
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        // ALLOC: one small object a stats call.
        let mut out = String::with_capacity(320);
        let _ = write!(
            out,
            "{{\"confirmed\":{},\"released\":{},\"release_failed\":{},\"refused\":{{",
            get(&self.confirmed),
            get(&self.released),
            get(&self.release_failed)
        );
        for (i, (refusal, count)) in REFUSALS.iter().zip(&self.refused).enumerate() {
            let comma = if i == 0 { "" } else { "," };
            let _ = write!(out, "{comma}\"{}\":{}", name(*refusal), get(count));
        }
        let _ = write!(
            out,
            "}},\"publish\":{},\"bulk\":{},\"gets\":{},\"runs\":{},\"bytes\":{}}}",
            get(&self.publish),
            get(&self.bulk),
            copies.gets,
            copies.runs,
            copies.bytes
        );
        out
    }
}

/// What a holder's copies for confirmations fetched since start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HolderCopies {
    /// GETs sent to the object store.
    pub gets: u64,
    /// Runs copied.
    pub runs: u64,
    /// Bytes copied.
    pub bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/ebs-open-items AC-4
    #[test]
    fn each_refusal_has_its_own_slot_and_name() {
        for (i, refusal) in REFUSALS.iter().enumerate() {
            let answers = Answers::default();
            answers.answered(false, &CopyConfirmResponse::Refused(*refusal));
            assert_eq!(slot(*refusal), i, "{refusal:?}");
            let json = answers.json(HolderCopies::default());
            let named = format!("\"{}\":1", name(*refusal));
            assert!(json.contains(&named), "{json}");
            assert_eq!(
                json.matches(":1").count(),
                2,
                "one refusal and its class: {json}"
            );
        }
        let answers = Answers::default();
        answers.released(&CopyConfirmResponse::Refused(Refusal::CopyFailed));
        let json = answers.json(HolderCopies::default());
        assert!(json.contains(r#""release_failed":1"#), "{json}");
        assert!(
            json.contains(r#""copy_failed":0"#),
            "a release is no copy ask"
        );
    }
}
