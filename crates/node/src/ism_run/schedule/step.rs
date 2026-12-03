//! One step of a claimed index: the record re-read, evaluated and written
//! back over what was read.

use oss_format::DocKind;
use oss_meta::MetaError;
use serde_json::{Value, json};

use super::{Owned, Scheduler};
use crate::ism_run::evaluate;

impl Scheduler {
    /// Re-reads the record (another writer may have changed it since the
    /// refresh), evaluates it and writes it back if it changed.
    pub(super) fn run(
        &self,
        owned: &Owned,
        slot: u64,
        now_ms: i64,
        marker: &mut [u8],
    ) -> Result<Option<Value>, MetaError> {
        let mut doc = vec![0u8; DocKind::IsmManaged.max_doc_bytes()];
        let Some(n) = self.managed.get(&owned.index, marker, &mut doc)? else {
            return Ok(None);
        };
        let Ok(mut fresh) = serde_json::from_slice::<Value>(doc.get(..n).unwrap_or_default())
        else {
            return Ok(None);
        };
        // What is stored now: the outcome is written only over this.
        let stored = fresh.clone();
        // The count the owner verified since the record was written.
        if let Some(docs) = owned.record["docs_seen"].as_u64() {
            fresh["docs_seen"] = Value::from(docs);
        }
        if fresh["enabled"].as_bool() != Some(true)
            || fresh["policy_id"] != owned.record["policy_id"]
        {
            return Ok(None);
        }
        let step = evaluate(&fresh, &owned.policy, now_ms, self.backend.as_ref());
        let mut next = step.record;
        let floor = i64::try_from(slot).unwrap_or(i64::MAX).saturating_add(1);
        next["next_eval"] = step.next_eval.map_or(Value::Null, |t| json!(t.max(floor)));
        if next["deleted"] == true {
            // The index is gone with its record's reason to exist.
            self.managed.delete(&owned.index, marker)?;
            return Ok(None);
        }
        if next == fresh {
            return Ok(Some(next));
        }
        // ALLOC: the document's text, a few hundred bytes.
        let bytes = next.to_string().into_bytes();
        // Fenced: the record is replaced only while it is still the one this
        // evaluation read. A node whose claim lapsed during a slow action, or
        // a change recorded meanwhile (a retry, a new policy), leaves the
        // record as it is and the next evaluation starts from it.
        let mut landed = false;
        let mut body = vec![0u8; DocKind::IsmManaged.max_doc_bytes()];
        self.managed
            .update(&owned.index, marker, &mut body, &mut |old| {
                landed = false;
                let same = old
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                    .is_some_and(|now| now == stored);
                landed = same;
                Ok(same.then(|| bytes.clone()))
            })?;
        if !landed {
            return Ok(None);
        }
        self.leave_history(&fresh, &next, now_ms);
        Ok(Some(next))
    }
}
