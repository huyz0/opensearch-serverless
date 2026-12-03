//! The roles `_nodes` and `_cat/nodes` show for a node.

use oss_format::NodeLease;

/// The roles a client is shown: the node's own, without the one that says
/// it answers heartbeats, which is for its peers.
pub(crate) fn shown_roles(lease: &NodeLease) -> Vec<String> {
    lease
        .roles()
        .iter()
        .filter(|r| *r != oss_cluster::lease::heartbeat::HEARTBEAT_ROLE)
        .cloned() // ALLOC: a node's few roles, a listing.
        .collect() // ALLOC: as above.
}

/// Stock's one-letter role abbreviations, `-` for none.
pub(super) fn abbreviations(roles: &[String]) -> String {
    // ALLOC: one letter a role.
    let letters: String = roles
        .iter()
        .map(|r| match r.as_str() {
            "cluster_manager" | "master" => 'm',
            "data" => 'd',
            "ingest" => 'i',
            "remote_cluster_client" => 'r',
            "search" => 's',
            "warm" => 'w',
            "ml" => 'l',
            _ => '-',
        })
        .collect();
    if letters.is_empty() {
        "-".to_owned()
    } else {
        letters
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_role_that_says_a_node_answers_heartbeats_is_not_shown_to_clients() {
        let mut lease = NodeLease::new("n1", "e", "127.0.0.1:9300", 0);
        lease.set_roles(vec![
            "heartbeat".to_owned(),
            "search".to_owned(),
            "write".to_owned(),
        ]);
        assert_eq!(shown_roles(&lease), ["search", "write"]);
        assert_eq!(abbreviations(&shown_roles(&lease)), "s-");
        assert!(shown_roles(&NodeLease::new("n2", "e", "a", 0)).is_empty());
    }
}
