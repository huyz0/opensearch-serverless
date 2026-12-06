//! Stock component names and reserved ids for the plugins built into the node.

/// One built-in plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtin {
    /// Its id, as the status route shows it.
    pub id: &'static str,
    /// The stock plugin's name, as `_cat/plugins` shows it.
    pub component: &'static str,
}

/// Learning to rank, including its feature-store routes and rescorer.
pub const LTR: Builtin = stock("ltr", "opensearch-ltr");

const fn stock(id: &'static str, component: &'static str) -> Builtin {
    Builtin { id, component }
}

/// The complete inventory of built-in plugin ids and stock component names.
pub const BUILTINS: &[Builtin] = &[
    stock("alerting", "opensearch-alerting"),
    stock("anomaly_detection", "opensearch-anomaly-detection"),
    stock("asynchronous_search", "opensearch-asynchronous-search"),
    stock("geospatial", "opensearch-geospatial"),
    stock("ism", "opensearch-index-management"),
    stock("knn", "opensearch-knn"),
    LTR,
    stock("ml", "opensearch-ml"),
    stock("notifications", "opensearch-notifications"),
    stock("observability", "opensearch-observability"),
    stock("reports", "opensearch-reports-scheduler"),
    stock("security", "opensearch-security"),
    stock("sql", "opensearch-sql"),
];

/// Built-ins with live routes, and their route counts.
pub(super) fn present(
    owners: impl IntoIterator<Item = &'static str>,
) -> Vec<(&'static Builtin, usize)> {
    let mut counts = [0usize; BUILTINS.len()];
    for owner in owners {
        if let Some(i) = BUILTINS.iter().position(|b| b.id == owner) {
            counts[i] = counts[i].saturating_add(1);
        }
    }
    BUILTINS
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .collect() // ALLOC: one entry per built-in plugin, a status request.
}

#[cfg(test)]
mod tests {
    use super::{LTR, present};

    #[test]
    fn each_built_in_carries_the_stock_plugins_name() {
        let stock = [
            ("alerting", "opensearch-alerting"),
            ("anomaly_detection", "opensearch-anomaly-detection"),
            ("asynchronous_search", "opensearch-asynchronous-search"),
            ("geospatial", "opensearch-geospatial"),
            ("ism", "opensearch-index-management"),
            ("knn", "opensearch-knn"),
            ("ltr", "opensearch-ltr"),
            ("ml", "opensearch-ml"),
            ("notifications", "opensearch-notifications"),
            ("observability", "opensearch-observability"),
            ("reports", "opensearch-reports-scheduler"),
            ("security", "opensearch-security"),
            ("sql", "opensearch-sql"),
        ];
        let named: Vec<(&str, &str)> = super::BUILTINS
            .iter()
            .map(|b| (b.id, b.component))
            .collect();
        assert_eq!(named, stock);
    }

    #[test]
    fn present_counts_each_owner_and_ignores_unknown_ids() {
        assert_eq!(present(["ltr", "another", "ltr"]), [(&LTR, 2)]);
        assert!(present(["another"]).is_empty());
    }
}
