//! Holders that could not read the deadline and the bulk mark: older
//! processes, asked without them from then on (docs/specs/ebs-recopy-time).

use std::sync::{Mutex, PoisonError};

/// The most processes remembered; the oldest is forgotten past it, and is
/// asked with the flags once more if it is still running.
const MOST: usize = 1024;

/// Ephemeral ids of processes that refused the flags, in the order noted.
#[derive(Debug, Default)]
pub(super) struct Older {
    ids: Mutex<Vec<String>>,
}

impl Older {
    /// Whether the process `ephemeral` refused the flags.
    pub(super) fn knows(&self, ephemeral: &str) -> bool {
        self.ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|id| id == ephemeral)
    }

    /// Remembers that the process `ephemeral` refused the flags.
    pub(super) fn note(&self, ephemeral: &str) {
        let mut ids = self.ids.lock().unwrap_or_else(PoisonError::into_inner);
        if ids.iter().any(|id| id == ephemeral) {
            return;
        }
        if ids.len() >= MOST {
            ids.remove(0);
        }
        // ALLOC: one id a process that refused, at most MOST.
        ids.push(ephemeral.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_remembered_once_and_the_oldest_forgotten_past_the_bound() {
        let older = Older::default();
        assert!(!older.knows("e0"));
        for n in 0..=MOST {
            older.note(&format!("e{n}"));
            older.note(&format!("e{n}"));
        }
        assert!(!older.knows("e0"), "the oldest is forgotten");
        assert!(older.knows("e1"));
        assert!(older.knows(&format!("e{MOST}")));
        assert_eq!(older.ids.lock().unwrap().len(), MOST);
    }
}
