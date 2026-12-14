//! The create of an index for a caller: a request, or an item of a bulk.

use oss_rest::{Request, RestError};

use super::{IndexService, is_create_key, is_pin_key, refusal};
use crate::doc_route::scratch::Caller;

impl IndexService {
    /// Creates `index` as the request `asked` says: the pins split off, the
    /// templates layered, the settings read. The uuid and the shard count.
    pub(crate) fn create_asked(
        &self,
        req: &mut Request<'_>,
        index: &str,
        asked: oss_coordinator::indices::create::CreateRequest,
    ) -> Result<(String, u32), RestError> {
        let identity = req.identity().cloned();
        let mut caller = Caller::new(req.body(), identity.as_ref());
        self.create_as(&mut caller, index, asked)
    }

    /// As [`IndexService::create_asked`], for a caller that is not a request.
    pub(crate) fn create_as(
        &self,
        caller: &mut Caller<'_>,
        index: &str,
        mut asked: oss_coordinator::indices::create::CreateRequest,
    ) -> Result<(String, u32), RestError> {
        // A setting the node does not read is refused before any request.
        // ALLOC: the non-pin settings of one create, bounded by the body.
        let own: Vec<_> = asked
            .settings
            .iter()
            .filter(|(k, _)| !is_pin_key(k))
            .cloned()
            .collect();
        crate::create_settings::refuse_others(&own, is_create_key)?;
        // The index's own analyzers are checked before any pinned module is read.
        super::analysis::custom_analysis(&asked.settings)?;
        let pins = self.pinned(caller.identity, &asked.settings)?;
        asked.settings = own;
        let asked = match &self.templates {
            Some(templates) => {
                let (mut marker, mut doc, held) = self.template_scratch(&mut *caller.scratch)?;
                let applied = templates
                    .apply(index, asked, &mut marker, &mut doc)
                    .map_err(refusal);
                drop((marker, doc));
                caller.scratch.release(held);
                let asked = applied?;
                crate::create_settings::refuse_others(&asked.settings, is_create_key)?;
                asked
            }
            None => asked,
        };
        let mut asked = asked;
        let aliases = super::aliases::plan(&mut asked)?;
        let shards = asked.shards;
        let held = self.reserve_aliases(caller, &aliases)?;
        if let Err(e) = self.check_aliases(index, &aliases) {
            caller.scratch.release(held);
            return Err(e);
        }
        let uuid = self.build_with_aliases(caller, index, asked, &pins, &aliases, held)?;
        Ok((uuid, shards))
    }
}
