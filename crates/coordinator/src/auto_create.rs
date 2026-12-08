//! Which index names a write may create by naming them: the value of the
//! stock `action.auto_create_index` setting.
//!
//! `true` lets every name be created, `false` none. Otherwise the value is a
//! comma-separated list of patterns, each optionally prefixed `+` (allow, the
//! default) or `-` (refuse); the first pattern a name matches decides, and a
//! name no pattern matches is not created.

use crate::glob::glob;

/// The stock key.
pub const KEY: &str = "action.auto_create_index";

/// What the setting holds, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Policy {
    /// `true` or `false`.
    All(bool),
    /// Patterns in order, each with whether a match allows the name.
    Patterns(Vec<(bool, String)>),
}

impl Default for Policy {
    /// `true`, as stock.
    fn default() -> Self {
        Self::All(true)
    }
}

impl Policy {
    /// The policy `value` states.
    ///
    /// # Errors
    ///
    /// The refusal stock gives a list with an empty pattern.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "true" => return Ok(Self::All(true)),
            "false" => return Ok(Self::All(false)),
            _ => {}
        }
        // ALLOC: one entry a pattern, once a setting change.
        let mut rules = Vec::new();
        for part in value.split(',') {
            let part = part.trim();
            let (allow, pattern) = match part.as_bytes().first() {
                Some(b'+') => (true, part.get(1..).unwrap_or_default()),
                Some(b'-') => (false, part.get(1..).unwrap_or_default()),
                _ => (true, part),
            };
            if pattern.is_empty() {
                // ALLOC: error path; one message.
                return Err(format!(
                    "Can't parse [{KEY}] value [{value}]: an index pattern is empty"
                ));
            }
            // ALLOC: one entry a pattern, once a setting change.
            rules.push((allow, pattern.to_owned()));
        }
        Ok(Self::Patterns(rules))
    }

    /// Whether a write may create `index`.
    #[must_use]
    pub fn allows(&self, index: &str) -> bool {
        match self {
            Self::All(all) => *all,
            Self::Patterns(rules) => rules
                .iter()
                .find(|(_, pattern)| glob(pattern, index))
                .is_some_and(|(allow, _)| *allow),
        }
    }

    /// Whether any name may be created: false lets a write skip the check.
    #[must_use]
    pub fn any(&self) -> bool {
        !matches!(self, Self::All(false))
    }
}

/// The policy as a node follows it: replaced while it runs, read by one
/// `Arc` clone.
#[derive(Debug, Default)]
pub struct LivePolicy {
    held: std::sync::RwLock<std::sync::Arc<Policy>>,
}

impl LivePolicy {
    /// Puts `value` in force; a value that does not parse leaves the policy as it is.
    pub fn set(&self, value: &str) {
        let Ok(next) = Policy::parse(value) else {
            return;
        };
        self.put(next);
    }

    /// Puts the stock default (`true`) in force: the setting is unset.
    pub fn reset(&self) {
        self.put(Policy::default());
    }

    fn put(&self, next: Policy) {
        let mut slot = self
            .held
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if **slot != next {
            // ALLOC: one entry a pattern, when the setting changed.
            *slot = std::sync::Arc::new(next);
        }
    }

    /// The policy in force.
    #[must_use]
    pub fn current(&self) -> std::sync::Arc<Policy> {
        std::sync::Arc::clone(
            &self
                .held
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn true_and_false_allow_all_or_none() {
        assert!(Policy::parse("true").unwrap().allows("x"));
        assert!(!Policy::parse(" false ").unwrap().allows("x"));
        assert!(!Policy::parse("false").unwrap().any());
        assert!(Policy::parse("true").unwrap().any());
    }

    #[test]
    fn the_first_matching_pattern_decides_and_no_match_refuses() {
        let p = Policy::parse("-logs-bad*, +logs-*, other").unwrap();
        assert!(p.allows("logs-ok"));
        assert!(!p.allows("logs-bad-1"));
        assert!(p.allows("other"));
        assert!(!p.allows("else"));
        assert!(p.any());
    }

    #[test]
    fn an_empty_pattern_is_refused_with_its_value() {
        for bad in ["", "a,,b", "+", "-", "a,"] {
            let e = Policy::parse(bad).unwrap_err();
            assert!(e.contains(&format!("[{bad}]")), "{e}");
        }
    }

    #[test]
    fn the_live_policy_follows_set_and_reset_and_ignores_a_bad_value() {
        let live = LivePolicy::default();
        assert!(live.current().allows("a"));
        live.set("b*");
        assert!(!live.current().allows("a"));
        assert!(live.current().allows("bc"));
        live.set("a,,");
        assert!(live.current().allows("bc"));
        live.reset();
        assert!(live.current().allows("a"));
    }
}
