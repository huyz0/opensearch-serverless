//! The history document a runner step leaves.

use oss_ext::doc_sink::Doc;
use serde_json::{Value, json};

use super::{HISTORY_INDEX, Scheduler};

impl Scheduler {
    /// One history document when what a step did (state, action, step or
    /// message) is not what the record said before.
    pub(super) fn leave_history(&self, before: &Value, after: &Value, now_ms: i64) {
        let Some(sink) = &self.history else {
            return;
        };
        let same = ["state", "action", "step", "info", "retry_info"]
            .iter()
            .all(|k| before[*k] == after[*k]);
        if same {
            return;
        }
        let doc = json!({"managed_index_meta_data": {
            "index": after["index"], "index_uuid": after["index_uuid"],
            "policy_id": after["policy_id"], "state": after["state"],
            "action": after["action"], "step": after["step"],
            "retry_info": after["retry_info"], "info": after["info"]},
            "history_timestamp": now_ms});
        // ALLOC: one document a changed step, a few hundred bytes.
        let source = doc.to_string().into_bytes();
        // Best effort: a history that cannot be written must not hold the step.
        let _ = sink.index(HISTORY_INDEX, &[Doc { id: None, source }]);
    }
}
