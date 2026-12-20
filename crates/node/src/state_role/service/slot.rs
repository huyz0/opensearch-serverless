//! Where the driver puts one call's answer: a slot a caller waits on, or a
//! hand that takes the answer on the driver's thread and must not block.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Instant;

use oss_state::Reply;

/// Takes an answer on the driver's thread; it must not block.
pub type Hand = Box<dyn FnOnce(Reply) + Send>;

// One answer, handed from the driver to the caller waiting for it.
pub(super) struct Slot {
    reply: Mutex<Option<Reply>>,
    ready: Condvar,
    hand: Mutex<Option<Hand>>,
}

impl Slot {
    // A slot a caller waits on.
    pub(super) fn waiting() -> Self {
        Self {
            reply: Mutex::new(None),
            ready: Condvar::new(),
            hand: Mutex::new(None),
        }
    }

    // A slot that gives its answer to `hand`.
    pub(super) fn handing(hand: Hand) -> Self {
        Self {
            hand: Mutex::new(Some(hand)),
            ..Self::waiting()
        }
    }

    pub(super) fn put(&self, reply: Reply) {
        let hand = self
            .hand
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(hand) = hand {
            hand(reply);
            return;
        }
        *self.reply.lock().unwrap_or_else(PoisonError::into_inner) = Some(reply);
        self.ready.notify_all();
    }

    // Waits until `deadline` for the answer; past it a write is `Ambiguous`,
    // a query `Busy`.
    pub(super) fn wait(&self, deadline: Instant, write: bool) -> Reply {
        let mut held = self.reply.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(reply) = held.take() {
                return reply;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return if write { Reply::Ambiguous } else { Reply::Busy };
            }
            held = self
                .ready
                .wait_timeout(held, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}
