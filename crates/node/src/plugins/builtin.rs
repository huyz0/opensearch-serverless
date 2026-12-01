//! Built-in plugins (docs/specs/plugin-system slice 8): core code the node
//! assembles in process and serves through its own route handlers, such as
//! learning to rank. The plugin system lists each beside the policy's
//! plugins, names it as the holder of its routes, and keeps its id from a
//! policy entry. A built-in is present when the router holds one of its
//! routes, so a node whose setting turns it off lists none.

/// One built-in plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtin {
    /// Its id, as the status route shows it.
    pub id: &'static str,
    /// The path prefixes its routes live under, on whole segments.
    pub prefixes: &'static [&'static str],
}

/// Learning to rank: the feature store routes, `sltr` and `ltr_log`.
pub const LTR: Builtin = Builtin {
    id: "ltr",
    prefixes: &["/_ltr", "/_plugins/_ltr"],
};

/// Every built-in plugin this build knows.
pub const BUILTINS: &[Builtin] = &[LTR];

/// Whether `path` is under `prefix` on whole segments.
fn under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Builtin {
    /// Whether route `pattern` is this plugin's.
    pub fn holds(&self, pattern: &str) -> bool {
        self.prefixes.iter().any(|p| under(pattern, p))
    }
}

/// The built-in plugin holding route `pattern`, if any.
pub fn holder(pattern: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.holds(pattern))
}

/// Each built-in plugin with a route in `patterns`, and how many it holds.
pub fn present<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Vec<(&'static Builtin, usize)> {
    let mut counts = [0usize; BUILTINS.len()];
    for p in patterns {
        if let Some(i) = BUILTINS.iter().position(|b| b.holds(p)) {
            counts[i] = counts[i].saturating_add(1);
        }
    }
    BUILTINS
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .collect() // ALLOC: start-time, one entry per built-in plugin.
}

#[cfg(test)]
mod tests {
    use super::{LTR, holder, present};

    #[test]
    fn a_route_is_learning_to_ranks_on_whole_segments_only() {
        assert!(LTR.holds("/_ltr"));
        assert!(LTR.holds("/_ltr/{store}/_model/{name}"));
        assert!(LTR.holds("/_plugins/_ltr/_stats"));
        assert!(!LTR.holds("/_ltrx"));
        assert!(!LTR.holds("/_plugins/_ltrx/a"));
        assert!(!LTR.holds("/_plugins"));
        assert_eq!(holder("/_ltr/_stats"), Some(&LTR));
        assert_eq!(holder("/_search"), None);
    }

    #[test]
    fn present_counts_each_built_ins_routes_and_skips_one_with_none() {
        assert_eq!(present(["/_ltr", "/_search", "/_ltr/{store}"]), [(&LTR, 2)]);
        assert!(present(["/_search"]).is_empty());
    }
}
