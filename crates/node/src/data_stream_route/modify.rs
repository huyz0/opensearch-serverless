//! One stream owns its canonical backing namespace. Only historical
//! generations may leave it, through the rollover alias protocol.
use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Modify {
    actions: Vec<Action>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    remove_backing_index: Member,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    data_stream: String,
    index: String,
}

fn generation(name: &str, index: &str) -> Result<i64, RestError> {
    if let Some((_, suffix)) = index.rsplit_once('-')
        && let Ok(n) = suffix.parse::<i64>()
        && n > 0
        && backing_index_name(name, n) == index
    {
        return Ok(n);
    }
    Err(RestError::illegal_argument(
        "expected a native backing index of this stream",
    ))
}

impl DataStreamService {
    pub(super) fn modify(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        crate::route_util::catalog_page::unscoped(req)?;
        req.body().reserve(2 << 20)?;
        let bytes = crate::route_util::read_body(req, 16 << 10, "stream changes exceed 16 KiB")?;
        // ALLOC: typed actions bounded by the body and its parse reservation.
        let changes: Modify = serde_json::from_slice(&bytes)
            .map_err(|_| RestError::illegal_argument("only remove_backing_index is supported"))?;
        let Some(first) = changes
            .actions
            .first()
            .filter(|_| changes.actions.len() <= 16)
        else {
            return Err(RestError::illegal_argument("expected 1 to 16 actions"));
        };
        let name = &first.remove_backing_index.data_stream;
        if name.starts_with('.') || validate_index_or_alias(name).is_err() {
            return Err(RestError::illegal_argument(
                "expected one literal stream name",
            ));
        }
        for (at, action) in changes.actions.iter().enumerate() {
            let item = &action.remove_backing_index;
            if &item.data_stream != name
                || validate_index_or_alias(&item.index).is_err()
                || changes
                    .actions
                    .iter()
                    .take(at)
                    .any(|other| other.remove_backing_index.index == item.index)
            {
                return Err(RestError::illegal_argument(
                    "each backing index must occur once and belong to the same stream",
                ));
            }
            generation(name, &item.index)?;
        }
        req.body().reserve(self.buffer_bytes.saturating_mul(6))?;
        let Some(at) = self
            .mutate(|m| m.resolve_for_mutation(name))
            .map_err(read_failed)?
        else {
            return Err(missing(name));
        };
        let before = at.alias;
        if !before.data_stream {
            return Err(missing(name));
        }
        if before.mutation_pending() {
            return Err(contended(name));
        }
        if before.indices.len() > 1024 {
            return Err(RestError::illegal_argument(
                "membership changes support at most 1024 backing indices",
            ));
        }
        // ALLOC: one ordered member per backing index of the bounded stream.
        let mut members = std::collections::BTreeMap::new();
        for item in &before.indices {
            let number = generation(name, item)?;
            if members
                .last_key_value()
                .is_some_and(|(last, _)| *last >= number)
            {
                return Err(RestError::illegal_argument(
                    "backing generations must be ordered",
                ));
            }
            members.insert(number, item.clone());
        }
        if members.last_key_value().map(|(n, _)| *n) != Some(before.generation) {
            return Err(changed(name));
        }
        // ALLOC: one descriptor buffer reused across the validated actions.
        let mut buf = vec![0; self.buffer_bytes];
        for action in &changes.actions {
            let index = &action.remove_backing_index.index;
            let n = generation(name, index)?;
            if n >= before.generation {
                return Err(RestError::illegal_argument(
                    "only older backing indices can be modified",
                ));
            }
            if members.remove(&n).is_none() {
                return Err(RestError::illegal_argument("index is not a stream member"));
            }
            let record = self
                .descriptors
                .get(index, &mut buf)
                .map_err(read_failed)?
                .ok_or_else(|| crate::get_route::index_not_found(index))?;
            if oss_format::is_restoring(record.settings) {
                return Err(changed(name));
            }
            crate::metadata_block::check_settings(index, record.settings)?;
        }
        let after = before.with_members(members.into_values().collect());
        match self.mutate(|m| m.update_alias(&before, &after, at.generation)) {
            Ok(Some(_)) => resp.send(200, JSON, ACK),
            Ok(None)
            | Err(MetaError::Superseded | MetaError::Contended | MetaError::MissingMember(_)) => {
                Err(changed(name))
            }
            Err(e) => Err(read_failed(e)),
        }
    }
}
