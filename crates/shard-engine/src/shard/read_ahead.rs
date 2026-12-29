//! Reading a source before the shard is held: the fast path's plan, given
//! out to read sources against with no shard borrowed, and `index_routed`,
//! which indexes with no such read (`Shard::index_read` takes one).

use oss_doc::fast::{Fast, FastPlan};

use super::{Expect, Refused, Shard, Written, uid};

impl Shard<'_> {
    /// As [`Shard::index`], keeping the custom `routing` value so a get
    /// returns it. A routed document takes the complete path.
    ///
    /// # Errors
    ///
    /// As [`Shard::index`].
    pub fn index_routed(
        &mut self,
        id: &str,
        source: &[u8],
        routing: Option<&str>,
        create: bool,
        expect: &Expect,
    ) -> Result<Written, Refused> {
        self.index_read(id, source, routing, create, expect, None)
    }

    /// The fast path's current plan, to read sources against away from
    /// this shard with [`Shard::read_ahead`]; `None` when every source
    /// takes the complete path.
    pub fn fast_plan(&mut self) -> Option<FastPlan> {
        self.fast.plan(&self.indexer, &self.mapping)
    }

    /// `source` of `id` read against `plan`, as [`Shard::index_read`]
    /// would read it, or `None` when it takes another path (a routed
    /// document, an id with no key, a source the plan declines).
    #[must_use]
    pub fn read_ahead(
        plan: &FastPlan,
        id: &str,
        source: &[u8],
        routing: Option<&str>,
    ) -> Option<Fast> {
        if routing.is_some() {
            return None;
        }
        plan.prepare(source, &uid(id).ok()?)
    }
}
