//! A node's answers to `cluster:monitor/nodes/usage[n]` and
//! `cluster:monitor/nodes/hot_threads[n]`.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/node/usage/NodeUsage.java`
//! and `node/hotthreads/NodeHotThreads.java` at 3.10.0.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::Output;

use crate::Error;

/// `NodeUsage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeUsage {
    /// This node.
    pub node: DiscoveryNode,
    /// When it was read, in epoch milliseconds.
    pub timestamp: i64,
    /// Since when the counts run, in epoch milliseconds.
    pub since: i64,
    /// REST action counts by handler name, when asked for.
    pub rest: Option<Vec<(String, i64)>>,
    /// Whether aggregation counts were asked for: written as an empty map,
    /// as this node counts none.
    pub aggregations: bool,
}

impl NodeUsage {
    /// `NodeUsage.writeTo`: the two maps as generic values, a map
    /// (type 10) or null.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        const MAP: u8 = 10;
        const NULL: u8 = 0xff;
        const LONG: u8 = 2;
        self.node.write(out, true)?;
        out.long(self.timestamp)?;
        out.long(self.since)?;
        match &self.rest {
            None => out.byte(NULL)?,
            Some(counts) => {
                out.byte(MAP)?;
                out.count(counts.len())?;
                for (name, count) in counts {
                    out.string(name)?;
                    out.byte(LONG)?;
                    out.long(*count)?;
                }
            }
        }
        if self.aggregations {
            out.byte(MAP)?;
            out.count(0)?;
        } else {
            out.byte(NULL)?;
        }
        Ok(())
    }
}

/// `NodeHotThreads`: the node and its report as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeHotThreads {
    /// This node.
    pub node: DiscoveryNode,
    /// The report.
    pub text: String,
}

impl NodeHotThreads {
    /// `NodeHotThreads.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        Ok(out.string(&self.text)?)
    }
}
