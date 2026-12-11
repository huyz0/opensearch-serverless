//! docs/specs/node-stats AC-9, AC-10: the `fs` and `transport` sections.

use super::*;

// docs/specs/node-stats AC-9, AC-10
#[test]
fn node_stats_measure_the_file_system_and_draw_the_transport_counters() {
    let r = two_nodes();
    let n1 = &json(&r, "/_nodes/_local/stats/fs,transport")["nodes"]["n1"];
    assert_eq!(
        n1["transport"],
        serde_json::json!({
            "server_open": 2, "total_outbound_connections": 3,
            "rx_count": 11, "rx_size_in_bytes": 1100,
            "tx_count": 13, "tx_size_in_bytes": 1300
        })
    );
    if cfg!(target_os = "linux") {
        let fs = &n1["fs"];
        let total = fs["total"]["total_in_bytes"].as_u64().expect("total");
        let free = fs["total"]["free_in_bytes"].as_u64().expect("free");
        let available = fs["total"]["available_in_bytes"].as_u64().expect("avail");
        assert!(total > 0 && free <= total && available <= free, "{fs}");
        let data = fs["data"].as_array().expect("data");
        assert_eq!(data.len(), 1, "{fs}");
        assert_eq!(data[0]["total_in_bytes"], total);
        assert!(
            data[0]["mount"]
                .as_str()
                .is_some_and(|m| m.starts_with('/'))
        );
        assert!(fs["io_stats"]["total"]["operations"].is_u64(), "{fs}");
    }
}
