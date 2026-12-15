//! What the node membership provider last listed, kept in memory for the
//! state role: node names only, with the time they were read. A hint, never a
//! truth: a view older than its limit is no view.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The names the provider listed, and when.
#[derive(Default)]
pub struct View {
    seen: Mutex<Option<(Instant, Vec<String>)>>,
}

impl View {
    /// Keeps `names`, the node names of a provider's answer.
    pub fn set(&self, names: Vec<String>) {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), names));
    }

    /// The names, when they were listed within `max_age`.
    #[must_use]
    pub fn names(&self, max_age: Duration) -> Option<Vec<String>> {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.as_ref()
            .filter(|(at, _)| at.elapsed() <= max_age)
            .map(|(_, names)| names.clone())
    }
}

/// The view of this process: one node runs in a process, and its provider
/// loop writes it.
#[must_use]
pub fn shared() -> Arc<View> {
    static VIEW: OnceLock<Arc<View>> = OnceLock::new();
    Arc::clone(VIEW.get_or_init(Arc::default))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_kept_and_an_old_view_is_none() {
        let v = View::default();
        assert_eq!(v.names(Duration::from_secs(1)), None);
        v.set(vec!["state-0".to_owned(), "state-1".to_owned()]);
        assert_eq!(
            v.names(Duration::from_secs(60)),
            Some(vec!["state-0".to_owned(), "state-1".to_owned()])
        );
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(v.names(Duration::from_millis(1)), None);
    }
}
