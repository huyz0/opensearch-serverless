//! The index names no request may capture or restore into: patterns an
//! operator declares, in the simple `*` syntax, as the shell's `SystemIndices`
//! holds the ones plugins declare.

use crate::glob::glob;
use crate::route::resolve::Refusal;

/// The declared patterns.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SystemIndices {
    patterns: Vec<String>,
}

impl SystemIndices {
    /// No system index: nothing is refused.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The patterns in a comma-separated list; blanks are dropped.
    #[must_use]
    pub fn parse(list: &str) -> Self {
        Self {
            patterns: list
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                // ALLOC: one entry a pattern, once a node.
                .map(str::to_owned)
                .collect(),
        }
    }

    /// Whether `index` matches a declared pattern.
    #[must_use]
    pub fn contains(&self, index: &str) -> bool {
        self.patterns.iter().any(|p| glob(p, index))
    }
}

/// The declared patterns as a node follows them: replaced while it runs,
/// read by one `Arc` clone.
#[derive(Debug, Default)]
pub struct LiveSystemIndices {
    held: std::sync::RwLock<std::sync::Arc<SystemIndices>>,
}

impl LiveSystemIndices {
    /// Patterns fixed at `list`, a comma-separated list.
    #[must_use]
    pub fn fixed(list: &str) -> Self {
        let live = Self::default();
        live.set(list);
        live
    }

    /// Puts the patterns in `list` in force; a list that is the same changes nothing.
    pub fn set(&self, list: &str) {
        let next = SystemIndices::parse(list);
        let mut slot = self
            .held
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if **slot != next {
            // ALLOC: one entry a pattern, when the list changed.
            *slot = std::sync::Arc::new(next);
        }
    }

    /// Whether `index` matches a pattern in force.
    #[must_use]
    pub fn contains(&self, index: &str) -> bool {
        self.held
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(index)
    }
}

/// The refusal for restoring a system index, or into one.
#[must_use]
pub fn restore_refusal(index: &str) -> Refusal {
    Refusal {
        status: 403,
        kind: "system_index",
        // ALLOC: error path; one message.
        reason: format!("[{index}] is a system index and cannot be restored"),
        index: None,
        meta: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_a_system_index_when_a_pattern_matches_all_of_it() {
        let s = SystemIndices::parse(" .kibana*, .tasks ,,");
        assert!(s.contains(".kibana"));
        assert!(s.contains(".kibana_1"));
        assert!(s.contains(".tasks"));
        assert!(
            !s.contains(".tasks2"),
            "an exact pattern matches the whole name"
        );
        assert!(!s.contains("logs"));
        assert!(!SystemIndices::none().contains(".kibana"));
        assert!(!SystemIndices::parse("").contains(""));
    }

    #[test]
    fn the_restore_refusal_is_a_403() {
        let r = restore_refusal(".kibana");
        assert_eq!((r.status, r.kind), (403, "system_index"));
        assert!(r.reason.contains(".kibana") && r.reason.contains("restored"));
    }
}
