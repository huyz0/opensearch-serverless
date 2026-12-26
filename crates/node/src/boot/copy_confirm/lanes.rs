//! The transport lanes the holder's actions take: copy confirmations, their
//! bulk asks, and peer blob reads, searches' apart from holders' copies.

use oss_transport::actions::blob::{BLOB_READ_ACTION, COPY_READ_LANE_HEADER};
use oss_transport::actions::copy_confirm::{BULK_LANE_HEADER, COPY_CONFIRM_ACTION};
use oss_transport::server::{Lane, ServerConfig};

use super::{lane, quorum_log, state_role};
use crate::boot::config::NodeConfig;

/// `transport` with the confirmations' lane, when the switch is on, and the
/// peer reads' lane, when the node keeps local copies.
pub(in crate::boot) fn with_lane(config: &NodeConfig, transport: ServerConfig) -> ServerConfig {
    let mut transport = state_role::with_lane(config, quorum_log::with_lane(config, transport));
    transport.lanes.extend(copy_lanes(config));
    transport
}

/// The peer reads' lanes, when the node keeps local copies, and the
/// confirmations' lanes, when the switch is on.
pub(crate) fn copy_lanes(config: &NodeConfig) -> Vec<Lane> {
    // ALLOC: at most four lanes, once a node.
    let mut lanes = Vec::with_capacity(4);
    if let Some(lane) = config.peer_reads {
        lanes.push(Lane {
            // ALLOC: one action name, once a node.
            actions: vec![BLOB_READ_ACTION.to_owned()],
            workers: lane.workers,
            queue: lane.queue,
            header: None,
        });
        // Holders' reads of an ebs commit, apart from searches' reads and
        // sized as they are (docs/specs/ebs-accept).
        let (key, value) = COPY_READ_LANE_HEADER;
        lanes.push(Lane {
            // ALLOC: one action name and one header, once a node.
            actions: vec![BLOB_READ_ACTION.to_owned()],
            workers: lane.workers,
            queue: lane.queue,
            header: Some((key.to_owned(), value.to_owned())),
        });
    }
    if let Some(lane) = lane(config) {
        lanes.push(Lane {
            // ALLOC: one action name, once a node.
            actions: vec![COPY_CONFIRM_ACTION.to_owned()],
            workers: lane.workers,
            queue: lane.queue,
            header: None,
        });
    }
    if let Some(lane) = config.local_copy.as_ref().and_then(|c| c.confirm_bulk) {
        let (key, value) = BULK_LANE_HEADER;
        lanes.push(Lane {
            // ALLOC: one action name and one header, once a node.
            actions: vec![COPY_CONFIRM_ACTION.to_owned()],
            workers: lane.workers,
            queue: lane.queue,
            header: Some((key.to_owned(), value.to_owned())),
        });
    }
    lanes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr};

    fn config(confirm: &str) -> NodeConfig {
        let lookup = |key: &str| match key {
            "OSS_NODE_ID" => Some("n1".to_owned()),
            "OSS_STORE" => Some("fs".to_owned()),
            "OSS_FS_ROOT" => Some("/unused".to_owned()),
            "OSS_LOCAL_COPY_DIR" => Some("/unused-copies".to_owned()),
            "OSS_LOCAL_COPY_BYTES" => Some("1048576".to_owned()),
            "OSS_EBS_COPY_CONFIRM" => Some(confirm.to_owned()),
            "OSS_EBS_COPY_CONFIRM_WORKERS" => Some("3".to_owned()),
            "OSS_EBS_COPY_CONFIRM_QUEUE" => Some("7".to_owned()),
            _ => None,
        };
        NodeConfig::from_lookup(lookup).expect("valid")
    }

    fn transport() -> ServerConfig {
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        ServerConfig::new(crate::boot::transport::describe("n1", "e", at), "c", 4)
    }

    fn blob_lanes() -> Vec<Lane> {
        let lane = |header: Option<(&str, &str)>| Lane {
            actions: vec![BLOB_READ_ACTION.to_owned()],
            workers: 2,
            queue: 32,
            header: header.map(|(k, v)| (k.to_owned(), v.to_owned())),
        };
        vec![lane(None), lane(Some(COPY_READ_LANE_HEADER))]
    }

    // docs/specs/ebs-copy-confirm AC-23, docs/specs/ebs-peer-reads AC-8,
    // docs/specs/ebs-accept AC-6
    #[test]
    fn the_lane_is_added_only_with_the_switch_on() {
        assert_eq!(
            with_lane(&config("false"), transport()).lanes,
            blob_lanes(),
            "a node keeping local copies serves peer reads on their own lanes"
        );
        assert_eq!(
            with_lane(&config("true"), transport()).lanes,
            [
                blob_lanes(),
                vec![
                    Lane {
                        actions: vec![COPY_CONFIRM_ACTION.to_owned()],
                        workers: 3,
                        queue: 7,
                        header: None,
                    },
                    // Drains' and repairs' asks, at the settings' defaults
                    // (docs/specs/ebs-recopy-time).
                    Lane {
                        actions: vec![COPY_CONFIRM_ACTION.to_owned()],
                        workers: 2,
                        queue: 64,
                        header: Some((
                            BULK_LANE_HEADER.0.to_owned(),
                            BULK_LANE_HEADER.1.to_owned()
                        )),
                    }
                ],
            ]
            .concat()
        );
    }

    // docs/specs/ebs-peer-reads AC-8
    #[test]
    fn a_node_without_local_copies_serves_no_peer_reads() {
        let lookup = |key: &str| match key {
            "OSS_NODE_ID" => Some("n1".to_owned()),
            "OSS_STORE" => Some("fs".to_owned()),
            "OSS_FS_ROOT" => Some("/unused".to_owned()),
            _ => None,
        };
        let config = NodeConfig::from_lookup(lookup).expect("valid");
        assert_eq!(config.peer_reads, None);
        assert!(with_lane(&config, transport()).lanes.is_empty());
    }
}
