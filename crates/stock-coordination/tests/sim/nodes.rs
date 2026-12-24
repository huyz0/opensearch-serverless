//! The simulation's nodes and its seeded random numbers.

use std::net::{IpAddr, Ipv4Addr};

use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::version::WireVersion;

/// splitmix64.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

pub const R1: &str = "r1-eph";

pub fn node(name: &str, last: u8, manager: bool) -> DiscoveryNode {
    DiscoveryNode {
        name: name.into(),
        id: format!("{name}-id"),
        ephemeral_id: format!("{name}-eph"),
        host_name: name.into(),
        host_address: format!("10.0.0.{last}"),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)),
            host: format!("10.0.0.{last}"),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: if manager {
            vec![NodeRole::new("cluster_manager", "m", false)]
        } else {
            vec![NodeRole::data()]
        },
        version: WireVersion::SHELL,
    }
}
