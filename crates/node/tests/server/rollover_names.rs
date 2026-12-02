//! docs/specs/rollover-route AC-3: how many taken backing names a data
//! stream's rollover moves past.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_meta::{DeleteMode, DescriptorStore};

use crate::rollover_route::{BUF, call, json, rig};

// AC-3: eight taken names are moved past; a ninth is the refusal.
#[test]
fn a_rollover_moves_past_eight_taken_backing_names_and_no_more() {
    for (taken, rolls) in [(8u32, true), (9, false)] {
        let r = rig();
        assert_eq!(call(&r, "PUT", "/_data_stream/logs-1", None).status, 200);
        let store = Arc::clone(&r.store) as Arc<dyn BlobStore>;
        let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).expect("names");
        let mut buf = vec![0u8; BUF];
        for generation in 2..2 + taken {
            let name = format!(".ds-logs-1-{generation:06}");
            let squatter = oss_format::IndexRecord::new(&name, "squat", 1);
            descriptors
                .create(&squatter, 1, &mut buf)
                .expect("squatter");
        }
        let reply = call(&r, "POST", "/logs-1/_rollover", None);
        if rolls {
            assert_eq!(json(&reply)["new_index"], ".ds-logs-1-000010");
        } else {
            // The last name's own refusal, not a search past the bound.
            assert_eq!(reply.status, 400);
            assert!(
                String::from_utf8_lossy(&reply.body).contains(".ds-logs-1-000010"),
                "{}",
                String::from_utf8_lossy(&reply.body)
            );
            let got = json(&call(&r, "GET", "/_data_stream/logs-1", None));
            assert_eq!(got["data_streams"][0]["generation"], 1);
        }
    }
}
